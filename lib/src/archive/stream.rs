//! Sequential archive reading over the existing Archive reader.

mod solid;
pub use solid::*;

use super::{
    Archive, ArchiveHeader,
    read::{next_archive_number, read_part_header, verify_next_archive_number},
};
use crate::{
    Chunk, ChunkType, EntryHeader, Metadata, RawChunk, ReadOption,
    entry::{EntryReader, MetadataChunks, parse_normal_header},
    io::{ChunkBody, read_chunk_header},
    util::io::try_zeroed_vec,
};
use std::{
    collections::VecDeque,
    io::{self, Cursor, Read},
};

/// Input and decoder budgets for sequential reading.
///
/// The payload buffer and the metadata budgets are independent of the size
/// of a data chunk. Buffers supplied by the caller and password derivation
/// configured through the entry's read options are outside these limits.
#[derive(Clone, Copy, Debug)]
pub struct StreamLimits {
    data_buffer: u32,
    metadata_bytes: usize,
    metadata_chunks: usize,
    zstd_window_log: u32,
    xz_memlimit: u64,
}

impl StreamLimits {
    /// Sets the maximum data read per step and the metadata budgets per entry.
    ///
    /// The data buffer must be nonzero. Header bytes count toward the
    /// metadata budget, as do retained unknown ancillary chunks.
    #[inline]
    pub const fn new(data_buffer: u32, metadata_bytes: usize, metadata_chunks: usize) -> Self {
        Self {
            data_buffer,
            metadata_bytes,
            metadata_chunks,
            zstd_window_log: 27,
            xz_memlimit: 256 * 1024 * 1024,
        }
    }

    /// Sets the base-two logarithm of the buffered Zstandard window limit.
    ///
    /// This limits the decoder's window allocation, not buffers owned by the
    /// caller or the declared window of a frame decoded without that allocation.
    /// The default is 27 (128 MiB); the supported range is 10 through 30.
    #[inline]
    pub const fn with_zstd_window_log(mut self, log: u32) -> Self {
        self.zstd_window_log = log;
        self
    }

    /// Sets the XZ decoder memory limit in bytes (256 MiB by default).
    #[inline]
    pub const fn with_xz_memlimit(mut self, limit: u64) -> Self {
        self.xz_memlimit = limit;
        self
    }

    fn check(self) -> io::Result<()> {
        if self.data_buffer == 0
            || self.xz_memlimit == 0
            || !(10..=30).contains(&self.zstd_window_log)
        {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid stream limits",
            ))
        } else {
            Ok(())
        }
    }
}

/// Provides the input for the next physical part of a split archive.
///
/// The expected part number is the zero-based value stored in its header.
pub trait PartProvider<R> {
    /// Returns the requested part, or None if it is not available.
    ///
    /// # Errors
    ///
    /// Implementations may report an underlying I/O error.
    fn next_part(&mut self, expected: u32) -> io::Result<Option<R>>;
}

impl<R, F: FnMut(u32) -> io::Result<Option<R>>> PartProvider<R> for F {
    #[inline]
    fn next_part(&mut self, expected: u32) -> io::Result<Option<R>> {
        self(expected)
    }
}

/// A provider that has no continuation parts.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoParts;

