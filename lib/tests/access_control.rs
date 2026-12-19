use libpna::{AclChunk, Archive, Chunk, ChunkType, FileEntryBuilder, RawChunk};

#[test]
fn public_acl_formats_round_trip_through_archive() {
    let fixtures: [(&str, &[u8]); 6] = [
        (
            "POSIX: default only",
            &[0, 1, 0, 0, 0, 0, 0, 0, 0, 3, 0, 7, 2, 5, 5, 0],
        ),
        (
            "NFSv4: future ACE type",
            &[
                0, 2, 0, 0, 0, 1, 128, 0, 0, 0, 0, 0, 0, 128, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 9,
                b'E', b'V', b'E', b'R', b'Y', b'O', b'N', b'E', b'@', 0, 0, 0,
            ],
        ),
        (
            "Windows: NULL DACL and absent SACL",
            &[
                0, 3, 1, 23, 4, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        ),
        (
            "Darwin: explicit no ACL and flags",
            &[0, 4, 255, 255, 255, 255, 1, 2, 3, 4],
        ),
        (
            "NFSv4.1: absent DACL and empty SACL",
            &[
                0, 5, 128, 0, 0, 1, 255, 255, 255, 255, 0, 0, 0, 2, 0, 0, 0, 0,
            ],
        ),
        ("Unknown private format", &[128, 10, 1, 2, 3]),
    ];
    for (name, bytes) in fixtures {
        let acl = AclChunk::from_bytes(bytes).unwrap();
        let raw = acl.into_raw_chunk();
        assert_eq!(raw.ty().to_string(), "aCLS");
        assert_eq!(raw.data(), bytes);
        let mut file = FileEntryBuilder::new("file".into()).unwrap();
        file.add_extra_chunk(raw);
        let mut archive = Archive::write_header(Vec::new()).unwrap();
        archive.add_entry(file.build().unwrap()).unwrap();
        let data = archive.finalize().unwrap();
        let mut archive = Archive::read_header(data.as_slice()).unwrap();
        let entry = archive.entries().skip_solid().next().unwrap().unwrap();
        assert_eq!(
            entry.acl_chunk().unwrap().unwrap().to_bytes(),
            bytes,
            "{name}"
        );
    }
}

#[test]
fn posix_and_darwin_names_preserve_non_utf8_bytes() {
    let posix = [
        0, 1, 0, 0, 0, 5, 0, 7, 1, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 255, 2, 5, 4, 5, 5, 0, 0, 0, 0,
        0,
    ];
    let darwin = [
        0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
        0, 0, 0, 2, 77, 0, 0, 1, 255,
    ];
    assert_eq!(AclChunk::from_bytes(&posix).unwrap().to_bytes(), posix);
    assert_eq!(AclChunk::from_bytes(&darwin).unwrap().to_bytes(), darwin);
}

#[test]
fn unknown_nfs_principal_discriminator_leaves_payload_opaque() {
    let bytes = [
        0, 2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 99, 42,
    ];
    let acl = AclChunk::from_bytes(&bytes).unwrap();
    assert!(!acl.is_supported());
    assert_eq!(acl.to_bytes(), bytes);
}

#[test]
fn malformed_known_format_is_not_returned_as_an_acl() {
    for bytes in [
        &[][..],
        &[0],
        &[0, 0],
        &[0, 1, 0, 0, 0, 0],
        &[0, 3, 1, 0, 0, 128],
        &[0, 4, 255, 255, 255, 255, 0, 0, 0, 0, 1],
        &[0, 5, 0, 0, 0, 0, 255, 255, 255, 255],
    ] {
        assert!(AclChunk::from_bytes(bytes).is_err(), "{bytes:02x?}");
    }
}

#[test]
fn duplicate_acl_is_an_acl_error_not_an_entry_read_error() {
    let mut file = FileEntryBuilder::new("file".into()).unwrap();
    for _ in 0..2 {
        file.add_extra_chunk(RawChunk::from_data(ChunkType::aCLS, [130, 1].to_vec()));
    }
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    archive.add_entry(file.build().unwrap()).unwrap();
    let src = archive.finalize().unwrap();
    let mut archive = Archive::read_header(src.as_slice()).unwrap();
    let entry = archive.entries().skip_solid().next().unwrap().unwrap();
    assert!(entry.acl_chunk().is_err());
}
