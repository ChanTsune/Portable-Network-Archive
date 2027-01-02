use crate::utils::{
    archive::{for_each_entry, read_hardlink_target},
    setup,
};
use clap::Parser;
use pna::DataKind;
use portable_network_archive::cli;
use std::{collections::HashMap, fs, path::Path};

fn init_resource<P: AsRef<Path>>(path: P) {
    let path = path.as_ref();
    let parent_path = path.parent().unwrap_or_else(|| Path::new("."));
    let base_path = parent_path.join("in");
    let base_path = &base_path;
    if base_path.exists() {
        fs::remove_dir_all(base_path).unwrap();
    }
    fs::create_dir_all(base_path).unwrap();
    fs::write(base_path.join("origin.txt"), b"abc").unwrap();
    fs::hard_link(base_path.join("origin.txt"), base_path.join("link.txt")).unwrap();
    fs::create_dir_all(base_path.join("origin")).unwrap();
    fs::write(base_path.join("origin/origin2.txt"), b"def").unwrap();
    fs::create_dir_all(base_path.join("link")).unwrap();
    fs::hard_link(
        base_path.join("origin/origin2.txt"),
        base_path.join("link/link2.txt"),
    )
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "c",
        "-f",
        &path.to_string_lossy(),
        "--overwrite",
        &base_path.to_string_lossy(),
    ])
    .unwrap()
    .execute()
    .unwrap();
}

fn assert_hardlink_pair(
    kinds: &HashMap<String, pna::DataKind>,
    targets: &HashMap<String, String>,
    a: &str,
    b: &str,
) {
    match (kinds[a], kinds[b]) {
        (pna::DataKind::FILE, pna::DataKind::HARD_LINK) => {
            assert_eq!(targets[b], a);
        }
        (pna::DataKind::HARD_LINK, pna::DataKind::FILE) => {
            assert_eq!(targets[a], b);
        }
        (kind_a, kind_b) => {
            panic!("expected one file and one hard link entry, got {kind_a:?} and {kind_b:?}");
        }
    }
}

/// Precondition: A directory contains two pairs of hard-linked files.
/// Action: Creates an archive from the directory and extracts it.
/// Expectation: One file of each pair is stored as a hard link entry
/// referencing the other, and extraction restores the shared contents.
#[test]
fn hardlink() {
    setup();
    init_resource("hardlink/hardlink.pna");

    let mut kinds = HashMap::new();
    let mut hardlink_targets = HashMap::new();
    for_each_entry("hardlink/hardlink.pna", |entry| {
        let name = entry.header().path().to_string();
        if entry.header().data_kind() == pna::DataKind::HARD_LINK {
            hardlink_targets.insert(name.clone(), read_hardlink_target(&entry));
        }
        kinds.insert(name, entry.header().data_kind());
    })
    .unwrap();

    assert_eq!(kinds.len(), 7);
    assert_eq!(kinds["hardlink/in"], pna::DataKind::DIRECTORY);
    assert_eq!(kinds["hardlink/in/link"], pna::DataKind::DIRECTORY);
    assert_eq!(kinds["hardlink/in/origin"], pna::DataKind::DIRECTORY);
    assert_hardlink_pair(
        &kinds,
        &hardlink_targets,
        "hardlink/in/origin.txt",
        "hardlink/in/link.txt",
    );
    assert_hardlink_pair(
        &kinds,
        &hardlink_targets,
        "hardlink/in/origin/origin2.txt",
        "hardlink/in/link/link2.txt",
    );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "hardlink/hardlink.pna",
        "--overwrite",
        "--out-dir",
        "hardlink/dist",
    ])
    .unwrap()
    .execute()
    .unwrap();

    assert_eq!(
        "abc",
        fs::read_to_string("hardlink/dist/hardlink/in/origin.txt").unwrap()
    );

    assert_eq!(
        "abc",
        fs::read_to_string("hardlink/dist/hardlink/in/link.txt").unwrap()
    );

    assert_eq!(
        "def",
        fs::read_to_string("hardlink/dist/hardlink/in/origin/origin2.txt").unwrap()
    );
    assert_eq!(
        "def",
        fs::read_to_string("hardlink/dist/hardlink/in/link/link2.txt").unwrap()
    );
}

