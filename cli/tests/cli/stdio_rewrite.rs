use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::{CommandCargoExt, cargo_bin_cmd};
use pna::Archive;
use predicates::prelude::*;
use std::{
    fs,
    io::Write,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn count_entries(bytes: &[u8]) -> usize {
    Archive::read_header(bytes)
        .unwrap()
        .entries()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap()
        .len()
}

/// Precondition: An archive carries entries, permissions, timestamps, and metadata.
/// Action: Rewrite it with each transformation using named files and using standard input/output.
/// Expectation: The produced archives are identical and contain all expected entries.
#[test]
fn rewrite_commands_from_stdin_to_stdout() {
    setup();
    let root = "stdio_rewrite_commands";
    fs::create_dir_all(root).unwrap();
    TestResources::extract_in("zstd_keep_all.pna", root).unwrap();
    fs::write(format!("{root}/added.txt"), b"new entry").unwrap();
    let input = fs::read(format!("{root}/zstd_keep_all.pna")).unwrap();

    for (args, expected_count) in [
        (&["experimental", "chmod", "754", "raw/text.txt"][..], 16),
        (
            &[
                "experimental",
                "chown",
                "--numeric-owner",
                "--no-owner-lookup",
                "123:456",
                "raw/text.txt",
            ],
            16,
        ),
        (&["delete", "raw/text.txt"], 15),
        (&["strip"], 16),
        (
            &[
                "experimental",
                "acl",
                "set",
                "-m",
                "u:stdio-test:r,w",
                "raw/text.txt",
            ],
            16,
        ),
        (
            &[
                "xattr",
                "set",
                "--name",
                "user.stdio",
                "--value",
                "testing",
                "raw/text.txt",
            ],
            16,
        ),
        (&["sort"], 16),
        (&["update", "added.txt"], 17),
    ] {
        cargo_bin_cmd!("pna")
            .current_dir(root)
            .args(args)
            .args([
                "-f",
                "zstd_keep_all.pna",
                "--output",
                "expected.pna",
                "--overwrite",
            ])
            .assert()
            .success()
            .stdout("");
        let expected = fs::read(format!("{root}/expected.pna")).unwrap();
        assert_ne!(
            expected, input,
            "transformation did not change the fixture: {args:?}"
        );
        assert_eq!(count_entries(&expected), expected_count);

        cargo_bin_cmd!("pna")
            .current_dir(root)
            .args(args)
            .write_stdin(input.clone())
            .assert()
            .success()
            .stdout(expected);
    }
    assert_eq!(
        fs::read(format!("{root}/zstd_keep_all.pna")).unwrap(),
        input
    );
}

/// Precondition: A solid archive is encrypted.
/// Action: Rewrite it through standard input/output while retaining its solid structure.
/// Expectation: The output remains a solid archive that can be fully decrypted and verified.
#[test]
fn rewrite_encrypted_solid_from_stdin() {
    setup();
    let assert = cargo_bin_cmd!("pna")
        .args(["strip", "--password", "password"])
        .write_stdin(
            TestResources::get("solid_zstd_aes_gcm.pna")
                .unwrap()
                .data
                .into_owned(),
        )
        .assert()
        .success();

    let bytes = assert.get_output().stdout.as_slice();
    let mut archive = Archive::read_header(bytes).unwrap();
    let entries = archive
        .entries()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(entries.len(), 1);
    assert!(matches!(entries[0], pna::ReadEntry::Solid(_)));
    cargo_bin_cmd!("pna")
        .args(["experimental", "verify", "--password", "password"])
        .write_stdin(bytes.to_vec())
        .assert()
        .success()
        .stdout(predicate::str::contains("total: 9, ok: 9, failed: 0"));
}

/// Precondition: An archive uses a legacy owner representation.
/// Action: Migrate from standard input to an explicit output file.
/// Expectation: The migrated file equals migration of the named input; an omitted output remains invalid.
#[test]
fn migrate_from_stdin_requires_output_file() {
    setup();
    let root = "stdio_migrate";
    TestResources::extract_in("0.33.0/zstd_keep_all.pna", root).unwrap();
    let input = fs::read(format!("{root}/0.33.0/zstd_keep_all.pna")).unwrap();

    cargo_bin_cmd!("pna")
        .current_dir(root)
        .args([
            "migrate",
            "-f",
            "0.33.0/zstd_keep_all.pna",
            "--output",
            "expected.pna",
            "--overwrite",
        ])
        .assert()
        .success()
        .stdout("");
    let expected = fs::read(format!("{root}/expected.pna")).unwrap();
    assert_eq!(count_entries(&expected), 16);
    assert_ne!(expected, input);

    cargo_bin_cmd!("pna")
        .current_dir(root)
        .args(["migrate", "--output", "actual.pna", "--overwrite"])
        .write_stdin(input.clone())
        .assert()
        .success()
        .stdout("");
    assert_eq!(fs::read(format!("{root}/actual.pna")).unwrap(), expected);

    cargo_bin_cmd!("pna")
        .args(["migrate"])
        .write_stdin(input)
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("--output"));
}

