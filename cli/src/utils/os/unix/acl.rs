use crate::chunk::{Ace, AcePlatform, Acl, Flag, Identifier, OwnerType, Permission};
use std::io;
use std::path::Path;

// FreeBSD exposes lpathconf(2), but the libc crate does not bind it.
#[cfg(target_os = "freebsd")]
unsafe extern "C" {
    fn lpathconf(path: *const libc::c_char, name: libc::c_int) -> libc::c_long;
}

/// FreeBSD selects the ACL model per filesystem, not per OS.
#[cfg(any(test, target_os = "freebsd"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FreeBsdAclKind {
    Posix1e,
    Nfs4,
}

/// Identifies the native ACL model of a path, respecting symlink handling.
///
/// This is separate from `AcePlatform::FreeBSD`: an archive's platform tag
/// cannot tell us which ACL model the destination filesystem accepts.
#[cfg(target_os = "freebsd")]
pub(crate) fn freebsd_acl_kind(path: &Path, follow_links: bool) -> io::Result<FreeBsdAclKind> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))?;
    // SAFETY: c_path is a NUL-terminated pathname valid for the duration of the call.
    let result = unsafe {
        if follow_links {
            libc::pathconf(c_path.as_ptr(), libc::_PC_ACL_NFS4)
        } else {
            lpathconf(c_path.as_ptr(), libc::_PC_ACL_NFS4)
        }
    };
    match result {
        0 => Ok(FreeBsdAclKind::Posix1e),
        1 => Ok(FreeBsdAclKind::Nfs4),
        -1 => Err(io::Error::last_os_error()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected _PC_ACL_NFS4 value",
        )),
    }
}

#[cfg(any(test, target_os = "freebsd"))]
fn restore_legacy_freebsd_other(acl: &Acl, destination: FreeBsdAclKind) -> io::Result<bool> {
    let has_other = acl
        .entries
        .iter()
        .any(|ace| ace.owner_type == OwnerType::Other);
    let has_everyone = acl
        .entries
        .iter()
        .any(|ace| ace.owner_type == OwnerType::Everyone);
    if has_everyone && has_other {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "mixed Other and explicit Everyone in ACL",
        ));
    }
    if acl.platform != AcePlatform::FreeBSD {
        if destination == FreeBsdAclKind::Posix1e && has_everyone {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "NFSv4 Everyone cannot be restored as POSIX.1e Other",
            ));
        }
        if destination == FreeBsdAclKind::Nfs4 && has_other {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "non-FreeBSD Other cannot be restored as NFSv4 Everyone",
            ));
        }
        return Ok(false);
    }

    let posix = acl.entries.iter().any(|ace| {
        ace.owner_type == OwnerType::Mask
            || ace.flags.contains(Flag::DEFAULT)
            || ace
                .permission
                .intersects(Permission::READ | Permission::WRITE)
    });
    let nfs4 = has_everyone
        || acl.entries.iter().any(|ace| {
            !ace.allow
                || !(ace.flags - Flag::DEFAULT).is_empty()
                || !(ace.permission - (Permission::READ | Permission::WRITE | Permission::EXECUTE))
                    .is_empty()
        });
    let reason = match (posix, nfs4, destination) {
        (true, true, _) => "mixed POSIX.1e and NFSv4 evidence in FreeBSD ACL",
        (true, false, FreeBsdAclKind::Nfs4) => "FreeBSD POSIX.1e ACL cannot be restored as NFSv4",
        (false, true, FreeBsdAclKind::Posix1e) => {
            "FreeBSD NFSv4 ACL cannot be restored as POSIX.1e"
        }
        (false, false, FreeBsdAclKind::Nfs4) if has_other => {
            "cannot determine whether FreeBSD Other is a legacy NFSv4 Everyone"
        }
        _ => return Ok(nfs4 && has_other),
    };
    Err(io::Error::new(io::ErrorKind::InvalidInput, reason))
}

