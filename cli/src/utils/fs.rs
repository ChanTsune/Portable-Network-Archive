mod file_id;
mod nodump;
mod owner;

#[cfg(windows)]
use crate::utils::os::windows;
pub(crate) use file_id::{HardlinkResolver, is_same_file};
pub(crate) use nodump::is_nodump;
pub(crate) use owner::*;
pub(crate) use pna::fs::*;
use std::{
    fs,
    io::{self, BufRead},
    path::Path,
};

/// Returns the current process umask.
///
/// On Unix, reads the umask via the `umask(0); umask(mode)` pattern.
/// On non-Unix platforms, returns a default of 0o022.
///
/// # Restricted Usage
///
/// This function should **only** be called from [`GlobalContext::new()`](crate::cli::GlobalContext::new).
/// All other code should use `ctx.umask()` to access the cached value.
///
/// # Thread Safety
///
/// There is a brief race window between `umask(0)` and `umask(mode)` where
/// files created by other threads would use umask 0. This is why `GlobalContext`
/// must be constructed before spawning any threads.
pub(crate) fn current_umask() -> u16 {
    #[cfg(unix)]
    {
        // SAFETY: `libc::umask` is async-signal-safe and always succeeds.
        unsafe {
            let mode = libc::umask(0);
            libc::umask(mode);
            mode as _
        }
    }
    #[cfg(not(unix))]
    {
        0o022
    }
}

#[cfg(any(windows, unix))]
pub(crate) fn lchown<P: AsRef<Path>>(
    path: P,
    owner: Option<UserId>,
    group: Option<GroupId>,
) -> io::Result<()> {
    #[cfg(windows)]
    fn inner(path: &Path, owner: Option<UserId>, group: Option<GroupId>) -> io::Result<()> {
        windows::fs::lchown(path, owner.map(|it| it.0), group.map(|it| it.0))
    }
    #[cfg(unix)]
    fn inner(path: &Path, owner: Option<UserId>, group: Option<GroupId>) -> io::Result<()> {
        std::os::unix::fs::lchown(
            path,
            owner.map(|it| it.as_raw()),
            group.map(|it| it.as_raw()),
        )
    }
    inner(path.as_ref(), owner, group)
}

#[cfg(any(windows, unix))]
pub(crate) fn chmod<P: AsRef<Path>>(path: P, mode: u16) -> io::Result<()> {
    #[cfg(windows)]
    fn inner(path: &Path, mode: u16) -> io::Result<()> {
        windows::fs::chmod(path, mode)
    }
    #[cfg(unix)]
    fn inner(path: &Path, mode: u16) -> io::Result<()> {
        crate::utils::os::unix::fs::chmod(path, mode)
    }
    inner(path.as_ref(), mode)
}

/// Reads the extended attributes of a path.
///
/// On Windows, `follow_links` selects the link or its target. On Unix,
/// `follow_links` selects whether xattr operations follow the path's
/// symbolic link.
pub(crate) fn get_xattrs(
    path: &Path,
    follow_links: bool,
) -> io::Result<Vec<pna::ExtendedAttribute>> {
    #[cfg(windows)]
    fn inner(path: &Path, follow_links: bool) -> io::Result<Vec<pna::ExtendedAttribute>> {
        windows::fs::xattrs::get_xattrs(path, follow_links)
    }
    #[cfg(unix)]
    fn inner(path: &Path, follow_links: bool) -> io::Result<Vec<pna::ExtendedAttribute>> {
        crate::utils::os::unix::fs::xattrs::get_xattrs(path, follow_links)
    }
    #[cfg(not(any(unix, windows)))]
    fn inner(_path: &Path, _follow_links: bool) -> io::Result<Vec<pna::ExtendedAttribute>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    inner(path, follow_links)
}

