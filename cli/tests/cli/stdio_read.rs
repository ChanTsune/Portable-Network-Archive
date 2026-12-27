use crate::utils::{
    EmbedExt, TestResources, archive::corrupt_first_chunk, diff::assert_dirs_equal, setup,
};
use assert_cmd::cargo::{CommandCargoExt, cargo_bin_cmd};
use predicates::prelude::*;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Precondition: Archives contain normal and solid entries, encryption, ACLs, or xattrs.
/// Action: Query each archive by file path and from standard input.
/// Expectation: The query reports the same complete output in either input mode.
#[test]
fn read_commands_from_stdin() {
    setup();
    let root = "stdio_read_commands";
    fs::create_dir_all(root).unwrap();

    for (fixture, args, marker) in [
        ("zstd.pna", &["list"][..], "raw/text.txt\n"),
        ("solid_zstd.pna", &["list", "--solid"], "raw/text.txt\n"),
        (
            "zstd.pna",
            &["experimental", "verify", "--fast"],
            "total: 9, ok: 9, failed: 0",
        ),
        (
            "solid_zstd_aes_gcm.pna",
            &["experimental", "verify", "--password", "password"],
            "total: 9, ok: 9, failed: 0",
        ),
        (
            "mixed_acl.pna",
            &["experimental", "acl", "get", "*"],
            "# platform: windows\n",
        ),
        (
            "zstd_keep_xattr.pna",
            &["xattr", "get", "--dump", "raw/text.txt"],
            "user.pna.xattr=\"test\"\n",
        ),
        ("zstd.pna", &["experimental", "chunk", "list"], "AHED"),
    ] {
        TestResources::extract_in(fixture, root).unwrap();
        let archive = format!("{root}/{fixture}");
        let expected = cargo_bin_cmd!("pna")
            .args(args)
            .args(["-f", &archive])
            .assert()
            .success()
            .stdout(predicate::str::contains(marker))
            .get_output()
            .stdout
            .clone();
        cargo_bin_cmd!("pna")
            .args(args)
            .write_stdin(fs::read(archive).unwrap())
            .assert()
            .success()
            .stdout(expected);
    }
}

/// Precondition: An archive has a CRC error followed by intact entries.
/// Action: Verify the corrupted archive from standard input.
/// Expectation: Verification reports the corruption, continues checking, and fails.
#[test]
fn verify_stdin_recovers_after_crc_error() {
    setup();
    let root = "stdio_verify_crc";
    TestResources::extract_in("zstd.pna", root).unwrap();
    let archive = format!("{root}/zstd.pna");
    assert!(corrupt_first_chunk(&archive, pna::ChunkType::FDAT, false).unwrap());
    let expected = cargo_bin_cmd!("pna")
        .args(["experimental", "verify", "-f", &archive])
        .assert()
        .failure()
        .stdout(predicate::str::contains("FAILED").and(predicate::str::contains("ok: 0,").not()))
        .get_output()
        .stdout
        .clone();
    cargo_bin_cmd!("pna")
        .args(["experimental", "verify"])
        .write_stdin(fs::read(archive).unwrap())
        .assert()
        .failure()
        .stdout(expected);
}

/// Precondition: An encrypted solid archive exists.
/// Action: Extract it from standard input with the correct password.
/// Expectation: The complete extracted directory tree matches the original.
#[test]
fn extract_from_stdin() {
    setup();
    let root = "stdio_extract";
    let out = format!("{root}/out");
    let _ = fs::remove_dir_all(&out);
    TestResources::extract_in("raw/", format!("{root}/expected")).unwrap();

    cargo_bin_cmd!("pna")
        .args(["extract", "--out-dir", &out, "--password", "password"])
        .write_stdin(
            TestResources::get("solid_zstd_aes_gcm.pna")
                .unwrap()
                .data
                .into_owned(),
        )
        .assert()
        .success();

    assert_dirs_equal(format!("{root}/expected"), out);
}

