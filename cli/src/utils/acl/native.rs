use pna::AclChunk;
use std::{io, path::Path};

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(all(feature = "acl", target_os = "freebsd"))]
mod freebsd;
#[cfg(all(feature = "acl", target_os = "linux"))]
mod linux;
#[cfg(all(feature = "acl", windows))]
mod windows;

#[cfg(target_os = "macos")]
pub(crate) use darwin::capture;
#[cfg(all(feature = "acl", target_os = "freebsd"))]
pub(crate) use freebsd::capture;
#[cfg(all(feature = "acl", target_os = "linux"))]
pub(crate) use linux::capture;
#[cfg(all(feature = "acl", windows))]
pub(crate) use windows::capture;

pub(crate) fn supports(acl: &AclChunk) -> bool {
    use pna::acl::*;
    acl.is_supported()
        && match acl.format_id() {
            POSIX1E => cfg!(all(
                feature = "acl",
                any(target_os = "linux", target_os = "freebsd")
            )),
            NFS4 => cfg!(all(feature = "acl", target_os = "freebsd")),
            DARWIN => cfg!(target_os = "macos"),
            WINDOWS_NT => cfg!(all(feature = "acl", windows)),
            _ => false,
        }
}

pub(crate) fn restore(path: &Path, follow_links: bool, acl: &AclChunk) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    return darwin::restore(path, follow_links, acl);
    #[cfg(all(feature = "acl", target_os = "freebsd"))]
    return freebsd::restore(path, follow_links, acl);
    #[cfg(all(feature = "acl", target_os = "linux"))]
    return linux::restore(path, follow_links, acl);
    #[cfg(all(feature = "acl", windows))]
    return windows::restore(path, follow_links, acl);
    #[cfg(not(any(
        target_os = "macos",
        all(
            feature = "acl",
            any(target_os = "linux", target_os = "freebsd", windows)
        )
    )))]
    {
        let _ = (path, follow_links, acl);
        Err(unsupported("ACLs are unsupported on this platform"))
    }
}

#[cfg(not(any(target_os = "macos", all(feature = "acl", windows))))]
fn unsupported(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, reason)
}
