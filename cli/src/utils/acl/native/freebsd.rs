use std::{
    ffi::{CString, c_char, c_int, c_void},
    io,
    os::unix::ffi::OsStrExt,
    path::Path,
};

use super::unsupported;
use crate::utils::os::unix::acl::{FreeBsdAclKind, freebsd_acl_kind};
use pna::{
    AclChunk,
    acl::{
        NFS4, NfsAce, NfsPrincipal, POSIX1E, PosixAce, PosixAcl, PosixTag, decode_nfs_acl,
        encode_nfs_acl,
    },
};

const TYPE_NFS4: c_int = 4;
const POSIX_PERMISSIONS: [(u32, u32); 3] = [(1, 1), (2, 2), (4, 4)];
const TYPE_ACCESS: c_int = 2;
const TYPE_DEFAULT: c_int = 3;
const FIRST: c_int = 0;
const NEXT: c_int = 1;
const OWNER: u32 = 1;
const USER: u32 = 2;
const GROUP_OWNER: u32 = 4;
const GROUP: u32 = 8;
const EVERYONE: u32 = 64;
const FLAGS: [(u32, u32); 7] = [
    (1, 1),
    (2, 2),
    (4, 4),
    (8, 8),
    (16, 16),
    (32, 32),
    (128, 128),
];
const PERMISSIONS: [(u32, u32); 14] = [
    (0x8, 0x1),
    (0x10, 0x2),
    (0x20, 0x4),
    (0x40, 0x8),
    (0x80, 0x10),
    (0x1, 0x20),
    (0x100, 0x40),
    (0x200, 0x80),
    (0x400, 0x100),
    (0x800, 0x10000),
    (0x1000, 0x20000),
    (0x2000, 0x40000),
    (0x4000, 0x80000),
    (0x8000, 0x100000),
];