#[cfg(target_os = "freebsd")]
fn freebsd_acl_entries(acl: Acl, destination: FreeBsdAclKind) -> io::Result<Vec<exacl::AclEntry>> {
    let restore_everyone = restore_legacy_freebsd_other(&acl, destination)?;
    let acl = crate::chunk::acl_convert_current_platform(acl);
    let mut entries = Vec::with_capacity(acl.entries.len());
    for ace in acl.entries {
        let legacy_other = restore_everyone && ace.owner_type == OwnerType::Other;
        let mut entry: exacl::AclEntry = ace.into();
        if legacy_other {
            entry.kind = exacl::AclEntryKind::Everyone;
        } else if destination == FreeBsdAclKind::Nfs4 && entry.kind == exacl::AclEntryKind::Other {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "non-native Other cannot be restored on FreeBSD NFSv4",
            ));
        }
        entries.push(entry);
    }
    validate_freebsd_acl_entries(&entries, destination)?;
    Ok(entries)
}

#[cfg(target_os = "freebsd")]
fn validate_freebsd_acl_entries(
    entries: &[exacl::AclEntry],
    destination: FreeBsdAclKind,
) -> io::Result<()> {
    for (index, entry) in entries.iter().enumerate() {
        let reason = match destination {
            FreeBsdAclKind::Nfs4 if entry.kind == exacl::AclEntryKind::Mask => {
                "POSIX.1e mask has no NFSv4 equivalent"
            }
            FreeBsdAclKind::Nfs4 if entry.flags.contains(exacl::Flag::DEFAULT) => {
                "POSIX.1e default ACL cannot be represented as NFSv4 inheritance"
            }
            FreeBsdAclKind::Posix1e if !entry.allow => {
                "NFSv4 deny ACE cannot be represented by POSIX.1e"
            }
            FreeBsdAclKind::Posix1e if entry.flags.intersects(exacl::Flag::NFS4_SPECIFIC) => {
                "NFSv4 inheritance flags have no POSIX.1e equivalent"
            }
            FreeBsdAclKind::Posix1e if entry.perms.intersects(exacl::Perm::NFS4_SPECIFIC) => {
                "NFSv4-specific rights have no POSIX.1e equivalent"
            }
            _ => continue,
        };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("FreeBSD {destination:?} ACL cannot represent ACE {index}: {reason}"),
        ));
    }
    Ok(())
}

fn acl_option(follow_links: bool) -> Option<exacl::AclOption> {
    (!follow_links).then_some(exacl::AclOption::SYMLINK_ACL)
}

