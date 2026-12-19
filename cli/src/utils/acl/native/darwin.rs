use pna::{AclChunk, acl::DARWIN};
use std::{ffi::CString, io, os::unix::ffi::OsStrExt, path::Path, ptr};

const FILESEC_MAGIC: u32 = 0x012c_c16d;
const FILESEC_HEADER: usize = 44;
const ACE_SIZE: usize = 24;
const NO_ACL: u32 = u32::MAX;

fn acl_attribute() -> libc::attrlist {
    libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_EXTENDED_SECURITY,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "inconsistent Darwin ACL")
}

fn native_u32(bytes: &[u8]) -> u32 {
    u32::from_ne_bytes(bytes.try_into().unwrap())
}

fn options(follow_links: bool) -> u32 {
    if follow_links {
        0
    } else {
        libc::FSOPT_NOFOLLOW
    }
}

pub(crate) fn capture(path: &Path, follow_links: bool) -> io::Result<Option<AclChunk>> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // XNU allows at most 128 ACEs. getattrlist includes the length and attrreference.
    let mut buffer = [0u8; 12 + FILESEC_HEADER + 128 * ACE_SIZE];
    // SAFETY: the path and attribute list are valid and the output covers the given size.
    let result = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            ptr::from_mut(&mut acl_attribute()).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            options(follow_links) | libc::FSOPT_REPORT_FULLSIZE,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    let total = native_u32(&buffer[..4]) as usize;
    let offset = i32::from_ne_bytes(buffer[4..8].try_into().unwrap());
    let length = native_u32(&buffer[8..12]) as usize;
    if !(12..=buffer.len()).contains(&total) {
        return Err(invalid());
    }
    if length == 0 {
        return AclChunk::new(DARWIN, [255, 255, 255, 255, 0, 0, 0, 0]).map(Some);
    }
    let start = 4usize
        .checked_add_signed(offset as isize)
        .filter(|&n| n >= 12)
        .ok_or_else(invalid)?;
    let native = buffer[..total]
        .get(start..)
        .and_then(|b| b.get(..length))
        .ok_or_else(invalid)?;
    if native.len() < FILESEC_HEADER || native_u32(&native[..4]) != FILESEC_MAGIC {
        return Err(invalid());
    }
    let count = native_u32(&native[36..40]);
    let entries = if count == NO_ACL { 0 } else { count as usize };
    let aces = &native[FILESEC_HEADER..];
    if entries.checked_mul(ACE_SIZE) != Some(aces.len()) {
        return Err(invalid());
    }
    let mut data = Vec::with_capacity(8 + entries * 28);
    data.extend(count.to_be_bytes());
    data.extend(native_u32(&native[40..44]).to_be_bytes());
    for ace in aces.as_chunks::<ACE_SIZE>().0 {
        data.extend_from_slice(&ace[..16]);
        data.extend(native_u32(&ace[16..20]).to_be_bytes());
        data.extend(native_u32(&ace[20..24]).to_be_bytes());
        data.extend([0; 4]); // UUID only; no numeric ID or name.
    }
    AclChunk::new(DARWIN, data).map(Some)
}

pub(crate) fn restore(path: &Path, follow_links: bool, acl: &AclChunk) -> io::Result<()> {
    if acl.format_id() != DARWIN {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not a Darwin ACL",
        ));
    }
    let path = CString::new(path.as_os_str().as_bytes())?;
    let data = acl.payload();
    let header = data.first_chunk::<8>().ok_or_else(invalid)?;
    let count = u32::from_be_bytes(header[..4].try_into().unwrap());
    let flags = u32::from_be_bytes(header[4..].try_into().unwrap());
    let entries = if count == NO_ACL { 0 } else { count as usize };
    if entries > 128 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Darwin supports at most 128 ACEs",
        ));
    }
    let size = FILESEC_HEADER + entries * ACE_SIZE;
    let mut buffer = Vec::with_capacity(8 + size);
    buffer.extend(8i32.to_ne_bytes()); // attrreference_t points past itself.
    buffer.extend((size as u32).to_ne_bytes());
    buffer.extend(FILESEC_MAGIC.to_ne_bytes());
    buffer.extend([0; 32]); // Neither owner nor group is part of an aCLS.
    buffer.extend(count.to_ne_bytes());
    buffer.extend(flags.to_ne_bytes());
    let mut aces = &data[8..];
    for _ in 0..entries {
        let (ace, tail) = aces.split_first_chunk::<26>().ok_or_else(invalid)?;
        buffer.extend_from_slice(&ace[..16]);
        buffer.extend(u32::from_be_bytes(ace[16..20].try_into().unwrap()).to_ne_bytes());
        buffer.extend(u32::from_be_bytes(ace[20..24].try_into().unwrap()).to_ne_bytes());
        let tail = match ace[25] {
            0 => tail,
            1 => tail.get(8..).ok_or_else(invalid)?,
            _ => return Err(invalid()),
        };
        let (length, tail) = tail.split_first_chunk::<2>().ok_or_else(invalid)?;
        aces = tail
            .get(usize::from(u16::from_be_bytes(*length))..)
            .ok_or_else(invalid)?;
    }
    if !aces.is_empty() {
        return Err(invalid());
    }
    // SAFETY: the attribute reference points inside this buffer, which holds a complete filesec.
    let result = unsafe {
        libc::setattrlist(
            path.as_ptr(),
            ptr::from_mut(&mut acl_attribute()).cast(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            options(follow_links),
        )
    };
    if result == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn native_round_trip_and_link_isolation() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("pna-darwin-acl-{:x}", rand::random::<u128>()));
        fs::create_dir(&dir)?;
        let _cleanup = scopeguard::guard(&dir, |dir| {
            let _ = fs::remove_dir_all(dir);
        });
        let file = dir.join("file");
        let link = dir.join("link");
        fs::write(&file, [])?;
        symlink(&file, &link)?;
        let original_link = capture(&link, false)?;
        let mut body = vec![0, 0, 0, 1, 0, 0, 0, 0];
        // Darwin's well-known everyone UUID.
        body.extend([
            0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0xab, 0xcd, 0xef, 0, 0, 0, 0x0c,
        ]);
        body.extend([0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 0]);
        let acl = AclChunk::new(pna::acl::DARWIN, body)?;
        restore(&file, true, &acl)?;
        assert_eq!(capture(&link, true)?.as_ref(), Some(&acl));
        assert_eq!(capture(&link, false)?, original_link);
        let empty = AclChunk::new(pna::acl::DARWIN, [0u8; 8])?;
        restore(&link, false, &empty)?;
        assert_eq!(capture(&link, false)?.as_ref(), Some(&empty));
        assert_eq!(capture(&file, true)?.as_ref(), Some(&acl));
        let absent = AclChunk::new(pna::acl::DARWIN, [255, 255, 255, 255, 0, 0, 0, 0])?;
        restore(&file, true, &absent)?;
        assert_eq!(capture(&file, true)?.as_ref(), Some(&absent));
        Ok(())
    }
}