unsafe extern "C" {
    fn acl_get_file(path: *const c_char, kind: c_int) -> *mut c_void;
    fn acl_get_link_np(path: *const c_char, kind: c_int) -> *mut c_void;
    fn acl_set_file(path: *const c_char, kind: c_int, acl: *mut c_void) -> c_int;
    fn acl_set_link_np(path: *const c_char, kind: c_int, acl: *mut c_void) -> c_int;
    fn acl_get_entry(acl: *mut c_void, id: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_get_tag_type(entry: *mut c_void, tag: *mut u32) -> c_int;
    fn acl_get_entry_type_np(entry: *mut c_void, kind: *mut u16) -> c_int;
    fn acl_get_qualifier(entry: *mut c_void) -> *mut c_void;
    fn acl_get_permset(entry: *mut c_void, set: *mut *mut c_void) -> c_int;
    fn acl_get_flagset_np(entry: *mut c_void, set: *mut *mut c_void) -> c_int;
    fn acl_get_perm_np(set: *mut c_void, permission: u32) -> c_int;
    fn acl_get_flag_np(set: *mut c_void, flag: u16) -> c_int;
    fn acl_init(count: c_int) -> *mut c_void;
    fn acl_create_entry(acl: *mut *mut c_void, entry: *mut *mut c_void) -> c_int;
    fn acl_set_tag_type(entry: *mut c_void, tag: u32) -> c_int;
    fn acl_set_qualifier(entry: *mut c_void, qualifier: *const c_void) -> c_int;
    fn acl_set_entry_type_np(entry: *mut c_void, kind: u16) -> c_int;
    fn acl_add_perm(set: *mut c_void, permission: u32) -> c_int;
    fn acl_add_flag_np(set: *mut c_void, flag: u16) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
}

struct OwnedAcl(*mut c_void);
impl Drop for OwnedAcl {
    fn drop(&mut self) {
        // SAFETY: all ACL and qualifier pointers come from FreeBSD's ACL APIs.
        unsafe { acl_free(self.0) };
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
fn checked(code: c_int) -> io::Result<()> {
    if code == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn path_c(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| invalid("NUL in FreeBSD path"))
}
fn get_bits(set: *mut c_void, kinds: &[(u32, u32)], flag: bool) -> io::Result<u32> {
    let mut result = 0;
    for &(native, wire) in kinds {
        // SAFETY: set is a live ACL permission or flag set.
        let found = unsafe {
            if flag {
                acl_get_flag_np(set, native as u16)
            } else {
                acl_get_perm_np(set, native)
            }
        };
        if found == -1 {
            return Err(io::Error::last_os_error());
        }
        if found == 1 {
            result |= wire;
        }
    }
    Ok(result)
}

fn add_bits(set: *mut c_void, bits: u32, map: &[(u32, u32)], flag: bool) -> io::Result<()> {
    let known = map.iter().fold(0, |a, (_, wire)| a | wire);
    if bits & !known != 0 {
        return Err(unsupported("unmapped NFSv4 permission or flag"));
    }
    for &(native, wire) in map {
        if bits & wire != 0 {
            // SAFETY: the ACL permission/flag set is live.
            let result = unsafe {
                if flag {
                    acl_add_flag_np(set, native as u16)
                } else {
                    acl_add_perm(set, native)
                }
            };
            checked(result)?;
        }
    }
    Ok(())
}

impl OwnedAcl {
    fn read(path: &CString, follow: bool, kind: c_int) -> io::Result<Self> {
        // SAFETY: path is a valid NUL-terminated string.
        let ptr = unsafe {
            if follow {
                acl_get_file(path.as_ptr(), kind)
            } else {
                acl_get_link_np(path.as_ptr(), kind)
            }
        };
        if ptr.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(ptr))
        }
    }

    fn new(count: usize) -> io::Result<Self> {
        let count = c_int::try_from(count).map_err(|_| unsupported("too many FreeBSD ACEs"))?;
        // SAFETY: acl_init returns an owned allocation or null.
        let ptr = unsafe { acl_init(count) };
        if ptr.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(ptr))
        }
    }

    fn visit(&self, mut f: impl FnMut(*mut c_void) -> io::Result<()>) -> io::Result<()> {
        let mut direction = FIRST;
        loop {
            let mut entry = std::ptr::null_mut();
            // SAFETY: self owns the ACL; the entry is borrowed during each callback.
            match unsafe { acl_get_entry(self.0, direction, &mut entry) } {
                0 => return Ok(()),
                1 => f(entry)?,
                _ => return Err(io::Error::last_os_error()),
            }
            direction = NEXT;
        }
    }

    fn add(&mut self, tag: u32, id: Option<u64>) -> io::Result<*mut c_void> {
        let mut entry = std::ptr::null_mut();
        // SAFETY: acl_create_entry initializes entry and may replace the owned native ACL.
        unsafe {
            checked(acl_create_entry(&mut self.0, &mut entry))?;
            checked(acl_set_tag_type(entry, tag))?;
            if let Some(id) = id {
                let id = u32::try_from(id)
                    .ok()
                    .filter(|v| *v != u32::MAX)
                    .ok_or_else(|| unsupported("ACL ID outside the FreeBSD range"))?;
                checked(acl_set_qualifier(entry, (&raw const id).cast()))?;
            }
        }
        Ok(entry)
    }

    fn set(&self, path: &CString, follow: bool, kind: c_int) -> io::Result<()> {
        // SAFETY: path and ACL stay live for the duration of the call.
        checked(unsafe {
            if follow {
                acl_set_file(path.as_ptr(), kind, self.0)
            } else {
                acl_set_link_np(path.as_ptr(), kind, self.0)
            }
        })
    }
}

fn qualifier(entry: *mut c_void) -> io::Result<u64> {
    // SAFETY: caller provides an entry whose tag represents a named user or group.
    let ptr = unsafe { acl_get_qualifier(entry) };
    if ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let owned = OwnedAcl(ptr);
    // SAFETY: FreeBSD uid_t and gid_t are u32; the native qualifier is suitably aligned.
    Ok(u64::from(unsafe { *owned.0.cast::<u32>() }))
}

