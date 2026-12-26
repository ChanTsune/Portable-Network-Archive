#![cfg(not(target_family = "wasm"))]

use crate::utils::setup;
use assert_cmd::cargo::cargo_bin_cmd;
use pna::{Archive, ReadOptions};
use predicates::prelude::predicate;
use std::fs;
use std::io::{Cursor, Read};

fn read_archive_entries(bytes: &[u8]) -> Vec<(String, String)> {
    let mut archive = Archive::read_header(Cursor::new(bytes)).unwrap();
    archive
        .entries()
        .extract_solid_entries(&ReadOptions::builder().build())
        .map(|entry| {
            let entry = entry.unwrap();
            let mut reader = entry.reader(ReadOptions::builder().build()).unwrap();
            let mut content = String::new();
            reader.read_to_string(&mut content).unwrap();
            (entry.name().to_string(), content)
        })
        .collect()
}

/// Precondition: A file exists in the filesystem.
/// Action: Create archive using bsdtar with --mac-metadata --unstable flags.
/// Expectation: Command writes an archive containing the requested file data.
#[test]
fn bsdtar_create_with_mac_metadata_writes_archive_entry() {
    setup();
    let file = "bsdtar_mac_metadata_option_accepted.txt";
    fs::write(file, "test content").unwrap();

    let mut cmd = cargo_bin_cmd!("pna");
    let output = cmd
        .arg("compat")
        .arg("bsdtar")
        .arg("-c")
        .arg("--unstable")
        .arg("--mac-metadata")
        .arg(file)
        .assert()
        .success();

    assert_eq!(
        read_archive_entries(output.get_output().stdout.as_slice()),
        vec![(file.to_string(), "test content".to_string())],
        "--mac-metadata create should emit an archive with the requested entry"
    );
}

/// Precondition: A file exists in the filesystem.
/// Action: Create archive using bsdtar with --no-mac-metadata --unstable flags.
/// Expectation: Command succeeds (option is recognized and accepted).
#[test]
fn bsdtar_no_mac_metadata_option_accepted() {
    setup();
    let file = "bsdtar_no_mac_metadata_option_accepted.txt";
    fs::write(file, "test content").unwrap();

    let mut cmd = cargo_bin_cmd!("pna");
    cmd.arg("compat")
        .arg("bsdtar")
        .arg("-c")
        .arg("--unstable")
        .arg("--no-mac-metadata")
        .arg(file)
        .assert()
        .success();
}

/// Precondition: A file exists in the filesystem.
/// Action: Attempt to use --mac-metadata without --unstable flag.
/// Expectation: Command fails because --mac-metadata requires --unstable.
#[test]
fn bsdtar_mac_metadata_requires_unstable() {
    setup();
    let file = "bsdtar_mac_metadata_requires_unstable.txt";
    fs::write(file, "test content").unwrap();

    let mut cmd = cargo_bin_cmd!("pna");
    cmd.arg("compat")
        .arg("bsdtar")
        .arg("-c")
        .arg("--mac-metadata")
        .arg(file)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--unstable"));
}

