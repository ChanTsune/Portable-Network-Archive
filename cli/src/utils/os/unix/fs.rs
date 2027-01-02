pub(crate) mod owner;
pub(crate) mod xattrs;

use std::{fs, io, os::unix::fs::PermissionsExt, path::Path};

#[inline]
pub(crate) fn chmod(path: &Path, mode: u16) -> io::Result<()> {
    match fs::set_permissions(path, fs::Permissions::from_mode(mode.into())) {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) =>
        {
            // NOTE: broken symlink will never success set permissions
            Ok(())
        }
        result => result,
    }
}

/// A file flag bit and the names that denote it. The first name is the one
/// reported for the flag; the rest are aliases accepted when setting it.
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
type FlagTable = &'static [(u32, &'static [&'static str])];

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn flag_names(flags: u32, table: FlagTable) -> Vec<String> {
    table
        .iter()
        .filter(|(bit, _)| 0 < flags & bit)
        .map(|(_, names)| names[0].to_string())
        .collect()
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "android",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
fn flag_bits(flags: &[String], table: FlagTable) -> u32 {
    flags.iter().fold(0, |bits, flag| {
        bits | table
            .iter()
            .find(|(_, names)| names.contains(&flag.as_str()))
            .map_or(0, |(bit, _)| *bit)
    })
}

#[cfg(target_os = "macos")]
const MACOS_FLAGS: FlagTable = &[
    (libc::UF_NODUMP, &["nodump"]),
    (libc::UF_IMMUTABLE, &["uchg"]),
    (libc::UF_APPEND, &["uappnd"]),
    (libc::UF_OPAQUE, &["opaque"]),
    (libc::UF_HIDDEN, &["hidden"]),
    (libc::SF_ARCHIVED, &["archived"]),
    (libc::SF_IMMUTABLE, &["schg"]),
    (libc::SF_APPEND, &["sappnd"]),
];

#[cfg(target_os = "macos")]
pub(crate) fn get_flags(path: &Path, follow_links: bool) -> io::Result<Vec<String>> {
    use nix::sys::stat::{lstat, stat};

    let stat = if follow_links {
        stat(path)
    } else {
        lstat(path)
    }?;
    Ok(flag_names(stat.st_flags, MACOS_FLAGS))
}

/// Sets file flags on macOS.
///
/// Note: This implementation overwrites all existing flags rather than merging them, which
/// matches libarchive/bsdtar behavior. libarchive directly calls `chflags()` on BSD systems;
/// `chflags()` replaces all flags, while on Linux it uses ioctl to read current flags first
/// and merge them. This cross-platform inconsistency exists in bsdtar itself.
/// See: https://github.com/libarchive/libarchive/blob/master/libarchive/archive_write_disk_posix.c
#[cfg(target_os = "macos")]
pub(crate) fn set_flags(path: &Path, flags: &[String]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let flag_bits = flag_bits(flags, MACOS_FLAGS);
    unsafe extern "C" {
        fn lchflags(path: *const libc::c_char, flags: libc::c_uint) -> libc::c_int;
    }
    if unsafe { lchflags(c_path.as_ptr(), flag_bits) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// macOS copyfile() API for AppleDouble format handling.
/// Reference: https://keith.github.io/xcode-man-pages/copyfile.3.html
#[cfg(target_os = "macos")]
pub(crate) mod copyfile {
    use libc::{
        COPYFILE_ACL, COPYFILE_NOFOLLOW, COPYFILE_NOFOLLOW_DST, COPYFILE_PACK, COPYFILE_UNPACK,
        COPYFILE_XATTR, copyfile_flags_t, copyfile_state_t,
    };
    use std::{
        fs, io,
        path::Path,
        sync::atomic::{AtomicU64, Ordering},
    };

    /// Counter for generating unique temporary file names.
    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn copyfile<P: ?Sized + nix::NixPath, Q: ?Sized + nix::NixPath>(
        from: &P,
        to: &Q,
        state: copyfile_state_t,
        flags: copyfile_flags_t,
    ) -> nix::Result<()> {
        let res = from.with_nix_path(|from| {
            to.with_nix_path(|to| unsafe {
                libc::copyfile(from.as_ptr(), to.as_ptr(), state, flags)
            })
        })??;
        nix::errno::Errno::result(res)?;
        Ok(())
    }

    /// Packs Mac metadata into AppleDouble format.
    /// Returns the AppleDouble data as a byte vector.
    pub fn pack_apple_double(source_path: &Path, follow_links: bool) -> io::Result<Vec<u8>> {
        // Create a temporary file for the AppleDouble output
        let temp_dir = std::env::temp_dir();
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_file = temp_dir.join(format!("pna_appledouble_{}_{counter}", std::process::id()));
        let clean = scopeguard::guard(&temp_file, |path| {
            let _ = fs::remove_file(path);
        });

        let nofollow = if follow_links {
            COPYFILE_NOFOLLOW_DST
        } else {
            COPYFILE_NOFOLLOW
        };
        copyfile(
            source_path,
            &temp_file,
            std::ptr::null_mut(),
            nofollow | COPYFILE_ACL | COPYFILE_XATTR | COPYFILE_PACK,
        )?;

        // Read the AppleDouble data
        let data = fs::read(&temp_file)?;
        drop(clean);
        Ok(data)
    }

    /// Unpacks AppleDouble data and applies metadata to the target file.
    pub fn unpack_apple_double(apple_double_data: &[u8], target_path: &Path) -> io::Result<()> {
        // Write AppleDouble data to a temporary file
        let temp_dir = std::env::temp_dir();
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_file = temp_dir.join(format!("pna_appledouble_{}_{counter}", std::process::id()));
        let clean = scopeguard::guard(&temp_file, |path| {
            let _ = fs::remove_file(path);
        });
        fs::write(&temp_file, apple_double_data)?;

        // Unpack AppleDouble format to target
        copyfile(
            &temp_file,
            target_path,
            std::ptr::null_mut(),
            COPYFILE_NOFOLLOW | COPYFILE_ACL | COPYFILE_XATTR | COPYFILE_UNPACK,
        )?;
        drop(clean);
        Ok(())
    }
}

// Linux file flags (FS_IOC_GETFLAGS/FS_IOC_SETFLAGS)
// Reference: https://man7.org/linux/man-pages/man2/ioctl_iflags.2.html
#[cfg(any(target_os = "linux", target_os = "android"))]
mod linux_flags {
    // Linux ext2/ext3/ext4/btrfs file attribute flags
    pub const FS_COMPR_FL: libc::c_int = 0x00000004; // 'c' - compress file
    pub const FS_IMMUTABLE_FL: libc::c_int = 0x00000010; // 'i' - immutable file
    pub const FS_APPEND_FL: libc::c_int = 0x00000020; // 'a' - append only
    pub const FS_NODUMP_FL: libc::c_int = 0x00000040; // 'd' - no dump
    pub const FS_NOATIME_FL: libc::c_int = 0x00000080; // 'A' - no atime updates
    pub const FS_NOCOW_FL: libc::c_int = 0x00800000; // 'C' - no copy on write (btrfs)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const LINUX_FLAGS: FlagTable = &[
    (linux_flags::FS_NODUMP_FL as u32, &["nodump"]),
    // Linux FS_IMMUTABLE_FL is equivalent to BSD SF_IMMUTABLE (system-level)
    (linux_flags::FS_IMMUTABLE_FL as u32, &["schg", "simmutable"]),
    // Linux FS_APPEND_FL is equivalent to BSD SF_APPEND (system-level)
    (linux_flags::FS_APPEND_FL as u32, &["sappnd", "sappend"]),
    (linux_flags::FS_NOATIME_FL as u32, &["noatime"]),
    (linux_flags::FS_COMPR_FL as u32, &["compr", "compress"]),
    (linux_flags::FS_NOCOW_FL as u32, &["nocow"]),
];

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn get_flags(path: &Path, follow_links: bool) -> io::Result<Vec<String>> {
    use nix::fcntl::{OFlag, open};
    use nix::sys::stat::Mode;
    use std::os::fd::AsRawFd;

    nix::ioctl_read_bad!(fs_ioc_getflags, libc::FS_IOC_GETFLAGS, libc::c_int);

    let mut oflag = OFlag::O_RDONLY;
    oflag.set(OFlag::O_NOFOLLOW, !follow_links);
    let fd = match open(path, oflag, Mode::empty()) {
        Ok(fd) => fd,
        Err(nix::errno::Errno::ELOOP) if !follow_links => {
            // Symlinks don't support file flags on Linux
            return Ok(Vec::new());
        }
        Err(e) => return Err(e.into()),
    };

    let mut flags: libc::c_int = 0;
    match unsafe { fs_ioc_getflags(fd.as_raw_fd(), &mut flags) } {
        Ok(_) => {}
        Err(nix::errno::Errno::ENOTTY | nix::errno::Errno::EOPNOTSUPP) => {
            // Filesystem does not support flags (e.g., tmpfs, nfs)
            return Ok(Vec::new());
        }
        Err(e) => return Err(e.into()),
    }

    // Map Linux flags to libarchive-compatible names
    Ok(flag_names(flags as u32, LINUX_FLAGS))
}

/// Sets file flags on Linux.
///
/// Note: This implementation reads current flags first and merges them with new flags,
/// which matches libarchive/bsdtar behavior on Linux. libarchive uses ioctl to read
/// current flags (`FS_IOC_GETFLAGS`) then computes `newflags = (oldflags & ~clear) | set`
/// before writing. This differs from BSD systems where `chflags()` overwrites all flags.
/// This cross-platform inconsistency exists in bsdtar itself.
/// See: https://github.com/libarchive/libarchive/blob/master/libarchive/archive_write_disk_posix.c
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) fn set_flags(path: &Path, flags: &[String]) -> io::Result<()> {
    use nix::fcntl::{OFlag, open};
    use nix::sys::stat::Mode;
    use std::os::fd::AsRawFd;

    if flags.is_empty() {
        return Ok(());
    }

    nix::ioctl_read_bad!(fs_ioc_getflags, libc::FS_IOC_GETFLAGS, libc::c_int);
    nix::ioctl_write_ptr_bad!(fs_ioc_setflags, libc::FS_IOC_SETFLAGS, libc::c_int);

    let fd = match open(path, OFlag::O_RDONLY | OFlag::O_NOFOLLOW, Mode::empty()) {
        Ok(fd) => fd,
        Err(nix::errno::Errno::ELOOP) => {
            // Symlinks don't support file flags on Linux
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "symlinks do not support file flags",
            ));
        }
        Err(e) => return Err(e.into()),
    };

    // Preserve the flags this call does not set
    let mut current_flags: libc::c_int = 0;
    match unsafe { fs_ioc_getflags(fd.as_raw_fd(), &mut current_flags) } {
        Ok(_) => {}
        Err(nix::errno::Errno::ENOTTY | nix::errno::Errno::EOPNOTSUPP) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "filesystem does not support file flags",
            ));
        }
        Err(e) => return Err(e.into()),
    }

    // Flags not supported on Linux (e.g., uchg, uappnd, opaque, hidden, archived)
    // have no table entry and are ignored.
    let new_flags = current_flags | flag_bits(flags, LINUX_FLAGS) as libc::c_int;

    if new_flags != current_flags {
        unsafe { fs_ioc_setflags(fd.as_raw_fd(), &new_flags) }?;
    }

    Ok(())
}

