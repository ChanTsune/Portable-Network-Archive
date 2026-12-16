//! Compatibility test with before 0.19.1 specification ACLs
#![cfg(feature = "acl")]
use crate::utils::{EmbedExt, TestResources, setup};
use clap::Parser;
use portable_network_archive::cli;

fn extract_legacy_acl(archive: &str, out_dir: &str, _nfs4_error: &str) {
    setup();
    TestResources::extract_in(archive, ".").unwrap();
    let result = cli::Cli::try_parse_from([
        "pna",
        "--quiet",
        "x",
        "-f",
        archive,
        "--overwrite",
        "--out-dir",
        out_dir,
        "--keep-acl",
        "--unstable",
    ])
    .unwrap()
    .execute();
    #[cfg(target_os = "freebsd")]
    if super::restore_acl::native_acl_is_nfs4(std::path::Path::new(".")) {
        let err = result.unwrap_err();
        assert!(format!("{err:#}").contains(_nfs4_error), "{err:#}");
        return;
    }
    result.unwrap();
}

#[test]
fn extract_windows_acl() {
    extract_legacy_acl(
        "0.19.1/windows_acl.pna",
        "0.19.1/windows_acl/out/",
        "non-native Other cannot be restored on FreeBSD NFSv4",
    );
}

#[test]
fn extract_linux_acl() {
    extract_legacy_acl(
        "0.19.1/linux_acl.pna",
        "0.19.1/linux_acl/out/",
        "non-FreeBSD Other cannot be restored as NFSv4 Everyone",
    );
}

#[test]
fn extract_macos_acl() {
    extract_legacy_acl(
        "0.19.1/macos_acl.pna",
        "0.19.1/macos_acl/out/",
        "non-native Other cannot be restored on FreeBSD NFSv4",
    );
}

#[test]
fn extract_freebsd_acl() {
    extract_legacy_acl(
        "0.19.1/freebsd_acl.pna",
        "0.19.1/freebsd_acl/out/",
        "FreeBSD POSIX.1e ACL cannot be restored as NFSv4",
    );
}