fn tag_and_perms(entry: *mut c_void) -> io::Result<(u32, *mut c_void)> {
    let mut tag = 0;
    let mut perms = std::ptr::null_mut();
    // SAFETY: entry comes from a live native ACL.
    unsafe {
        checked(acl_get_tag_type(entry, &mut tag))?;
        checked(acl_get_permset(entry, &mut perms))?;
    }
    Ok((tag, perms))
}

fn read_posix(acl: &OwnedAcl) -> io::Result<Vec<PosixAce>> {
    let mut out = Vec::new();
    acl.visit(|entry| {
        let (tag, permset) = tag_and_perms(entry)?;
        if !(1..=32).contains(&tag) || !tag.is_power_of_two() {
            return Err(unsupported("unknown FreeBSD POSIX ACL tag"));
        }
        let tag = PosixTag::try_from(tag.trailing_zeros() as u8)?;
        let qualifier = matches!(tag, PosixTag::User | PosixTag::Group)
            .then(|| qualifier(entry))
            .transpose()?;
        out.push(PosixAce {
            tag,
            permissions: get_bits(permset, &POSIX_PERMISSIONS, false)? as u8,
            qualifier,
            name: Vec::new(),
        });
        Ok(())
    })?;
    Ok(out)
}

fn read_nfs(acl: &OwnedAcl) -> io::Result<Vec<NfsAce>> {
    let mut out = Vec::new();
    acl.visit(|entry| {
        let (tag, perms) = tag_and_perms(entry)?;
        let mut kind = 0;
        let mut flagset = std::ptr::null_mut();
        // SAFETY: entry comes from a live native NFSv4 ACL.
        unsafe {
            checked(acl_get_entry_type_np(entry, &mut kind))?;
            checked(acl_get_flagset_np(entry, &mut flagset))?;
        }
        let kind = match kind {
            0x100 => 0,
            0x200 => 1,
            0x400 => 2,
            0x800 => 3,
            _ => return Err(unsupported("unknown native NFSv4 ACE type")),
        };
        let principal = match tag {
            OWNER => NfsPrincipal::Special("OWNER@".into()),
            GROUP_OWNER => NfsPrincipal::Special("GROUP@".into()),
            EVERYONE => NfsPrincipal::Special("EVERYONE@".into()),
            USER | GROUP => NfsPrincipal::Principal {
                id: Some(qualifier(entry)?),
                name: String::new(),
            },
            _ => return Err(unsupported("unknown native NFSv4 principal")),
        };
        let flags = get_bits(flagset, &FLAGS, true)? | if tag == GROUP { 0x40 } else { 0 };
        out.push(NfsAce {
            kind,
            flags,
            access_mask: get_bits(perms, &PERMISSIONS, false)?,
            principal,
        });
        Ok(())
    })?;
    Ok(out)
}

pub(crate) fn capture(path: &Path, follow: bool) -> io::Result<Option<AclChunk>> {
    let kind = freebsd_acl_kind(path, follow)?;
    let meta = if follow {
        path.metadata()?
    } else {
        path.symlink_metadata()?
    };
    let path = path_c(path)?;
    let (format, payload) = match kind {
        FreeBsdAclKind::Posix1e => {
            let access = read_posix(&OwnedAcl::read(&path, follow, TYPE_ACCESS)?)?;
            let default = if meta.is_dir() {
                read_posix(&OwnedAcl::read(&path, follow, TYPE_DEFAULT)?)?
            } else {
                Vec::new()
            };
            (POSIX1E, PosixAcl { access, default }.encode()?)
        }
        FreeBsdAclKind::Nfs4 => (
            NFS4,
            encode_nfs_acl(&read_nfs(&OwnedAcl::read(&path, follow, TYPE_NFS4)?)?)?,
        ),
    };
    AclChunk::new(format, payload).map(Some)
}

