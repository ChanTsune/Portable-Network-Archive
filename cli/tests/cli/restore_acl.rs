#![cfg(feature = "acl")]
use crate::utils::{EmbedExt, TestResources, setup};
use assert_cmd::cargo::cargo_bin_cmd;
use std::{fs, path::Path};

const WINDOWS_ACL_ENTRY: &str = concat!(
    ":g:everyone:allow:r|w|x|delete|append|delete_child|readattr|writeattr|",
    "readextattr|writeextattr|readsecurity|writesecurity|chown|sync|read_data|write_data"
);
struct RestoreAclCase {
    archive: &'static str,
    entry: &'static str,
    platform: &'static str,
    acl_entry: &'static str,
}

/// `""` on platforms with no ACL implementation to restore through (OpenBSD,
/// Solaris, …). The archive still carries its ACL metadata there, so only the
/// archive-side assertions apply.
const fn current_platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "freebsd") {
        "freebsd"
    } else {
        ""
    }
}

fn expected_acl_dump(case: &RestoreAclCase) -> String {
    format!(
        "# file: {}\n# owner: \n# group: \n# platform: {}\n{}\n\n",
        case.entry, case.platform, case.acl_entry
    )
}

fn assert_archive_acl(case: &RestoreAclCase) {
    cargo_bin_cmd!("pna")
        .args([
            "--quiet",
            "experimental",
            "acl",
            "get",
            "-f",
            case.archive,
            case.entry,
        ])
        .assert()
        .success()
        .stdout(expected_acl_dump(case));
}

fn extract_archive(
    case: &RestoreAclCase,
    out_dir: &str,
    keep_acl: bool,
) -> assert_cmd::assert::Assert {
    let mut args = vec![
        "--quiet",
        "x",
        "-f",
        case.archive,
        "--overwrite",
        "--out-dir",
        out_dir,
    ];
    if keep_acl {
        args.extend(["--keep-acl", "--unstable"]);
    }
    cargo_bin_cmd!("pna").args(args).assert()
}

