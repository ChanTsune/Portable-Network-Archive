use crate::utils::setup;
use assert_cmd::cargo::cargo_bin_cmd;
use pna::{Archive, ChunkType, FileEntryBuilder, RawChunk};
use predicates::prelude::*;
use std::fs;

fn archive_with_acl(name: &str, ty: ChunkType, bytes: &[u8]) -> Vec<u8> {
    let mut archive = Archive::write_header(Vec::new()).unwrap();
    let mut file = FileEntryBuilder::new(name.into()).unwrap();
    file.add_extra_chunk(RawChunk::from_data(ty, bytes.to_vec()));
    archive.add_entry(file.build().unwrap()).unwrap();
    archive.finalize().unwrap()
}

/// Precondition: An archive has a valid ACL in an unsupported format.
/// Action: Copy the entry as raw chunks, then attempt a typed rewrite.
/// Expectation: Raw copying preserves the archive; the typed rewrite does not replace the destination.
#[test]
fn opaque_acl_is_copied_only_by_raw_paths() {
    setup();
    let dir = "opaque_acl";
    fs::create_dir_all(dir).unwrap();
    let input = format!("{dir}/in.pna");
    let output = format!("{dir}/out.pna");
    let data = archive_with_acl("file", ChunkType::aCLS, &[0x80, 3, 1, 2]);
    fs::write(&input, &data).unwrap();
    cargo_bin_cmd!("pna")
        .args(["concat", "-f", &input, "--output", &output, "--overwrite"])
        .assert()
        .success();
    assert_eq!(fs::read(&output).unwrap(), data);

    fs::write(&output, b"previous output").unwrap();
    cargo_bin_cmd!("pna")
        .args(["sort", "-f", &input, "--output", &output, "--overwrite"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "unsupported aCLS format requires raw copying",
        ));
    assert_eq!(fs::read(input).unwrap(), data);
    assert_eq!(fs::read(output).unwrap(), b"previous output");
}

/// Precondition: An archive contains a public ACL chunk with an opaque format.
/// Action: List private chunks and list ACLs separately.
/// Expectation: The public ACL is shown only by the ACL view.
#[test]
fn public_acl_is_not_listed_as_private() {
    setup();
    let input = "list_public_acl.pna";
    fs::write(
        input,
        archive_with_acl("file", ChunkType::aCLS, &[0x80, 3, 1, 2]),
    )
    .unwrap();

    cargo_bin_cmd!("pna")
        .args(["list", "-f", input, "-l", "--unstable", "--private"])
        .assert()
        .success()
        .stdout(predicate::str::contains("aCLS").not());
    cargo_bin_cmd!("pna")
        .args(["list", "-f", input, "-l", "--unstable", "-e"])
        .assert()
        .success()
        .stdout(predicates::str::contains("aCLS: 80030102"));
}