// BSD file flags (same API as macOS, BSD heritage)
// Reference: https://man.freebsd.org/cgi/man.cgi?query=chflags&sektion=2
#[cfg(any(
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
// The `UF_*`/`SF_*` constants are `c_ulong` except on OpenBSD, where they
// are `c_uint`; `st_flags` is `u32` on all of these systems.
const BSD_FLAGS: FlagTable = &[
    (libc::UF_NODUMP as u32, &["nodump"]),
    (libc::UF_IMMUTABLE as u32, &["uchg", "uimmutable"]),
    (libc::UF_APPEND as u32, &["uappnd", "uappend"]),
    (libc::UF_OPAQUE as u32, &["opaque"]),
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    (libc::UF_NOUNLINK as u32, &["uunlnk"]),
    (libc::SF_ARCHIVED as u32, &["archived"]),
    (libc::SF_IMMUTABLE as u32, &["schg", "simmutable"]),
    (libc::SF_APPEND as u32, &["sappnd", "sappend"]),
    #[cfg(any(target_os = "freebsd", target_os = "dragonfly"))]
    (libc::SF_NOUNLINK as u32, &["sunlnk"]),
];

#[cfg(any(
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
pub(crate) fn get_flags(path: &Path, follow_links: bool) -> io::Result<Vec<String>> {
    use nix::sys::stat::{lstat, stat};

    let stat = if follow_links {
        stat(path)
    } else {
        lstat(path)
    }?;
    Ok(flag_names(stat.st_flags, BSD_FLAGS))
}

