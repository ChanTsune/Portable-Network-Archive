use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::cargo_bin_cmd;

/// Precondition: An archive entry has multiple extended attributes set.
/// Action: Run `pna xattr get` with `--dump` to display attribute values.
/// Expectation: All attributes are shown with their values in quoted format.
#[test]
fn xattr_get_dump() {
    setup();
    TestResources::extract_in("raw/", "xattr_get_dump/in/").unwrap();

    let mut cmd = cargo_bin_cmd!("pna");
    cmd.args([
        "--quiet",
        "c",
        "-f",
        "xattr_get_dump/xattr_get_dump.pna",
        "--overwrite",
        "xattr_get_dump/in/",
    ])
    .assert()
    .success();

    let archive_path = "xattr_get_dump/xattr_get_dump.pna";
    let file_to_set_xattr = "xattr_get_dump/in/raw/empty.txt";
    let xattrs_to_set = [
        ("user.meta", "0x0102030405"),
        ("user.name", "pna"),
        ("user.value", "inspired by png data structure"),
    ];

    for (name, value) in xattrs_to_set {
        let mut cmd = cargo_bin_cmd!("pna");
        cmd.args([
            "--quiet",
            "xattr",
            "set",
            "-f",
            archive_path,
            file_to_set_xattr,
            "--name",
            name,
            "--value",
            value,
        ])
        .assert()
        .success();
    }
    // Sort entries to stabilize entry order.
    let mut cmd = cargo_bin_cmd!("pna");
    cmd.args(["--quiet", "sort", "-f", "xattr_get_dump/xattr_get_dump.pna"])
        .assert()
        .success();

    let mut cmd = cargo_bin_cmd!("pna");
    let assert = cmd
        .args([
            "--quiet",
            "xattr",
            "get",
            "-f",
            "xattr_get_dump/xattr_get_dump.pna",
            "xattr_get_dump/in/raw/empty.txt",
            "--dump",
        ])
        .assert();

    assert.stdout(concat!(
        "# file: xattr_get_dump/in/raw/empty.txt\n",
        "user.meta=\"\x01\x02\x03\x04\x05\"\n",
        "user.name=\"pna\"\n",
        "user.value=\"inspired by png data structure\"\n",
        "\n",
    ));
}

/// A dump must transfer attribute flags as well as names and values.
#[test]
fn xattr_dump_restore_preserves_flags() {
    use crate::utils::archive;
    use std::{fs, io::Write};

    setup();
    let root = "xattr_dump_restore_preserves_flags";
    fs::create_dir_all(root).unwrap();
    let source = format!("{root}/source.pna");
    let destination = format!("{root}/destination.pna");
    let dump = format!("{root}/attrs.dump");
    let expected = vec![
        archive::xattr("user.normal", b"normal"),
        archive::xattr("user.required", b"required").with_flags(0x80),
        archive::xattr("user.unknown", b"unknown").with_flags(0x81),
    ];

    for (path, attrs) in [
        (source.as_str(), expected.clone()),
        (destination.as_str(), vec![]),
    ] {
        let mut writer = pna::Archive::write_header(fs::File::create(path).unwrap()).unwrap();
        writer
            .write_file(
                "file".into(),
                pna::Metadata::new().with_xattrs(attrs),
                pna::WriteOptions::store(),
                |writer| writer.write_all(b"content"),
            )
            .unwrap();
        writer.finalize().unwrap();
    }

    let output = cargo_bin_cmd!("pna")
        .args(["--quiet", "xattr", "get", "-f", &source, "file", "--dump"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    fs::write(&dump, output).unwrap();
    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "xattr",
            "set",
            "-f",
            &destination,
            "--restore",
            &dump,
        ])
        .assert()
        .success();

    assert_eq!(
        archive::xattrs_by_entry(&destination, None),
        vec![("file".to_owned(), expected)]
    );
}
