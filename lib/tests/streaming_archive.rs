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

#[test]
fn solid_entries_share_the_normal_reader_and_finish_before_outer_entry() {
    let options = ReadOptions::with_password(Some("stream interop"));
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    let mut settings = WriteOptions::builder();
    settings
        .compression(Compression::XZ)
        .encryption(Encryption::AES)
        .cipher_mode(CipherMode::GCM)
        .hash_algorithm(HashAlgorithm::pbkdf2_sha256_with(Some(1000)))
        .password(Some("stream interop"));
    archive
        .write_solid_with(settings.build(), |solid| {
            let mut entry = FileEntryBuilder::new("inside".into())?;
            entry.write_all(PAYLOAD)?;
            solid.add_entry(entry.build()?)?;
            let mut entry = FileEntryBuilder::new("second".into())?;
            entry.write_all(b"skipped")?;
            solid.add_entry(entry.build()?)?;
            Ok(())
        })
        .unwrap();
    let mut entry = FileEntryBuilder::new("outside".into()).unwrap();
    entry.write_all(b"outer").unwrap();
    archive.add_entry(entry.build().unwrap()).unwrap();
    let bytes = archive.finalize().unwrap();

    let archive = Archive::read_header(bytes.as_slice()).unwrap();
    let mut entries = archive.into_streaming_entries(StreamLimits::new(11, 4096, 64));
    let Some(StreamingReadEntry::Solid(solid)) = entries.next_entry().unwrap() else {
        panic!("expected solid")
    };
    assert_eq!(solid.header().compression(), Compression::XZ);
    let mut solid = solid.entries(&options).unwrap();
    let inside = solid.next_entry().unwrap().unwrap();
    assert_eq!(inside.header().path().as_str(), "inside");
    let mut reader = inside.reader(&options).unwrap();
    let mut output = Vec::new();
    reader.read_to_end(&mut output).unwrap();
    let completed = reader.finish().unwrap();
    assert_eq!(completed.header().path().as_str(), "inside");
    assert_eq!(output, PAYLOAD);
    let second = solid.next_entry().unwrap().unwrap().skip().unwrap();
    assert_eq!(second.header().path().as_str(), "second");
    assert!(solid.next_entry().unwrap().is_none());
    solid.finish().unwrap();
    let Some(StreamingReadEntry::Normal(outside)) = entries.next_entry().unwrap() else {
        panic!("expected outside")
    };
    let mut reader = outside.reader(&options).unwrap();
    output.clear();
    reader.read_to_end(&mut output).unwrap();
    assert_eq!(output, b"outer");
    reader.finish().unwrap();
    assert!(entries.next_entry().unwrap().is_none());
}

#[test]
fn normal_body_crosses_parts_from_the_existing_split_writer() {
    use std::{cell::RefCell, rc::Rc};

    #[derive(Clone)]
    struct Part(Rc<RefCell<Vec<u8>>>);

    impl Write for Part {
        fn write(&mut self, input: &[u8]) -> io::Result<usize> {
            self.0.borrow_mut().write(input)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut parts = Vec::new();
    let payload: Vec<_> = (0..16384u32).map(|n| (n * 23) as u8).collect();
    let mut archive = Archive::write_split_header(1024, |_| {
        let part = Part(Rc::new(RefCell::new(Vec::new())));
        parts.push(part.clone());
        Ok(part)
    })
    .unwrap();
    let mut builder = FileEntryBuilder::new("split".into()).unwrap();
    builder.write_all(&payload).unwrap();
    archive.add_entry(builder.build().unwrap()).unwrap();
    archive.finalize().unwrap();
    let parts = parts
        .into_iter()
        .map(|part| std::mem::take(&mut *part.0.borrow_mut()))
        .collect::<Vec<_>>();
    assert!(parts.len() > 2);

    let archive = Archive::read_header(parts[0].as_slice()).unwrap();
    let mut entries = archive
        .into_streaming_entries_with_parts(StreamLimits::new(37, 4096, 64), |index: u32| {
            Ok(parts.get(index as usize).map(Vec::as_slice))
        });
    let Some(StreamingReadEntry::Normal(entry)) = entries.next_entry().unwrap() else {
        panic!("expected split normal entry");
    };
    let mut reader = entry.reader(ReadOptions::builder().build()).unwrap();
    let mut actual = Vec::new();
    reader.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, payload);
    let completion = reader.finish().unwrap();
    assert_eq!(completion.header().path().as_str(), "split");
    assert!(entries.next_entry().unwrap().is_none());
    assert!(entries.into_inner().is_empty());
}

#[test]
fn truncated_codecs_cannot_finish_a_structurally_complete_entry() {
    for compression in [
        Compression::DEFLATE,
        Compression::ZSTANDARD,
        Compression::XZ,
    ] {
        let archive = built(compression, Encryption::NO, CipherMode::CTR, PAYLOAD);
        let mut input = archive.as_slice();
        libpna::io::read_signature(&mut input).unwrap();
        let mut rewritten = libpna::PNA_SIGNATURE.to_vec();
        loop {
            let chunk = libpna::io::read_chunk(&mut input, u32::MAX).unwrap();
            let ty = libpna::Chunk::ty(&chunk);
            let data = libpna::Chunk::data(&chunk);
            let data = if ty == libpna::ChunkType::FDAT {
                &data[..data.len() - 1]
            } else {
                data
            };
            libpna::io::write_chunk(&mut rewritten, (ty, data)).unwrap();
            if ty == libpna::ChunkType::AEND {
                break;
            }
        }
        let archive = Archive::read_header(rewritten.as_slice()).unwrap();
        let mut cursor = archive.into_streaming_entries(StreamLimits::new(17, 4096, 64));
        let Some(StreamingReadEntry::Normal(entry)) = cursor.next_entry().unwrap() else {
            panic!("expected normal entry");
        };
        let reader = entry.reader(ReadOptions::builder().build()).unwrap();
        assert!(
            reader.finish().is_err(),
            "{compression:?} must not treat a truncated codec stream as complete"
        );
    }
}

#[test]
fn abandoned_reader_cannot_advance_into_the_same_entry() {
    let bytes = built(Compression::NO, Encryption::NO, CipherMode::CTR, PAYLOAD);
    let archive = Archive::read_header(bytes.as_slice()).unwrap();
    let mut cursor = archive.into_streaming_entries(StreamLimits::new(3, 4096, 64));
    let Some(StreamingReadEntry::Normal(entry)) = cursor.next_entry().unwrap() else {
        panic!("expected normal entry");
    };
    let mut reader = entry.reader(ReadOptions::builder().build()).unwrap();
    let mut first = [0; 1];
    reader.read_exact(&mut first).unwrap();
    assert_eq!(first, [PAYLOAD[0]]);
    drop(reader);
    let tail = cursor.next_entry();
    assert!(matches!(tail, Err(e) if e.kind() == io::ErrorKind::InvalidInput));
}
