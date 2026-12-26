use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::cargo_bin_cmd;
use clap::Parser;
use portable_network_archive::cli;
use predicates::prelude::*;

/// Precondition: A pre-built archive (zstd.pna) is available with user and group ACLs set.
/// Action: Remove two groups in a single operation.
/// Expectation: Both groups are removed and the user ACL remains.
#[test]
fn acl_set_remove() {
    setup();
    TestResources::extract_in("zstd.pna", "acl_set_remove/").unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "experimental",
        "acl",
        "set",
        "-f",
        "acl_set_remove/zstd.pna",
        "raw/text.txt",
        "--platform",
        "freebsd",
        "-m",
        "u:test:read_data|write_data|x",
    ])
    .unwrap()
    .execute()
    .unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "experimental",
        "acl",
        "set",
        "-f",
        "acl_set_remove/zstd.pna",
        "raw/text.txt",
        "--platform",
        "freebsd",
        "-m",
        "g:test_group:read_data|write_data|x,g:second:read_data",
    ])
    .unwrap()
    .execute()
    .unwrap();

    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            "acl_set_remove/zstd.pna",
            "raw/text.txt",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(":u:test:allow:x|read_data|write_data")
                .and(predicate::str::contains(
                    ":g:test_group:allow:x|read_data|write_data",
                ))
                .and(predicate::str::contains(":g:second:allow:read_data")),
        );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "experimental",
        "acl",
        "set",
        "-f",
        "acl_set_remove/zstd.pna",
        "raw/text.txt",
        "-x",
        "g:test_group,g:second",
    ])
    .unwrap()
    .execute()
    .unwrap();

    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            "acl_set_remove/zstd.pna",
            "raw/text.txt",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(":u:test:allow:x|read_data|write_data")
                .and(predicate::str::contains(":g:").not()),
        );
}