/// Precondition: A file exists in the filesystem.
/// Action: Attempt to use both --mac-metadata and --no-mac-metadata together.
/// Expectation: Command fails because the options are mutually exclusive.
#[test]
fn bsdtar_mac_metadata_and_no_mac_metadata_mutually_exclusive() {
    setup();
    let file = "bsdtar_mac_metadata_mutually_exclusive.txt";
    fs::write(file, "test content").unwrap();

    let mut cmd = cargo_bin_cmd!("pna");
    cmd.arg("compat")
        .arg("bsdtar")
        .arg("-c")
        .arg("--unstable")
        .arg("--mac-metadata")
        .arg("--no-mac-metadata")
        .arg(file)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// Precondition: A file exists in the filesystem.
/// Action: Extract archive using bsdtar with --mac-metadata --unstable flags.
/// Expectation: Command succeeds (option is recognized for extract mode).
#[test]
fn bsdtar_extract_mac_metadata_option_accepted() {
    setup();
    fs::create_dir_all("bsdtar_extract_mac_metadata_dir").unwrap();
    fs::write("bsdtar_extract_mac_metadata_dir/test.txt", "test content").unwrap();
    fs::create_dir_all("bsdtar_extract_mac_metadata_dir/out").unwrap();

    // Create an archive first
    cargo_bin_cmd!("pna")
        .args([
            "create",
            "-f",
            "bsdtar_extract_mac_metadata_dir/test.pna",
            "--overwrite",
            "bsdtar_extract_mac_metadata_dir/test.txt",
        ])
        .assert()
        .success();

    // Extract with --mac-metadata
    cargo_bin_cmd!("pna")
        .args([
            "compat",
            "bsdtar",
            "-x",
            "--unstable",
            "--mac-metadata",
            "-f",
            "bsdtar_extract_mac_metadata_dir/test.pna",
            "--out-dir",
            "bsdtar_extract_mac_metadata_dir/out",
        ])
        .assert()
        .success();
}

/// Precondition: A file exists in the filesystem.
/// Action: Use bsdtar append mode with --mac-metadata --unstable flags.
/// Expectation: Command succeeds (option is recognized for append mode).
#[test]
fn bsdtar_append_mac_metadata_option_accepted() {
    setup();
    fs::create_dir_all("bsdtar_append_mac_metadata_dir").unwrap();
    fs::write("bsdtar_append_mac_metadata_dir/file1.txt", "test content 1").unwrap();
    fs::write("bsdtar_append_mac_metadata_dir/file2.txt", "test content 2").unwrap();

    // Create an archive first
    cargo_bin_cmd!("pna")
        .args([
            "create",
            "-f",
            "bsdtar_append_mac_metadata_dir/test.pna",
            "--overwrite",
            "bsdtar_append_mac_metadata_dir/file1.txt",
        ])
        .assert()
        .success();

    // Append with --mac-metadata
    cargo_bin_cmd!("pna")
        .args([
            "compat",
            "bsdtar",
            "-r",
            "--unstable",
            "--mac-metadata",
            "-f",
            "bsdtar_append_mac_metadata_dir/test.pna",
            "bsdtar_append_mac_metadata_dir/file2.txt",
        ])
        .assert()
        .success();
}

/// Precondition: A file exists in the filesystem.
/// Action: Use bsdtar update mode with --mac-metadata --unstable flags.
/// Expectation: Command succeeds (option is recognized for update mode).
#[test]
fn bsdtar_update_mac_metadata_option_accepted() {
    setup();
    fs::create_dir_all("bsdtar_update_mac_metadata_dir").unwrap();
    fs::write("bsdtar_update_mac_metadata_dir/test.txt", "test content").unwrap();

    // Create an archive first
    cargo_bin_cmd!("pna")
        .args([
            "create",
            "-f",
            "bsdtar_update_mac_metadata_dir/test.pna",
            "--overwrite",
            "bsdtar_update_mac_metadata_dir/test.txt",
        ])
        .assert()
        .success();

    // Update the file
    fs::write("bsdtar_update_mac_metadata_dir/test.txt", "updated content").unwrap();

    // Update with --mac-metadata
    cargo_bin_cmd!("pna")
        .args([
            "compat",
            "bsdtar",
            "-u",
            "--unstable",
            "--mac-metadata",
            "-f",
            "bsdtar_update_mac_metadata_dir/test.pna",
            "bsdtar_update_mac_metadata_dir/test.txt",
        ])
        .assert()
        .success();
}

// macOS-specific tests that verify xattr preservation
#[cfg(target_os = "macos")]
mod macos_tests {
    use super::*;
    use std::process::Command;

    fn assert_read_acl(path: &std::path::Path) {
        let listed = Command::new("/bin/ls")
            .arg("-le")
            .arg(path)
            .output()
            .unwrap();
        assert!(listed.status.success());
        let listed = String::from_utf8(listed.stdout).unwrap();
        assert_eq!(listed.matches("everyone allow read").count(), 1, "{listed}");
    }

    /// Precondition: A macOS file has an ACL, a custom xattr, and a resource fork.
    /// Action: Archive both metadata formats and extract them together and individually.
    /// Expectation: Either format restores the ACL and AppleDouble also restores the xattr and fork.
    #[test]
    #[cfg(feature = "acl")]
    fn mac_metadata_and_acls_preserve_independent_copies() {
        use pna::{Chunk, ChunkType};
        setup();
        let dir = std::path::Path::new("mac_metadata_separate_acl");
        fs::create_dir_all(dir).unwrap();
        let file = dir.join("source");
        fs::write(&file, b"content").unwrap();
        assert!(
            Command::new("/bin/chmod")
                .args(["+a", "everyone allow read"])
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        xattr::set(&file, "com.example.pna", b"xattr").unwrap();
        xattr::set(&file, "com.apple.ResourceFork", b"fork").unwrap();
        let create = cargo_bin_cmd!("pna")
            .current_dir(dir)
            .args([
                "compat",
                "bsdtar",
                "-c",
                "--unstable",
                "--mac-metadata",
                "--acls",
                "source",
            ])
            .assert()
            .success();
        let bytes = create.get_output().stdout.as_slice();
        let mut reader = Archive::read_header(Cursor::new(bytes)).unwrap();
        let entry = reader.entries().skip_solid().next().unwrap().unwrap();
        let acl = entry.acl_chunk().unwrap().unwrap();
        assert_eq!(acl.format_id(), pna::acl::DARWIN);
        assert_eq!(&acl.payload()[..4], &1u32.to_be_bytes());
        let types = entry
            .extra_chunks()
            .iter()
            .map(|it| it.ty())
            .collect::<Vec<_>>();
        assert_eq!(
            types,
            [ChunkType::aCLS, ChunkType::private(*b"maMd").unwrap()]
        );

        for (label, flags, xattr, fork) in [
            (
                "both",
                ["--mac-metadata", "--acls"],
                Some(b"xattr".as_slice()),
                Some(b"fork".as_slice()),
            ),
            (
                "apple_double",
                ["--mac-metadata", "--no-acls"],
                Some(b"xattr".as_slice()),
                Some(b"fork".as_slice()),
            ),
            ("acl", ["--no-mac-metadata", "--acls"], None, None),
        ] {
            cargo_bin_cmd!("pna")
                .current_dir(dir)
                .write_stdin(bytes)
                .args([
                    "compat",
                    "bsdtar",
                    "-x",
                    "--unstable",
                    "--overwrite",
                    "--out-dir",
                    label,
                ])
                .args(flags)
                .assert()
                .success();
            let extracted = dir.join(label).join("source");
            assert_read_acl(&extracted);
            assert_eq!(
                xattr::get(&extracted, "com.example.pna")
                    .unwrap()
                    .as_deref(),
                xattr
            );
            assert_eq!(
                xattr::get(&extracted, "com.apple.ResourceFork")
                    .unwrap()
                    .as_deref(),
                fork
            );
        }
    }

    /// Precondition: A macOS file has an ACL and a custom xattr.
    /// Action: Archive with Mac metadata alone or with explicit --no-acls and extract with --no-acls.
    /// Expectation: AppleDouble alone stores and restores both the ACL and the xattr.
    #[test]
    fn mac_metadata_preserves_acl_without_separate_acl_chunk() {
        use pna::{Chunk, ChunkType};
        setup();
        let dir = std::path::Path::new("mac_no_acls_create");
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("source");
        fs::write(&path, b"content").unwrap();
        assert!(
            Command::new("/bin/chmod")
                .args(["+a", "everyone allow read"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        xattr::set(&path, "com.example.pna", b"xattr").unwrap();
        for (label, flags) in [("no_acls", &["--no-acls"][..]), ("default", &[][..])] {
            let create = cargo_bin_cmd!("pna")
                .current_dir(dir)
                .args(["compat", "bsdtar", "-c", "--unstable", "--mac-metadata"])
                .args(flags)
                .arg("source")
                .assert()
                .success();
            let bytes = create.get_output().stdout.as_slice();
            let mut archive = Archive::read_header(Cursor::new(bytes)).unwrap();
            let entry = archive.entries().skip_solid().next().unwrap().unwrap();
            let chunks = entry.extra_chunks();
            assert_eq!(chunks.len(), 1);
            assert_eq!(chunks[0].ty(), ChunkType::private(*b"maMd").unwrap());
            cargo_bin_cmd!("pna")
                .current_dir(dir)
                .write_stdin(bytes)
                .args([
                    "compat",
                    "bsdtar",
                    "-x",
                    "--unstable",
                    "--mac-metadata",
                    "--no-acls",
                    "--overwrite",
                    "--out-dir",
                    label,
                ])
                .assert()
                .success();
            let extracted = dir.join(label).join("source");
            assert_read_acl(&extracted);
            assert_eq!(
                xattr::get(&extracted, "com.example.pna")
                    .unwrap()
                    .as_deref(),
                Some(b"xattr".as_slice())
            );
        }
    }

    /// Precondition: An archive contains a native macOS ACL but no AppleDouble metadata.
    /// Action: Extract with same-permissions and an explicit no-acls override.
    /// Expectation: The archived ACL is not restored.
    #[test]
    #[cfg(feature = "acl")]
    fn mac_no_acls_overrides_same_permissions() {
        setup();
        let dir = std::path::Path::new("mac_no_acls_same_permissions");
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("source"), b"content").unwrap();
        assert!(
            Command::new("/bin/chmod")
                .current_dir(dir)
                .args(["+a", "everyone allow read", "source"])
                .status()
                .unwrap()
                .success()
        );
        let archive = cargo_bin_cmd!("pna")
            .current_dir(dir)
            .args([
                "compat",
                "bsdtar",
                "-c",
                "--unstable",
                "--acls",
                "--no-mac-metadata",
                "source",
            ])
            .assert()
            .success();
        let bytes = archive.get_output().stdout.as_slice();
        let mut reader = Archive::read_header(Cursor::new(bytes)).unwrap();
        let entry = reader.entries().skip_solid().next().unwrap().unwrap();
        assert!(entry.acl_chunk().unwrap().is_some());

        cargo_bin_cmd!("pna")
            .current_dir(dir)
            .write_stdin(bytes)
            .args([
                "compat",
                "bsdtar",
                "-xp",
                "--unstable",
                "--no-acls",
                "--overwrite",
                "--out-dir",
                "output",
            ])
            .assert()
            .success();
        let output = Command::new("/bin/ls")
            .current_dir(dir)
            .args(["-le", "output/source"])
            .output()
            .unwrap();
        assert!(output.status.success());
        let listed = String::from_utf8(output.stdout).unwrap();
        assert!(!listed.contains("everyone allow read"), "{listed}");
    }

    fn round_trip_link(mode: &str) -> std::path::PathBuf {
        setup();
        let dir = std::path::PathBuf::from(format!("bsdtar_mac_metadata_link_{mode}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("out")).unwrap();
        let target = dir.join("target");
        fs::write(&target, b"contents").unwrap();
        xattr::set(&target, "com.example.pna", b"target").unwrap();
        std::os::unix::fs::symlink("target", dir.join("link")).unwrap();

        for (action, args) in [(mode, &["link"][..]), ("-x", &["--out-dir", "out"][..])] {
            cargo_bin_cmd!("pna")
                .current_dir(&dir)
                .args([
                    "compat",
                    "bsdtar",
                    action,
                    "--unstable",
                    "--mac-metadata",
                    "-f",
                    "archive.pna",
                ])
                .args(args)
                .assert()
                .success();
        }
        dir.join("out/link")
    }

    fn assert_followed_link(mode: &str) {
        let path = round_trip_link(mode);
        assert!(fs::symlink_metadata(&path).unwrap().is_file());
        assert_eq!(fs::read(&path).unwrap(), b"contents");
        assert_eq!(
            xattr::get(&path, "com.example.pna").unwrap(),
            Some(b"target".to_vec())
        );
    }

    #[test]
    fn mac_metadata_follows_logical_links() {
        assert_followed_link("-cL");
    }

    #[test]
    fn mac_metadata_follows_command_line_links() {
        assert_followed_link("-cH");
    }

    #[test]
    fn mac_metadata_does_not_follow_physical_links() {
        let path = round_trip_link("-c");
        assert_eq!(
            fs::read_link(&path).unwrap(),
            std::path::Path::new("target")
        );
        assert_eq!(xattr::get(path, "com.example.pna").unwrap(), None);
    }

    /// Precondition: A file with extended attributes exists on macOS.
    /// Action: Create archive with --mac-metadata and extract it.
    /// Expectation: Extended attributes are preserved in the archive and restored on extraction.
    #[test]
    fn bsdtar_mac_metadata_preserves_xattrs() {
        setup();
        fs::create_dir_all("bsdtar_mac_metadata_xattr_dir").unwrap();
        fs::write("bsdtar_mac_metadata_xattr_dir/test.txt", "test content").unwrap();
        fs::create_dir_all("bsdtar_mac_metadata_xattr_dir/out").unwrap();

        // Set xattr
        let status = Command::new("xattr")
            .args([
                "-w",
                "com.example.test",
                "test_value",
                "bsdtar_mac_metadata_xattr_dir/test.txt",
            ])
            .status()
            .expect("Failed to run xattr");
        assert!(
            status.success(),
            "xattr failed with code: {:?}",
            status.code()
        );

        // Create archive with --mac-metadata
        cargo_bin_cmd!("pna")
            .args([
                "compat",
                "bsdtar",
                "-c",
                "--unstable",
                "--mac-metadata",
                "--overwrite",
                "-f",
                "bsdtar_mac_metadata_xattr_dir/test.pna",
                "bsdtar_mac_metadata_xattr_dir/test.txt",
            ])
            .assert()
            .success();

        // Extract with --mac-metadata
        cargo_bin_cmd!("pna")
            .args([
                "compat",
                "bsdtar",
                "-x",
                "--unstable",
                "--mac-metadata",
                "-f",
                "bsdtar_mac_metadata_xattr_dir/test.pna",
                "--out-dir",
                "bsdtar_mac_metadata_xattr_dir/out",
                "--overwrite",
            ])
            .assert()
            .success();

        // Verify xattr is preserved
        let output = Command::new("xattr")
            .args([
                "-p",
                "com.example.test",
                "bsdtar_mac_metadata_xattr_dir/out/bsdtar_mac_metadata_xattr_dir/test.txt",
            ])
            .output()
            .expect("Failed to read xattr");

        assert!(output.status.success());
        let extracted_value = String::from_utf8_lossy(&output.stdout);
        assert_eq!(extracted_value.trim(), "test_value");
    }

    /// Precondition: A file with extended attributes exists on macOS.
    /// Action: Create archive with --no-mac-metadata and extract it.
    /// Expectation: Extended attributes are NOT preserved.
    #[test]
    fn bsdtar_no_mac_metadata_excludes_xattrs() {
        setup();
        fs::create_dir_all("bsdtar_no_mac_metadata_xattr_dir").unwrap();
        fs::write("bsdtar_no_mac_metadata_xattr_dir/test.txt", "test content").unwrap();
        fs::create_dir_all("bsdtar_no_mac_metadata_xattr_dir/out").unwrap();

        // Set xattr
        let status = Command::new("xattr")
            .args([
                "-w",
                "com.example.test",
                "test_value",
                "bsdtar_no_mac_metadata_xattr_dir/test.txt",
            ])
            .status()
            .expect("Failed to run xattr");
        assert!(
            status.success(),
            "xattr failed with code: {:?}",
            status.code()
        );

        // Create archive with --no-mac-metadata
        cargo_bin_cmd!("pna")
            .args([
                "compat",
                "bsdtar",
                "-c",
                "--unstable",
                "--no-mac-metadata",
                "--overwrite",
                "-f",
                "bsdtar_no_mac_metadata_xattr_dir/test.pna",
                "bsdtar_no_mac_metadata_xattr_dir/test.txt",
            ])
            .assert()
            .success();

        // Extract with --mac-metadata (even if we try to restore, nothing should be there)
        cargo_bin_cmd!("pna")
            .args([
                "compat",
                "bsdtar",
                "-x",
                "--unstable",
                "--mac-metadata",
                "-f",
                "bsdtar_no_mac_metadata_xattr_dir/test.pna",
                "--out-dir",
                "bsdtar_no_mac_metadata_xattr_dir/out",
                "--overwrite",
            ])
            .assert()
            .success();

        // Verify xattr is NOT preserved
        let output = Command::new("xattr")
            .args([
                "-p",
                "com.example.test",
                "bsdtar_no_mac_metadata_xattr_dir/out/bsdtar_no_mac_metadata_xattr_dir/test.txt",
            ])
            .output()
            .expect("Failed to check xattr");

        // xattr command should fail because the attribute doesn't exist
        assert!(!output.status.success());
    }
}