/// Precondition: The destination path exists and its name is a single dash.
/// Action: Rewrite standard input with that explicit output, with and without overwrite.
/// Expectation: No-clobber preserves the destination; overwrite writes a valid archive to the literal file, never stdout.
#[test]
fn rewrite_stdin_to_literal_dash_file() {
    setup();
    let root = "stdio_rewrite_dash";
    fs::create_dir_all(root).unwrap();
    let path = format!("{root}/-");
    fs::write(&path, b"sentinel").unwrap();
    let input = TestResources::get("zstd.pna").unwrap().data.into_owned();

    cargo_bin_cmd!("pna")
        .current_dir(root)
        .args(["delete", "raw/text.txt", "--output", "-"])
        .write_stdin(input.clone())
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("already exists"));
    assert_eq!(fs::read(&path).unwrap(), b"sentinel");

    cargo_bin_cmd!("pna")
        .current_dir(root)
        .args(["delete", "raw/text.txt", "--output", "-", "--overwrite"])
        .write_stdin(input)
        .assert()
        .success()
        .stdout("");
    assert_eq!(count_entries(&fs::read(&path).unwrap()), 8);
}

/// Precondition: A selected pathname does not exist in the input archive.
/// Action: Rewrite standard input to stdout and to an existing file destination.
/// Expectation: Failure never emits a complete archive on stdout and never replaces the file.
#[test]
fn unmatched_stdin_rewrite_does_not_finalize_or_replace() {
    setup();
    let root = "stdio_rewrite_unmatched";
    fs::create_dir_all(root).unwrap();
    let path = format!("{root}/archive.pna");
    fs::write(&path, b"sentinel").unwrap();
    let input = TestResources::get("zstd.pna").unwrap().data.into_owned();

    let assert = cargo_bin_cmd!("pna")
        .args(["experimental", "chmod", "644", "absent.txt"])
        .write_stdin(input.clone())
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found in archive"));
    let mut bytes = assert.get_output().stdout.as_slice();
    pna::io::read_signature(&mut bytes).unwrap();
    assert!(
        pna::io::read_chunks(bytes, u32::MAX)
            .collect::<std::io::Result<Vec<_>>>()
            .is_err()
    );

    cargo_bin_cmd!("pna")
        .args([
            "experimental",
            "chmod",
            "644",
            "absent.txt",
            "--output",
            &path,
            "--overwrite",
        ])
        .write_stdin(input)
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("not found in archive"));
    assert_eq!(fs::read(&path).unwrap(), b"sentinel");
    assert_eq!(fs::read_dir(root).unwrap().count(), 1);
}

