use crate::utils::{EmbedExt, TestResources, archive, setup};
use assert_cmd::cargo::cargo_bin_cmd;
use pna::{Chunk, ChunkType};
use std::fs;

/// Precondition: A POSIX ACL dump uses pipe-separated permissions.
/// Action: Restore the ACL onto an existing archive entry.
/// Expectation: Only a public aCLS chunk is written; unrelated entries have no ACL.
#[test]
fn acl_set_restores_legacy_text_as_standard_acl() {
    setup();
    TestResources::extract_in("zstd.pna", "restore_acl_text").unwrap();
    let path = "restore_acl_text/zstd.pna";
    let dump = "restore_acl_text/acl.txt";
    fs::write(
        dump,
        "# file: raw/text.txt\n# platform: linux\n:u::allow:r|w|x\n:g::allow:r|x\n:o::allow:r\n",
    )
    .unwrap();

    cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "set", "-f", path, "--restore", dump])
        .assert()
        .success();
    let mut records = Vec::new();
    archive::for_each_entry(path, |entry| {
        let chunks = entry
            .extra_chunks()
            .iter()
            .filter(|c| matches!(c.ty().to_string().as_str(), "aCLS" | "faCl" | "faCe"))
            .map(|c| (c.ty(), c.data().to_vec()))
            .collect::<Vec<_>>();
        if !chunks.is_empty() {
            records.push((entry.name().to_string(), chunks));
        }
    })
    .unwrap();
    assert_eq!(
        records,
        [(
            "raw/text.txt".into(),
            vec![(
                ChunkType::aCLS,
                vec![0, 1, 0, 0, 0, 3, 0, 7, 2, 5, 5, 4, 0, 0, 0, 0,]
            )]
        ),]
    );
}

/// Precondition: An ACL dump describes a UUID-backed Darwin entry with flags.
/// Action: Restore the dump, read it back, and restore again.
/// Expectation: The new ACL uses the same recorded UUID and bits on both archives.
#[test]
fn acl_set_restores_binary_dump_without_changing_facets() {
    setup();
    TestResources::extract_in("zstd.pna", "restore_acl_binary").unwrap();
    let path = "restore_acl_binary/zstd.pna";
    let dump = "restore_acl_binary/acl.txt";
    fs::write(
        dump,
        "# file: raw/text.txt\n# aCLS: 00040000000100000000abcdefabcdefabcdefabcdef0000000c000000210000000e02000000\n",
    ).unwrap();
    cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "set", "-f", path, "--restore", dump])
        .assert()
        .success();

    let output = cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "get", "-f", path, "raw/text.txt"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert!(String::from_utf8_lossy(&output).contains(
        "# aCLS: 00040000000100000000abcdefabcdefabcdefabcdef0000000c000000210000000e02000000",
    ));
    fs::write(dump, &output).unwrap();
    cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "set", "-f", path, "--restore", dump])
        .assert()
        .success();
    let restored = cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "get", "-f", path, "raw/text.txt"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(restored, output);
}

/// Precondition: A dump specifies distinct ACL models for one entry.
/// Action: Attempt to restore the dump in place.
/// Expectation: The command refuses and the original archive remains unchanged.
#[test]
fn acl_set_refuses_multiple_models_without_rewriting() {
    setup();
    TestResources::extract_in("zstd.pna", "restore_acl_conflict").unwrap();
    let path = "restore_acl_conflict/zstd.pna";
    let dump = "restore_acl_conflict/acl.txt";
    let original = fs::read(path).unwrap();
    fs::write(
        dump,
        "# file: raw/text.txt\n# platform: linux\n:u::allow:r|w|x\n# platform: freebsd\n:e::allow:read_data\n",
    ).unwrap();
    cargo_bin_cmd!("pna")
        .args(["experimental", "acl", "set", "-f", path, "--restore", dump])
        .assert()
        .failure();
    assert_eq!(fs::read(path).unwrap(), original);
}

/// Precondition: The last block in an ACL dump contains an invalid permission or flag list.
/// Action: Restore the dump to an existing archive.
/// Expectation: The entire edit is refused rather than losing the unknown information.
#[test]
fn acl_set_refuses_late_unknown_tokens() {
    setup();
    let dir = "restore_acl_unknown";
    TestResources::extract_in("zstd.pna", dir).unwrap();
    let path = format!("{dir}/zstd.pna");
    let dump = format!("{dir}/acl.txt");
    let original = fs::read(&path).unwrap();
    for line in [
        ":e::allow:read_data|unknown_right",
        "unknown_flag:e::allow:read_data",
        ":e::allow:read_data,write_data",
        "file_inherit,directory_inherit:e::allow:read_data",
    ] {
        fs::write(
            &dump,
            format!("# file: raw/text.txt\n# platform: freebsd\n:e::allow:read_data\n\n# file: raw/empty.txt\n# platform: freebsd\n{line}\n"),
        ).unwrap();
        cargo_bin_cmd!("pna")
            .args([
                "experimental",
                "acl",
                "set",
                "-f",
                &path,
                "--restore",
                &dump,
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains(
                "unknown legacy ACL permission or flag",
            ));
        assert_eq!(fs::read(&path).unwrap(), original);
    }
}

/// Precondition: A dump has a valid ACL followed by an empty platform group.
/// Action: Attempt to restore the dump in place.
/// Expectation: The archive is not modified by silently ignoring the empty group.
#[test]
fn acl_set_refuses_empty_platform_group() {
    setup();
    let dir = "restore_acl_empty_group";
    TestResources::extract_in("zstd.pna", dir).unwrap();
    let path = format!("{dir}/zstd.pna");
    let dump = format!("{dir}/dump.txt");
    let original = fs::read(&path).unwrap();
    fs::write(
        &dump,
        "# file: raw/text.txt\n# platform: freebsd\n:e::allow:read_data\n# platform: macos\n",
    )
    .unwrap();
    cargo_bin_cmd!("pna")
        .args([
            "experimental",
            "acl",
            "set",
            "-f",
            &path,
            "--restore",
            &dump,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("empty platform group"));
    assert_eq!(fs::read(&path).unwrap(), original);
}
