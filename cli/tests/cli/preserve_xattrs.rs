/// Precondition: A directory tree on Windows whose file, parent directory,
/// and a symlink target carry extended attributes with non-default flags.
/// Action: Create and extract with `--preserve-xattrs`, both for the tree and
/// for the symlink with `--follow-links`, inspecting every produced archive.
/// Expectation: Names, values, and flags of the extended attributes survive
/// each filesystem round trip.
#[cfg(windows)]
#[test]
fn preserve_eas_and_follow_links() {
    use crate::utils::{archive, setup, windows_ea};
    use clap::Parser;
    use pna::{ExtendedAttribute, XattrName, XattrValue};
    use portable_network_archive::cli;
    use std::{fs, io::ErrorKind, os::windows::fs::symlink_file, path::Path};

    fn attr(name: &str, flags: u8) -> ExtendedAttribute {
        ExtendedAttribute::new(
            XattrName::try_from(name).unwrap(),
            XattrValue::try_from(b"\x00\xffvalue".as_slice()).unwrap(),
        )
        .with_flags(flags)
    }

    fn assert_attrs(actual: &[ExtendedAttribute], expected: &[ExtendedAttribute]) {
        let mut actual = actual.to_vec();
        actual.sort();
        let mut expected = expected.to_vec();
        expected.sort();
        assert_eq!(actual, expected);
    }

    fn assert_archive_entries(path: &str, expected: &[&str]) {
        let mut actual = archive::get_archive_entry_names(path);
        actual.sort();
        let mut expected = expected
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(actual, expected);
    }

    setup();
    let root = Path::new("preserve_eas");
    if root.exists() {
        fs::remove_dir_all(root).unwrap();
    }
    let _cleanup = std::mem::DropGuard::new(root.to_path_buf(), |root| {
        let _ = fs::remove_dir_all(root);
    });
    fs::create_dir(root).unwrap();
    let probe = root.join("probe");
    fs::write(&probe, b"").unwrap();
    skip_unless!(
        "xattr",
        match windows_ea::set_eas(&probe, &[attr("PNA_PROBE", 0)]) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::Unsupported => false,
            Err(error) => panic!("setting a Windows extended attribute failed: {error}"),
        }
    );

    let file_attrs = [attr("PNA_NORMAL", 0), attr("PNA_REQUIRED", 0x80)];
    let dir_attrs = [attr("PNA_DIR", 0)];
    fs::create_dir("preserve_eas/source").unwrap();
    fs::write("preserve_eas/source/file", b"payload").unwrap();
    symlink_file("file", "preserve_eas/source/link").unwrap();
    windows_ea::set_eas(Path::new("preserve_eas/source/file"), &file_attrs).unwrap();
    windows_ea::set_eas(Path::new("preserve_eas/source"), &dir_attrs).unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "preserve_eas/archive.pna",
        "--overwrite",
        "--preserve-xattrs",
        "preserve_eas/source",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_archive_entries(
        "preserve_eas/archive.pna",
        &[
            "preserve_eas/source",
            "preserve_eas/source/file",
            "preserve_eas/source/link",
        ],
    );
    let stored = archive::xattrs_by_entry("preserve_eas/archive.pna", None);
    let mut stored_names = stored
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    stored_names.sort_unstable();
    assert_eq!(
        stored_names,
        ["preserve_eas/source", "preserve_eas/source/file"]
    );
    let stored_file = &stored
        .iter()
        .find(|(name, _)| name == "preserve_eas/source/file")
        .unwrap()
        .1;
    assert_attrs(stored_file, &file_attrs);
    let stored_dir = &stored
        .iter()
        .find(|(name, _)| name == "preserve_eas/source")
        .unwrap()
        .1;
    assert_attrs(stored_dir, &dir_attrs);

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "preserve_eas/archive.pna",
        "--overwrite",
        "--preserve-xattrs",
        "--out-dir",
        "preserve_eas/out",
        "--strip-components",
        "1",
    ])
    .unwrap()
    .execute()
    .unwrap();
    crate::utils::diff::assert_dirs_equal("preserve_eas/source", "preserve_eas/out/source");
    assert_eq!(
        fs::read_dir("preserve_eas/out")
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>(),
        ["source"]
    );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "preserve_eas/roundtrip.pna",
        "--overwrite",
        "--preserve-xattrs",
        "preserve_eas/out/source",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_archive_entries(
        "preserve_eas/roundtrip.pna",
        &[
            "preserve_eas/out/source",
            "preserve_eas/out/source/file",
            "preserve_eas/out/source/link",
        ],
    );
    let restored = archive::xattrs_by_entry("preserve_eas/roundtrip.pna", None);
    let mut restored_names = restored
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    restored_names.sort_unstable();
    assert_eq!(
        restored_names,
        ["preserve_eas/out/source", "preserve_eas/out/source/file"]
    );
    let restored_file = &restored
        .iter()
        .find(|(name, _)| name == "preserve_eas/out/source/file")
        .unwrap()
        .1;
    assert_attrs(restored_file, &file_attrs);
    let restored_dir = &restored
        .iter()
        .find(|(name, _)| name == "preserve_eas/out/source")
        .unwrap()
        .1;
    assert_attrs(restored_dir, &dir_attrs);

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "preserve_eas/followed.pna",
        "--overwrite",
        "--preserve-xattrs",
        "--follow-links",
        "preserve_eas/source/link",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_archive_entries("preserve_eas/followed.pna", &["preserve_eas/source/link"]);
    let followed = archive::xattrs_by_entry("preserve_eas/followed.pna", None);
    let mut followed_names = followed
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    followed_names.sort_unstable();
    assert_eq!(followed_names, ["preserve_eas/source/link"]);
    let followed_file = &followed
        .iter()
        .find(|(name, _)| name == "preserve_eas/source/link")
        .unwrap()
        .1;
    assert_attrs(followed_file, &file_attrs);

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "preserve_eas/followed.pna",
        "--overwrite",
        "--preserve-xattrs",
        "--out-dir",
        "preserve_eas/followed_out",
        "--strip-components",
        "2",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_eq!(
        fs::read_dir("preserve_eas/followed_out")
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>(),
        ["link"]
    );
    assert!(
        !fs::symlink_metadata("preserve_eas/followed_out/link")
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        fs::read("preserve_eas/followed_out/link").unwrap(),
        b"payload"
    );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        "preserve_eas/followed_roundtrip.pna",
        "--overwrite",
        "--preserve-xattrs",
        "--follow-links",
        "preserve_eas/followed_out/link",
    ])
    .unwrap()
    .execute()
    .unwrap();
    assert_archive_entries(
        "preserve_eas/followed_roundtrip.pna",
        &["preserve_eas/followed_out/link"],
    );
    let followed_restored = archive::xattrs_by_entry("preserve_eas/followed_roundtrip.pna", None);
    let mut followed_restored_names = followed_restored
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    followed_restored_names.sort_unstable();
    assert_eq!(followed_restored_names, ["preserve_eas/followed_out/link"]);
    let followed_restored_file = &followed_restored
        .iter()
        .find(|(name, _)| name == "preserve_eas/followed_out/link")
        .unwrap()
        .1;
    assert_attrs(followed_restored_file, &file_attrs);
}