/// Precondition: Standard input is an open pipe without archive bytes.
/// Action: Request an impossible input/destination combination or a rewrite with no target/action.
/// Expectation: The command rejects it before reading from the pipe or emitting archive bytes.
#[test]
fn invalid_stdin_rewrite_rejected_before_reading() {
    setup();
    for (args, message) in [
        (
            &["delete", "--unstable", "--files-from-stdin"][..],
            "--file",
        ),
        (&["update", "--unstable", "--files-from-stdin"], "--file"),
        (
            &["experimental", "acl", "set", "--restore-from-stdin"],
            "--file",
        ),
        (&["xattr", "set", "--restore-from-stdin"], "--file"),
        (&["sort", "--overwrite", "--password"], "--file"),
        (&["update", "--overwrite", "new.txt"], "--file"),
        (
            &[
                "experimental",
                "chmod",
                "--overwrite",
                "644",
                "raw/text.txt",
            ],
            "--file",
        ),
        (
            &["experimental", "chmod", "644", "--password"],
            "at least one target",
        ),
        (
            &["experimental", "chown", "123", "--password"],
            "at least one target",
        ),
        (&["delete", "--password"], "at least one target"),
        (
            &[
                "experimental",
                "acl",
                "set",
                "-m",
                "u:stdio:r",
                "--password",
            ],
            "at least one target",
        ),
        (
            &["experimental", "acl", "set", "raw/text.txt", "--password"],
            "ACL operation is required",
        ),
        (
            &["xattr", "set", "--name", "user.test", "--password"],
            "at least one target",
        ),
        (
            &["xattr", "set", "raw/text.txt", "--password"],
            "extended attribute operation is required",
        ),
        (&["update", "--password"], "at least one update source"),
    ] {
        let mut child = Command::cargo_bin("pna")
            .unwrap()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("invalid rewrite waited for archive input: {args:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        drop(stdin);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{args:?}: {output:?}"
        );
    }
}

/// Precondition: A permission or extended attribute restore file contains no records.
/// Action: Apply the explicitly requested restoration using standard input/output.
/// Expectation: A complete unchanged archive is produced instead of a successful empty output.
#[test]
fn empty_restore_from_file_keeps_stdin_archive() {
    setup();
    let root = "stdio_rewrite_restore";
    fs::create_dir_all(root).unwrap();
    fs::write(format!("{root}/empty.txt"), b"").unwrap();
    let input = TestResources::get("zstd.pna").unwrap().data.into_owned();

    for args in [
        &["experimental", "acl", "set", "--restore", "empty.txt"][..],
        &["xattr", "set", "--restore", "empty.txt"],
    ] {
        cargo_bin_cmd!("pna")
            .current_dir(root)
            .args(args)
            .write_stdin(input.clone())
            .assert()
            .success()
            .stdout(input.clone());
    }
}

/// Precondition: An explicitly supplied file list is empty.
/// Action: Delete or update the streamed archive using that list.
/// Expectation: The complete original archive is written, without rejecting the explicit empty source.
#[test]
fn empty_file_list_keeps_stdin_archive() {
    setup();
    let root = "stdio_rewrite_filelist";
    fs::create_dir_all(root).unwrap();
    fs::write(format!("{root}/empty.txt"), b"").unwrap();
    let input = TestResources::get("zstd.pna").unwrap().data.into_owned();

    for args in [
        &["delete", "--unstable", "--files-from", "empty.txt"][..],
        &["update", "--unstable", "--files-from", "empty.txt"],
    ] {
        cargo_bin_cmd!("pna")
            .current_dir(root)
            .args(args)
            .write_stdin(input.clone())
            .assert()
            .success()
            .stdout(input.clone());
    }
}

/// Precondition: A downstream consumer closes the pipe before reading an archive.
/// Action: Rewrite standard input to the closed pipe.
/// Expectation: The broken pipe is treated as clean termination.
#[test]
fn rewrite_stdout_handles_broken_pipe() {
    setup();
    let input = TestResources::get("zstd.pna").unwrap().data.into_owned();
    let mut child = Command::cargo_bin("pna")
        .unwrap()
        .args(["strip"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}
