use crate::utils::{EmbedExt, TestResources, setup};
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
            panic!("concat did not finish while stdin remained open");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// Precondition: Two distinct input archives exist.
/// Action: Concatenate them without an output path.
/// Expectation: Stdout consists of a complete archive in operand order and both inputs are unchanged.
#[test]
fn concat_files_to_stdout() {
    setup();
    fs::create_dir_all("concat_files_to_stdout").unwrap();
    let a = archive_bytes(&[("a", b"alpha")]);
    let b = archive_bytes(&[("b", b"beta")]);
    fs::write("concat_files_to_stdout/a.pna", &a).unwrap();
    fs::write("concat_files_to_stdout/b.pna", &b).unwrap();

    let result = cargo_bin_cmd!("pna")
        .args([
            "concat",
            "--files",
            "concat_files_to_stdout/a.pna",
            "--files",
            "concat_files_to_stdout/b.pna",
        ])
        .assert()
        .success()
        .stderr("");
    assert_eq!(
        result.get_output().stdout,
        archive_bytes(&[("a", b"alpha"), ("b", b"beta")])
    );
    assert_eq!(fs::read("concat_files_to_stdout/a.pna").unwrap(), a);
    assert_eq!(fs::read("concat_files_to_stdout/b.pna").unwrap(), b);
}

/// Precondition: An encrypted solid archive is available on stdin and a destination is supplied.
/// Action: Concatenate without an input path.
/// Expectation: The original archive bytes are written only to the destination, without requiring a password.
#[test]
fn concat_stdin_to_file() {
    setup();
    let _ = fs::remove_dir_all("concat_stdin_to_file");
    TestResources::extract_in("solid_zstd_aes_gcm.pna", "concat_stdin_to_file").unwrap();
    let archive = fs::read("concat_stdin_to_file/solid_zstd_aes_gcm.pna").unwrap();
    cargo_bin_cmd!("pna")
        .args(["concat", "--output", "concat_stdin_to_file/out.pna"])
        .write_stdin(archive.clone())
        .assert()
        .success()
        .stdout("")
        .stderr("");
    assert_eq!(fs::read("concat_stdin_to_file/out.pna").unwrap(), archive);
}

/// Precondition: A split logical archive followed by another archive is available on a pipe.
/// Action: Concatenate its parts with neither endpoint specified, keeping the sender open.
/// Expectation: The complete joined archive is emitted and the process exits at the final archive end.
#[test]
fn concat_split_stdin_to_stdout_without_eof() {
    setup();
    let (mut first, mut second) = (Vec::new(), Vec::new());
    let mut archive = Archive::write_header(&mut first).unwrap();
    write_entry(&mut archive, "a", b"alpha");
    let mut archive = archive.split_to_next_archive(&mut second).unwrap();
    write_entry(&mut archive, "b", b"beta");
    archive.finalize().unwrap();

    let mut child = Command::cargo_bin("pna")
        .unwrap()
        .arg("concat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    first.extend(second);
    first.extend(archive_bytes(&[("c", b"gamma")]));
    child.stdin.as_mut().unwrap().write_all(&first).unwrap();

    let result = wait_before_closing_stdin(child);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        result.stdout,
        archive_bytes(&[("a", b"alpha"), ("b", b"beta")])
    );
    assert!(result.stderr.is_empty());
}

/// Precondition: A file with the literal dash name exists.
/// Action: Concatenate it to stdout, then use the literal dash as an output path.
/// Expectation: The dash is treated as a filename for both explicit endpoints.
#[test]
fn concat_explicit_dash_is_a_file() {
    setup();
    let dir = "concat_explicit_dash_is_a_file";
    fs::create_dir_all(dir).unwrap();
    let a = archive_bytes(&[("a", b"alpha")]);
    let b = archive_bytes(&[("b", b"beta")]);
    fs::write(format!("{dir}/-"), &a).unwrap();

    let result = cargo_bin_cmd!("pna")
        .current_dir(dir)
        .args(["concat", "--files", "-"])
        .assert()
        .success()
        .stderr("");
    assert_eq!(result.get_output().stdout, a);
    assert_eq!(fs::read(format!("{dir}/-")).unwrap(), a);

    cargo_bin_cmd!("pna")
        .current_dir(dir)
        .args(["concat", "--output", "-", "--overwrite"])
        .write_stdin(b.clone())
        .assert()
        .success()
        .stdout("")
        .stderr("");
    assert_eq!(fs::read(format!("{dir}/-")).unwrap(), b);
}

