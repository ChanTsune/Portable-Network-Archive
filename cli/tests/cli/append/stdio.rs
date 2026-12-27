use crate::utils::{TestResources, setup};
use assert_cmd::cargo::{CommandCargoExt, cargo_bin_cmd};
use pna::{Archive, Metadata, WriteOptions};
use std::{
    fs,
    io::Write,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn write_entry(archive: &mut Archive<impl Write>, name: &str, content: &[u8]) {
    archive
        .write_file(name.into(), Metadata::new(), WriteOptions::store(), |w| {
            w.write_all(content)
        })
        .unwrap();
}

fn archive_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    for (name, content) in entries {
        write_entry(&mut archive, name, content);
    }
    archive.finalize().unwrap()
}

fn wait_before_closing_stdin(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("append did not finish while stdin remained open");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// Precondition: Normal or solid archives, including encrypted entries, and an additional file exist.
/// Action: Append the file using both the named archive and standard input.
/// Expectation: The standard output archive exactly matches in-place append, preserving the opaque entries.
#[test]
fn append_stdin_to_stdout_matches_named_append() {
    setup();
    let dir = "append_stdin_to_stdout";
    fs::create_dir_all(dir).unwrap();
    fs::write(format!("{dir}/new.txt"), b"new content").unwrap();

    for fixture in [
        "zstd.pna",
        "zstd_aes_gcm.pna",
        "solid_zstd.pna",
        "solid_zstd_aes_gcm.pna",
    ] {
        let base = TestResources::get(fixture).unwrap().data.into_owned();
        let path = format!("{dir}/{fixture}");
        fs::write(&path, &base).unwrap();
        cargo_bin_cmd!("pna")
            .current_dir(dir)
            .args([
                "append",
                "--overwrite",
                "--file",
                fixture,
                "--store",
                "new.txt",
            ])
            .assert()
            .success()
            .stdout("")
            .stderr("");
        let expected = fs::read(path).unwrap();
        assert!(expected.starts_with(&base[..base.len() - 12]));
        assert!(expected.len() > base.len());

        cargo_bin_cmd!("pna")
            .current_dir(dir)
            .args(["append", "--store", "new.txt"])
            .write_stdin(base)
            .assert()
            .success()
            .stdout(expected)
            .stderr("");
    }
}

/// Precondition: Multiple parts of a logical archive and a later unrelated archive are available on an open pipe.
/// Action: Append an additional file without naming an archive.
/// Expectation: The process completes after the logical archive end and emits the joined archive with the new entry.
#[test]
fn append_split_stdin_to_stdout_without_eof() {
    setup();
    let dir = "append_split_stdin";
    fs::create_dir_all(dir).unwrap();
    fs::write(format!("{dir}/new.txt"), b"new content").unwrap();
    let (mut first, mut second) = (Vec::new(), Vec::new());
    let mut archive = Archive::write_header(&mut first).unwrap();
    write_entry(&mut archive, "a", b"alpha");
    let mut archive = archive.split_to_next_archive(&mut second).unwrap();
    write_entry(&mut archive, "b", b"beta");
    archive.finalize().unwrap();

    fs::write(
        format!("{dir}/expected.pna"),
        archive_bytes(&[("a", b"alpha"), ("b", b"beta")]),
    )
    .unwrap();
    cargo_bin_cmd!("pna")
        .current_dir(dir)
        .args([
            "append",
            "--overwrite",
            "--file",
            "expected.pna",
            "--store",
            "new.txt",
        ])
        .assert()
        .success();
    let expected = fs::read(format!("{dir}/expected.pna")).unwrap();

    let mut child = Command::cargo_bin("pna")
        .unwrap()
        .current_dir(dir)
        .args(["a", "--store", "new.txt"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    first.extend(second);
    first.extend(archive_bytes(&[("unrelated", b"gamma")]));
    child.stdin.as_mut().unwrap().write_all(&first).unwrap();

    let result = wait_before_closing_stdin(child);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, expected);
    assert!(result.stderr.is_empty());
}

/// Precondition: The archive file is literally named with a dash.
/// Action: Request in-place append using that explicit filename.
/// Expectation: The file is updated without reading stdin or emitting archive bytes on stdout.
#[test]
fn append_explicit_dash_is_a_file() {
    setup();
    let dir = "append_explicit_dash";
    fs::create_dir_all(dir).unwrap();
    let original = archive_bytes(&[("a", b"alpha")]);
    fs::write(format!("{dir}/-"), &original).unwrap();
    fs::write(format!("{dir}/new.txt"), b"new content").unwrap();
    let child = Command::cargo_bin("pna")
        .unwrap()
        .current_dir(dir)
        .args(["append", "--overwrite", "--file", "-", "--store", "new.txt"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let result = wait_before_closing_stdin(child);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stdout.is_empty());
    assert!(result.stderr.is_empty());
    let bytes = fs::read(format!("{dir}/-")).unwrap();
    assert!(bytes.starts_with(&original[..original.len() - 12]));
    let mut archive = Archive::read_header(bytes.as_slice()).unwrap();
    let mut names = Vec::new();
    for entry in archive.entries() {
        let pna::ReadEntry::Normal(entry) = entry.unwrap() else {
            panic!("unexpected solid entry");
        };
        names.push(entry.name().to_string());
    }
    assert_eq!(names, ["a", "new.txt"]);
}

/// Precondition: Stdin remains open without an archive path.
/// Action: Request in-place append or filename-list input, including a password prompt.
/// Expectation: Argument parsing rejects the incompatible option before input is read.
#[test]
fn append_stdin_rejects_conflicting_options_before_reading() {
    setup();
    for args in [
        &["append", "--overwrite", "--password"][..],
        &["append", "--unstable", "--files-from-stdin", "--password"][..],
    ] {
        let child = Command::cargo_bin("pna")
            .unwrap()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let result = wait_before_closing_stdin(child);
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("--file <ARCHIVE>"));
    }
}

/// Precondition: An archive's final chunk is truncated or fails its checksum.
/// Action: Append from stdin.
/// Expectation: The command fails and stdout is not finalized as a complete archive.
#[test]
fn append_invalid_stdin_does_not_finalize_stdout() {
    setup();
    let full = archive_bytes(&[("a", b"alpha")]);
    let truncated = full[..full.len() - 1].to_vec();
    let mut corrupt = full.clone();
    *corrupt.last_mut().unwrap() ^= 1;

    for input in [truncated, corrupt] {
        let result = cargo_bin_cmd!("pna")
            .arg("append")
            .write_stdin(input)
            .assert()
            .code(1);
        assert_eq!(result.get_output().stdout, full[..full.len() - 12]);
        assert!(!result.get_output().stderr.is_empty());
    }
}

/// Precondition: The first part of a logical archive is present but its promised continuation is absent.
/// Action: Append from stdin.
/// Expectation: The missing part is an error, and stdout has no archive-end marker.
#[test]
fn append_missing_next_part_does_not_finalize_stdout() {
    setup();
    let mut first = Vec::new();
    let mut archive = Archive::write_header(&mut first).unwrap();
    write_entry(&mut archive, "a", b"alpha");
    archive.split_to_next_archive(Vec::new()).unwrap();

    let result = cargo_bin_cmd!("pna")
        .arg("append")
        .write_stdin(first)
        .assert()
        .code(1);
    let full = archive_bytes(&[("a", b"alpha")]);
    assert_eq!(result.get_output().stdout, full[..full.len() - 12]);
    assert!(!result.get_output().stderr.is_empty());
}