/// Restores extended attributes without following symbolic links.
pub(crate) fn set_xattrs(path: &Path, attrs: &[pna::ExtendedAttribute]) -> io::Result<()> {
    #[cfg(windows)]
    fn inner(path: &Path, attrs: &[pna::ExtendedAttribute]) -> io::Result<()> {
        windows::fs::xattrs::set_xattrs(path, attrs)
    }
    #[cfg(unix)]
    fn inner(path: &Path, attrs: &[pna::ExtendedAttribute]) -> io::Result<()> {
        crate::utils::os::unix::fs::xattrs::set_xattrs(path, attrs)
    }
    #[cfg(not(any(unix, windows)))]
    fn inner(_path: &Path, _attrs: &[pna::ExtendedAttribute]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    inner(path, attrs)
}

pub(crate) fn get_flags<P: AsRef<Path>>(path: P, follow_links: bool) -> io::Result<Vec<String>> {
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    fn inner(path: &Path, follow_links: bool) -> io::Result<Vec<String>> {
        crate::utils::os::unix::fs::get_flags(path, follow_links)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    )))]
    fn inner(_path: &Path, _follow_links: bool) -> io::Result<Vec<String>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "file flags are not supported on this platform",
        ))
    }
    inner(path.as_ref(), follow_links)
}

pub(crate) fn set_flags<P: AsRef<Path>>(path: P, flags: &[String]) -> io::Result<()> {
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    ))]
    fn inner(path: &Path, flags: &[String]) -> io::Result<()> {
        crate::utils::os::unix::fs::set_flags(path, flags)
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    )))]
    fn inner(_path: &Path, _flags: &[String]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "file flags are not supported on this platform",
        ))
    }
    inner(path.as_ref(), flags)
}

#[inline]
pub(crate) fn file_create(path: impl AsRef<Path>, overwrite: bool) -> io::Result<fs::File> {
    if overwrite {
        fs::File::create(path)
    } else {
        fs::File::create_new(path)
    }
}

/// Atomically renames `src` onto `dst`, failing when anything already occupies `dst`.
///
/// Unlike [`fs::rename`], which silently replaces an existing file on Unix, the
/// filesystem itself refuses the link when the destination name is taken, so no
/// check-then-act race exists. A dangling symlink is never replaced either.
pub(crate) fn rename_no_overwrite(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> io::Result<()> {
    let (src, dst) = (src.as_ref(), dst.as_ref());
    if let Err(error) = fs::hard_link(src, dst) {
        // The link itself is the atomic guard; this lookup only selects the message.
        let message = if fs::symlink_metadata(dst).is_ok() {
            format!(
                "{} already exists (use --overwrite to replace it)",
                dst.display()
            )
        } else {
            format!("failed to publish {}: {error}", dst.display())
        };
        return Err(io::Error::new(error.kind(), message));
    }
    fs::remove_file(src)
}

/// Returns the first non-empty line from a file as UTF-8, if any.
///
/// Empty lines are skipped. The trailing line terminator (`\n` or `\r\n`)
/// is not included in the returned string.
///
/// # Returns
///
/// - `Ok(Some(line))` if a non-empty line was found.
/// - `Ok(None)` if the file contains no non-empty lines.
/// - `Err(e)` if an I/O error occurs while opening or reading the file.
///
/// # Errors
///
/// Propagates any I/O error that occurs while opening or reading the file.
#[inline]
pub(crate) fn read_first_non_empty_line<P: AsRef<Path>>(path: P) -> io::Result<Option<String>> {
    let file = fs::File::open(path)?;
    let reader = io::BufReader::new(file);
    for line in reader.lines() {
        let line = line?;
        if !line.is_empty() {
            return Ok(Some(line));
        }
    }
    Ok(None)
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use super::read_first_non_empty_line;
    use std::{
        fs,
        io::Write,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("pna-password-test-{name}-{nanos}"))
    }

    #[test]
    fn reads_first_non_empty_line_and_skips_empty_prefix() {
        let path = temp_path("first-line");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(file).unwrap();
        writeln!(file, "secret").unwrap();
        writeln!(file, "ignored").unwrap();

        let result = read_first_non_empty_line(&path);
        let _ = fs::remove_file(&path);
        assert_eq!(result.unwrap().as_deref(), Some("secret"));
    }

    #[test]
    fn returns_none_for_empty_or_blank_file() {
        let empty = temp_path("empty");
        fs::write(&empty, "").unwrap();
        let empty_result = read_first_non_empty_line(&empty);
        let _ = fs::remove_file(&empty);
        assert_eq!(empty_result.unwrap(), None);

        let blank = temp_path("blank");
        fs::write(&blank, "\n\n").unwrap();
        let blank_result = read_first_non_empty_line(&blank);
        let _ = fs::remove_file(&blank);
        assert_eq!(blank_result.unwrap(), None);
    }
}