fn init_hardlink_archive(dir: &str) -> (String, String) {
    let dir_path = Path::new(dir);
    let _ = fs::remove_dir_all(dir_path);
    fs::create_dir_all(dir_path).unwrap();

    let orig = format!("{dir}/orig.txt");
    let link = format!("{dir}/link.txt");
    fs::write(&orig, "content").unwrap();
    fs::hard_link(&orig, &link).unwrap();

    let archive_path = format!("{dir}/test.pna");
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        &archive_path,
        "--overwrite",
        &orig,
        &link,
    ])
    .unwrap()
    .execute()
    .unwrap();
    (archive_path, link)
}

fn run_diff(archive_path: &str) -> bool {
    cli::Cli::try_parse_from(["pna", "--quiet", "experimental", "diff", "-f", archive_path])
        .unwrap()
        .execute()
        .is_ok()
}

/// Precondition: Archive contains a hard link whose files are unchanged.
/// Action: Runs `pna experimental diff` against the archive.
/// Expectation: Finds no differences.
#[test]
fn diff_matches_intact_hardlink() {
    setup();
    let (archive_path, _) = init_hardlink_archive("hardlink_diff_matches");
    assert!(run_diff(&archive_path));
}

/// Precondition: Archive contains a hard link.
/// Action: Replaces the link with a regular file, then runs `pna experimental diff`.
/// Expectation: Exits with an error because the files are not linked.
#[test]
fn diff_detects_broken_hardlink() {
    setup();
    let (archive_path, link) = init_hardlink_archive("hardlink_diff_broken");
    fs::remove_file(&link).unwrap();
    fs::write(&link, "content").unwrap();
    assert!(!run_diff(&archive_path));
}

/// Precondition: Archive contains a hard link.
/// Action: Removes the link from the filesystem, then runs `pna experimental diff`.
/// Expectation: Exits with an error because the entry is missing.
#[test]
fn diff_detects_missing_hardlink() {
    setup();
    let (archive_path, link) = init_hardlink_archive("hardlink_diff_missing");
    fs::remove_file(&link).unwrap();
    assert!(!run_diff(&archive_path));
}

fn linked_files(dir: &str) -> [String; 4] {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(format!("{dir}/nested")).unwrap();
    let paths =
        ["first", "nested/second", "nested/third", "test.pna"].map(|p| format!("{dir}/{p}"));
    fs::write(&paths[0], b"payload").unwrap();
    fs::hard_link(&paths[0], &paths[1]).unwrap();
    fs::hard_link(&paths[0], &paths[2]).unwrap();
    paths
}

fn run(args: &[&str]) {
    cli::Cli::try_parse_from(std::iter::once("pna").chain(args.iter().copied()))
        .unwrap()
        .execute()
        .unwrap();
}

fn assert_entries(path: &str, expected: &[(&str, DataKind, &str)]) {
    let mut entries = Vec::new();
    for_each_entry(path, |e| entries.push(e)).unwrap();
    assert_eq!(entries.len(), expected.len());
    for (entry, &(name, kind, data)) in entries.iter().zip(expected) {
        assert_eq!(entry.name().as_str(), name);
        assert_eq!(entry.header().data_kind(), kind, "{name}");
        let reader = entry.reader(pna::ReadOptions::builder().build()).unwrap();
        assert_eq!(std::io::read_to_string(reader).unwrap(), data, "{name}");
    }
}