fn assert_extracted_payload_matches_baseline(baseline_path: &Path, keep_acl_path: &Path) {
    let baseline = fs::read(baseline_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", baseline_path.display()));
    let keep_acl = fs::read(keep_acl_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", keep_acl_path.display()));
    assert_eq!(
        keep_acl, baseline,
        "--keep-acl extraction should preserve file bytes from normal extraction"
    );
}

#[cfg(target_os = "freebsd")]
pub(super) fn native_acl_is_nfs4(path: &Path) -> bool {
    exacl::getfacl(path, None)
        .unwrap()
        .iter()
        .any(|entry| entry.kind == exacl::AclEntryKind::Everyone)
}

fn assert_current_platform_acl_roundtrip(case: &RestoreAclCase, out_dir: &Path) {
    let current_platform = current_platform();

    let roundtrip_archive = out_dir.parent().unwrap().join("roundtrip.pna");
    cargo_bin_cmd!("pna")
        .current_dir(out_dir)
        .args([
            "--quiet",
            "c",
            "-f",
            "../roundtrip.pna",
            "--overwrite",
            case.entry,
            "--keep-acl",
            "--unstable",
        ])
        .assert()
        .success();

    let mut archive =
        pna::Archive::read_header(fs::File::open(roundtrip_archive).unwrap()).unwrap();
    let mut entries = archive.entries().skip_solid();
    let entry = entries.next().unwrap().unwrap();
    assert!(entries.next().is_none());
    assert_eq!(entry.name().as_str(), case.entry);
    let acl = entry.acl_chunk().unwrap().unwrap();
    let payload = acl.payload();
    match current_platform {
        "linux" | "freebsd" => {
            assert_eq!(acl.format_id(), pna::acl::POSIX1E);
            assert_eq!(payload, &[0, 0, 0, 3, 0, 7, 2, 6, 5, 4, 0, 0, 0, 0]);
        }
        "macos" => {
            assert_eq!(acl.format_id(), pna::acl::DARWIN);
            let (entries, tail) = payload[8..].as_chunks::<28>();
            assert!(tail.is_empty());
            assert_eq!(
                &payload[..8],
                if case.platform.is_empty() {
                    &[0, 0, 0, 3, 0, 0, 0, 0]
                } else {
                    &[0, 0, 0, 1, 0, 0, 0, 0]
                }
            );
            let permissions = entries
                .iter()
                .map(|ace| {
                    (
                        u32::from_be_bytes(ace[16..20].try_into().unwrap()),
                        u32::from_be_bytes(ace[20..24].try_into().unwrap()),
                    )
                })
                .collect::<Vec<_>>();
            if case.platform.is_empty() {
                assert_eq!(permissions, [(1, 0x1fbe), (1, 0x1fb6), (1, 0x0a82)]);
            } else {
                assert_eq!(permissions, [(1, 0x3e)]);
            }
            assert_eq!(
                &entries.last().unwrap()[..16],
                &[
                    0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0, 0,
                    0, 12,
                ]
            );
        }
        "windows" => {
            assert_eq!(acl.format_id(), pna::acl::WINDOWS_NT);
            assert_eq!(&payload[4..16], &[0; 12]);
            let offset = u32::from_le_bytes(payload[16..20].try_into().unwrap()) as usize;
            let dacl = &payload[offset..];
            let mut ace = &dacl[8..];
            let mut masks = Vec::new();
            let mut sids = Vec::new();
            for _ in 0..u16::from_le_bytes(dacl[4..6].try_into().unwrap()) {
                assert_eq!(ace[0], 0);
                let size = u16::from_le_bytes(ace[2..4].try_into().unwrap()) as usize;
                masks.push(u32::from_le_bytes(ace[4..8].try_into().unwrap()));
                sids.push(&ace[8..size]);
                ace = &ace[size..];
            }
            if case.platform.is_empty() {
                assert_eq!(masks, [0x1701bf, 0x17019f, 0x120089]);
                assert!(sids.last().unwrap().ends_with(&501u32.to_le_bytes()));
            } else {
                assert_eq!(masks, [0x1f01ff]);
                assert_eq!(sids, [&[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0][..]]);
            }
        }
        _ => unreachable!("unsupported current platform {current_platform}"),
    }
}

fn assert_restore_acl(case: RestoreAclCase, _nfs4_error: &str) {
    setup();
    TestResources::extract_in(case.archive, ".").unwrap();
    assert_archive_acl(&case);

    let archive_stem = case.archive.trim_end_matches(".pna");
    let baseline_dir = format!("{archive_stem}/baseline");
    let keep_acl_dir = format!("{archive_stem}/keep-acl");
    extract_archive(&case, &baseline_dir, false).success();
    let baseline_path = Path::new(&baseline_dir).join(case.entry);
    let result = extract_archive(&case, &keep_acl_dir, true);
    #[cfg(target_os = "freebsd")]
    if native_acl_is_nfs4(&baseline_path) {
        result
            .failure()
            .stderr(predicates::str::contains(_nfs4_error));
        return;
    }
    result.success();

    let keep_acl_path = Path::new(&keep_acl_dir).join(case.entry);
    assert_extracted_payload_matches_baseline(&baseline_path, &keep_acl_path);

    let platform = current_platform();
    if !platform.is_empty() && (case.platform.is_empty() || case.platform == platform) {
        assert_current_platform_acl_roundtrip(&case, Path::new(&keep_acl_dir));
    }
}

/// Precondition: A Windows ACL fixture archive is available.
/// Action: Inspect its ACL dump, extract it with `--keep-acl`, and verify the payload fixture.
/// Expectation: The ACL stays readable and is restored only where it can be represented.
#[test]
fn extract_windows_acl() {
    assert_restore_acl(
        RestoreAclCase {
            archive: "windows_acl.pna",
            entry: "windows_acl.txt",
            platform: "windows",
            acl_entry: WINDOWS_ACL_ENTRY,
        },
        "non-native Other cannot be restored on FreeBSD NFSv4",
    );
}

/// Precondition: A Linux ACL fixture archive is available.
/// Action: Inspect its ACL dump, extract it with `--keep-acl`, and round-trip ACLs on Linux.
/// Expectation: The ACL stays readable and POSIX Other is never treated as NFSv4 Everyone.
#[test]
fn extract_linux_acl() {
    assert_restore_acl(
        RestoreAclCase {
            archive: "linux_acl.pna",
            entry: "linux_acl.txt",
            platform: "linux",
            acl_entry: ":u::allow:r|w|x\n:g::allow:r|w\n:o::allow:r",
        },
        "non-FreeBSD Other cannot be restored as NFSv4 Everyone",
    );
}

/// Precondition: A macOS ACL fixture archive is available.
/// Action: Inspect its ACL dump, extract it with `--keep-acl`, and round-trip ACLs on macOS.
/// Expectation: The ACL stays readable and is restored only where it can be represented.
#[test]
fn extract_macos_acl() {
    assert_restore_acl(
        RestoreAclCase {
            archive: "macos_acl.pna",
            entry: "macos_acl.txt",
            platform: "macos",
            acl_entry: ":g:everyone:allow:r|w|x|delete|append",
        },
        "non-native Other cannot be restored on FreeBSD NFSv4",
    );
}

/// Precondition: A FreeBSD ACL fixture archive is available.
/// Action: Inspect its ACL dump, extract it with `--keep-acl`, and round-trip ACLs on FreeBSD.
/// Expectation: The ACL stays readable and POSIX Other is never treated as NFSv4 Everyone.
#[test]
fn extract_freebsd_acl() {
    assert_restore_acl(
        RestoreAclCase {
            archive: "freebsd_acl.pna",
            entry: "freebsd_acl.txt",
            platform: "freebsd",
            acl_entry: ":u::allow:r|w|x\n:g::allow:r|w\n:o::allow:r",
        },
        "FreeBSD POSIX.1e ACL cannot be restored as NFSv4",
    );
}

/// Precondition: A generic ACL fixture archive without a platform tag is available.
/// Action: Inspect its ACL dump, extract it with `--keep-acl`, and round-trip ACLs on ACL-capable platforms.
/// Expectation: The ACL stays readable and its Other principal is not guessed on NFSv4.
#[test]
fn extract_generic_acl() {
    assert_restore_acl(
        RestoreAclCase {
            archive: "generic_acl.pna",
            entry: "generic_acl.txt",
            platform: "",
            acl_entry: ":u::allow:r|w|x\n:g::allow:r|w\n:o::allow:r",
        },
        "non-FreeBSD Other cannot be restored as NFSv4 Everyone",
    );
}
