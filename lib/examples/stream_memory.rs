//! Independent process for measuring requested Rust heap during archive reading.
//!
//! Usage:
//! stream_memory TOTAL_BYTES FDAT_BYTES
//! stream_memory make-deflate|make-zstd|make-xz NEW_ARCHIVE TOTAL_BYTES
//! stream_memory read ARCHIVE TOTAL_BYTES
//! The source synthesizes equal bytes without allocating the payload. Its CRC
//! and a streaming CRC of the decoded body must agree with the expected value.

use crc32fast::Hasher;
use libpna::{
    Archive, ChunkType, Compression, EntryWriteAttributes, Metadata, RawChunk, ReadOptions,
    StreamLimits, StreamingReadEntry, WriteOptions,
};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    fs::File,
    io::{self, BufWriter, Read, Write},
    num::NonZeroU32,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

struct Meter;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn added(n: usize) {
    PEAK.fetch_max(LIVE.fetch_add(n, Relaxed) + n, Relaxed);
}

// SAFETY: The wrapper forwards the exact allocation request to System and
// changes only allocation counters when the corresponding operation succeeds.
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            added(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            added(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let resized = unsafe { System.realloc(ptr, layout, size) };
        if !resized.is_null() {
            if size >= layout.size() {
                added(size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - size, Relaxed);
            }
        }
        resized
    }
}

#[global_allocator]
static ALLOCATOR: Meter = Meter;

const BYTE: u8 = 0x5a;
const SCRATCH: u32 = 64 * 1024;
const METADATA_BYTES: usize = 4608;
const METADATA_LIMIT_CHUNKS: usize = 80;
const METADATA_CHUNKS: usize = 64;
const READER_BUFFER: usize = 8 * 1024;
const MAX_REQUESTED_HEAP: usize = 128 * 1024;

struct GeneratedArchive {
    prefix: io::Cursor<Vec<u8>>,
    frame: [u8; 8],
    frame_offset: usize,
    remaining: u64,
    chunk_len: u32,
    in_chunk: u32,
    crc: Hasher,
    checksum: [u8; 4],
    crc_pos: usize,
    tail: io::Cursor<Vec<u8>>,
}

impl GeneratedArchive {
    fn new(total: u64, chunk_len: u32) -> io::Result<Self> {
        let mut writer = Archive::write_header(Vec::new())?;
        writer.write_file(
            "stream-memory".into(),
            Metadata::new(),
            WriteOptions::builder().build(),
            |_| Ok(()),
        )?;
        let mut prefix = writer.into_inner();
        prefix.truncate(prefix.len() - 12); // The empty file's FEND.
        let mut tail = Vec::new();
        let attribute = xattr();
        for _ in 0..METADATA_CHUNKS {
            libpna::io::write_chunk(&mut tail, (ChunkType::xATR, attribute))?;
        }
        libpna::io::write_chunk(&mut tail, (ChunkType::FEND, []))?;
        libpna::io::write_chunk(&mut tail, (ChunkType::AEND, []))?;
        Ok(Self {
            prefix: io::Cursor::new(prefix),
            frame: [0; 8],
            frame_offset: 8,
            remaining: total,
            chunk_len,
            in_chunk: 0,
            crc: Hasher::new(),
            checksum: [0; 4],
            crc_pos: 4,
            tail: io::Cursor::new(tail),
        })
    }
}

impl Read for GeneratedArchive {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let prefix = self.prefix.read(out)?;
        if prefix != 0 {
            return Ok(prefix);
        }
        if self.crc_pos < 4 {
            let n = (&self.checksum[self.crc_pos..]).read(out)?;
            self.crc_pos += n;
            return Ok(n);
        }
        if self.frame_offset < 8 {
            let n = (&self.frame[self.frame_offset..]).read(out)?;
            self.frame_offset += n;
            return Ok(n);
        }
        if self.in_chunk > 0 {
            let n = (self.in_chunk as usize).min(out.len());
            out[..n].fill(BYTE);
            self.crc.update(&out[..n]);
            self.in_chunk -= n as u32;
            if self.in_chunk == 0 {
                self.checksum = std::mem::replace(&mut self.crc, Hasher::new())
                    .finalize()
                    .to_be_bytes();
                self.crc_pos = 0;
            }
            return Ok(n);
        }
        if self.remaining == 0 {
            return self.tail.read(out);
        }
        self.in_chunk = self.remaining.min(u64::from(self.chunk_len)) as u32;
        self.remaining -= u64::from(self.in_chunk);
        self.frame[..4].copy_from_slice(&self.in_chunk.to_be_bytes());
        self.frame[4..].copy_from_slice(b"FDAT");
        self.crc.update(b"FDAT");
        self.frame_offset = 0;
        self.read(out)
    }
}

