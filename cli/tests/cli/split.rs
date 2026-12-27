use crate::utils::{EmbedExt, TestResources, diff::assert_dirs_equal, setup};
use clap::Parser;
use portable_network_archive::cli;
use std::fs;
use std::io::Write;

#[test]
fn split_archive() {
    setup();
    TestResources::extract_in("raw/", "split_archive/in/").unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_archive/split.pna",
        "--overwrite",
        "split_archive/in/",
    ])
    .unwrap()
    .execute()
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_archive/split.pna",
        "--overwrite",
        "--max-size",
        "100kb",
        "--out-dir",
        "split_archive/split/",
    ])
    .unwrap()
    .execute()
    .unwrap();

    // check split file size
    for entry in fs::read_dir("split_archive/split/").unwrap() {
        assert!(fs::metadata(entry.unwrap().path()).unwrap().len() <= 100 * 1000);
    }

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "split_archive/split/split.part1.pna",
        "--overwrite",
        "--out-dir",
        "split_archive/out/",
        "--strip-components",
        "2",
    ])
    .unwrap()
    .execute()
    .unwrap();

    // check completely extracted
    assert_dirs_equal("split_archive/in/", "split_archive/out/");
}

/// Precondition: An entry's first, unsplittable chunk is larger than the space left
/// in the current part but fits in a fresh one.
/// Action: Run `pna split` with a max size that forces that boundary.
/// Expectation: The entry starts a new part, every part stays within the max size,
/// and the split archive round-trips.
#[test]
fn split_archive_first_chunk_exceeds_remaining() {
    setup();

    let test_dir = "split_first_chunk_test/in/";
    fs::create_dir_all(test_dir).unwrap();

    for i in 0..5 {
        let filename = format!("{}file{}.txt", test_dir, i);
        let mut file = fs::File::create(&filename).unwrap();
        file.write_all(&[b'A' + i; 20]).unwrap();
    }

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_first_chunk_test/test.pna",
        "--overwrite",
        test_dir,
    ])
    .unwrap()
    .execute()
    .unwrap();

    // Small enough to force tight part boundaries.
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_first_chunk_test/test.pna",
        "--overwrite",
        "--max-size",
        "150",
        "--out-dir",
        "split_first_chunk_test/split/",
    ])
    .unwrap()
    .execute()
    .unwrap();

    let split_dir = fs::read_dir("split_first_chunk_test/split/").unwrap();
    let mut part_count = 0;
    for entry in split_dir {
        let path = entry.unwrap().path();
        let size = fs::metadata(&path).unwrap().len();
        assert!(
            size <= 150,
            "Split part {} exceeds max size: {} > 150",
            path.display(),
            size
        );
        part_count += 1;
    }
    assert!(
        part_count > 1,
        "Expected multiple split parts, got {}",
        part_count
    );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        "split_first_chunk_test/split/test.part1.pna",
        "--overwrite",
        "--out-dir",
        "split_first_chunk_test/out/",
        "--strip-components",
        "2",
    ])
    .unwrap()
    .execute()
    .unwrap();

    assert_dirs_equal(test_dir, "split_first_chunk_test/out/");
}

/// Precondition: A valid archive exists.
/// Action: Run `pna split` with `--max-size` below the minimum threshold.
/// Expectation: The command returns an error indicating the minimum size requirement.
#[test]
fn split_fails_with_too_small_max_size() {
    setup();
    TestResources::extract_in("zstd.pna", "split_too_small/").unwrap();

    let result = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_too_small/zstd.pna",
        "--max-size",
        "50",
        "--out-dir",
        "split_too_small/out/",
    ])
    .unwrap()
    .execute();

    let err = result.unwrap_err();
    assert!(
        err.to_string().contains("must be at least"),
        "error should mention minimum size requirement: {err}"
    );
}

/// Precondition: The output base exists, but no numbered output files exist.
/// Action: Split an archive into multiple parts without `--overwrite`, then repeat.
/// Expectation: The first split preserves the base file and creates the parts;
/// the second refuses to overwrite the existing parts.
#[test]
fn split_fails_without_overwrite_when_output_exists() {
    setup();
    let dir = "split_no_overwrite";
    if fs::exists(dir).unwrap() {
        fs::remove_dir_all(dir).unwrap();
    }
    TestResources::extract_in("zstd.pna", dir).unwrap();
    fs::create_dir_all("split_no_overwrite/out/").unwrap();
    let base = "split_no_overwrite/out/zstd.pna";
    fs::write(base, b"existing").unwrap();

    let args = [
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_no_overwrite/zstd.pna",
        "--max-size",
        "100kb",
        "--out-dir",
        "split_no_overwrite/out/",
    ];
    cli::Cli::try_parse_from(args).unwrap().execute().unwrap();

    assert_eq!(fs::read(base).unwrap(), b"existing");
    let mut names = fs::read_dir("split_no_overwrite/out/")
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(names, ["zstd.part1.pna", "zstd.part2.pna", "zstd.pna"]);

    let error = cli::Cli::try_parse_from(args)
        .unwrap()
        .execute()
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(base).unwrap(), b"existing");
}