/// Precondition: The input archive is missing part of its final chunk.
/// Action: Concatenate from stdin to stdout.
/// Expectation: The failure is reported and stdout has no archive-end marker.
#[test]
fn concat_truncated_stdin_does_not_finalize_stdout() {
    setup();
    let valid = archive_bytes(&[("a", b"alpha")]);
    let truncated = valid[..valid.len() - 1].to_vec();

    let result = cargo_bin_cmd!("pna")
        .arg("concat")
        .write_stdin(truncated)
        .assert()
        .code(1);
    assert_eq!(result.get_output().stdout, valid[..valid.len() - 12]);
    assert!(!result.get_output().stderr.is_empty());
}

/// Precondition: The final input chunk checksum is incorrect.
/// Action: Concatenate from stdin to stdout.
/// Expectation: The failure is reported and stdout has no archive-end marker.
#[test]
fn concat_corrupt_stdin_does_not_finalize_stdout() {
    setup();
    let valid = archive_bytes(&[("a", b"alpha")]);
    let mut corrupt = valid.clone();
    *corrupt.last_mut().unwrap() ^= 1;

    let result = cargo_bin_cmd!("pna")
        .arg("concat")
        .write_stdin(corrupt)
        .assert()
        .code(1);
    assert_eq!(result.get_output().stdout, valid[..valid.len() - 12]);
    assert!(!result.get_output().stderr.is_empty());
}

/// Precondition: The output file exists and stdin contains a corrupt archive.
/// Action: Concatenate with replacement permitted.
/// Expectation: The failure does not replace the destination.
#[test]
fn concat_invalid_stdin_preserves_output() {
    setup();
    fs::create_dir_all("concat_invalid_stdin_preserves_output").unwrap();
    let output = "concat_invalid_stdin_preserves_output/out.pna";
    fs::write(output, b"original").unwrap();
    let mut corrupt = archive_bytes(&[("a", b"alpha")]);
    *corrupt.last_mut().unwrap() ^= 1;

    cargo_bin_cmd!("pna")
        .args(["concat", "--output", output, "--overwrite"])
        .write_stdin(corrupt)
        .assert()
        .code(1)
        .stdout("");
    assert_eq!(fs::read(output).unwrap(), b"original");
}

/// Precondition: Stdin is open but no output path is supplied.
/// Action: Request file replacement.
/// Expectation: The invalid flag combination fails without consuming stdin.
#[test]
fn concat_overwrite_requires_output_before_reading_stdin() {
    setup();
    let child = Command::cargo_bin("pna")
        .unwrap()
        .args(["concat", "--overwrite"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let result = wait_before_closing_stdin(child);
    assert_eq!(result.status.code(), Some(2));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--output <OUTPUT>"));
}

/// Precondition: An output file exists while stdin is open.
/// Action: Concatenate without allowing replacement.
/// Expectation: The existing destination is refused before consuming stdin.
#[test]
fn concat_occupied_output_is_refused_before_reading_stdin() {
    setup();
    fs::create_dir_all("concat_occupied_output").unwrap();
    let output = "concat_occupied_output/out.pna";
    fs::write(output, b"original").unwrap();

    let child = Command::cargo_bin("pna")
        .unwrap()
        .args(["concat", "--output", output])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let result = wait_before_closing_stdin(child);
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
    assert_eq!(fs::read(output).unwrap(), b"original");
}