pub fn set_facl<P: AsRef<Path>>(path: P, acl: Acl, follow_links: bool) -> io::Result<()> {
    let path = path.as_ref();
    #[cfg(target_os = "linux")]
    if !follow_links && path.symlink_metadata()?.file_type().is_symlink() {
        return Ok(());
    }
    #[cfg(target_os = "freebsd")]
    let native_kind = freebsd_acl_kind(path, follow_links)?;
    #[cfg(not(target_os = "freebsd"))]
    let mut acl_entries: Vec<exacl::AclEntry> =
        acl.entries.into_iter().map(Into::into).collect::<Vec<_>>();
    #[cfg(target_os = "freebsd")]
    let mut acl_entries = freebsd_acl_entries(acl, native_kind)?;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = if follow_links {
            std::fs::metadata(path)?
        } else {
            std::fs::symlink_metadata(path)?
        };

        acl_entries = acl_entries
            .into_iter()
            .map(|mut it| {
                if it.kind == exacl::AclEntryKind::User && it.name.is_empty() {
                    it.name = meta.uid().to_string();
                    it
                } else if it.kind == exacl::AclEntryKind::Group && it.name.is_empty() {
                    it.name = meta.gid().to_string();
                    it
                } else {
                    it
                }
            })
            .collect();
    }
    #[cfg(target_os = "linux")]
    let needs_posix_entries = true;
    #[cfg(target_os = "freebsd")]
    let needs_posix_entries = native_kind == FreeBsdAclKind::Posix1e;
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if needs_posix_entries {
        let mut exist_user = false;
        let mut exist_group = false;
        let mut exist_other = false;
        for entry in acl_entries.iter() {
            match entry.kind {
                exacl::AclEntryKind::User if entry.name.is_empty() => exist_user = true,
                exacl::AclEntryKind::Group if entry.name.is_empty() => exist_group = true,
                exacl::AclEntryKind::Other => exist_other = true,
                _ => (),
            }
        }
        if !exist_user || !exist_group || !exist_other {
            let facl = exacl::getfacl(path, acl_option(follow_links))?;
            if !exist_user {
                acl_entries.push(
                    facl.iter()
                        .find(|it| {
                            it.allow
                                && it.flags.is_empty()
                                && it.name.is_empty()
                                && it.kind == exacl::AclEntryKind::User
                        })
                        .expect("failed to find owner ace")
                        .clone(),
                );
            }
            if !exist_group {
                acl_entries.push(
                    facl.iter()
                        .find(|it| {
                            it.allow
                                && it.flags.is_empty()
                                && it.name.is_empty()
                                && it.kind == exacl::AclEntryKind::Group
                        })
                        .expect("failed to find owner group ace")
                        .clone(),
                );
            }
            if !exist_other {
                acl_entries.push(
                    facl.iter()
                        .find(|it| {
                            it.allow
                                && it.flags.is_empty()
                                && it.name.is_empty()
                                && it.kind == exacl::AclEntryKind::Other
                        })
                        .expect("failed to find other ace")
                        .clone(),
                );
            }
        }
    }
    exacl::setfacl(&[path], &acl_entries, acl_option(follow_links))
}

pub fn get_facl<P: AsRef<Path>>(path: P, follow_links: bool) -> io::Result<Acl> {
    let path = path.as_ref();
    #[cfg(target_os = "linux")]
    if !follow_links && path.symlink_metadata()?.file_type().is_symlink() {
        return Ok(Acl {
            platform: AcePlatform::CURRENT,
            entries: vec![],
        });
    }
    #[cfg(target_os = "freebsd")]
    if log::log_enabled!(log::Level::Trace) {
        log::trace!(
            "Native FreeBSD ACL model for {}: {:?}",
            path.display(),
            freebsd_acl_kind(path, follow_links)
        );
    }
    let ace_list = exacl::getfacl(path, acl_option(follow_links))?;
    Ok(Acl {
        platform: AcePlatform::CURRENT,
        entries: ace_list.into_iter().map(Into::into).collect(),
    })
}

