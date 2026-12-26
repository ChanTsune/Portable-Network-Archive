use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::cargo_bin_cmd;
use clap::Parser;
use portable_network_archive::cli;
use predicates::prelude::*;

/// Precondition: A pre-built archive (zstd.pna) is available.
/// Action: Modify a user ACL with the legacy and current permission separators.
/// Expectation: Both forms apply the requested permissions and only the legacy form warns.
#[test]
fn acl_set_modify_user() {
    setup();
    TestResources::extract_in("zstd.pna", "acl_set_modify_user/").unwrap();

    for (permissions, warning, expected) in [
        (
            "u:test:r,w,x",
            "warning: comma-separated ACL permissions and flags are deprecated. Use '|' instead of ','.\n",
            ":u:test:allow:r|w|x",
        ),
        ("u:test:r|x", "", ":u:test:allow:r|x"),
    ] {
        cargo_bin_cmd!("pna")
            .args([
                "experimental",
                "acl",
                "set",
                "--overwrite",
                "-f",
                "acl_set_modify_user/zstd.pna",
                "raw/text.txt",
                "-m",
                permissions,
            ])
            .assert()
            .success()
            .stderr(warning);

        cargo_bin_cmd!("pna")
            .args([
                "--quiet",
                "experimental",
                "acl",
                "get",
                "-f",
                "acl_set_modify_user/zstd.pna",
                "raw/text.txt",
            ])
            .assert()
            .success()
            .stdout(predicate::str::contains(expected));
    }

    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            "acl_set_modify_user/zstd.pna",
            "raw/empty.txt",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(":u:")
                .not()
                .and(predicate::str::contains(":g:").not()),
        );
}

/// Precondition: A pre-built archive (zstd.pna) is available.
/// Action: Set user ACL, then set group ACL with `-m g:test_group:r,w,x`.
/// Expectation: Both user and group ACLs exist on the entry.
#[test]
fn acl_set_modify_group() {
    setup();
    TestResources::extract_in("zstd.pna", "acl_set_modify_group/").unwrap();

    // Set user ACL first
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "experimental",
        "acl",
        "set",
        "-f",
        "acl_set_modify_group/zstd.pna",
        "raw/text.txt",
        "-m",
        "u:test:r,w,x",
    ])
    .unwrap()
    .execute()
    .unwrap();

    // Set group ACL with -m (modify)
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "experimental",
        "acl",
        "set",
        "-f",
        "acl_set_modify_group/zstd.pna",
        "raw/text.txt",
        "-m",
        "g:test_group:r,w,x",
    ])
    .unwrap()
    .execute()
    .unwrap();

    // Verify both user and group ACLs exist
    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            "acl_set_modify_group/zstd.pna",
            "raw/text.txt",
        ])
        .assert()
        .success()
        .stdout(
            predicate::str::contains(":u:test:allow:r|w|x")
                .and(predicate::str::contains(":g:test_group:allow:r|w|x")),
        );
}
