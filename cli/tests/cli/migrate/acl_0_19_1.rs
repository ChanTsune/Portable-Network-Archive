use crate::utils::{EmbedExt, TestResources, archive, setup};
use clap::Parser;
use pna::{Archive, Chunk, ChunkType, FileEntryBuilder, Metadata, OwnerUserSid, RawChunk};
use portable_network_archive::cli;
use std::fs;

fn migrate(input: &str, output: &str) -> anyhow::Result<()> {
    cli::Cli::try_parse_from([
        "pna",
        "migrate",
        "-f",
        input,
        "--output",
        output,
        "--overwrite",
    ])?
    .execute()
}

/// Precondition: Archives contain representable inline and grouped legacy ACLs.
/// Action: Migrate both archives.
/// Expectation: Each output contains only the standard ACL with the original permissions.
#[test]
fn migrate_posix_acl_encodings() {
    setup();
    for source in [
        "0.19.1/linux_acl.pna",
        "linux_acl.pna",
        "0.19.1/freebsd_acl.pna",
    ] {
        let src = format!("migrate_posix_acl_encodings/{source}");
        TestResources::extract_in(source, "migrate_posix_acl_encodings").unwrap();
        let dst = format!("{src}.migrated");
        migrate(&src, &dst).unwrap();
        let mut chunks = Vec::new();
        archive::for_each_entry(&dst, |entry| {
            chunks.extend(
                entry
                    .extra_chunks()
                    .iter()
                    .map(|c| (c.ty(), c.data().to_vec())),
            );
        })
        .unwrap();
        assert_eq!(
            chunks,
            [(
                ChunkType::aCLS,
                vec![0, 1, 0, 0, 0, 3, 0, 7, 2, 6, 5, 4, 0, 0, 0, 0]
            ),],
            "{source}"
        );
    }
}

/// Precondition: A legacy Darwin ACL names a principal without an archived UUID.
/// Action: Migrate with permission to overwrite an existing output.
/// Expectation: Conversion is refused without changing input or output.
#[test]
fn refuse_unresolved_legacy_acl_without_overwriting() {
    setup();
    TestResources::extract_in("0.19.1/macos_acl.pna", "migrate_unresolved_acl").unwrap();
    let src = "migrate_unresolved_acl/0.19.1/macos_acl.pna";
    let dst = "migrate_unresolved_acl/out.pna";
    let original = fs::read(src).unwrap();
    fs::write(dst, b"existing output").unwrap();
    assert!(migrate(src, dst).is_err());
    assert_eq!(fs::read(src).unwrap(), original);
    assert_eq!(fs::read(dst).unwrap(), b"existing output");
}

fn write_coexistent_archive(path: &str, acls: [(&str, u8); 2]) {
    let old_platform = ChunkType::private(*b"faCl").unwrap();
    let old_entry = ChunkType::private(*b"faCe").unwrap();
    let mut writer = Archive::write_header(fs::File::create(path).unwrap()).unwrap();
    for (name, other) in acls {
        let mut file = FileEntryBuilder::new(name.into()).unwrap();
        file.add_extra_chunk(RawChunk::from_data(old_platform, b"linux".to_vec()));
        for ace in [
            b":u::allow:r|w|x".as_slice(),
            b":g::allow:r|x",
            b":o::allow:r",
        ] {
            file.add_extra_chunk(RawChunk::from_data(old_entry, ace.to_vec()));
        }
        file.add_extra_chunk(RawChunk::from_data(
            ChunkType::aCLS,
            vec![0, 1, 0, 0, 0, 3, 5, other, 2, 5, 0, 7, 0, 0, 0, 0],
        ));
        writer.add_entry(file.build().unwrap()).unwrap();
    }
    writer.finalize().unwrap();
}

/// Precondition: Each entry records the same permissions in its two ACL representations.
/// Action: Migrate the archive.
/// Expectation: Legacy records are removed while the existing standard ACL bytes remain identical.
#[test]
fn migrate_preserves_existing_equivalent_acl() {
    setup();
    let dir = "migrate_coexistent_acl";
    fs::create_dir_all(dir).unwrap();
    let src = format!("{dir}/source.pna");
    let dst = format!("{dir}/out.pna");
    write_coexistent_archive(&src, [("a", 4), ("b", 4)]);
    migrate(&src, &dst).unwrap();

    let mut names = Vec::new();
    archive::for_each_entry(&dst, |entry| {
        let chunks = entry
            .extra_chunks()
            .iter()
            .map(|chunk| (chunk.ty(), chunk.data()))
            .collect::<Vec<_>>();
        assert_eq!(
            chunks,
            [(
                ChunkType::aCLS,
                &[0, 1, 0, 0, 0, 3, 5, 4, 2, 5, 0, 7, 0, 0, 0, 0][..]
            )]
        );
        names.push(entry.name().to_string());
    })
    .unwrap();
    assert_eq!(names, ["a", "b"]);
}

/// Precondition: A later entry contains conflicting versions of its ACL.
/// Action: Attempt migration with permission to replace a pre-existing output.
/// Expectation: The entire operation fails without modifying input or output.
#[test]
fn conflicting_acl_refuses_entire_migration() {
    setup();
    let dir = "migrate_late_conflict";
    fs::create_dir_all(dir).unwrap();
    let src = format!("{dir}/source.pna");
    let dst = format!("{dir}/out.pna");
    write_coexistent_archive(&src, [("a", 4), ("b", 0)]);
    let before = fs::read(&src).unwrap();
    fs::write(&dst, b"destination").unwrap();
    let error = migrate(&src, &dst).unwrap_err();
    assert!(format!("{error:#}").contains("cannot migrate ACL for 'b'"));
    assert_eq!(fs::read(src).unwrap(), before);
    assert_eq!(fs::read(dst).unwrap(), b"destination");
}