#[allow(clippy::from_over_into)]
impl Into<Ace> for exacl::AclEntry {
    fn into(self) -> Ace {
        let mut flags = Flag::empty();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::DEFAULT) {
            flags.insert(Flag::DEFAULT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::FILE_INHERIT) {
            flags.insert(Flag::FILE_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::DIRECTORY_INHERIT) {
            flags.insert(Flag::DIRECTORY_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::ONLY_INHERIT) {
            flags.insert(Flag::ONLY_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::LIMIT_INHERIT) {
            flags.insert(Flag::LIMIT_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.flags.contains(exacl::Flag::INHERITED) {
            flags.insert(Flag::INHERITED);
        }
        let mut permission = Permission::empty();
        if self.perms.contains(exacl::Perm::READ) {
            permission.insert(Permission::READ);
        }
        if self.perms.contains(exacl::Perm::WRITE) {
            permission.insert(Permission::WRITE);
        }
        if self.perms.contains(exacl::Perm::EXECUTE) {
            permission.insert(Permission::EXECUTE);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::DELETE) {
            permission.insert(Permission::DELETE);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::APPEND) {
            permission.insert(Permission::APPEND);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::DELETE_CHILD) {
            permission.insert(Permission::DELETE_CHILD);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::READATTR) {
            permission.insert(Permission::READATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::WRITEATTR) {
            permission.insert(Permission::WRITEATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::READEXTATTR) {
            permission.insert(Permission::READEXTATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::WRITEEXTATTR) {
            permission.insert(Permission::WRITEEXTATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::READSECURITY) {
            permission.insert(Permission::READSECURITY);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::WRITESECURITY) {
            permission.insert(Permission::WRITESECURITY);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::CHOWN) {
            permission.insert(Permission::CHOWN);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if self.perms.contains(exacl::Perm::SYNC) {
            permission.insert(Permission::SYNC);
        }
        #[cfg(target_os = "freebsd")]
        if self.perms.contains(exacl::Perm::READ_DATA) {
            permission.insert(Permission::READ_DATA);
        }
        #[cfg(target_os = "freebsd")]
        if self.perms.contains(exacl::Perm::WRITE_DATA) {
            permission.insert(Permission::WRITE_DATA);
        }

        Ace {
            flags,
            owner_type: match self.kind {
                exacl::AclEntryKind::User if self.name.is_empty() => OwnerType::Owner,
                exacl::AclEntryKind::User => OwnerType::User(Identifier(self.name)),
                exacl::AclEntryKind::Group if self.name.is_empty() => OwnerType::OwnerGroup,
                exacl::AclEntryKind::Group => OwnerType::Group(Identifier(self.name)),
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                exacl::AclEntryKind::Mask => OwnerType::Mask,
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                exacl::AclEntryKind::Other => OwnerType::Other,
                #[cfg(target_os = "freebsd")]
                exacl::AclEntryKind::Everyone => OwnerType::Everyone,
                exacl::AclEntryKind::Unknown => panic!("Unknown acl owner"),
            },
            allow: self.allow,
            permission,
        }
    }
}

#[allow(clippy::from_over_into)]
impl Into<exacl::AclEntry> for Ace {
    fn into(self) -> exacl::AclEntry {
        let slf = self;
        let (kind, name) = match slf.owner_type {
            OwnerType::Owner => (exacl::AclEntryKind::User, String::new()),
            OwnerType::User(u) => (exacl::AclEntryKind::User, u.0),
            OwnerType::OwnerGroup => (exacl::AclEntryKind::Group, String::new()),
            OwnerType::Group(u) => {
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                if u.0 == "everyone" {
                    (exacl::AclEntryKind::Other, String::new())
                } else {
                    (exacl::AclEntryKind::Group, u.0)
                }
                #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
                (exacl::AclEntryKind::Group, u.0)
            }
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            OwnerType::Mask => (exacl::AclEntryKind::Unknown, String::new()),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            OwnerType::Mask => (exacl::AclEntryKind::Mask, String::new()),
            #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
            OwnerType::Other => (exacl::AclEntryKind::Group, "everyone".into()),
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            OwnerType::Other => (exacl::AclEntryKind::Other, String::new()),
            #[cfg(target_os = "freebsd")]
            OwnerType::Everyone => (exacl::AclEntryKind::Everyone, String::new()),
            #[cfg(target_os = "linux")]
            OwnerType::Everyone => (exacl::AclEntryKind::Other, String::new()),
            #[cfg(target_os = "macos")]
            OwnerType::Everyone => (exacl::AclEntryKind::Group, "everyone".into()),
        };
        let mut perms = exacl::Perm::empty();
        if slf.permission.contains(Permission::READ) {
            perms.insert(exacl::Perm::READ);
        }
        if slf.permission.contains(Permission::WRITE) {
            perms.insert(exacl::Perm::WRITE);
        }
        if slf.permission.contains(Permission::EXECUTE) {
            perms.insert(exacl::Perm::EXECUTE);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::DELETE) {
            perms.insert(exacl::Perm::DELETE);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::APPEND) {
            perms.insert(exacl::Perm::APPEND);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::DELETE_CHILD) {
            perms.insert(exacl::Perm::DELETE_CHILD);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::READATTR) {
            perms.insert(exacl::Perm::READATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::WRITEATTR) {
            perms.insert(exacl::Perm::WRITEATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::READEXTATTR) {
            perms.insert(exacl::Perm::READEXTATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::WRITEEXTATTR) {
            perms.insert(exacl::Perm::WRITEEXTATTR);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::READSECURITY) {
            perms.insert(exacl::Perm::READSECURITY);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::WRITESECURITY) {
            perms.insert(exacl::Perm::WRITESECURITY);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::CHOWN) {
            perms.insert(exacl::Perm::CHOWN);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.permission.contains(Permission::SYNC) {
            perms.insert(exacl::Perm::SYNC);
        }
        #[cfg(target_os = "freebsd")]
        if slf.permission.contains(Permission::READ_DATA) {
            perms.insert(exacl::Perm::READ_DATA);
        }
        #[cfg(target_os = "freebsd")]
        if slf.permission.contains(Permission::WRITE_DATA) {
            perms.insert(exacl::Perm::WRITE_DATA);
        }

        let mut flags = exacl::Flag::empty();
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if slf.flags.contains(Flag::DEFAULT) {
            flags.insert(exacl::Flag::DEFAULT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.flags.contains(Flag::FILE_INHERIT) {
            flags.insert(exacl::Flag::FILE_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.flags.contains(Flag::DIRECTORY_INHERIT) {
            flags.insert(exacl::Flag::DIRECTORY_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.flags.contains(Flag::LIMIT_INHERIT) {
            flags.insert(exacl::Flag::LIMIT_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.flags.contains(Flag::ONLY_INHERIT) {
            flags.insert(exacl::Flag::ONLY_INHERIT);
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if slf.flags.contains(Flag::INHERITED) {
            flags.insert(exacl::Flag::INHERITED);
        }
        exacl::AclEntry {
            kind,
            name,
            perms,
            flags,
            allow: slf.allow,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_dialect_before_restoring_legacy_other() {
        use FreeBsdAclKind::{Nfs4, Posix1e};
        let cases = [
            (
                AcePlatform::FreeBSD,
                &[":o::allow:x", ":u::allow:read_data"][..],
                Nfs4,
                Ok(true),
            ),
            (
                AcePlatform::FreeBSD,
                &[":g::allow:write_data", ":o::allow:x"][..],
                Nfs4,
                Ok(true),
            ),
            (
                AcePlatform::FreeBSD,
                &["file_inherit:o::allow:x"][..],
                Nfs4,
                Ok(true),
            ),
            (AcePlatform::FreeBSD, &[":o::deny:x"][..], Nfs4, Ok(true)),
            (
                AcePlatform::FreeBSD,
                &[":o::allow:x"][..],
                Nfs4,
                Err("cannot determine"),
            ),
            (
                AcePlatform::FreeBSD,
                &[":o::allow:x"][..],
                Posix1e,
                Ok(false),
            ),
            (
                AcePlatform::FreeBSD,
                &[":o::allow:r|w|x"][..],
                Posix1e,
                Ok(false),
            ),
            (
                AcePlatform::FreeBSD,
                &[":o::allow:r|w|x"][..],
                Nfs4,
                Err("POSIX.1e ACL"),
            ),
            (
                AcePlatform::FreeBSD,
                &[":m::allow:x", ":o::allow:x"][..],
                Nfs4,
                Err("POSIX.1e ACL"),
            ),
            (
                AcePlatform::FreeBSD,
                &["default:u::allow:x", ":o::allow:x"][..],
                Nfs4,
                Err("POSIX.1e ACL"),
            ),
            (
                AcePlatform::FreeBSD,
                &[":u::allow:r", ":o::allow:read_data"][..],
                Nfs4,
                Err("mixed"),
            ),
            (
                AcePlatform::FreeBSD,
                &["default:u::allow:x", ":o::deny:x"][..],
                Posix1e,
                Err("mixed"),
            ),
            (
                AcePlatform::FreeBSD,
                &[":u::allow:read_data", ":o::allow:x"][..],
                Posix1e,
                Err("NFSv4 ACL"),
            ),
            (
                AcePlatform::General,
                &[":o::allow:x", ":u::allow:read_data"][..],
                Nfs4,
                Err("non-FreeBSD"),
            ),
            (
                AcePlatform::Linux,
                &[":o::allow:x"][..],
                Nfs4,
                Err("non-FreeBSD"),
            ),
        ];
        for (platform, records, destination, expected) in cases {
            let acl = Acl {
                platform,
                entries: records
                    .iter()
                    .map(|record| record.parse().unwrap())
                    .collect(),
            };
            let actual = restore_legacy_freebsd_other(&acl, destination);
            match expected {
                Ok(value) => assert_eq!(actual.unwrap(), value, "{records:?}"),
                Err(message) => {
                    let err = actual.unwrap_err();
                    assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{records:?}");
                    assert!(err.to_string().contains(message), "{records:?}: {err}");
                }
            }
        }
    }

    #[test]
    fn does_not_reinterpret_an_explicit_everyone() {
        let acl = Acl {
            platform: AcePlatform::FreeBSD,
            entries: vec![":e::allow:x".parse().unwrap()],
        };
        assert!(!restore_legacy_freebsd_other(&acl, FreeBsdAclKind::Nfs4).unwrap());
        let err = restore_legacy_freebsd_other(&acl, FreeBsdAclKind::Posix1e).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("NFSv4 ACL"));

        let mixed = Acl {
            platform: AcePlatform::FreeBSD,
            entries: vec![
                ":o::allow:x".parse().unwrap(),
                ":e::allow:x".parse().unwrap(),
            ],
        };
        let err = restore_legacy_freebsd_other(&mixed, FreeBsdAclKind::Nfs4).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(
            err.to_string()
                .contains("mixed Other and explicit Everyone")
        );
    }

    #[cfg(target_os = "freebsd")]
    #[test]
    fn rejects_unrepresentable_native_acl_entries() {
        use FreeBsdAclKind::{Nfs4, Posix1e};
        use exacl::{AclEntry, AclEntryKind, Flag, Perm};

        let owner = AclEntry::allow_user("", Perm::EXECUTE, None);
        let cases = [
            (
                Nfs4,
                AclEntry::allow_mask(Perm::EXECUTE, None),
                "POSIX.1e mask has no NFSv4 equivalent",
            ),
            (
                Nfs4,
                AclEntry::allow_user("", Perm::EXECUTE, Flag::DEFAULT),
                "POSIX.1e default ACL cannot be represented as NFSv4 inheritance",
            ),
            (
                Posix1e,
                AclEntry::deny_user("", Perm::EXECUTE, None),
                "NFSv4 deny ACE cannot be represented by POSIX.1e",
            ),
            (
                Posix1e,
                AclEntry::allow_user("", Perm::EXECUTE, Flag::FILE_INHERIT),
                "NFSv4 inheritance flags have no POSIX.1e equivalent",
            ),
            (
                Posix1e,
                AclEntry {
                    kind: AclEntryKind::Everyone,
                    name: String::new(),
                    perms: Perm::READ_DATA | Perm::WRITE_DATA,
                    flags: Flag::empty(),
                    allow: true,
                },
                "NFSv4-specific rights have no POSIX.1e equivalent",
            ),
        ];
        for (destination, ace, reason) in cases {
            let err = validate_freebsd_acl_entries(&[owner.clone(), ace], destination).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(
                err.to_string(),
                format!("FreeBSD {destination:?} ACL cannot represent ACE 1: {reason}"),
            );
        }
        for destination in [Posix1e, Nfs4] {
            validate_freebsd_acl_entries(std::slice::from_ref(&owner), destination).unwrap();
        }
    }

    #[test]
    fn ace_mutual_convert() {
        let acl_entry = exacl::AclEntry {
            kind: exacl::AclEntryKind::User,
            name: "name".into(),
            perms: exacl::Perm::all(),
            flags: exacl::Flag::all(),
            allow: false,
        };
        assert_eq!(
            acl_entry.clone(),
            <exacl::AclEntry as Into<Ace>>::into(acl_entry).into()
        );
    }
}