/// Precondition: An archive initially matches the filesystem.
/// Action: Compare it from standard input before and after changing the file, and compare invalid input.
/// Expectation: The success, difference, and error exit statuses remain distinct.
#[test]
fn diff_from_stdin() {
    setup();
    let root = "stdio_diff";
    fs::create_dir_all(root).unwrap();
    let path = format!("{root}/file.txt");
    let archive = format!("{root}/archive.pna");
    fs::write(&path, "alpha").unwrap();
    cargo_bin_cmd!("pna")
        .args(["create", "-f", &archive, "--overwrite", &path])
        .assert()
        .success();
    let bytes = fs::read(archive).unwrap();

    cargo_bin_cmd!("pna")
        .args(["experimental", "diff"])
        .write_stdin(bytes.clone())
        .assert()
        .success()
        .stdout("");

    fs::write(&path, "bravo").unwrap();
    cargo_bin_cmd!("pna")
        .args(["experimental", "diff"])
        .write_stdin(bytes)
        .assert()
        .code(1)
        .stdout(predicate::str::contains("Contents differ"))
        .stderr("");

    cargo_bin_cmd!("pna")
        .args(["experimental", "diff"])
        .write_stdin(b"not an archive".as_slice())
        .assert()
        .code(2);
}

/// Precondition: A file named with a single dash contains an archive.
/// Action: List it with an explicit archive path while supplying unrelated stdin data.
/// Expectation: The named file, not standard input, is read.
#[test]
fn read_literal_dash_filename() {
    setup();
    let root = "stdio_read_dash";
    fs::create_dir_all(root).unwrap();
    fs::write(
        format!("{root}/-"),
        TestResources::get("zstd.pna").unwrap().data,
    )
    .unwrap();

    cargo_bin_cmd!("pna")
        .current_dir(root)
        .args(["list", "-f", "-"])
        .write_stdin(b"not an archive".as_slice())
        .assert()
        .success()
        .stdout(predicate::str::contains("raw/text.txt\n"));
}

/// Precondition: A multipart archive is supplied as one contiguous input stream.
/// Action: Extract it without supplying an archive file path.
/// Expectation: Entries spanning parts are fully extracted.
#[test]
fn extract_multipart_from_stdin() {
    setup();
    let root = "stdio_read_multipart";
    let out = format!("{root}/out");
    let _ = fs::remove_dir_all(&out);
    TestResources::extract_in("multipart_test.txt", format!("{root}/expected")).unwrap();
    let part1 = TestResources::get("multipart.part1.pna").unwrap();
    let part2 = TestResources::get("multipart.part2.pna").unwrap();

    cargo_bin_cmd!("pna")
        .args(["extract", "--out-dir", &out])
        .write_stdin([part1.data.as_ref(), part2.data.as_ref()].concat())
        .assert()
        .success();

    assert_dirs_equal(format!("{root}/expected"), out);
}

/// Precondition: All parts of a multipart archive are available in a pipe whose writer stays open.
/// Action: List entries and list raw chunks from standard input.
/// Expectation: Entry traversal finishes at the logical archive end, and chunk traversal at the physical part end, without waiting for EOF.
#[test]
fn reading_stdin_stops_at_archive_end() {
    setup();
    let root = "stdio_read_end";
    TestResources::extract_in("multipart.part1.pna", root).unwrap();
    TestResources::extract_in("multipart.part2.pna", root).unwrap();
    let first = format!("{root}/multipart.part1.pna");
    let part1 = fs::read(&first).unwrap();
    let part2 = fs::read(format!("{root}/multipart.part2.pna")).unwrap();
    let joined = [part1.as_slice(), part2.as_slice()].concat();

    for (args, bytes, marker) in [
        (&["list"][..], joined.as_slice(), "multipart_test.txt\n"),
        (
            &["experimental", "chunk", "list"][..],
            joined.as_slice(),
            "ANXT",
        ),
    ] {
        let expected = cargo_bin_cmd!("pna")
            .args(args)
            .args(["-f", &first])
            .assert()
            .success()
            .stdout(predicate::str::contains(marker))
            .get_output()
            .stdout
            .clone();

        let mut child = Command::cargo_bin("pna")
            .unwrap()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(bytes).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("archive reader waited for EOF");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        drop(stdin);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, expected);
    }
}