fn xattr() -> [u8; 64] {
    let mut attribute = [0xAA; 64];
    attribute[..4].copy_from_slice(&1u32.to_be_bytes());
    attribute[4] = b'x';
    attribute[5..9].copy_from_slice(&55u32.to_be_bytes());
    attribute
}

fn write_fixture(path: &str, total: u64, compression: Compression) -> io::Result<()> {
    let mut archive = Archive::write_header(BufWriter::new(File::create_new(path)?))?;
    archive.set_max_chunk_size(NonZeroU32::new(SCRATCH).unwrap());
    let mut attributes = EntryWriteAttributes::new(Metadata::new());
    for _ in 0..METADATA_CHUNKS {
        attributes.add_extra_chunk(RawChunk::from_data(ChunkType::xATR, xattr().to_vec()));
    }
    archive.write_file(
        "stream-memory".into(),
        attributes,
        WriteOptions::builder().compression(compression).build(),
        |writer| {
            let mut left = total;
            let buffer = [BYTE; READER_BUFFER];
            while left > 0 {
                let n = left.min(READER_BUFFER as u64) as usize;
                writer.write_all(&buffer[..n])?;
                left -= n as u64;
            }
            Ok(())
        },
    )?;
    archive.finalize()?.flush()
}

fn rss_kib() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let find = |field: &str| {
        status.lines().find_map(|line| {
            line.strip_prefix(field)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    Some((find("VmRSS:")?, find("VmHWM:")?))
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args
        .next()
        .expect("TOTAL_BYTES, make-deflate, make-zstd, make-xz, or read");
    let arg = args.next().expect("FDAT_BYTES or ARCHIVE");
    match mode.as_str() {
        "make-deflate" | "make-zstd" | "make-xz" | "read" => {
            let total = args
                .next()
                .expect("TOTAL_BYTES")
                .parse()
                .expect("unsigned byte count");
            match mode.as_str() {
                "make-deflate" => write_fixture(&arg, total, Compression::DEFLATE),
                "make-zstd" => write_fixture(&arg, total, Compression::ZSTANDARD),
                "make-xz" => write_fixture(&arg, total, Compression::XZ),
                _ => report(File::open(&arg)?, total, None),
            }
        }
        _ => {
            let total = mode.parse().expect("unsigned byte count");
            let chunk = arg.parse().expect("unsigned chunk size");
            assert!(chunk > 0);
            report(GeneratedArchive::new(total, chunk)?, total, Some(chunk))
        }
    }
}

fn report(input: impl Read, total: u64, chunk: Option<u32>) -> io::Result<()> {
    let before_rss = rss_kib();
    let baseline = LIVE.load(Relaxed);
    PEAK.store(baseline, Relaxed);
    let mut archive = Archive::read_header(input)?.into_streaming_entries(
        StreamLimits::new(SCRATCH, METADATA_BYTES, METADATA_LIMIT_CHUNKS).with_zstd_window_log(23),
    );
    let Some(StreamingReadEntry::Normal(entry)) = archive.next_entry()? else {
        panic!("expected regular file");
    };
    assert_eq!(entry.header().path().as_str(), "stream-memory");
    let mut reader = entry.reader(ReadOptions::builder().build())?;
    let mut buffer = [0; READER_BUFFER];
    let mut bytes = 0u64;
    let mut checksum = Hasher::new();
    loop {
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        checksum.update(&buffer[..n]);
    }
    let completed = reader.finish()?;
    let metadata = completed.metadata();
    assert_eq!(metadata.xattrs().len(), METADATA_CHUNKS);
    if chunk.is_some() {
        assert_eq!(metadata.compressed_size() as u64, total);
    }
    let encoded_bytes = metadata.compressed_size();
    assert!(archive.next_entry()?.is_none());
    let _input = archive.into_inner();
    let peak = PEAK.load(Relaxed) - baseline;
    let after_rss = rss_kib();
    assert!(peak <= MAX_REQUESTED_HEAP, "heap delta was {peak} bytes");
    assert_eq!(bytes, total);
    let mut expected = Hasher::new();
    buffer.fill(BYTE);
    let mut left = total;
    while left > 0 {
        let n = left.min(READER_BUFFER as u64) as usize;
        expected.update(&buffer[..n]);
        left -= n as u64;
    }
    assert_eq!(checksum.finalize(), expected.finalize());
    println!(
        "decoded_bytes={bytes} encoded_bytes={encoded_bytes} synthetic_chunk_size={chunk:?} live_heap_baseline={baseline} live_heap_delta_peak={peak} caller_stack_buffer={READER_BUFFER} data_buffer={SCRATCH} metadata_bytes={METADATA_BYTES} metadata_chunks={METADATA_LIMIT_CHUNKS} rss_before_kib={before_rss:?} rss_after_kib={after_rss:?}"
    );
    Ok(())
}