fn native_posix(mut entries: Vec<PosixAce>) -> io::Result<Option<OwnedAcl>> {
    if entries.is_empty() {
        return Ok(None);
    }
    entries.sort_unstable_by_key(|ace| (ace.tag as u8, ace.qualifier));
    let mut acl = OwnedAcl::new(entries.len())?;
    for ace in entries {
        let entry = acl.add(1 << (ace.tag as u8), ace.qualifier)?;
        let mut perms = std::ptr::null_mut();
        // SAFETY: the returned permission set is borrowed from the owned native entry.
        unsafe { checked(acl_get_permset(entry, &mut perms))? };
        add_bits(perms, ace.permissions.into(), &POSIX_PERMISSIONS, false)?;
    }
    Ok(Some(acl))
}

fn native_nfs(entries: Vec<NfsAce>) -> io::Result<OwnedAcl> {
    let mut acl = OwnedAcl::new(entries.len())?;
    for ace in entries {
        let kind = match ace.kind {
            0 => 0x100,
            1 => 0x200,
            2 => 0x400,
            3 => 0x800,
            _ => return Err(unsupported("unknown NFSv4 ACE type")),
        };
        let (tag, id) = match ace.principal {
            NfsPrincipal::Special(s) => (
                match s.as_str() {
                    "OWNER@" => OWNER,
                    "GROUP@" => GROUP_OWNER,
                    "EVERYONE@" => EVERYONE,
                    _ => return Err(unsupported("non-FreeBSD NFSv4 special principal")),
                },
                None,
            ),
            NfsPrincipal::Principal { id, name } => {
                let is_group = ace.flags & 0x40 != 0;
                let id = if let Some(id) = id {
                    id
                } else if is_group {
                    nix::unistd::Group::from_name(&name)?
                        .map(|group| u64::from(group.gid.as_raw()))
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "NFSv4 group is not known on this system",
                            )
                        })?
                } else {
                    nix::unistd::User::from_name(&name)?
                        .map(|user| u64::from(user.uid.as_raw()))
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "NFSv4 user is not known on this system",
                            )
                        })?
                };
                (if is_group { GROUP } else { USER }, Some(id))
            }
        };
        let entry = acl.add(tag, id)?;
        let mut perms = std::ptr::null_mut();
        let mut flags = std::ptr::null_mut();
        // SAFETY: entry and both sets are live references into the owned ACL.
        unsafe {
            checked(acl_set_entry_type_np(entry, kind))?;
            checked(acl_get_permset(entry, &mut perms))?;
            checked(acl_get_flagset_np(entry, &mut flags))?;
        }
        add_bits(perms, ace.access_mask, &PERMISSIONS, false)?;
        add_bits(flags, ace.flags & !0x40, &FLAGS, true)?;
    }
    Ok(acl)
}

pub(crate) fn restore(path: &Path, follow: bool, acl: &AclChunk) -> io::Result<()> {
    match (freebsd_acl_kind(path, follow)?, acl.format_id()) {
        (FreeBsdAclKind::Posix1e, POSIX1E) => {
            let acl = PosixAcl::decode(acl.payload())?;
            if !acl.default.is_empty() {
                let meta = if follow {
                    path.metadata()?
                } else {
                    path.symlink_metadata()?
                };
                if !meta.is_dir() {
                    return Err(unsupported("default POSIX ACL requires a directory"));
                }
            }
            let default = native_posix(acl.default)?;
            let access = native_posix(acl.access)?;
            let path = path_c(path)?;
            if let Some(default) = default {
                default.set(&path, follow, TYPE_DEFAULT)?;
            }
            if let Some(access) = access {
                access.set(&path, follow, TYPE_ACCESS)?;
            }
            Ok(())
        }
        (FreeBsdAclKind::Nfs4, NFS4) => {
            native_nfs(decode_nfs_acl(acl.payload())?)?.set(&path_c(path)?, follow, TYPE_NFS4)
        }
        _ => Err(unsupported(
            "archive ACL model does not match the FreeBSD filesystem",
        )),
    }
}
