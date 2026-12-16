#![cfg(feature = "acl")]

use crate::utils::setup;
use assert_cmd::cargo::cargo_bin_cmd;
use std::{fs, path::Path};

/// Precondition: The FreeBSD test directory resides on a native ACL-enabled filesystem.
/// Action: Archive and extract a file with its native ACL.
/// Expectation: Both the principal identity in the archive and the native ACL survive.
#[test]
fn native_acl_roundtrip() {
    setup();
    let root = Path::new("freebsd_native_acl");
    fs::create_dir_all(root).unwrap();
    let input = root.join("input.txt");
    fs::write(&input, b"FreeBSD ACL roundtrip\n").unwrap();

    let before = exacl::getfacl(&input, None).unwrap();
    let nfs4 = before
        .iter()
        .any(|entry| entry.kind == exacl::AclEntryKind::Everyone);
    if let Ok(expected) = std::env::var("PNA_TEST_FREEBSD_ACL_KIND") {
        assert_eq!(nfs4, expected == "nfsv4", "wrong ACL model in CI");
    }

    let archive = root.join("archive.pna");
    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "c",
            "-f",
            archive.to_str().unwrap(),
            "--overwrite",
            input.to_str().unwrap(),
            "--keep-acl",
            "--unstable",
        ])
        .assert()
        .success();

    let dump = cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            archive.to_str().unwrap(),
            input.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dump = String::from_utf8(dump).unwrap();
    let principal = if nfs4 { ":e::" } else { ":o::" };
    assert!(
        dump.lines().any(|line| line.starts_with(principal)),
        "expected native ACL principal {principal} in archive:\n{dump}"
    );

    let out = root.join("out");
    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "x",
            "-f",
            archive.to_str().unwrap(),
            "--overwrite",
            "--out-dir",
            out.to_str().unwrap(),
            "--keep-acl",
            "--unstable",
        ])
        .assert()
        .success();

    let extracted = out.join(&input);
    assert_eq!(fs::read(&extracted).unwrap(), fs::read(&input).unwrap());
    let after = exacl::getfacl(extracted, None).unwrap();
    assert_eq!(after, before, "native FreeBSD ACL must roundtrip exactly");
}

fn write_acl_fixture(path: &Path, records: &[([u8; 4], &[u8])]) {
    use pna::{Archive, ChunkType, FileEntryBuilder, RawChunk};
    use std::io::Write;

    let mut archive = Archive::write_header(fs::File::create(path).unwrap()).unwrap();
    let mut entry = FileEntryBuilder::new("entry.txt".into()).unwrap();
    entry.write_all(b"legacy ACL\n").unwrap();
    for (name, data) in records {
        entry.add_extra_chunk(RawChunk::from_data(
            ChunkType::private(*name).unwrap(),
            data.to_vec(),
        ));
    }
    archive.add_entry(entry.build().unwrap()).unwrap();
    archive.finalize().unwrap();

    crate::utils::archive::for_each_entry(path, |entry| {
        use pna::prelude::*;
        let raw: Vec<_> = entry
            .extra_chunks()
            .iter()
            .map(|chunk| (chunk.ty(), chunk.data()))
            .collect();
        let expected: Vec<_> = records
            .iter()
            .map(|(name, bytes)| (ChunkType::private(*name).unwrap(), *bytes))
            .collect();
        assert_eq!(raw, expected);
    })
    .unwrap();
}

fn extract_acl_fixture(path: &Path, out: &Path) -> assert_cmd::assert::Assert {
    cargo_bin_cmd!("pna")
        .arg("--quiet")
        .args(["x", "--keep-acl", "--unstable", "--overwrite", "-f"])
        .arg(path)
        .arg("--out-dir")
        .arg(out)
        .assert()
}

/// Precondition: A legacy FreeBSD ACL encodes Everyone as Other and separate entries identify NFSv4.
/// Action: Extract the archive with ACL preservation on the native test filesystem.
/// Expectation: NFSv4 restores the original ordered principals and rights; POSIX.1e rejects the ACL.
#[test]
fn restores_legacy_everyone_with_same_acl_evidence() {
    setup();
    let dir = Path::new("freebsd_legacy_everyone");
    fs::create_dir_all(dir).unwrap();
    let archive = dir.join("legacy.pna");
    let out = dir.join("out");
    write_acl_fixture(
        &archive,
        &[
            (*b"faCl", b"linux"),
            (*b"faCe", b":o::allow:r"),
            (*b"faCl", b"freebsd"),
            (*b"faCe", b":u::allow:read_data"),
            (*b"faCe", b":o::allow:x"),
            (*b"faCe", b":g::allow:readattr"),
        ],
    );

    let native_nfs4 = super::restore_acl::native_acl_is_nfs4(dir);
    let result = extract_acl_fixture(&archive, &out);
    if native_nfs4 {
        use exacl::{AclEntry, AclEntryKind, Flag, Perm};
        result.success();
        let extracted = out.join("entry.txt");
        assert_eq!(fs::read(&extracted).unwrap(), b"legacy ACL\n");
        assert_eq!(
            exacl::getfacl(extracted, None).unwrap(),
            [
                AclEntry::allow_user("", Perm::READ_DATA, None),
                AclEntry {
                    kind: AclEntryKind::Everyone,
                    name: String::new(),
                    perms: Perm::EXECUTE,
                    flags: Flag::empty(),
                    allow: true,
                },
                AclEntry::allow_group("", Perm::READATTR, None),
            ]
        );
    } else {
        result.failure().stderr(predicates::str::contains(
            "FreeBSD NFSv4 ACL cannot be restored as POSIX.1e",
        ));
    }
}

/// Precondition: A FreeBSD ACL is ambiguous, while a different platform's ACL on the same entry uses extended rights.
/// Action: Extract with ACL preservation.
/// Expectation: NFSv4 does not reinterpret Other based on the other platform's records, and POSIX.1e keeps literal Other.
#[test]
fn does_not_borrow_dialect_evidence_from_another_acl() {
    setup();
    let dir = Path::new("freebsd_other_without_evidence");
    fs::create_dir_all(dir).unwrap();
    let archive = dir.join("legacy.pna");
    let out = dir.join("out");
    write_acl_fixture(
        &archive,
        &[
            (*b"faCl", b""),
            (*b"faCe", b":u::allow:read_data"),
            (*b"faCl", b"freebsd"),
            (*b"faCe", b":u::allow:x"),
            (*b"faCe", b":g::allow:x"),
            (*b"faCe", b":o::allow:x"),
        ],
    );

    let native_nfs4 = super::restore_acl::native_acl_is_nfs4(dir);
    let result = extract_acl_fixture(&archive, &out);
    if native_nfs4 {
        result.failure().stderr(predicates::str::contains(
            "cannot determine whether FreeBSD Other is a legacy NFSv4 Everyone",
        ));
    } else {
        use exacl::{AclEntry, Perm};
        result.success();
        let extracted = out.join("entry.txt");
        assert_eq!(fs::read(&extracted).unwrap(), b"legacy ACL\n");
        assert_eq!(
            exacl::getfacl(extracted, None).unwrap(),
            [
                AclEntry::allow_user("", Perm::EXECUTE, None),
                AclEntry::allow_group("", Perm::EXECUTE, None),
                AclEntry::allow_other(Perm::EXECUTE, None),
            ]
        );
    }
}