/// Sets file flags on BSD systems.
///
/// Note: This implementation overwrites all existing flags rather than merging them, which
/// matches libarchive/bsdtar behavior. libarchive directly calls `chflags()` on BSD systems;
/// `chflags()` replaces all flags, while on Linux it uses ioctl to read current flags first
/// and merge them. This cross-platform inconsistency exists in bsdtar itself.
/// See: https://github.com/libarchive/libarchive/blob/master/libarchive/archive_write_disk_posix.c
///
/// OpenBSD has no `lchflags()`, so it uses `chflagsat()` with
/// `AT_SYMLINK_NOFOLLOW` to avoid following symlinks instead.
#[cfg(any(
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
))]
pub(crate) fn set_flags(path: &Path, flags: &[String]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;

    if flags.is_empty() {
        return Ok(());
    }

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Linux-specific flags (noatime, compr, nocow) have no table entry
    // and are ignored.
    let flag_bits = flag_bits(flags, BSD_FLAGS);

    #[cfg(not(target_os = "openbsd"))]
    let result = unsafe { libc::lchflags(c_path.as_ptr(), flag_bits as _) };
    #[cfg(target_os = "openbsd")]
    let result = unsafe {
        libc::chflagsat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            flag_bits,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

#[cfg(all(
    test,
    any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    )
))]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    const TABLE: FlagTable = MACOS_FLAGS;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const TABLE: FlagTable = LINUX_FLAGS;
    #[cfg(any(
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    const TABLE: FlagTable = BSD_FLAGS;

    #[test]
    fn flag_table_round_trips_reported_names() {
        let all_bits = TABLE.iter().fold(0, |bits, (bit, _)| bits | bit);
        let names = flag_names(all_bits, TABLE);
        let reported: Vec<String> = TABLE
            .iter()
            .map(|(_, names)| names[0].to_string())
            .collect();
        assert_eq!(names, reported);
        assert_eq!(flag_bits(&names, TABLE), all_bits);
    }

    #[test]
    fn flag_table_accepts_aliases() {
        for (bit, names) in TABLE {
            for name in *names {
                assert_eq!(flag_bits(&[name.to_string()], TABLE), *bit, "{name}");
            }
        }
        assert_eq!(flag_bits(&["unknown-flag".to_string()], TABLE), 0);
    }
}