/// Precondition: An archive fits in one part and the output base already exists.
/// Action: Split without `--overwrite`, remove the conflicting output, retry,
/// and split again with `--overwrite`.
/// Expectation: The existing output is preserved on failure, the retry succeeds,
/// and explicit overwriting remains allowed.
#[test]
fn split_single_part_honors_overwrite() {
    setup();
    let dir = "split_single_part_overwrite";
    if fs::exists(dir).unwrap() {
        fs::remove_dir_all(dir).unwrap();
    }
    TestResources::extract_in("empty.pna", dir).unwrap();
    let input = "split_single_part_overwrite/empty.pna";
    let output = "split_single_part_overwrite/output.pna";
    fs::write(output, b"existing").unwrap();
    let original = fs::read(input).unwrap();
    let args = [
        "pna",
        "--quiet",
        "split",
        "-f",
        input,
        "--output",
        output,
        "--max-size",
        "100kb",
    ];
    let error = cli::Cli::try_parse_from(args)
        .unwrap()
        .execute()
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(output).unwrap(), b"existing");
    assert_eq!(fs::read(input).unwrap(), original);
    assert!(!fs::exists("split_single_part_overwrite/output.part1.pna").unwrap());

    fs::remove_file(output).unwrap();
    cli::Cli::try_parse_from(args).unwrap().execute().unwrap();
    assert_eq!(fs::read(output).unwrap(), original);
    assert!(!fs::exists("split_single_part_overwrite/output.part1.pna").unwrap());

    fs::write(output, b"existing").unwrap();
    cli::Cli::try_parse_from(args.into_iter().chain(["--overwrite"]))
        .unwrap()
        .execute()
        .unwrap();
    assert_eq!(fs::read(output).unwrap(), original);
    assert!(!fs::exists("split_single_part_overwrite/output.part1.pna").unwrap());
}

/// Precondition: An archive fits in one part and no output base is specified.
/// Action: Split without `--overwrite`.
/// Expectation: The existing input is preserved and the command refuses to overwrite it.
#[test]
fn split_single_part_without_overwrite_preserves_input() {
    setup();
    let dir = "split_single_part_preserves_input";
    if fs::exists(dir).unwrap() {
        fs::remove_dir_all(dir).unwrap();
    }
    TestResources::extract_in("empty.pna", dir).unwrap();
    let input = "split_single_part_preserves_input/empty.pna";
    let original = fs::read(input).unwrap();
    let error = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        input,
        "--max-size",
        "100kb",
    ])
    .unwrap()
    .execute()
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(input).unwrap(), original);
}

/// Precondition: An archive fits in one part and the named output is absent.
/// Action: Split without `--overwrite` using ordinary and part-numbered output names.
/// Expectation: Only the requested output is created, with the original archive contents.
#[test]
fn split_single_part_uses_requested_output_name() {
    setup();
    let dir = "split_single_part_output_name";
    if fs::exists(dir).unwrap() {
        fs::remove_dir_all(dir).unwrap();
    }
    TestResources::extract_in("empty.pna", dir).unwrap();
    let input = "split_single_part_output_name/empty.pna";
    let original = fs::read(input).unwrap();
    for (directory, name) in [
        ("split_single_part_output_name/ordinary", "archive.pna"),
        (
            "split_single_part_output_name/numbered",
            "archive.part1.pna",
        ),
    ] {
        let output = format!("{directory}/{name}");
        cli::Cli::try_parse_from([
            "pna",
            "--quiet",
            "split",
            "-f",
            input,
            "--output",
            &output,
            "--max-size",
            "100kb",
        ])
        .unwrap()
        .execute()
        .unwrap();
        assert_eq!(fs::read(output).unwrap(), original);
        assert_eq!(
            fs::read_dir(directory)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>(),
            [name],
        );
    }
}

/// Precondition: No archive exists at the specified path.
/// Action: Run `pna split` with a non-existent archive path.
/// Expectation: The command returns an error.
#[test]
fn split_fails_with_missing_archive() {
    setup();

    let result = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_missing/nonexistent.pna",
        "--max-size",
        "100kb",
    ])
    .unwrap()
    .execute();

    assert!(
        result.is_err(),
        "split should fail with non-existent archive"
    );
}

/// Precondition: A valid archive exists.
/// Action: Run `pna split` with `--output` naming a different base path.
/// Expectation: The split parts are created under the requested base path.
#[test]
fn split_output_renames_parts_for_file_input() {
    setup();

    let test_dir = "split_output/in/";
    fs::create_dir_all(test_dir).unwrap();

    for i in 0..5 {
        let filename = format!("{test_dir}file{i}.txt");
        let mut file = fs::File::create(&filename).unwrap();
        file.write_all(&[b'A' + i; 20]).unwrap();
    }

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_output/input.pna",
        "--overwrite",
        test_dir,
    ])
    .unwrap()
    .execute()
    .unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_output/input.pna",
        "--output",
        "split_output/renamed.pna",
        "--overwrite",
        "--max-size",
        "150",
    ])
    .unwrap()
    .execute()
    .unwrap();

    assert!(
        fs::metadata("split_output/renamed.part1.pna").is_ok(),
        "split with --output should create renamed parts"
    );
}