impl<R> PartProvider<R> for NoParts {
    #[inline]
    fn next_part(&mut self, _: u32) -> io::Result<Option<R>> {
        Ok(None)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Entry,
    End,
    Failed,
}

type Frame = (u32, ChunkType);

trait Frames {
    fn next_frame(&mut self) -> io::Result<Option<Frame>>;
    fn read_body(&mut self, output: &mut [u8]) -> io::Result<usize>;
    fn crc(&self) -> Option<u32>;
}

enum Body {
    Physical(ChunkBody),
    Buffered(Cursor<Vec<u8>>, u32),
}

struct Framed<R> {
    input: R,
    max_wire: u32,
    pending: VecDeque<RawChunk>,
    body: Option<Body>,
}

impl<R: Read> Frames for Framed<R> {
    fn next_frame(&mut self) -> io::Result<Option<Frame>> {
        if self.body.is_some() && self.crc().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unfinished chunk",
            ));
        }
        if let Some(chunk) = self.pending.pop_front() {
            let (len, ty, crc) = (chunk.length(), chunk.ty(), chunk.crc());
            crate::format::check_chunk_length_limit(len, self.max_wire)?;
            self.body = Some(Body::Buffered(Cursor::new(chunk.data), crc));
            return Ok(Some((len, ty)));
        }
        let mut first = [0];
        loop {
            match self.input.read(&mut first) {
                Ok(0) => return Ok(None),
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
        let (len, ty) =
            read_chunk_header(&mut first.as_slice().chain(&mut self.input), self.max_wire)?;
        self.body = Some(Body::Physical(ChunkBody::new(len, ty)));
        Ok(Some((len, ty)))
    }

    fn read_body(&mut self, output: &mut [u8]) -> io::Result<usize> {
        match self.body.as_mut().expect("an open frame") {
            Body::Physical(body) => body.read(&mut self.input, output),
            Body::Buffered(data, _) => data.read(output),
        }
    }

    fn crc(&self) -> Option<u32> {
        match self.body.as_ref()? {
            Body::Physical(body) => body.crc(),
            Body::Buffered(data, crc) => {
                (data.position() == data.get_ref().len() as u64).then_some(*crc)
            }
        }
    }
}

fn collect_frame(source: &mut impl Frames, (len, ty): Frame) -> io::Result<RawChunk> {
    let mut data = try_zeroed_vec(len as usize)?;
    source.read_body(&mut data)?;
    let crc = source.crc().expect("the entire chunk was read");
    Ok(RawChunk {
        length: len,
        ty,
        data,
        crc,
    })
}

fn empty_frame(source: &mut impl Frames, len: u32) -> io::Result<()> {
    if len != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "nonempty marker chunk",
        ));
    }
    source.read_body(&mut [])?;
    Ok(())
}

struct ArchiveSource<R, P> {
    framed: Framed<R>,
    header: ArchiveHeader,
    parts: P,
}

impl<R: Read, P: PartProvider<R>> Frames for ArchiveSource<R, P> {
    fn next_frame(&mut self) -> io::Result<Option<Frame>> {
        loop {
            let Some((len, ty)) = self.framed.next_frame()? else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            if ty != ChunkType::ANXT {
                return Ok(Some((len, ty)));
            }
            empty_frame(&mut self.framed, len)?;
            let Some((len, ChunkType::AEND)) = self.framed.next_frame()? else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "expected AEND after ANXT",
                ));
            };
            empty_frame(&mut self.framed, len)?;
            let expected = next_archive_number(&self.header)?;
            let mut next = self.parts.next_part(expected)?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("archive part {expected} is required"),
                )
            })?;
            let header = read_part_header(&mut next)?;
            verify_next_archive_number(&self.header, &header)?;
            self.header = header;
            self.framed.input = next;
        }
    }

    fn read_body(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.framed.read_body(output)
    }

    fn crc(&self) -> Option<u32> {
        self.framed.crc()
    }
}

/// A sequential cursor over the physical entries of an archive.
pub struct StreamingEntries<R, P = NoParts> {
    source: ArchiveSource<R, P>,
    limits: StreamLimits,
    state: State,
}

impl<R: Read> Archive<R> {
    /// Consumes this archive to read its entries without keeping their bodies.
    ///
    /// An entry must be finished or skipped before advancing the cursor.
    /// Switch at an entry boundary. If this archive has already reached an
    /// end-of-part marker through the owned reader, open its next part with
    /// [Self::read_next_archive] first.
    #[inline]
    pub fn into_streaming_entries(self, limits: StreamLimits) -> StreamingEntries<R> {
        self.into_streaming_entries_with_parts(limits, NoParts)
    }

