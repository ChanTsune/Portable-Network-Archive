use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::cargo_bin_cmd;
use std::fs;

/// Precondition: An archive contains a regular file.
/// Action: Replace its POSIX ACL, modify two entries together, then replace the ACL again.
/// Expectation: The complete ACL is stored and the later edits preserve the other entries.
#[test]
fn set_and_modify_posix_acl_lists() {
    setup();
    TestResources::extract_in("zstd.pna", "acl_set_posix").unwrap();
    let path = "acl_set_posix/zstd.pna";
    for (option, entries, expected) in [
        (
            "--set",
            "u::rwx,g::r-x,o::---",
            ":u::allow:r|w|x\n:g::allow:r|x\n:o::allow:\n",
        ),
        (
            "-m",
            "u::r|w,o::r--",
            ":u::allow:r|w\n:g::allow:r|x\n:o::allow:r\n",
        ),
        (
            "--set",
            "u::r--,g::---,o::---",
            ":u::allow:r\n:g::allow:\n:o::allow:\n",
        ),
    ] {
        cargo_bin_cmd!("pna")
            .args([
                "experimental",
                "acl",
                "set",
                "-f",
                path,
                "--overwrite",
                option,
                entries,
                "raw/text.txt",
            ])
            .assert()
            .success();
        cargo_bin_cmd!("pna")
            .args(["experimental", "acl", "get", "-f", path, "raw/text.txt"])
            .assert()
            .success()
            .stdout(format!(
                "# file: raw/text.txt\n# owner: \n# group: \n# platform: \n{expected}\n"
            ));
    }
}

/// Precondition: An archive contains a regular file.
/// Action: Supply invalid entry lists or comma-separated permissions to ACL edits.
/// Expectation: The command refuses each invalid list and preserves the original archive.
#[test]
fn refuse_invalid_acl_lists() {
    setup();
    TestResources::extract_in("zstd.pna", "acl_invalid_lists").unwrap();
    let path = "acl_invalid_lists/zstd.pna";
    let before = fs::read(path).unwrap();
    for (option, entries) in [
        ("--set", "u::r,w,x,g::r-x,o::---"),
        ("-m", "u:test:read_data,write_data,x"),
        ("-x", "u:test:read_data,write_data"),
        ("--set", "u::rwx,,g::r-x,o::---"),
        ("-m", "u::rw-,"),
        ("-x", ",g:staff"),
    ] {
        cargo_bin_cmd!("pna")
            .args([
                "experimental",
                "acl",
                "set",
                "-f",
                path,
                "--overwrite",
                option,
                entries,
                "raw/text.txt",
            ])
            .assert()
            .code(2);
        assert_eq!(fs::read(path).unwrap(), before);
    }
    cargo_bin_cmd!("pna")
        .args([
            "experimental",
            "acl",
            "set",
            "-f",
            path,
            "--overwrite",
            "--set",
            "u::rwx",
            "raw/text.txt",
        ])
        .assert()
        .code(1)
        .stderr(predicates::str::contains(
            "requires exactly one u::, g:: and o:: entry",
        ));
    assert_eq!(fs::read(path).unwrap(), before);
}