/// Precondition: A legacy POSIX ACL records a decimal principal without an identity type.
/// Action: Attempt migration to the standard POSIX model.
/// Expectation: The decimal token is not guessed to be a numeric UID.
#[test]
fn migrate_refuses_ambiguous_decimal_identity() {
    setup();
    let legacy = [
        (*b"faCl", b"linux".as_slice()),
        (*b"faCe", b":u::allow:r|w|x"),
        (*b"faCe", b":u:1234:allow:r"),
        (*b"faCe", b":g::allow:r|x"),
        (*b"faCe", b":m::allow:r|x"),
        (*b"faCe", b":o::allow:r"),
    ];
    assert_legacy_refusal(
        "decimal_acl",
        legacy_entry(&legacy),
        "does not identify an archived UID or GID",
    );
}

/// Precondition: The same entry records a POSIX ACL and an empty legacy Darwin group.
/// Action: Attempt migration.
/// Expectation: The empty platform marker is not silently dropped.
#[test]
fn migrate_refuses_empty_legacy_group() {
    setup();
    let legacy = [
        (*b"faCl", b"linux".as_slice()),
        (*b"faCe", b":u::allow:r|w|x"),
        (*b"faCe", b":g::allow:r|x"),
        (*b"faCe", b":o::allow:r"),
        (*b"faCl", b"macos"),
    ];
    assert_legacy_refusal(
        "empty_legacy_acl_group",
        legacy_entry(&legacy),
        "empty legacy ACL group",
    );
}

/// Precondition: A legacy ACL describes platform-independent permissions.
/// Action: Attempt to migrate without choosing a target model.
/// Expectation: The generic ACL is not silently narrowed to POSIX.1e.
#[test]
fn migrate_refuses_model_selection_for_generic_acl() {
    setup();
    let entry = legacy_entry(&[
        (*b"faCl", b""),
        (*b"faCe", b":u::allow:r|w|x"),
        (*b"faCe", b":g::allow:r|x"),
        (*b"faCe", b":o::allow:r"),
    ]);
    assert_legacy_refusal(
        "generic_acl_selection",
        entry,
        "cannot select one standard model",
    );
}

/// Precondition: A legacy Windows ACE refers to the destination owner, and the archive has a source SID.
/// Action: Attempt to migrate to the standard Windows model.
/// Expectation: The destination-relative identity is not replaced with the source SID.
#[test]
fn migrate_refuses_freezing_relative_windows_owner() {
    setup();
    let mut entry = legacy_entry(&[(*b"faCl", b"windows"), (*b"faCe", b":u::allow:read_data")]);
    entry.metadata(
        Metadata::new()
            .with_owner_user_sid(Some(OwnerUserSid::new("S-1-5-21-1-2-3-1000").unwrap())),
    );
    assert_legacy_refusal(
        "relative_windows_acl",
        entry,
        "relative to the destination owner or group",
    );
}

fn legacy_entry(chunks: &[([u8; 4], &[u8])]) -> FileEntryBuilder {
    let mut entry = FileEntryBuilder::new("file".into()).unwrap();
    for (name, bytes) in chunks {
        entry.add_extra_chunk(RawChunk::from_data(
            ChunkType::private(*name).unwrap(),
            bytes.to_vec(),
        ));
    }
    entry
}

fn assert_legacy_refusal(dir: &str, entry: FileEntryBuilder, reason: &str) {
    fs::create_dir_all(dir).unwrap();
    let src = format!("{dir}/source.pna");
    let dst = format!("{dir}/output.pna");
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    archive.add_entry(entry.build().unwrap()).unwrap();
    let original = archive.finalize().unwrap();
    fs::write(&src, &original).unwrap();
    fs::write(&dst, b"old destination").unwrap();
    let error = migrate(&src, &dst).unwrap_err();
    assert!(format!("{error:#}").contains(reason));
    assert_eq!(fs::read(src).unwrap(), original);
    assert_eq!(fs::read(dst).unwrap(), b"old destination");
}

/// Precondition: A legacy Windows ACL uses the explicit Everyone principal.
/// Action: Migrate the entry.
/// Expectation: The standard DACL names the well-known Everyone SID.
#[test]
fn migrate_windows_everyone_without_account_lookup() {
    setup();
    let dir = "migrate_windows_everyone";
    fs::create_dir_all(dir).unwrap();
    let src = format!("{dir}/source.pna");
    let dst = format!("{dir}/output.pna");
    let entry = legacy_entry(&[(*b"faCl", b"windows"), (*b"faCe", b":e::allow:read_data")]);
    let mut archive = Archive::write_header(fs::File::create(&src).unwrap()).unwrap();
    archive.add_entry(entry.build().unwrap()).unwrap();
    archive.finalize().unwrap();
    migrate(&src, &dst).unwrap();

    let mut archive = Archive::read_header(fs::File::open(dst).unwrap()).unwrap();
    let mut entries = archive.entries().skip_solid();
    let entry = entries.next().unwrap().unwrap();
    assert!(entries.next().is_none());
    assert_eq!(entry.extra_chunks().len(), 1);
    let actual = entry.acl_chunk().unwrap().unwrap();
    assert_eq!(
        actual.to_bytes(),
        [
            0, 3, 1, 0, 4, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 4, 0, 28, 0, 1, 0,
            0, 0, 0, 0, 20, 0, 1, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0,
        ]
    );
}