    /// Consumes this archive and supplies additional physical parts on demand.
    ///
    /// The same switching rules as [Self::into_streaming_entries] apply.
    /// A missing part is reported as an error, never as the end of the archive.
    #[inline]
    pub fn into_streaming_entries_with_parts<P: PartProvider<R>>(
        self,
        limits: StreamLimits,
        parts: P,
    ) -> StreamingEntries<R, P> {
        let max_wire = self.max_chunk_size.map_or(u32::MAX, |n| n.get());
        StreamingEntries {
            source: ArchiveSource {
                framed: Framed {
                    input: self.inner,
                    max_wire,
                    pending: self.buf.into(),
                    body: None,
                },
                header: self.header,
                parts,
            },
            limits,
            state: if self.next_archive {
                State::Failed
            } else {
                State::Ready
            },
        }
    }
}

impl<R, P> StreamingEntries<R, P> {
    /// Returns the current physical input without performing more I/O.
    ///
    /// Only after the cursor returns None is the input at the end of the
    /// whole archive. At any other point it may be inside an entry.
    #[inline]
    pub fn into_inner(self) -> R {
        self.source.framed.input
    }
}

impl<R: Read, P: PartProvider<R>> StreamingEntries<R, P> {
    /// Reads the next entry header, without reading its data.
    ///
    /// None indicates a verified archive end. Dropping an unfinished entry
    /// does not read any more input and prevents further cursor advancement.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid limits, invalid framing, I/O errors,
    /// unsupported entries, or an earlier unfinished entry.
    #[inline]
    pub fn next_entry(&mut self) -> io::Result<Option<StreamingReadEntry<'_, R, P>>> {
        match self.state {
            State::End => return Ok(None),
            State::Ready => self.state = State::Failed,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot advance this entry cursor",
                ));
            }
        }
        self.limits.check()?;
        match self
            .source
            .next_frame()?
            .ok_or(io::ErrorKind::UnexpectedEof)?
        {
            (len, ChunkType::AEND) => {
                empty_frame(&mut self.source, len)?;
                self.state = State::End;
                Ok(None)
            }
            frame @ (_, ChunkType::FHED) => {
                let session = Normal::new(&mut self.source, &mut self.state, self.limits, frame)?;
                Ok(Some(StreamingReadEntry::Normal(NormalEntrySession(
                    session,
                ))))
            }
            frame @ (_, ChunkType::SHED) => {
                let session =
                    SolidEntrySession::new(&mut self.source, &mut self.state, self.limits, frame)?;
                Ok(Some(StreamingReadEntry::Solid(session)))
            }
            (_, ty) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected physical chunk {ty}"),
            )),
        }
    }
}

/// A physical entry read sequentially from an archive.
#[non_exhaustive]
pub enum StreamingReadEntry<'a, R, P = NoParts> {
    /// A regular logical entry, including directories and links.
    Normal(NormalEntrySession<'a, R, P>),
    /// A solid block containing one or more logical normal entries.
    Solid(SolidEntrySession<'a, R, P>),
}

/// A normal entry whose body has not yet been read.
#[must_use = "read or skip the entry before advancing the cursor"]
pub struct NormalEntrySession<'a, R, P = NoParts>(Normal<'a, ArchiveSource<R, P>>);

impl<'a, R: Read, P: PartProvider<R>> NormalEntrySession<'a, R, P> {
    /// Returns the entry header.
    #[inline]
    pub fn header(&self) -> &EntryHeader {
        &self.0.header
    }

    /// Opens the entry's decoded body using the existing entry read options.
    ///
    /// An I/O, codec or integrity error may follow data already returned.
    ///
    /// # Errors
    ///
    /// Returns an error if entry framing or decoder initialization fails,
    /// including unsupported methods or invalid read options.
    #[inline]
    pub fn reader(self, options: impl ReadOption) -> io::Result<StreamingEntryReader<'a, R, P>> {
        self.0.reader(options).map(StreamingEntryReader)
    }

    /// Walks the physical entry without decoding the payload.
    ///
    /// This validates the framing and CRCs, not the codec or cipher.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid framing, a limit violation, or underlying I/O.
    #[inline]
    pub fn skip(self) -> io::Result<EntryCompletion> {
        self.0.skip()
    }
}

