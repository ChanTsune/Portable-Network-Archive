mod atime;
mod ctime;
mod entry_order;
mod mtime;
mod option_exclude;
mod option_exclude_vcs;
mod option_keep_timestamp;
#[cfg(any(windows, target_os = "macos"))]
mod option_newer_ctime;
mod option_newer_ctime_than;
mod option_newer_mtime;
#[cfg(not(target_family = "wasm"))]
mod option_newer_mtime_than;
#[cfg(any(windows, target_os = "macos"))]
mod option_older_ctime;
mod option_older_ctime_than;
mod option_older_mtime;
#[cfg(not(target_family = "wasm"))]
mod option_older_mtime_than;
#[cfg(not(target_family = "wasm"))]
mod option_overwrite;
#[cfg(not(target_family = "wasm"))]
mod stdio;

use crate::utils::{EmbedExt, TestResources, diff::assert_dirs_equal, setup};
use clap::Parser;
use portable_network_archive::cli;

/// Precondition: An archive and additional input files exist.
/// Action: Append the additional files and extract the archive.
/// Expectation: Extraction reproduces the original and added files.
#[test]
fn archive_append() {
    setup();
    TestResources::extract_in("raw/", "archive_append/in/").unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "archive_append/append.pna",
        "--overwrite",
        "archive_append/in/",
    ])
    .unwrap()
    .execute()
    .unwrap();

    TestResources::extract_in("store.pna", "archive_append/in/").unwrap();
    TestResources::extract_in("zstd.pna", "archive_append/in/").unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "append",
        "-f",
        "archive_append/append.pna",
        "archive_append/in/store.pna",
        "archive_append/in/zstd.pna",
    ])
    .unwrap()
    .execute()
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "archive_append/append.pna",
        "--overwrite",
        "--out-dir",
        "archive_append/out/",
        "--strip-components",
        "2",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_dirs_equal("archive_append/in/", "archive_append/out/");
}

/// Precondition: A split archive and additional input files exist.
/// Action: Append the additional files and extract the archive parts.
/// Expectation: Extraction reproduces the original and added files.
#[test]
fn archive_append_split() {
    setup();
    TestResources::extract_in("raw/", "archive_append_split/in/").unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "archive_append_split/append_split.pna",
        "--overwrite",
        "archive_append_split/in/",
        "--split",
        "100kib",
    ])
    .unwrap()
    .execute()
    .unwrap();

    TestResources::extract_in("store.pna", "archive_append_split/in/").unwrap();
    TestResources::extract_in("zstd.pna", "archive_append_split/in/").unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "append",
        "-f",
        "archive_append_split/append_split.part1.pna",
        "archive_append_split/in/store.pna",
        "archive_append_split/in/zstd.pna",
    ])
    .unwrap()
    .execute()
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "archive_append_split/append_split.part1.pna",
        "--overwrite",
        "--out-dir",
        "archive_append_split/out/",
        "--strip-components",
        "2",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_dirs_equal("archive_append_split/in/", "archive_append_split/out/");
}
