use libpna::{
    Archive, CipherMode, Compression, Encryption, FileEntryBuilder, HashAlgorithm, ReadOptions,
    StreamLimits, StreamingReadEntry, WriteOptions,
};
use std::{
    cell::Cell,
    io::{self, Read, Write},
};

const PAYLOAD: &[u8] = b"exact payload from the existing writer";

fn built(
    compression: Compression,
    encryption: Encryption,
    mode: CipherMode,
    payload: &[u8],
) -> Vec<u8> {
    let mut options = WriteOptions::builder();
    options
        .compression(compression)
        .encryption(encryption)
        .cipher_mode(mode)
        .hash_algorithm(HashAlgorithm::pbkdf2_sha256_with(Some(1000)))
        .password(Some("stream interop"));
    let mut entry = FileEntryBuilder::new_with_options("entry".into(), options.build()).unwrap();
    entry.write_all(payload).unwrap();
    let entry = entry.build().unwrap();
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    archive.add_entry(entry).unwrap();
    archive.finalize().unwrap()
}

#[test]
fn stored_single_chunk_progresses_before_rest_of_body_and_crc_arrive() {
    struct Gated<'a> {
        input: &'a [u8],
        position: usize,
        allowed: &'a Cell<usize>,
    }

    impl Read for Gated<'_> {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            if self.position == self.input.len() {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let end = self.allowed.get().min(self.input.len());
            let n = output.len().min(end - self.position);
            if n == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            output[..n].copy_from_slice(&self.input[self.position..self.position + n]);
            self.position += n;
            Ok(n)
        }
    }

    let payload = vec![b'X'; 256 * 1024];
    let mut bytes = built(Compression::NO, Encryption::NO, CipherMode::CTR, &payload);
    let offset = bytes
        .windows(4)
        .position(|window| window == b"FDAT")
        .unwrap();
    let end = bytes.len();
    bytes.extend_from_slice(b"tail");
    let allowed = Cell::new(offset + 4 + 113);
    let archive = Archive::read_header(Gated {
        input: &bytes,
        position: 0,
        allowed: &allowed,
    })
    .unwrap();
    let mut entries = archive.into_streaming_entries(StreamLimits::new(113, 4096, 64));
    let entry = match entries.next_entry().unwrap().unwrap() {
        StreamingReadEntry::Normal(entry) => entry,
        #[allow(unreachable_patterns)]
        _ => panic!("expected a normal entry"),
    };
    assert_eq!(entry.header().path().as_str(), "entry");
    let mut reader = entry.reader(ReadOptions::builder().build()).unwrap();
    let mut first = [0; 113];
    reader.read_exact(&mut first).unwrap();
    assert_eq!(first, [b'X'; 113]);
    allowed.set(end);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, payload[113..]);
    assert_eq!(
        reader.finish().unwrap().metadata().compressed_size(),
        payload.len()
    );
    assert!(entries.next_entry().unwrap().is_none());
    assert!(entries.next_entry().unwrap().is_none());
    assert_eq!(entries.into_inner().position, end);
}

#[test]
fn normal_reader_agrees_with_owned_writer_and_reader() {
    let cases = [
        (Compression::NO, Encryption::NO, CipherMode::CTR),
        (Compression::DEFLATE, Encryption::NO, CipherMode::CTR),
        (Compression::ZSTANDARD, Encryption::NO, CipherMode::CTR),
        (Compression::XZ, Encryption::NO, CipherMode::CTR),
        (Compression::NO, Encryption::AES, CipherMode::CBC),
        (Compression::DEFLATE, Encryption::AES, CipherMode::CTR),
        (Compression::ZSTANDARD, Encryption::AES, CipherMode::GCM),
        (Compression::XZ, Encryption::CAMELLIA, CipherMode::CBC),
        (Compression::NO, Encryption::CAMELLIA, CipherMode::CTR),
        (Compression::DEFLATE, Encryption::CAMELLIA, CipherMode::GCM),
    ];
    let options = ReadOptions::with_password(Some("stream interop"));
    for (compression, encryption, mode) in cases {
        let bytes = built(compression, encryption, mode, PAYLOAD);
        let mut archive = Archive::read_header(bytes.as_slice()).unwrap();
        let owned = archive.entries().skip_solid().next().unwrap().unwrap();
        let mut decoded = Vec::new();
        owned
            .reader(&options)
            .unwrap()
            .read_to_end(&mut decoded)
            .unwrap();
        let archive = Archive::read_header(bytes.as_slice()).unwrap();
        let mut cursor = archive.into_streaming_entries(StreamLimits::new(17, 4096, 64));
        let entry = match cursor.next_entry().unwrap().unwrap() {
            StreamingReadEntry::Normal(entry) => entry,
            #[allow(unreachable_patterns)]
            _ => panic!("expected normal entry"),
        };
        let mut reader = entry.reader(&options).unwrap();
        let mut small = Vec::new();
        reader.read_to_end(&mut small).unwrap();
        let finished = reader.finish().unwrap();
        assert_eq!(
            (
                small.as_slice(),
                decoded.as_slice(),
                finished.header(),
                finished.metadata(),
                finished.extra_chunks()
            ),
            (
                PAYLOAD,
                PAYLOAD,
                owned.header(),
                owned.metadata(),
                owned.extra_chunks()
            ),
            "{compression:?}/{encryption:?}/{mode:?}"
        );
    }
}