/// Metadata and additional chunks from an entry read to its terminator.
#[derive(Debug)]
pub struct EntryCompletion {
    header: EntryHeader,
    metadata: Metadata,
    extra: Vec<RawChunk>,
}

impl EntryCompletion {
    /// Returns the verified entry header.
    #[inline]
    pub fn header(&self) -> &EntryHeader {
        &self.header
    }

    /// Returns metadata, including fields that followed the body.
    #[inline]
    pub fn metadata(&self) -> &Metadata {
        &self.metadata
    }

    /// Returns additional chunks not interpreted as standard metadata.
    #[inline]
    pub fn extra_chunks(&self) -> &[RawChunk] {
        &self.extra
    }
}

struct Budget {
    bytes: usize,
    chunks: usize,
}

impl Budget {
    fn new(limits: StreamLimits) -> Self {
        Self {
            bytes: limits.metadata_bytes,
            chunks: limits.metadata_chunks,
        }
    }

    fn take(&mut self, len: u32) -> io::Result<()> {
        let len = len as usize;
        if len > self.bytes || self.chunks == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "entry metadata limit exceeded",
            ));
        }
        self.bytes -= len;
        self.chunks -= 1;
        Ok(())
    }
}

struct Normal<'a, S> {
    header: EntryHeader,
    header_chunk: RawChunk,
    payload: Payload<'a, S>,
    state: &'a mut State,
}

impl<'a, S: Frames> Normal<'a, S> {
    fn new(
        source: &'a mut S,
        state: &'a mut State,
        limits: StreamLimits,
        frame: Frame,
    ) -> io::Result<Self> {
        let mut budget = Budget::new(limits);
        budget.take(frame.0)?;
        let header_chunk = collect_frame(source, frame)?;
        let header = parse_normal_header(header_chunk.data())?;
        *state = State::Entry;
        Ok(Self {
            header,
            header_chunk,
            payload: Payload::new(source, limits, budget, ChunkType::FDAT, ChunkType::FEND),
            state,
        })
    }

    fn reader(self, options: impl ReadOption) -> io::Result<Decoded<'a, S>> {
        let Self {
            header,
            header_chunk,
            mut payload,
            state,
        } = self;
        payload.advance()?;
        let phsf = payload.phsf.take();
        let limits = payload.limits;
        let reader = EntryReader::with_limits(
            payload,
            (
                header.compression(),
                header.encryption(),
                header.cipher_mode(),
            ),
            phsf.as_deref(),
            options,
            header_chunk,
            Some((limits.zstd_window_log, limits.xz_memlimit)),
        )?;
        Ok(Decoded {
            header,
            reader,
            state,
            failed: None,
        })
    }

    fn skip(mut self) -> io::Result<EntryCompletion> {
        io::copy(&mut self.payload, &mut io::sink())?;
        let completed = self.payload.completion(self.header)?;
        *self.state = State::Ready;
        Ok(completed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PayloadPhase {
    BeforeData,
    Data,
    AfterData,
    Complete,
}

struct Payload<'a, S> {
    source: &'a mut S,
    limits: StreamLimits,
    budget: Budget,
    data: ChunkType,
    end: ChunkType,
    phase: PayloadPhase,
    has_data: bool,
    encoded_size: u64,
    metadata: MetadataChunks,
    phsf: Option<String>,
    extra: Vec<RawChunk>,
}

impl<'a, S: Frames> Payload<'a, S> {
    fn new(
        source: &'a mut S,
        limits: StreamLimits,
        budget: Budget,
        data: ChunkType,
        end: ChunkType,
    ) -> Self {
        Self {
            source,
            limits,
            budget,
            data,
            end,
            phase: PayloadPhase::BeforeData,
            has_data: false,
            encoded_size: 0,
            metadata: MetadataChunks::new(),
            phsf: None,
            extra: Vec::new(),
        }
    }

    fn advance(&mut self) -> io::Result<()> {
        while !self.has_data && self.phase != PayloadPhase::Complete {
            let frame = self
                .source
                .next_frame()?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            let (len, ty) = frame;
            if ty == self.data {
                if self.phase == PayloadPhase::AfterData {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "nonconsecutive data chunks",
                    ));
                }
                self.phase = PayloadPhase::Data;
                self.encoded_size = self
                    .encoded_size
                    .checked_add(u64::from(len))
                    .ok_or(io::ErrorKind::InvalidData)?;
                self.has_data = true;
                continue;
            }
            if ty == self.end {
                empty_frame(self.source, len)?;
                self.phase = PayloadPhase::Complete;
                continue;
            }
            self.budget.take(len)?;
            if ty == ChunkType::PHSF {
                if self.phase != PayloadPhase::BeforeData || self.phsf.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "expected a single PHSF before data",
                    ));
                }
                self.phsf = Some(
                    String::from_utf8(collect_frame(self.source, frame)?.data)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
                );
                continue;
            }
            if ty.is_critical() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unexpected critical chunk {ty}"),
                ));
            }
            if self.phase == PayloadPhase::Data {
                self.phase = PayloadPhase::AfterData;
            }
            let chunk = collect_frame(self.source, frame)?;
            if self.data != ChunkType::FDAT || !self.metadata.read(ty, chunk.data())? {
                self.extra.push(chunk);
            }
        }
        Ok(())
    }

    fn completion(self, header: EntryHeader) -> io::Result<EntryCompletion> {
        if self.phase != PayloadPhase::Complete {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "entry did not reach its terminator",
            ));
        }
        let encoded_size = self.encoded_size.try_into().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "entry size cannot be represented on this platform",
            )
        })?;
        Ok(EntryCompletion {
            header,
            metadata: self.metadata.finish(encoded_size),
            extra: self.extra,
        })
    }
}

