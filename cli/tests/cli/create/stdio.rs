use crate::utils::setup;
use assert_cmd::cargo::cargo_bin_cmd;
use pna::{Archive, ReadEntry, ReadOptions};
use std::{fs, io::Read};

fn archive_contents(mut bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = Archive::read_header(&mut bytes).unwrap();
    let contents = archive
        .entries_with_options(&ReadOptions::builder().build())
        .map(|entry| {
            let entry = entry.unwrap();
            let mut contents = Vec::new();
            entry
                .reader(ReadOptions::builder().build())
                .unwrap()
                .read_to_end(&mut contents)
                .unwrap();
            (entry.header().path().to_string(), contents)
        })
        .collect();
    drop(archive);
    assert!(bytes.is_empty(), "unexpected bytes after archive");
    contents
}

/// Precondition: Files to archive are available and their names can be read from stdin.
/// Action: Create an archive without specifying an output file, with and without solid compression.
/// Expectation: Stdout consists of one complete archive containing exactly the requested files.
#[test]
fn create_to_stdout() {
    setup();
    let dir = "create_to_stdout";
    fs::create_dir_all(dir).unwrap();
    fs::write(format!("{dir}/first.txt"), b"first").unwrap();
    fs::write(format!("{dir}/second.txt"), b"second").unwrap();

    for (options, expected_solid) in [(&[][..], false), (&["--solid"][..], true)] {
        let mut cmd = cargo_bin_cmd!("pna");
        cmd.current_dir(dir)
            .args(["create", "--unstable", "--files-from-stdin"])
            .args(options)
            .write_stdin("first.txt\nsecond.txt\n");
        let output = cmd.assert().success();
        let bytes = output.get_output().stdout.as_slice();
        let mut archive = Archive::read_header(bytes).unwrap();
        assert_eq!(
            matches!(
                archive.entries().next().unwrap().unwrap(),
                ReadEntry::Solid(_)
            ),
            expected_solid,
            "options={options:?}"
        );
        assert_eq!(
            archive_contents(bytes),
            [
                ("first.txt".to_string(), b"first".to_vec()),
                ("second.txt".to_string(), b"second".to_vec()),
            ],
            "options={options:?}"
        );
    }
}

/// Precondition: A file is available to archive.
/// Action: Create an archive with the literal dash as an explicit destination.
/// Expectation: An archive is written to that filename, not stdout.
#[test]
fn explicit_dash_is_a_file() {
    setup();
    let dir = "create_explicit_dash";
    fs::create_dir_all(dir).unwrap();
    fs::write(format!("{dir}/entry.txt"), b"entry").unwrap();

    cargo_bin_cmd!("pna")
        .current_dir(dir)
        .args(["create", "-f", "-", "--overwrite", "entry.txt"])
        .assert()
        .success()
        .stdout("");

    assert_eq!(
        archive_contents(&fs::read(format!("{dir}/-")).unwrap()),
        [("entry.txt".to_string(), b"entry".to_vec())]
    );
}

/// Precondition: No file has been selected as the archive destination.
/// Action: Request file-specific output behavior.
/// Expectation: The command rejects the invalid arguments without writing archive bytes.
#[test]
fn stdout_rejects_file_only_options() {
    setup();
    for option in ["--split", "--overwrite", "--no-overwrite"] {
        cargo_bin_cmd!("pna")
            .args(["create", option, "--unstable", "--files-from-stdin"])
            .assert()
            .failure()
            .stdout("")
            .stderr(predicates::str::contains("--file <ARCHIVE>"));
    }
}

/// Precondition: No files have been requested for archiving.
/// Action: Create an archive without specifying an output file.
/// Expectation: Stdout contains a complete empty archive.
#[test]
fn create_empty_to_stdout() {
    setup();
    let output = cargo_bin_cmd!("pna").arg("create").assert().success();
    assert!(archive_contents(&output.get_output().stdout).is_empty());
}