/// Precondition: Three hard links share a file and the first path is shallower.
/// Action: Strip the first path during creation and extract the remaining entries.
/// Expectation: The first survivor stores the payload and both names restore one file.
#[test]
fn strip_components_keeps_surviving_hardlinks() {
    setup();
    let [a, b, c, archive] = linked_files("strip_hardlinks");
    run(&[
        "c",
        "--unstable",
        "--strip-components",
        "2",
        "-f",
        &archive,
        &a,
        &b,
        &c,
    ]);
    assert_entries(
        &archive,
        &[
            ("second", DataKind::FILE, "payload"),
            ("third", DataKind::HARD_LINK, "second"),
        ],
    );
    run(&["x", "-f", &archive, "--out-dir", "strip_hardlinks/out"]);
    let second = "strip_hardlinks/out/second";
    let third = "strip_hardlinks/out/third";
    assert_eq!(fs::read(second).unwrap(), b"payload");
    assert_eq!(fs::read(third).unwrap(), b"payload");
    fs::write(second, b"changed").unwrap();
    assert_eq!(fs::read(third).unwrap(), b"changed");
}

/// Precondition: Two hard links collapse to one archive name and a third stays distinct.
/// Action: Append the group with a pathname substitution.
/// Expectation: Both same-name entries carry data and the distinct alias links to that name.
#[test]
fn append_hardlinks_with_colliding_names() {
    setup();
    let [a, b, c, archive] = linked_files("append_colliding_hardlinks");
    crate::utils::archive::create_test_archive(&archive, &[]);
    let transform = "s,first$,nested/second,";
    run(&[
        "append",
        "-f",
        &archive,
        "--overwrite",
        "--unstable",
        "--transform",
        transform,
        &a,
        &b,
        &c,
    ]);
    assert_entries(
        &archive,
        &[
            (&b, DataKind::FILE, "payload"),
            (&b, DataKind::FILE, "payload"),
            (&c, DataKind::HARD_LINK, &b),
        ],
    );
}

/// Precondition: An unchanged archived file has two new aliases.
/// Action: Update the group with and without a substitution and in bsdtar mode.
/// Expectation: Native update reuses the retained name only when it remains unchanged.
/// BSD tar update groups only newly written entries.
#[test]
fn update_hardlink_to_unchanged_file() {
    setup();
    let [a, b, c, archive] = linked_files("update_unchanged_hardlink");
    run(&["c", "--keep-timestamp", "-f", &archive, &a]);
    let copy = format!("{archive}.copy");
    fs::copy(&archive, &copy).unwrap();
    run(&["update", "-f", &copy, "--overwrite", &a, &b, &c]);
    assert_entries(
        &copy,
        &[
            (&a, DataKind::FILE, "payload"),
            (&b, DataKind::HARD_LINK, &a),
            (&c, DataKind::HARD_LINK, &a),
        ],
    );

    let new_group = [
        (a.as_str(), DataKind::FILE, "payload"),
        (&b, DataKind::FILE, "payload"),
        (&c, DataKind::HARD_LINK, &b),
    ];
    fs::copy(&archive, &copy).unwrap();
    run(&[
        "update",
        "-f",
        &copy,
        "--overwrite",
        "--unstable",
        "-s",
        "/first$/renamed/",
        &a,
        &a,
        &b,
        &c,
    ]);
    assert_entries(&copy, &new_group);
    run(&["compat", "bsdtar", "-uf", &archive, &a, &b, &c]);
    assert_entries(&archive, &new_group);
}

