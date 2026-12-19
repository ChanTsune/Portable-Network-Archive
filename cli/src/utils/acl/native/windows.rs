use crate::utils::os::windows::fs::{open_read_metadata, open_write_dacl};
use pna::{AclChunk, acl::WINDOWS_NT};
use std::{ffi::c_void, io, path::Path, slice};
use windows::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    Security::{
        Authorization::{SE_FILE_OBJECT, SetSecurityInfo},
        DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, SE_DACL_PRESENT, SE_DACL_PROTECTED, SE_SACL_PRESENT,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    },
};

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlValidRelativeSecurityDescriptor(sd: *const c_void, length: u32, information: u32) -> u8;
}

pub(crate) fn capture(path: &Path, follow_links: bool) -> io::Result<Option<AclChunk>> {
    let handle = open_read_metadata(path, follow_links)?;
    let mut size = 0u32;
    // SAFETY: a zero-length query writes only the required length.
    let result = unsafe {
        GetKernelObjectSecurity(
            handle.raw(),
            DACL_SECURITY_INFORMATION.0,
            None,
            0,
            &mut size,
        )
    };
    if let Err(e) = result
        && e.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult()
    {
        return Err(e.into());
    }
    loop {
        if size < 20 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "short Windows security descriptor",
            ));
        }
        let mut data = vec![0u32; (size as usize).div_ceil(4)];
        let capacity = size;
        // SAFETY: the buffer is DWORD-aligned and has at least capacity bytes.
        let result = unsafe {
            GetKernelObjectSecurity(
                handle.raw(),
                DACL_SECURITY_INFORMATION.0,
                Some(PSECURITY_DESCRIPTOR(data.as_mut_ptr().cast())),
                capacity,
                &mut size,
            )
        };
        match result {
            Err(e) if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && size > capacity => {
                continue;
            }
            Err(e) => return Err(e.into()),
            Ok(()) if size > capacity => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid security descriptor size",
                ));
            }
            Ok(()) => {}
        }
        // SAFETY: data is initialized and the query returned at most capacity bytes.
        let sd = unsafe { slice::from_raw_parts(data.as_ptr().cast::<u8>(), size as usize) };
        return AclChunk::new(WINDOWS_NT, sd).map(Some);
    }
}

pub(crate) fn restore(path: &Path, follow_links: bool, acl: &AclChunk) -> io::Result<()> {
    if acl.format_id() != WINDOWS_NT {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not a Windows ACL",
        ));
    }
    let sd = acl.payload();
    let control = u16::from_le_bytes(sd[2..4].try_into().unwrap());
    if control & SE_SACL_PRESENT.0 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows SACL restoration is not supported",
        ));
    }
    if control & SE_DACL_PRESENT.0 == 0 {
        // An unrecorded DACL is not a request to install a NULL DACL.
        return Ok(());
    }
    let size = u32::try_from(sd.len()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "security descriptor exceeds native size",
        )
    })?;
    let mut aligned = vec![0u32; sd.len().div_ceil(4)];
    // SAFETY: the two allocations are disjoint and the destination covers sd.len() bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(sd.as_ptr(), aligned.as_mut_ptr().cast::<u8>(), sd.len())
    };
    let offset = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
    let ptr = aligned.as_ptr().cast();
    // SAFETY: ptr is DWORD-aligned and size is the number of initialized descriptor bytes.
    if offset != 0
        && unsafe { RtlValidRelativeSecurityDescriptor(ptr, size, DACL_SECURITY_INFORMATION.0) }
            == 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Windows rejected the security descriptor",
        ));
    }
    let info = DACL_SECURITY_INFORMATION
        | if control & SE_DACL_PROTECTED.0 != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
    let dacl = if offset == 0 {
        None
    } else {
        // SAFETY: the nonzero ACL offset is aligned and contained in the validated buffer.
        Some(unsafe { aligned.as_ptr().cast::<u8>().add(offset).cast() })
    };
    let handle = open_write_dacl(path, follow_links)?;
    // SAFETY: the ACL is NULL or refers to the validated aligned buffer, which remains live.
    unsafe { SetSecurityInfo(handle.raw(), SE_FILE_OBJECT, info, None, None, dacl, None) }.ok()?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_dacl_without_including_owner_or_group() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("pna-dacl-{:x}", rand::random::<u128>()));
        std::fs::create_dir(&dir)?;
        let _cleanup = scopeguard::guard(&dir, |dir| {
            let _ = std::fs::remove_dir_all(dir);
        });
        let source = dir.join("source");
        let dest = dir.join("restored");
        std::fs::write(&source, [])?;
        std::fs::write(&dest, [])?;
        let mut bytes = vec![
            1, 0, 4, 0x90, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0,
        ];
        let ace = [
            0, 0, 20, 0, 0x89, 0, 0x12, 0, 1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0,
        ];
        bytes.extend([2, 0, 28, 0, 1, 0, 0, 0]);
        bytes.extend(ace);
        let input = AclChunk::new(WINDOWS_NT, bytes)?;
        restore(&source, false, &input)?;
        let original = capture(&source, false)?.unwrap();
        restore(&dest, false, &original)?;
        for actual in [original, capture(&dest, false)?.unwrap()] {
            let sd = actual.payload();
            assert_eq!(sd[0], 1);
            assert_eq!(&sd[4..12], &[0; 8]);
            assert_ne!(sd[3] & 0x10, 0, "lost DACL protection");
            let off = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
            assert!(off >= 20);
            assert_eq!(&sd[off + 4..off + 6], &[1, 0]);
            assert_eq!(&sd[off + 8..off + 28], &ace);
        }
        Ok(())
    }

    #[test]
    fn absent_and_protected_null_dacl_have_distinct_native_behavior() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("pna-null-dacl-{:x}", rand::random::<u128>()));
        std::fs::create_dir(&dir)?;
        let _cleanup = scopeguard::guard(&dir, |dir| {
            let _ = std::fs::remove_dir_all(dir);
        });
        let file = dir.join("file");
        std::fs::write(&file, [])?;
        let original = capture(&file, false)?.unwrap();
        let absent = AclChunk::new(
            WINDOWS_NT,
            [
                1, 0, 0, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        )?;
        restore(&file, false, &absent)?;
        assert_eq!(capture(&file, false)?.unwrap(), original);

        let null = AclChunk::new(
            WINDOWS_NT,
            [
                1, 0, 4, 0x90, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ],
        )?;
        restore(&file, false, &null)?;
        let actual = capture(&file, false)?.unwrap();
        assert_eq!(&actual.payload()[16..20], &[0; 4]);
        assert_ne!(actual.payload()[2] & 4, 0);
        assert_ne!(actual.payload()[3] & 0x10, 0);
        restore(&file, false, &original)?;
        Ok(())
    }
}