impl<S: Frames> Read for Payload<'_, S> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let n = output.len().min(self.limits.data_buffer as usize);
        loop {
            self.advance()?;
            if !self.has_data {
                return Ok(0);
            }
            let count = self.source.read_body(&mut output[..n])?;
            self.has_data = self.source.crc().is_none();
            if count != 0 {
                return Ok(count);
            }
        }
    }
}

struct Decoded<'a, S: Frames> {
    header: EntryHeader,
    reader: EntryReader<Payload<'a, S>>,
    state: &'a mut State,
    failed: Option<io::ErrorKind>,
}

impl<S: Frames> Decoded<'_, S> {
    fn finish(mut self) -> io::Result<EntryCompletion> {
        io::copy(&mut self, &mut io::sink())?;
        let completed = self.reader.finish()?.completion(self.header)?;
        *self.state = State::Ready;
        Ok(completed)
    }
}

impl<S: Frames> Read for Decoded<'_, S> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if let Some(kind) = self.failed {
            return Err(io::Error::new(kind, "entry reader has stopped"));
        }
        self.reader.read(output).inspect_err(|error| {
            if error.kind() != io::ErrorKind::Interrupted {
                self.failed = Some(error.kind());
            }
        })
    }
}

/// A sequential reader of a normal entry's decoded data.
///
/// Data from a large chunk is provisional until its CRC is checked. The
/// existing authenticated modes still validate their own data before release.
#[must_use = "finish the reader before advancing the cursor"]
pub struct StreamingEntryReader<'a, R: Read, P: PartProvider<R> = NoParts>(
    Decoded<'a, ArchiveSource<R, P>>,
);

impl<R: Read, P: PartProvider<R>> StreamingEntryReader<'_, R, P> {
    /// Drains unread data and validates entry completion.
    ///
    /// # Errors
    ///
    /// Returns an error if decoding or validation fails. Also returns an
    /// error when the encoded size does not fit in [Metadata::compressed_size].
    #[inline]
    pub fn finish(self) -> io::Result<EntryCompletion> {
        self.0.finish()
    }
}

impl<R: Read, P: PartProvider<R>> Read for StreamingEntryReader<'_, R, P> {
    #[inline]
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.0.read(output)
    }
}