/// Precondition: The archive contains a regular file and an unchanged link to it.
/// Action: Update the link and a new alias, then synchronize after deleting the original.
/// Expectation: The alias follows the retained link. Sync rebuilds it when its target is gone.
#[test]
fn update_hardlink_to_retained_hardlink() {
    setup();
    let [a, b, c, archive] = linked_files("update_retained_hardlink");
    run(&["c", "--keep-timestamp", "-f", &archive, &a, &b]);
    for (mode, flags) in [("plain", &[][..]), ("sync", &["--sync"])] {
        let copy = format!("{archive}.{mode}");
        fs::copy(&archive, &copy).unwrap();
        let mut args = vec![
            "update",
            "-f",
            &copy,
            "--overwrite",
            "--keep-timestamp",
            &b,
            &c,
        ];
        args.extend_from_slice(flags);
        run(&args);
        assert_entries(
            &copy,
            &[
                (&a, DataKind::FILE, "payload"),
                (&b, DataKind::HARD_LINK, &a),
                (&c, DataKind::HARD_LINK, &b),
            ],
        );
        let out = format!("{copy}.out");
        run(&["x", "-f", &copy, "--out-dir", &out]);
        for name in [&a, &b, &c] {
            assert_eq!(fs::read(format!("{out}/{name}")).unwrap(), b"payload");
        }
        fs::write(format!("{out}/{c}"), b"changed").unwrap();
        assert_eq!(fs::read(format!("{out}/{a}")).unwrap(), b"changed");
        assert_eq!(fs::read(format!("{out}/{b}")).unwrap(), b"changed");
    }
    fs::remove_file(&a).unwrap();
    run(&["update", "--sync", "-f", &archive, "--overwrite", &b, &c]);
    assert_entries(
        &archive,
        &[
            (&b, DataKind::FILE, "payload"),
            (&c, DataKind::HARD_LINK, &b),
        ],
    );
}

/// Precondition: An archived file has changed bytes but the same modification time.
/// Action: Update a new alias before the unchanged operand, with and without sync.
/// Expectation: The new alias carries the disk bytes and the retained file keeps its old bytes.
#[test]
fn update_new_hardlink_before_unchanged_path() {
    setup();
    let [a, b, _, archive] = linked_files("update_new_hardlink_first");
    let modified = fs::metadata(&b).unwrap().modified().unwrap();
    run(&["c", "--keep-timestamp", "-f", &archive, &b]);
    fs::write(&b, b"new").unwrap();
    fs::File::options()
        .write(true)
        .open(&b)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    for (mode, flags) in [("plain", &[][..]), ("sync", &["--sync"])] {
        let copy = format!("{archive}.{mode}");
        fs::copy(&archive, &copy).unwrap();
        let mut args = vec![
            "update",
            "-f",
            &copy,
            "--overwrite",
            "--keep-timestamp",
            &a,
            &b,
        ];
        args.extend_from_slice(flags);
        run(&args);
        assert_entries(
            &copy,
            &[(&b, DataKind::FILE, "payload"), (&a, DataKind::FILE, "new")],
        );
        let out = format!("{copy}.out");
        run(&["x", "-f", &copy, "--out-dir", &out]);
        assert_eq!(fs::read(format!("{out}/{a}")).unwrap(), b"new");
        assert_eq!(fs::read(format!("{out}/{b}")).unwrap(), b"payload");
    }
}

/// Precondition: An archive contains an encrypted hard link unrelated to the update.
/// Action: Add another pair of hard links without supplying a password.
/// Expectation: The encrypted entry is preserved verbatim and the new alias references its file.
#[test]
fn update_preserves_unrelated_encrypted_hardlink() {
    setup();
    let [a, b, _, archive] = linked_files("update_encrypted_hardlink");
    let options = pna::WriteOptions::builder()
        .encryption(pna::Encryption::AES)
        .password(Some("pass"))
        .build();
    let link =
        pna::HardLinkEntryBuilder::new_with_options("old_link".into(), "old".into(), options)
            .unwrap()
            .build()
            .unwrap();
    let mut writer = pna::Archive::write_header(fs::File::create(&archive).unwrap()).unwrap();
    writer
        .write_file(
            "old".into(),
            pna::Metadata::new(),
            pna::WriteOptions::store(),
            |w| std::io::Write::write_all(w, b"old"),
        )
        .unwrap();
    writer.add_entry(link.clone()).unwrap();
    writer.finalize().unwrap();
    run(&["update", "-f", &archive, "--overwrite", &a, &b]);
    let mut entries = Vec::new();
    for_each_entry(&archive, |e| entries.push(e)).unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(entries[0].name().as_str(), "old");
    assert_eq!(entries[1], link);
    assert_eq!(entries[2].name().as_str(), a);
    assert_eq!(entries[2].header().data_kind(), DataKind::FILE);
    assert_eq!(entries[3].name().as_str(), b);
    assert_eq!(read_hardlink_target(&entries[3]), a);
}