/// Precondition: A valid archive exists.
/// Action: Run `pna split` with a nested `--output` together with `--out-dir`,
/// including a missing directory followed by a parent component.
/// Expectation: The split parts resolve under `--out-dir` preserving the nested path.
#[test]
fn split_output_with_directory_resolves_under_out_dir() {
    setup();

    if fs::exists("split_output_nested").unwrap() {
        fs::remove_dir_all("split_output_nested").unwrap();
    }
    let test_dir = "split_output_nested/in/";
    fs::create_dir_all(test_dir).unwrap();

    for i in 0..5 {
        let filename = format!("{test_dir}file{i}.txt");
        let mut file = fs::File::create(&filename).unwrap();
        file.write_all(&[b'A' + i; 20]).unwrap();
    }

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_output_nested/input.pna",
        "--overwrite",
        test_dir,
    ])
    .unwrap()
    .execute()
    .unwrap();

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_output_nested/input.pna",
        "--output",
        "nested/named.pna",
        "--out-dir",
        "split_output_nested/parts",
        "--overwrite",
        "--max-size",
        "150",
    ])
    .unwrap()
    .execute()
    .unwrap();

    assert!(
        fs::metadata("split_output_nested/parts/nested/named.part1.pna").is_ok(),
        "relative --output should resolve under --out-dir"
    );
    assert!(
        fs::metadata("split_output_nested/parts/named.part1.pna").is_err(),
        "part should not be created directly under --out-dir"
    );

    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_output_nested/input.pna",
        "--output",
        "nested/parent.pna",
        "--out-dir",
        "split_output_nested/new/../parts",
        "--overwrite",
        "--max-size",
        "150",
    ])
    .unwrap()
    .execute()
    .unwrap();

    assert!(
        fs::metadata("split_output_nested/parts/nested/parent.part1.pna").is_ok(),
        "parent components after missing directories should resolve under --out-dir"
    );
}

/// Precondition: A split archive has multiple parts.
/// Action: Run `pna split` on the first part without `--out-dir` or `--output`.
/// Expectation: The command fails and leaves the input part unchanged.
#[test]
fn split_part_file_without_out_dir_fails_and_keeps_original() {
    setup();

    let test_dir = "split_same_file/in/";
    fs::create_dir_all(test_dir).unwrap();
    for i in 0..5 {
        let filename = format!("{test_dir}file{i}.txt");
        let mut file = fs::File::create(&filename).unwrap();
        file.write_all(&[b'A' + i; 20]).unwrap();
    }
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_same_file/test.pna",
        "--overwrite",
        test_dir,
    ])
    .unwrap()
    .execute()
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_same_file/test.pna",
        "--overwrite",
        "--max-size",
        "150",
        "--out-dir",
        "split_same_file/split/",
    ])
    .unwrap()
    .execute()
    .unwrap();

    let part = "split_same_file/split/test.part1.pna";
    let before = fs::read(part).unwrap();
    assert!(!before.is_empty(), "precondition: part file must exist");

    let result = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        part,
        "--overwrite",
        "--max-size",
        "150",
    ])
    .unwrap()
    .execute();

    assert!(
        result.is_err(),
        "splitting a part file in place should fail"
    );
    assert_eq!(
        fs::read(part).unwrap(),
        before,
        "input part file must be left untouched"
    );
}

/// Precondition: A split archive has multiple parts.
/// Action: Run `pna split` on the first part with `--output` naming the base
/// path of that same part.
/// Expectation: The command fails and leaves the input part unchanged.
#[test]
fn split_part_file_with_output_resolving_to_input_fails_and_keeps_original() {
    setup();

    let test_dir = "split_output_same_file/in/";
    fs::create_dir_all(test_dir).unwrap();
    for i in 0..5 {
        let filename = format!("{test_dir}file{i}.txt");
        let mut file = fs::File::create(&filename).unwrap();
        file.write_all(&[b'A' + i; 20]).unwrap();
    }
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "create",
        "-f",
        "split_output_same_file/test.pna",
        "--overwrite",
        test_dir,
    ])
    .unwrap()
    .execute()
    .unwrap();
    cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        "split_output_same_file/test.pna",
        "--overwrite",
        "--max-size",
        "150",
        "--out-dir",
        "split_output_same_file/split/",
    ])
    .unwrap()
    .execute()
    .unwrap();

    let part = "split_output_same_file/split/test.part1.pna";
    let before = fs::read(part).unwrap();
    assert!(!before.is_empty(), "precondition: part file must exist");

    let result = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "split",
        "-f",
        part,
        "--output",
        "split_output_same_file/split/test.pna",
        "--overwrite",
        "--max-size",
        "150",
    ])
    .unwrap()
    .execute();

    assert!(
        result.is_err(),
        "splitting a part file onto its own base path should fail"
    );
    assert_eq!(
        fs::read(part).unwrap(),
        before,
        "input part file must be left untouched"
    );
}
