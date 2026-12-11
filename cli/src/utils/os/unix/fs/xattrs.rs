use pna::ExtendedAttribute;
use std::ffi::OsString;
use std::io;
use std::path::Path;

/// Matches libarchive's ACL xattr filtering in `archive_read_disk_entry_from_file.c`
/// and `archive_write_disk_posix.c`.
fn is_acl_xattr(name: &str) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        matches!(
            name,
            "system.posix_acl_access"
                | "system.posix_acl_default"
                | "trusted.SGI_ACL_DEFAULT"
                | "trusted.SGI_ACL_FILE"
        ) || name.starts_with("xfsroot.")
    }
    #[cfg(target_os = "freebsd")]
    {
        matches!(
            name,
            "system.nfs4.acl" | "system.posix1e.acl_access" | "system.posix1e.acl_default"
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "freebsd")))]
    {
        let _ = name;
        false
    }
}

pub(crate) fn get_xattrs<P: AsRef<Path>>(
    path: P,
    follow_links: bool,
) -> io::Result<Vec<ExtendedAttribute>> {
    fn inner<'a>(
        path: &'a Path,
        list: impl FnOnce(&'a Path) -> io::Result<xattr::XAttrs>,
        mut get: impl FnMut(&'a Path, OsString) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<Vec<ExtendedAttribute>> {
        let raw_xattrs = list(path)?;
        let mut xattrs = Vec::new();
        for name in raw_xattrs {
            let name_str = name.to_string_lossy().into_owned();
            if is_acl_xattr(&name_str) {
                continue;
            }
            let value = get(path, name)?.unwrap_or_default();
            xattrs.push(ExtendedAttribute::new(
                pna::XattrName::try_from(name_str)
                    .expect("OS xattr name ABI bounds names to <= 255 bytes"),
                pna::XattrValue::try_from(value)
                    .expect("OS xattr value ABI bounds values to << u32::MAX bytes"),
            ))
        }
        Ok(xattrs)
    }
    if xattr::SUPPORTED_PLATFORM {
        let path = path.as_ref();
        if follow_links {
            inner(path, xattr::list_deref, xattr::get_deref)
        } else {
            inner(path, xattr::list, xattr::get)
        }
    } else {
        log::warn!("Currently extended attribute is not supported on this platform.");
        Ok(Vec::new())
    }
}

pub(crate) fn set_xattrs<P: AsRef<Path>>(path: P, xattrs: &[ExtendedAttribute]) -> io::Result<()> {
    fn inner(path: &Path, xattrs: &[ExtendedAttribute]) -> io::Result<()> {
        for x in xattrs {
            if is_acl_xattr(x.name()) {
                continue;
            }
            if x.flags() != 0 {
                log::warn!(
                    "Cannot restore extended attribute flags for '{}' on '{}'",
                    x.name(),
                    path.display()
                );
            }
            xattr::set(path, x.name(), x.value())?;
        }
        Ok(())
    }
    if xattr::SUPPORTED_PLATFORM {
        inner(path.as_ref(), xattrs)
    } else {
        log::warn!("Currently extended attribute is not supported on this platform.");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regular_xattrs_are_not_filtered() {
        assert!(!is_acl_xattr("user.myattr"));
        assert!(!is_acl_xattr("security.selinux"));
        assert!(!is_acl_xattr("trusted.something"));
        assert!(!is_acl_xattr("system.other"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_acl_xattrs_are_filtered() {
        assert!(is_acl_xattr("system.posix_acl_access"));
        assert!(is_acl_xattr("system.posix_acl_default"));
        assert!(is_acl_xattr("trusted.SGI_ACL_DEFAULT"));
        assert!(is_acl_xattr("trusted.SGI_ACL_FILE"));
        assert!(is_acl_xattr("xfsroot.acl"));
        assert!(is_acl_xattr("xfsroot.anything"));
    }

    #[cfg(target_os = "freebsd")]
    #[test]
    fn freebsd_acl_xattrs_are_filtered() {
        assert!(is_acl_xattr("system.nfs4.acl"));
        assert!(is_acl_xattr("system.posix1e.acl_access"));
        assert!(is_acl_xattr("system.posix1e.acl_default"));
    }
}
