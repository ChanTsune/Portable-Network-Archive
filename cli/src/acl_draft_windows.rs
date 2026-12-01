//! Native Windows security descriptor bridge for draft aCLS.
//!
//! A handle is used rather than a pathname API so symlink ACLs can be read
//! without following the link. SACL coverage is only claimed if every known SACL category
//! can be requested in one successful query.
use crate::utils::os::windows::fs::{open_read_acl, open_write_acl};
use pna::{AclChunk, RawChunk};
use std::{ffi::c_void, io, path::Path};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Security::Authorization::{SE_FILE_OBJECT, SetSecurityInfo};
use windows::Win32::Security::{ACL as Win32Acl, OBJECT_SECURITY_INFORMATION};

const DACL: u32 = 0x0000_0004;
const SACL: u32 = 0x0000_0008;
const LABEL: u32 = 0x0000_0010;
const ATTRIBUTE: u32 = 0x0000_0020;
const SCOPE: u32 = 0x0000_0040;
const PROCESS_TRUST_LABEL: u32 = 0x0000_0080;
const ACCESS_FILTER: u32 = 0x0000_0100;
const COMPLETE_SACL: u32 = SACL | LABEL | ATTRIBUTE | SCOPE | PROCESS_TRUST_LABEL | ACCESS_FILTER;
const PROTECTED_DACL: u32 = 0x8000_0000;
const PROTECTED_SACL: u32 = 0x4000_0000;
const SE_DACL_PRESENT: u16 = 0x0004;
const SE_SACL_PRESENT: u16 = 0x0010;
const SE_DACL_PROTECTED: u16 = 0x1000;
const SE_SACL_PROTECTED: u16 = 0x2000;

#[link(name = "advapi32")]
unsafe extern "system" {
    fn SetKernelObjectSecurity(handle: *mut c_void, info: u32, descriptor: *const c_void) -> i32;
    fn GetKernelObjectSecurity(
        handle: *mut c_void,
        info: u32,
        descriptor: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

fn query_raw(handle: *mut c_void, info: u32) -> io::Result<Vec<u8>> {
    let mut needed = 0u32;
    // SAFETY: the first call determines the required security descriptor size.
    unsafe { GetKernelObjectSecurity(handle, info, std::ptr::null_mut(), 0, &mut needed) };
    if needed < 20 {
        return Err(io::Error::last_os_error());
    }
    let mut bytes = vec![0u8; needed as usize];
    // SAFETY: valid handle; buffer is writable and the API supplies its size.
    let success = unsafe {
        GetKernelObjectSecurity(handle, info, bytes.as_mut_ptr().cast(), needed, &mut needed)
    };
    if success == 0 {
        return Err(io::Error::last_os_error());
    }
    bytes.truncate(needed as usize);
    Ok(bytes)
}

fn query(handle: *mut c_void, info: u32) -> io::Result<Vec<u8>> {
    let bytes = query_raw(handle, info)?;
    if bytes.len() < 20 || bytes[4..12] != [0u8; 8] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected owner or group in ACL-only security descriptor",
        ));
    }
    Ok(bytes)
}

/// Captures native DACL, and a complete SACL when the security privilege allows.
///
/// This never mislabels a partial LABEL-only response as complete SACL.
pub(crate) fn capture(path: &Path, follow_links: bool) -> io::Result<Option<RawChunk>> {
    let complete = open_read_acl(path, follow_links, true)
        .and_then(|handle| query(handle.raw().0, DACL | COMPLETE_SACL));
    let (coverage, sd) = match complete {
        Ok(sd) => (3u8, sd),
        Err(_) => {
            let handle = open_read_acl(path, follow_links, false)?;
            (1u8, query(handle.raw().0, DACL)?)
        }
    };
    let mut payload = Vec::with_capacity(sd.len() + 1);
    payload.push(coverage);
    payload.extend_from_slice(&sd);
    let chunk = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
    chunk.validate()?;
    Ok(Some(chunk.into_raw_chunk()))
}

/// Restores only security-information components declared by the coverage byte.
pub(crate) fn restore(path: &Path, chunk: &AclChunk, follow_links: bool) -> io::Result<()> {
    if chunk.format_id() != pna::acl::WINDOWS_NT {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "not Windows ACL data",
        ));
    }
    chunk.validate()?;
    let payload = chunk.payload();
    let coverage = payload[0];
    let sd = &payload[1..];

    let control = u16::from_le_bytes([sd[2], sd[3]]);
    // SetSecurityInfo cannot represent a covered, absent ACL. Do not
    // reinterpret absence as a NULL ACL (these have different semantics).
    if coverage & 1 != 0 && control & SE_DACL_PRESENT == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "covered but absent Windows DACL cannot be restored",
        ));
    }
    if coverage & 2 != 0 && control & SE_SACL_PRESENT == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "covered but absent Windows SACL cannot be restored",
        ));
    }
    let mut info = 0u32;
    if coverage & 1 != 0 {
        info |= DACL;
        // An unprotected DACL on a newly created file is already inheritable.
        // Requesting UNPROTECTED_DACL here also forces inheritance propagation,
        // which can fail with ACCESS_DENIED even when WRITE_DAC is available.
        // Apply protection explicitly only when the archived DACL requires it.
        if control & SE_DACL_PROTECTED != 0 {
            info |= PROTECTED_DACL;
        }
    }
    if coverage & 2 != 0 {
        info |= COMPLETE_SACL;
        if control & SE_SACL_PROTECTED != 0 {
            info |= PROTECTED_SACL;
        }
    }
    // The wire descriptor is self-relative. Its offsets refer to its first
    // byte. Native ACL parameters must have suitable memory alignment.
    let mut aligned = vec![0u32; sd.len().div_ceil(4)];
    // SAFETY: the destination is an allocated u32 buffer large enough for sd.
    let aligned_bytes = unsafe {
        std::slice::from_raw_parts_mut(
            aligned.as_mut_ptr().cast::<u8>(),
            aligned.len() * std::mem::size_of::<u32>(),
        )
    };
    aligned_bytes[..sd.len()].copy_from_slice(sd);
    let base = aligned.as_ptr().cast::<u8>();
    let acl_ptr = |offset: usize| -> io::Result<Option<*const Win32Acl>> {
        if offset == 0 {
            return Ok(None);
        }
        if offset < 20 || offset >= sd.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Windows ACL offset lies outside the descriptor",
            ));
        }
        // SAFETY: the offset is inside the aligned buffer.
        Ok(Some(unsafe { base.add(offset).cast::<Win32Acl>() }))
    };
    let dacl_offset = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
    let sacl_offset = u32::from_le_bytes(sd[12..16].try_into().unwrap()) as usize;
    let dacl = if coverage & 1 != 0 {
        acl_ptr(dacl_offset)?
    } else {
        None
    };
    let sacl = if coverage & 2 != 0 {
        acl_ptr(sacl_offset)?
    } else {
        None
    };
    let handle = open_write_acl(path, follow_links, coverage & 2 != 0)?;
    // SAFETY: SetSecurityInfo reads native ACL pointers from the aligned
    // descriptor while the backing buffer remains live.
    let status = unsafe {
        SetSecurityInfo(
            handle.raw(),
            SE_FILE_OBJECT,
            OBJECT_SECURITY_INFORMATION(info),
            None,
            None,
            dacl,
            sacl,
        )
    };
    if status != ERROR_SUCCESS {
        // Probe the native descriptor setter when the ACL setter denies access.
        // Both operate on the same handle and require WRITE_DAC for DACL-only data.
        if status.0 == 5 && coverage == 1 {
            // SAFETY: the validated self-relative descriptor is aligned and live.
            let fallback = unsafe {
                SetKernelObjectSecurity(handle.raw().0 as *mut c_void, DACL, base.cast())
            };
            if fallback != 0 {
                return Ok(());
            }
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "SetSecurityInfo returned ACCESS_DENIED; SetKernelObjectSecurity also failed: {}",
                    io::Error::last_os_error()
                ),
            ));
        }
        return Err(io::Error::new(
            io::Error::from_raw_os_error(status.0 as i32).kind(),
            format!(
                "SetSecurityInfo failed (status={}, coverage={coverage:#04x}, info={info:#010x}, control={control:#06x}, dacl_offset={dacl_offset}, sacl_offset={sacl_offset}): {}",
                status.0,
                io::Error::from_raw_os_error(status.0 as i32)
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_ownerless_relative_descriptor_validity() -> io::Result<()> {
        // Validate the actual ACL-only descriptor returned by Windows rather
        // than inferring validity from our structural aCLS decoder.
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn IsValidSecurityDescriptor(descriptor: *const c_void) -> i32;
        }
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn RtlValidRelativeSecurityDescriptor(
                descriptor: *const c_void,
                length: u32,
                information: u32,
            ) -> u8;
        }

        let folder =
            std::env::temp_dir().join(format!("pna-acl-ownerless-validity-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let path = folder.join("original.tmp");
        let result = (|| {
            std::fs::write(&path, b"ACL")?;
            let handle = open_read_acl(&path, true, false)?;
            let sd = query(handle.raw().0, DACL)?;
            let control = u16::from_le_bytes([sd[2], sd[3]]);
            assert_ne!(control & 0x8000, 0, "descriptor must be self-relative");
            assert_eq!(&sd[4..12], &[0; 8], "owner and group must be absent");

            // A self-relative descriptor may have different validity rules
            // between the Win32 and NT APIs. Record both results independently;
            // do not switch wire representations based on one API alone.
            let win32_valid = unsafe { IsValidSecurityDescriptor(sd.as_ptr().cast()) } != 0;
            let nt_valid = unsafe {
                RtlValidRelativeSecurityDescriptor(sd.as_ptr().cast(), sd.len() as u32, DACL)
            } != 0;
            assert!(
                win32_valid && nt_valid,
                "ownerless self-relative SD: IsValidSecurityDescriptor={win32_valid}, RtlValidRelativeSecurityDescriptor={nt_valid}, control={control:#06x}"
            );
            Ok(())
        })();
        std::fs::remove_dir_all(folder)?;
        result
    }

    #[test]
    fn native_ownerless_descriptor_defaulted_flags() {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn IsValidSecurityDescriptor(descriptor: *const c_void) -> i32;
            fn GetSecurityDescriptorControl(
                descriptor: *const c_void,
                control: *mut u16,
                revision: *mut u32,
            ) -> i32;
            fn GetSecurityDescriptorOwner(
                descriptor: *const c_void,
                sid: *mut *mut c_void,
                defaulted: *mut i32,
            ) -> i32;
            fn GetSecurityDescriptorGroup(
                descriptor: *const c_void,
                sid: *mut *mut c_void,
                defaulted: *mut i32,
            ) -> i32;
        }
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn RtlValidRelativeSecurityDescriptor(
                descriptor: *const c_void,
                length: u32,
                information: u32,
            ) -> u8;
        }

        // A concrete DACL, followed by two independent owner/group facets.
        // The SID bytes represent S-1-5-18 and S-1-5-32-545, respectively.
        // No descriptor is applied to a file or other securable object.
        let owner = [1u8, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
        let group = [1u8, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 33, 2, 0, 0];
        let validate = |sd: &[u8], info: u32| {
            let mut aligned = vec![0u32; sd.len().div_ceil(4)];
            // SAFETY: the allocated destination is aligned and large enough.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    sd.as_ptr(),
                    aligned.as_mut_ptr().cast::<u8>(),
                    sd.len(),
                );
            }
            let base = aligned.as_ptr().cast::<c_void>();
            let mut control = 0u16;
            let mut revision = 0u32;
            // SAFETY: base points to a complete, aligned descriptor;
            // output pointers are live for the duration of the call.
            let (win32, nt, parsed) = unsafe {
                (
                    IsValidSecurityDescriptor(base) != 0,
                    RtlValidRelativeSecurityDescriptor(base, sd.len() as u32, info) != 0,
                    GetSecurityDescriptorControl(base, &mut control, &mut revision) != 0,
                )
            };
            let expected = u16::from_le_bytes([sd[2], sd[3]]);
            eprintln!(
                "owner/group defaulted: control={expected:#06x}, info={info:#x}, \
                 native validity=({win32}, {nt}), parsed={parsed}, readback={control:#06x}"
            );
            assert!(win32 && nt && parsed);
            assert_eq!(control, expected);
            assert_eq!(revision, 1);
            if info & 3 == 3 {
                for (flag, expected_sid, getter) in [
                    (
                        1u16,
                        owner.as_slice(),
                        GetSecurityDescriptorOwner
                            as unsafe extern "system" fn(
                                *const c_void,
                                *mut *mut c_void,
                                *mut i32,
                            ) -> i32,
                    ),
                    (2u16, group.as_slice(), GetSecurityDescriptorGroup),
                ] {
                    let mut sid = std::ptr::null_mut();
                    let mut defaulted = -1;
                    // SAFETY: base and output pointers are live.
                    assert_ne!(unsafe { getter(base, &mut sid, &mut defaulted) }, 0);
                    assert!(!sid.is_null());
                    assert_eq!(defaulted != 0, expected & flag != 0);
                    // SAFETY: the validated descriptor contains the SID bytes
                    // constructed below at the corresponding offset.
                    assert_eq!(
                        unsafe {
                            std::slice::from_raw_parts(sid.cast::<u8>(), expected_sid.len())
                        },
                        expected_sid
                    );
                }
            }
        };

        for defaulted in 0..4u16 {
            let mut projected = vec![0u8; 20];
            projected[0] = 1;
            let control = 0x8000 | SE_DACL_PRESENT | defaulted;
            projected[2..4].copy_from_slice(&control.to_le_bytes());
            projected[16..20].copy_from_slice(&20u32.to_le_bytes());
            projected.extend_from_slice(&[2, 0, 8, 0, 0, 0, 0, 0]);
            assert_eq!(&projected[4..12], &[0; 8]);

            // Do not require owner/group information from an ACL projection.
            validate(&projected, DACL);

            // Recombine with separately recorded owner/group SID bytes.
            let mut reconstructed = projected.clone();
            let offset = reconstructed.len() as u32;
            reconstructed[4..8].copy_from_slice(&offset.to_le_bytes());
            reconstructed.extend_from_slice(&owner);
            let offset = reconstructed.len() as u32;
            reconstructed[8..12].copy_from_slice(&offset.to_le_bytes());
            reconstructed.extend_from_slice(&group);
            validate(&reconstructed, DACL | 3);
            assert_eq!(&reconstructed[20..28], &projected[20..28]);
        }
    }

    #[test]
    fn native_ownerless_descriptor_acl_state_matrix() {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn IsValidSecurityDescriptor(descriptor: *const c_void) -> i32;
        }
        #[link(name = "ntdll")]
        unsafe extern "system" {
            fn RtlValidRelativeSecurityDescriptor(
                descriptor: *const c_void,
                length: u32,
                information: u32,
            ) -> u8;
        }

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn GetSecurityDescriptorDacl(
                descriptor: *const c_void,
                present: *mut i32,
                acl: *mut *mut c_void,
                defaulted: *mut i32,
            ) -> i32;
            fn GetSecurityDescriptorSacl(
                descriptor: *const c_void,
                present: *mut i32,
                acl: *mut *mut c_void,
                defaulted: *mut i32,
            ) -> i32;
            fn IsValidAcl(acl: *const c_void) -> i32;
        }

        // The first candidate is an ordinary native self-relative descriptor.
        // Exercise all three states independently for DACL and SACL: absent,
        // present but NULL, and present with a structurally empty ACL.
        // These are API-validity probes, not proof of filesystem restoration.
        for dacl_state in 0..3u8 {
            for sacl_state in 0..3u8 {
                let mut sd = vec![0u8; 20];
                sd[0] = 1;
                let mut control = 0x8000u16;
                let mut requested = 0u32;
                for (state, offset_start, present, info) in [
                    (dacl_state, 16usize, SE_DACL_PRESENT, DACL),
                    (sacl_state, 12usize, SE_SACL_PRESENT, SACL),
                ] {
                    if state != 0 {
                        control |= present;
                        requested |= info;
                    }
                    if state == 2 {
                        let offset = u32::try_from(sd.len()).unwrap();
                        sd[offset_start..offset_start + 4].copy_from_slice(&offset.to_le_bytes());
                        // ACL_REVISION=2; AclSize=8; AceCount=0.
                        sd.extend_from_slice(&[2, 0, 8, 0, 0, 0, 0, 0]);
                    }
                }
                sd[2..4].copy_from_slice(&control.to_le_bytes());

                let win32_valid = unsafe { IsValidSecurityDescriptor(sd.as_ptr().cast()) } != 0;
                let nt_valid = unsafe {
                    RtlValidRelativeSecurityDescriptor(
                        sd.as_ptr().cast(),
                        sd.len() as u32,
                        requested,
                    )
                } != 0;
                assert!(
                    win32_valid && nt_valid,
                    "ownerless DACL state={dacl_state}, SACL state={sacl_state}: \
                     IsValidSecurityDescriptor={win32_valid}, \
                     RtlValidRelativeSecurityDescriptor={nt_valid}, \
                     control={control:#06x}, requested={requested:#010x}"
                );
                // Ask the native Windows parser whether each ACL is absent,
                // NULL, or an actual zero-ACE ACL. Structural validity alone
                // cannot prove these three states remain distinguishable.
                for (state, getter, name) in [
                    (
                        dacl_state,
                        GetSecurityDescriptorDacl
                            as unsafe extern "system" fn(
                                *const c_void,
                                *mut i32,
                                *mut *mut c_void,
                                *mut i32,
                            ) -> i32,
                        "DACL",
                    ),
                    (
                        sacl_state,
                        GetSecurityDescriptorSacl
                            as unsafe extern "system" fn(
                                *const c_void,
                                *mut i32,
                                *mut *mut c_void,
                                *mut i32,
                            ) -> i32,
                        "SACL",
                    ),
                ] {
                    let mut present = -1i32;
                    let mut acl = std::ptr::null_mut::<c_void>();
                    let mut defaulted = -1i32;
                    // SAFETY: sd is a complete native self-relative descriptor;
                    // the output pointers refer to live stack variables.
                    let ok = unsafe {
                        getter(sd.as_ptr().cast(), &mut present, &mut acl, &mut defaulted)
                    };
                    assert_ne!(ok, 0, "{name} native descriptor inspection failed");
                    assert_eq!(present != 0, state != 0, "{name} presence changed");
                    assert_eq!(!acl.is_null(), state == 2, "{name} NULL/empty changed");
                    if state == 2 {
                        // ACL header: revision (1), sbz1 (1), size (2),
                        // AceCount (2), sbz2 (2).
                        // SAFETY: Windows returned a pointer to an ACL within sd.
                        let ace_count = unsafe {
                            u16::from_le_bytes([*acl.cast::<u8>().add(4), *acl.cast::<u8>().add(5)])
                        };
                        assert_eq!(ace_count, 0, "{name} empty ACL acquired ACEs");
                        // Validate the native ACL itself, not only the enclosing SD.
                        // SAFETY: the ACL pointer comes from a validated live SD.
                        assert_ne!(
                            unsafe { IsValidAcl(acl.cast_const()) },
                            0,
                            "{name} empty ACL is not accepted by Windows"
                        );
                    }
                    assert_eq!(defaulted, 0, "{name} ACL defaulted flag changed");
                }
            }
        }
    }

    #[test]
    fn native_empty_protected_dacl_pna_roundtrip_on_distinct_file() -> io::Result<()> {
        use pna::{Archive, Chunk, FileEntryBuilder};

        // An empty DACL denies access; unlike a NULL DACL it is not a
        // permissive ACL. Keep the source file untouched and restore to a
        // separate file whose handle is opened before changing its ACL.
        let folder =
            std::env::temp_dir().join(format!("pna-acl-empty-dacl-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let restored = folder.join("restored.tmp");
        std::fs::write(&restored, b"ACL")?;
        let result = (|| {
            let mut sd = vec![0u8; 20];
            sd[0] = 1;
            let control = 0x8000u16 | SE_DACL_PRESENT | SE_DACL_PROTECTED;
            sd[2..4].copy_from_slice(&control.to_le_bytes());
            sd[16..20].copy_from_slice(&20u32.to_le_bytes());
            // ACL_REVISION=2, AclSize=8, AceCount=0.
            sd.extend_from_slice(&[2, 0, 8, 0, 0, 0, 0, 0]);
            let mut payload = vec![1u8]; // DACL-only coverage
            payload.extend_from_slice(&sd);
            let original = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
            original.validate()?;

            let mut bytes = Vec::new();
            {
                let mut archive = Archive::write_header(&mut bytes)?;
                let mut builder = FileEntryBuilder::new("empty-dacl.txt".into())?;
                builder.add_extra_chunk(original.clone().into_raw_chunk());
                archive.add_entry(builder.build()?)?;
                archive.finalize()?;
            }
            let mut archive = Archive::read_header(&bytes[..])?;
            let entry = archive.entries().skip_solid().next().unwrap()?;
            let decoded = entry.acl_chunk()?.expect("empty DACL aCLS in archive");
            assert_eq!(decoded, original, "PNA modified the empty DACL");

            // The file must remain accessible for ACL inspection even after
            // applying the empty DACL. Open the read handle in advance.
            let read_handle = open_read_acl(&restored, true, false)?;
            restore(&restored, &decoded, true)?;
            let observed = query(read_handle.raw().0, DACL)?;
            let observed_control = u16::from_le_bytes([observed[2], observed[3]]);
            assert_ne!(
                observed_control & SE_DACL_PRESENT,
                0,
                "empty DACL became absent"
            );
            assert_ne!(
                observed_control & SE_DACL_PROTECTED,
                0,
                "protected DACL lost its inheritance protection"
            );
            let offset = u32::from_le_bytes(observed[16..20].try_into().unwrap()) as usize;
            assert!(offset >= 20 && offset + 8 <= observed.len(), "DACL missing");
            assert_eq!(
                u16::from_le_bytes([observed[offset + 4], observed[offset + 5]]),
                0,
                "empty DACL gained ACEs after native restore"
            );
            Ok(())
        })();
        // Removing a file with a deny-all DACL can require restoring access;
        // the temporary directory is not used for any other test.
        let _ = std::fs::remove_dir_all(&folder);
        result
    }

    #[test]
    fn native_audit_and_label_sacl_archive_roundtrip() -> io::Result<()> {
        use pna::{Archive, Chunk, FileEntryBuilder};

        #[repr(C)]
        struct Luid {
            low: u32,
            high: i32,
        }

        #[repr(C)]
        struct TokenPrivileges {
            count: u32,
            luid: Luid,
            attributes: u32,
        }

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut c_void;
            fn CloseHandle(handle: *mut c_void) -> i32;
            fn GetLastError() -> u32;
            fn LocalFree(memory: *mut c_void) -> *mut c_void;
        }

        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
            fn LookupPrivilegeValueW(system: *const u16, name: *const u16, luid: *mut Luid) -> i32;
            fn AdjustTokenPrivileges(
                token: *mut c_void,
                disable_all: i32,
                state: *const TokenPrivileges,
                size: u32,
                previous: *mut TokenPrivileges,
                returned: *mut u32,
            ) -> i32;
            fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text: *const u16,
                revision: u32,
                descriptor: *mut *mut c_void,
                size: *mut u32,
            ) -> i32;
        }

        struct Token(*mut c_void);
        impl Drop for Token {
            fn drop(&mut self) {
                // SAFETY: the token is an owned handle.
                unsafe { CloseHandle(self.0) };
            }
        }
        struct Privilege<'a> {
            token: &'a Token,
            previous: TokenPrivileges,
        }
        impl Drop for Privilege<'_> {
            fn drop(&mut self) {
                // SAFETY: previous is the state returned by AdjustTokenPrivileges.
                unsafe {
                    AdjustTokenPrivileges(
                        self.token.0,
                        0,
                        &self.previous,
                        0,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
            }
        }
        struct Descriptor(*mut c_void);
        impl Drop for Descriptor {
            fn drop(&mut self) {
                // SAFETY: the SDDL conversion allocated this buffer with LocalAlloc.
                unsafe { LocalFree(self.0) };
            }
        }

        fn at(stage: &str, error: io::Error) -> io::Error {
            io::Error::new(error.kind(), format!("{stage}: {error}"))
        }

        // Do not accept DACL-only fallback as evidence of a full SACL query.
        // The CI runner must actually hold SeSecurityPrivilege.
        let mut token = std::ptr::null_mut();
        // SAFETY: the current process pseudo-handle and output pointer are valid.
        if unsafe { OpenProcessToken(GetCurrentProcess(), 0x28, &mut token) } == 0 {
            return Err(at("OpenProcessToken", io::Error::last_os_error()));
        }
        let token = Token(token);
        let name: Vec<u16> = "SeSecurityPrivilege\0".encode_utf16().collect();
        let mut state = TokenPrivileges {
            count: 1,
            luid: Luid { low: 0, high: 0 },
            attributes: 2, // SE_PRIVILEGE_ENABLED
        };
        // SAFETY: name is terminated and luid points to writable storage.
        if unsafe { LookupPrivilegeValueW(std::ptr::null(), name.as_ptr(), &mut state.luid) } == 0 {
            return Err(at("LookupPrivilegeValueW", io::Error::last_os_error()));
        }
        let mut previous = TokenPrivileges {
            count: 0,
            luid: Luid { low: 0, high: 0 },
            attributes: 0,
        };
        let mut returned = 0;
        // SAFETY: both TOKEN_PRIVILEGES structures have space for one entry.
        let adjusted = unsafe {
            AdjustTokenPrivileges(
                token.0,
                0,
                &state,
                std::mem::size_of::<TokenPrivileges>() as u32,
                &mut previous,
                &mut returned,
            )
        };
        // AdjustTokenPrivileges may return success with ERROR_NOT_ALL_ASSIGNED.
        let error = unsafe { GetLastError() };
        if adjusted == 0 || error != 0 {
            return Err(at(
                "enable SeSecurityPrivilege",
                io::Error::from_raw_os_error(error as i32),
            ));
        }
        let _privilege = Privilege {
            token: &token,
            previous,
        };

        // Parse the actual native ACE sequence, excluding unused ACL tail space.
        fn sacl_aces(sd: &[u8]) -> io::Result<Vec<Vec<u8>>> {
            let offset = u32::from_le_bytes(sd[12..16].try_into().unwrap()) as usize;
            if offset == 0 {
                return Err(io::Error::other("expected a non-NULL SACL"));
            }
            let acl = sd
                .get(offset..)
                .filter(|acl| acl.len() >= 8)
                .ok_or_else(|| io::Error::other("truncated SACL"))?;
            let length = u16::from_le_bytes([acl[2], acl[3]]) as usize;
            let count = u16::from_le_bytes([acl[4], acl[5]]);
            let acl = acl
                .get(..length)
                .filter(|acl| acl.len() >= 8)
                .ok_or_else(|| io::Error::other("invalid SACL size"))?;
            let mut cursor = 8;
            let mut aces = Vec::new();
            for _ in 0..count {
                let header = acl
                    .get(cursor..cursor + 4)
                    .ok_or_else(|| io::Error::other("truncated SACL ACE header"))?;
                let size = u16::from_le_bytes([header[2], header[3]]) as usize;
                let ace = acl
                    .get(cursor..cursor + size)
                    .filter(|ace| ace.len() >= 4)
                    .ok_or_else(|| io::Error::other("invalid SACL ACE size"))?;
                aces.push(ace.to_vec());
                cursor += size;
            }
            Ok(aces)
        }

        let folder = std::env::temp_dir().join(format!("pna-acl-sacl-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let source = folder.join("source.tmp");
        let destination = folder.join("destination.tmp");
        let result = (|| {
            std::fs::write(&source, b"ACL")?;
            std::fs::write(&destination, b"ACL")?;

            // Use the native SDDL parser to create independent audit and
            // integrity-label ACEs, not bytes generated by the PNA codec.
            let sddl: Vec<u16> = "S:(AU;SA;FR;;;WD)(ML;;NW;;;ME)\0".encode_utf16().collect();
            let mut descriptor = std::ptr::null_mut();
            // SAFETY: the terminated SDDL and output pointer are valid.
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    1,
                    &mut descriptor,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(at("parse SACL fixture", io::Error::last_os_error()));
            }
            let descriptor = Descriptor(descriptor);
            let handle = open_write_acl(&source, true, true)
                .map_err(|e| at("open source for SACL write", e))?;
            // SAFETY: the descriptor is a live native self-relative descriptor.
            if unsafe {
                SetKernelObjectSecurity(
                    handle.raw().0 as *mut c_void,
                    SACL | LABEL,
                    descriptor.0.cast_const(),
                )
            } == 0
            {
                return Err(at("set native audit and label", io::Error::last_os_error()));
            }
            let handle = open_read_acl(&source, true, true)
                .map_err(|e| at("open source for SACL read", e))?;
            let audit = sacl_aces(&query(handle.raw().0, SACL).map_err(|e| at("query audit", e))?)?;
            let label =
                sacl_aces(&query(handle.raw().0, LABEL).map_err(|e| at("query label", e))?)?;
            let expected = sacl_aces(
                &query(handle.raw().0, DACL | COMPLETE_SACL)
                    .map_err(|e| at("query all SACL categories", e))?,
            )?;
            assert!(audit.iter().any(|ace| ace[0] == 0x02), "missing audit ACE");
            assert!(label.iter().any(|ace| ace[0] == 0x11), "missing label ACE");
            for ace in audit.iter().chain(&label) {
                assert!(expected.contains(ace), "combined query lost an ACE");
            }

            // The backup path may return owner/group as well as both ACLs.
            // Compare native ACE sequences, not offsets or descriptor bytes.
            const BACKUP: u32 = 0x0001_0000;
            for mask in [BACKUP, BACKUP | 3 | DACL | SACL | LABEL] {
                let observation = query_raw(handle.raw().0, mask)
                    .and_then(|sd| sacl_aces(&sd))
                    .map(|aces| aces == expected);
                eprintln!("backup query probe: mask={mask:#010x}, same_sacl={observation:?}");
            }

            // Compare the full backup descriptor with the ACL-only projection.
            // Offsets and owner/group defaulting are not ACL semantics.
            let projection = (|| -> io::Result<()> {
                let full = query_raw(handle.raw().0, BACKUP | 3 | DACL | SACL | LABEL)?;
                let only = query(handle.raw().0, DACL | SACL | LABEL)?;
                let acl_bytes = |sd: &[u8], field: usize| -> io::Result<Option<Vec<u8>>> {
                    let offset =
                        u32::from_le_bytes(sd[field..field + 4].try_into().unwrap()) as usize;
                    if offset == 0 {
                        return Ok(None);
                    }
                    let header = sd
                        .get(offset..offset + 8)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    let size = u16::from_le_bytes([header[2], header[3]]) as usize;
                    Ok(Some(
                        sd.get(offset..offset + size)
                            .ok_or(io::ErrorKind::InvalidData)?
                            .to_vec(),
                    ))
                };
                let full_control = u16::from_le_bytes([full[2], full[3]]);
                let only_control = u16::from_le_bytes([only[2], only[3]]);
                let dacl_equal = acl_bytes(&full, 16)? == acl_bytes(&only, 16)?;
                let sacl_equal = sacl_aces(&full)? == sacl_aces(&only)?;
                eprintln!(
                    "backup projection: owner_group={:?}, full_control={full_control:#06x}, only_control={only_control:#06x}, dacl_equal={dacl_equal}, sacl_equal={sacl_equal}",
                    &full[4..12]
                );
                Ok(())
            })();
            eprintln!("backup projection result: {projection:?}");

            // Independent partial-application counterexample: the target
            // already contains a label. Apply only a different audit ACL;
            // determine whether the unrequested label survives.
            let partial = folder.join("partial.tmp");
            std::fs::write(&partial, b"ACL")?;
            let partial_handle = open_write_acl(&partial, true, true)?;
            // SAFETY: descriptor and handle are live.
            if unsafe {
                SetKernelObjectSecurity(
                    partial_handle.raw().0,
                    SACL | LABEL,
                    descriptor.0.cast_const(),
                )
            } == 0
            {
                return Err(at("initialize partial target", io::Error::last_os_error()));
            }
            let audit_sddl: Vec<u16> = "S:(AU;SA;FW;;;WD)\0".encode_utf16().collect();
            let mut audit_descriptor = std::ptr::null_mut();
            // SAFETY: the SDDL is terminated and the output pointer is valid.
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    audit_sddl.as_ptr(),
                    1,
                    &mut audit_descriptor,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(at("parse alternate audit", io::Error::last_os_error()));
            }
            let audit_descriptor = Descriptor(audit_descriptor);
            // SAFETY: descriptor and handle are live.
            if unsafe {
                SetKernelObjectSecurity(
                    partial_handle.raw().0,
                    SACL,
                    audit_descriptor.0.cast_const(),
                )
            } == 0
            {
                return Err(at("apply audit only", io::Error::last_os_error()));
            }
            let partial_read = open_read_acl(&partial, true, true)?;
            let partial_audit = sacl_aces(&query(partial_read.raw().0, SACL)?)?;
            let partial_label = sacl_aces(&query(partial_read.raw().0, LABEL)?)?;
            assert_ne!(
                partial_audit, audit,
                "audit-only change did not take effect"
            );
            assert_eq!(partial_label, label, "unrequested label changed");
            eprintln!("partial SACL probe: audit changed, label preserved");

            // Project a descriptor returned by the backup API, not a synthetic
            // descriptor. Owner/group provenance is outside the ACL payload.
            let backup = query_raw(handle.raw().0, BACKUP)?;
            let mut projected = backup[..20].to_vec();
            projected[4..20].fill(0);
            let control = u16::from_le_bytes([backup[2], backup[3]]) & !0x0003;
            projected[2..4].copy_from_slice(&control.to_le_bytes());
            for field in [12usize, 16] {
                let offset =
                    u32::from_le_bytes(backup[field..field + 4].try_into().unwrap()) as usize;
                if offset == 0 {
                    continue;
                }
                let header = backup
                    .get(offset..offset + 8)
                    .ok_or_else(|| io::Error::other("truncated backup ACL header"))?;
                let size = u16::from_le_bytes([header[2], header[3]]) as usize;
                let acl = backup
                    .get(offset..offset + size)
                    .ok_or_else(|| io::Error::other("truncated backup ACL"))?;
                let new_offset = projected.len() as u32;
                projected[field..field + 4].copy_from_slice(&new_offset.to_le_bytes());
                projected.extend_from_slice(acl);
            }
            #[link(name = "advapi32")]
            unsafe extern "system" {
                fn IsValidSecurityDescriptor(descriptor: *const c_void) -> i32;
            }
            #[link(name = "ntdll")]
            unsafe extern "system" {
                fn RtlValidRelativeSecurityDescriptor(
                    descriptor: *const c_void,
                    length: u32,
                    information: u32,
                ) -> u8;
            }
            let mut aligned = vec![0u32; projected.len().div_ceil(4)];
            // SAFETY: the allocated buffer is aligned and large enough.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    projected.as_ptr(),
                    aligned.as_mut_ptr().cast::<u8>(),
                    projected.len(),
                );
            }
            let base = aligned.as_ptr().cast::<c_void>();
            // SAFETY: base points to the live aligned descriptor.
            let valid = unsafe {
                IsValidSecurityDescriptor(base) != 0
                    && RtlValidRelativeSecurityDescriptor(base, projected.len() as u32, DACL | SACL)
                        != 0
            };
            assert!(valid, "projected backup descriptor is not native-valid");
            assert_eq!(sacl_aces(&projected)?, expected);
            let mut payload = vec![3u8];
            payload.extend_from_slice(&projected);
            let projection = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
            projection.validate()?;
            eprintln!("backup projection probe: ownerless native validation passed");

            // The generic GR mask in the previous TL SDDL fixture was
            // rejected. Test the documented binary structure separately
            // from the SDDL parser and filesystem installation.
            let trust_roundtrip = |sd: &[u8]| -> io::Result<()> {
                let expected = sacl_aces(sd)?;
                if !expected.iter().any(|ace| ace[0] == 0x14) {
                    return Err(io::Error::other("no process trust label ACE"));
                }
                let mut payload = vec![2u8];
                payload.extend_from_slice(sd);
                let original = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                original.validate()?;
                let mut bytes = Vec::new();
                {
                    let mut archive = Archive::write_header(&mut bytes)?;
                    let mut builder = FileEntryBuilder::new("trust.txt".into())?;
                    builder.add_extra_chunk(original.clone().into_raw_chunk());
                    archive.add_entry(builder.build()?)?;
                    archive.finalize()?;
                }
                let mut archive = Archive::read_header(&bytes[..])?;
                let entry = archive.entries().skip_solid().next().unwrap()?;
                let decoded = entry.acl_chunk()?.expect("trust ACE in archive");
                assert_eq!(decoded, original);
                assert_eq!(sacl_aces(&decoded.payload()[1..])?, expected);
                Ok(())
            };
            // Synthetic native-layout fixture: SD, ACL, ACE header, mask,
            // then a SID with authority 19 and two subauthorities.
            let mut trust = vec![0u8; 20];
            trust[0] = 1;
            trust[2..4].copy_from_slice(&0x8010u16.to_le_bytes());
            trust[12..16].copy_from_slice(&20u32.to_le_bytes());
            trust.extend_from_slice(&[2, 0, 32, 0, 1, 0, 0, 0]);
            trust.extend_from_slice(&[0x14, 0, 24, 0]);
            trust.extend_from_slice(&0x0012_0089u32.to_le_bytes());
            trust.extend_from_slice(&[1, 2, 0, 0, 0, 0, 0, 19]);
            trust.extend_from_slice(&512u32.to_le_bytes());
            trust.extend_from_slice(&4096u32.to_le_bytes());
            let mut aligned = vec![0u32; trust.len().div_ceil(4)];
            // SAFETY: aligned has sufficient storage for trust.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    trust.as_ptr(),
                    aligned.as_mut_ptr().cast::<u8>(),
                    trust.len(),
                );
            }
            let base = aligned.as_ptr().cast::<c_void>();
            // SAFETY: the descriptor is aligned and live.
            let validity = unsafe {
                (
                    IsValidSecurityDescriptor(base) != 0,
                    RtlValidRelativeSecurityDescriptor(base, trust.len() as u32, SACL) != 0,
                )
            };
            let result = trust_roundtrip(&trust);
            eprintln!("trust binary fixture: native validity={validity:?}, PNA={result:?}");

            // MSIX can contain real TL ACEs. Inspect existing package
            // directories read-only; do not change their permissions, take
            // ownership, or attempt to restore onto any system object.
            let installed = (|| -> io::Result<usize> {
                let root = std::env::var_os("ProgramFiles")
                    .ok_or_else(|| io::Error::other("ProgramFiles unavailable"))?;
                let root = std::path::PathBuf::from(root).join("WindowsApps");
                let mut found = 0;
                let mut examined = 0;
                let mut failures = 0;
                for entry in std::fs::read_dir(root)?.take(64) {
                    let entry = entry?;
                    if !entry.file_type()?.is_dir() {
                        continue;
                    }
                    examined += 1;
                    let queried = open_read_acl(&entry.path(), false, true)
                        .and_then(|h| query(h.raw().0, PROCESS_TRUST_LABEL));
                    let Ok(sd) = queried else {
                        failures += 1;
                        continue;
                    };
                    let Ok(aces) = sacl_aces(&sd) else {
                        continue;
                    };
                    if aces.iter().any(|ace| ace[0] == 0x14) {
                        trust_roundtrip(&sd)?;
                        found += 1;
                    }
                }
                eprintln!("MSIX trust scan: examined={examined}, query failures={failures}");
                Ok(found)
            })();
            eprintln!("MSIX native trust ACE archive roundtrips: {installed:?}");

            // Test the remaining categories independently. Archive the
            // native parser's descriptor before attempting filesystem
            // application, which may require a policy or a trusted process.
            #[link(name = "advapi32")]
            unsafe extern "system" {
                fn GetSecurityDescriptorLength(descriptor: *const c_void) -> u32;
            }
            for (name, mask, ace_type, sddl) in [
                ("scope", SCOPE, 0x13, "S:(SP;;;;;S-1-17-1)"),
                (
                    "access-filter",
                    ACCESS_FILTER,
                    0x15,
                    "S:(FL;;FR;;;WD;(@User.PnaProbe == 42))",
                ),
                (
                    "process-trust",
                    PROCESS_TRUST_LABEL,
                    0x14,
                    "S:(TL;;0x00120089;;;S-1-19-512-4096)",
                ),
            ] {
                let outcome = (|| -> io::Result<()> {
                    let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
                    let mut raw = std::ptr::null_mut();
                    // SAFETY: text is terminated and raw is writable.
                    if unsafe {
                        ConvertStringSecurityDescriptorToSecurityDescriptorW(
                            text.as_ptr(),
                            1,
                            &mut raw,
                            std::ptr::null_mut(),
                        )
                    } == 0
                    {
                        return Err(at("parse category fixture", io::Error::last_os_error()));
                    }
                    let descriptor = Descriptor(raw);
                    // SAFETY: the native parser returned a live descriptor.
                    let length = unsafe { GetSecurityDescriptorLength(raw.cast_const()) } as usize;
                    if length < 20 {
                        return Err(io::Error::other("invalid native descriptor length"));
                    }
                    // SAFETY: the native API supplies the allocated descriptor length.
                    let sd = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), length) };
                    if sd[4..12] != [0; 8] {
                        return Err(io::Error::other("unexpected owner/group in fixture"));
                    }
                    let expected = sacl_aces(sd)?;
                    if !expected.iter().any(|ace| ace[0] == ace_type) {
                        return Err(io::Error::other(
                            "native parser did not produce category ACE",
                        ));
                    }
                    let mut payload = vec![2u8];
                    payload.extend_from_slice(sd);
                    let original = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                    original.validate()?;

                    let archive_roundtrip = |chunk: &AclChunk| -> io::Result<AclChunk> {
                        let mut bytes = Vec::new();
                        {
                            let mut archive = Archive::write_header(&mut bytes)?;
                            let mut builder = FileEntryBuilder::new("category.txt".into())?;
                            builder.add_extra_chunk(chunk.clone().into_raw_chunk());
                            archive.add_entry(builder.build()?)?;
                            archive.finalize()?;
                        }
                        let mut archive = Archive::read_header(&bytes[..])?;
                        let entry = archive.entries().skip_solid().next().unwrap()?;
                        let decoded = entry.acl_chunk()?.expect("category ACL in archive");
                        assert_eq!(&decoded, chunk);
                        Ok(decoded)
                    };
                    archive_roundtrip(&original)?;
                    eprintln!("{name}: native parser and PNA fixture roundtrip passed");

                    let source = folder.join(format!("{name}-source.tmp"));
                    let destination = folder.join(format!("{name}-destination.tmp"));
                    std::fs::write(&source, b"ACL")?;
                    std::fs::write(&destination, b"ACL")?;
                    let source_handle = open_write_acl(&source, true, true)?;
                    // SAFETY: descriptor is a live native descriptor. The
                    // operation is restricted to this disposable test file.
                    if unsafe {
                        SetKernelObjectSecurity(
                            source_handle.raw().0,
                            mask,
                            descriptor.0.cast_const(),
                        )
                    } == 0
                    {
                        return Err(at("install category ACE", io::Error::last_os_error()));
                    }
                    let read = open_read_acl(&source, true, true)?;
                    let native_sd = query(read.raw().0, mask)?;
                    let native_aces = sacl_aces(&native_sd)?;
                    if native_aces != expected {
                        return Err(io::Error::other("installed category ACE changed"));
                    }

                    // BACKUP alone is not a completeness oracle: the prior
                    // CI lost the actual access-filter ACE on this path.
                    // Compare explicit requests without aborting the independent
                    // archive test or the subsequent category fixtures.
                    for request in [
                        BACKUP,
                        BACKUP | mask,
                        BACKUP | 3 | DACL | COMPLETE_SACL,
                        DACL | COMPLETE_SACL,
                    ] {
                        let observed = query_raw(read.raw().0, request).map(|sd| {
                            sacl_aces(&sd).map(|aces| {
                                let types: Vec<_> = aces.iter().map(|ace| ace[0]).collect();
                                let preserved = native_aces.iter().all(|ace| aces.contains(ace));
                                (preserved, types)
                            })
                        });
                        eprintln!("{name}: query {request:#010x}: {observed:?}");
                    }
                    let combined = capture(&source, true)
                        .and_then(|chunk| {
                            chunk.ok_or_else(|| io::Error::other("missing captured ACL"))
                        })
                        .and_then(|chunk| AclChunk::from_bytes(chunk.data()))
                        .and_then(|chunk| {
                            let decoded = archive_roundtrip(&chunk)?;
                            let aces = sacl_aces(&decoded.payload()[1..])?;
                            Ok(native_aces.iter().all(|ace| aces.contains(ace)))
                        });
                    eprintln!("{name}: combined capture retains category: {combined:?}");

                    // Independently archive the category-specific native SD,
                    // even if a combined acquisition API discarded the ACE.
                    // Presence here means recorded SACL, not full acquisition.
                    let mut payload = vec![2u8];
                    payload.extend_from_slice(&native_sd);
                    let chunk = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                    chunk.validate()?;
                    let decoded = archive_roundtrip(&chunk)?;
                    let sd = &decoded.payload()[1..];
                    assert_eq!(sacl_aces(sd)?, native_aces);
                    let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                    // SAFETY: aligned has enough storage for the descriptor.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            sd.as_ptr(),
                            aligned.as_mut_ptr().cast::<u8>(),
                            sd.len(),
                        );
                    }
                    let destination_handle = open_write_acl(&destination, true, true)?;
                    // SAFETY: the archived descriptor is aligned and live.
                    if unsafe {
                        SetKernelObjectSecurity(
                            destination_handle.raw().0,
                            mask,
                            aligned.as_ptr().cast(),
                        )
                    } == 0
                    {
                        return Err(at("restore category ACE", io::Error::last_os_error()));
                    }
                    let read = open_read_acl(&destination, true, true)?;
                    assert_eq!(sacl_aces(&query(read.raw().0, mask)?)?, native_aces);
                    Ok(())
                })();
                eprintln!("{name}: native category roundtrip: {outcome:?}");
            }

            // A resource-attribute ACE has actual opaque claim data. Observe
            // fixture creation, backup retrieval, PNA roundtrip and application
            // separately; failure to install it is not a wire-format failure.
            let resource_probe = (|| -> io::Result<()> {
                let text: Vec<u16> = "S:(RA;;;;;WD;(\"PnaProbe\",TU,0,42))\0"
                    .encode_utf16()
                    .collect();
                let mut raw = std::ptr::null_mut();
                // SAFETY: text is terminated and raw is writable.
                if unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        text.as_ptr(),
                        1,
                        &mut raw,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(at("parse resource attribute", io::Error::last_os_error()));
                }
                let resource = Descriptor(raw);
                let resource_source = folder.join("resource-source.tmp");
                let resource_destination = folder.join("resource-destination.tmp");
                std::fs::write(&resource_source, b"ACL")?;
                std::fs::write(&resource_destination, b"ACL")?;
                let source_handle = open_write_acl(&resource_source, true, true)?;
                // SAFETY: resource is a live native descriptor.
                if unsafe {
                    SetKernelObjectSecurity(
                        source_handle.raw().0,
                        ATTRIBUTE,
                        resource.0.cast_const(),
                    )
                } == 0
                {
                    return Err(at("install resource attribute", io::Error::last_os_error()));
                }
                let read = open_read_acl(&resource_source, true, true)?;
                let expected = sacl_aces(&query(read.raw().0, ATTRIBUTE)?)?;
                assert!(expected.iter().any(|ace| ace[0] == 0x12));
                let backup_aces = sacl_aces(&query_raw(read.raw().0, BACKUP)?)?;
                for ace in &expected {
                    assert!(backup_aces.contains(ace), "backup lost resource ACE");
                }
                let captured = capture(&resource_source, true)?.expect("resource ACL");
                let original = AclChunk::from_bytes(captured.data())?;
                assert_eq!(original.payload()[0], 3);
                let mut archive_bytes = Vec::new();
                {
                    let mut archive = Archive::write_header(&mut archive_bytes)?;
                    let mut builder = FileEntryBuilder::new("resource.txt".into())?;
                    builder.add_extra_chunk(captured);
                    archive.add_entry(builder.build()?)?;
                    archive.finalize()?;
                }
                let mut archive = Archive::read_header(&archive_bytes[..])?;
                let entry = archive.entries().skip_solid().next().unwrap()?;
                let decoded = entry.acl_chunk()?.expect("resource ACL in archive");
                assert_eq!(decoded, original);
                let sd = &decoded.payload()[1..];
                let archived_aces = sacl_aces(sd)?;
                for ace in &expected {
                    assert!(archived_aces.contains(ace), "archive lost resource ACE");
                }
                let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                // SAFETY: aligned has enough storage for the descriptor.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        sd.as_ptr(),
                        aligned.as_mut_ptr().cast::<u8>(),
                        sd.len(),
                    );
                }
                let destination_handle = open_write_acl(&resource_destination, true, true)?;
                // SAFETY: the archived descriptor is aligned and live.
                if unsafe {
                    SetKernelObjectSecurity(
                        destination_handle.raw().0,
                        ATTRIBUTE,
                        aligned.as_ptr().cast(),
                    )
                } == 0
                {
                    return Err(at("restore resource attribute", io::Error::last_os_error()));
                }
                let read = open_read_acl(&resource_destination, true, true)?;
                assert_eq!(sacl_aces(&query(read.raw().0, ATTRIBUTE)?)?, expected);
                Ok(())
            })();
            eprintln!("resource attribute probe: {resource_probe:?}");

            // Test representation before making any filesystem changes.
            // A native SDDL parser constructs the mixed SACL without
            // requiring a sequence of category-specific setters.
            let mixed_probe = (|| -> io::Result<()> {
                const MIXED: u32 = DACL | SACL | LABEL | ATTRIBUTE | SCOPE | ACCESS_FILTER;
                let text: Vec<u16> = concat!(
                    "S:(AU;SA;FR;;;WD)(ML;;NW;;;ME)",
                    "(RA;;;;;WD;(\"PnaProbe\",TU,0,42))",
                    "(SP;;;;;S-1-17-1)",
                    "(FL;;FR;;;WD;(@User.PnaProbe == 42))",
                    "(AU;SA;FR;;;WD)\0"
                )
                .encode_utf16()
                .collect();
                let mut raw = std::ptr::null_mut();
                // SAFETY: text is terminated and raw is writable.
                if unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        text.as_ptr(),
                        1,
                        &mut raw,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(at("parse mixed descriptor", io::Error::last_os_error()));
                }
                let mixed = Descriptor(raw);
                // SAFETY: mixed owns a native self-relative descriptor.
                let length = unsafe { GetSecurityDescriptorLength(mixed.0.cast_const()) };
                if length < 20 {
                    return Err(io::Error::other("invalid mixed descriptor length"));
                }
                // SAFETY: length was supplied by the native descriptor API.
                let parsed =
                    unsafe { std::slice::from_raw_parts(mixed.0.cast::<u8>(), length as usize) };
                let expected = sacl_aces(parsed)?;
                for ace_type in [0x02, 0x11, 0x12, 0x13, 0x15] {
                    assert!(expected.iter().any(|ace| ace[0] == ace_type));
                }
                assert_eq!(expected.iter().filter(|ace| ace[0] == 2).count(), 2);

                let acl = |sd: &[u8], field: usize| -> io::Result<Vec<u8>> {
                    let offset =
                        u32::from_le_bytes(sd[field..field + 4].try_into().unwrap()) as usize;
                    if offset == 0 {
                        return Err(io::Error::other("missing mixed ACL"));
                    }
                    let header = sd
                        .get(offset..offset + 8)
                        .ok_or(io::ErrorKind::InvalidData)?;
                    let size = u16::from_le_bytes([header[2], header[3]]) as usize;
                    Ok(sd
                        .get(offset..offset + size)
                        .ok_or(io::ErrorKind::InvalidData)?
                        .to_vec())
                };

                // Reuse the source's native DACL rather than inventing an
                // access policy. Assemble only the descriptor header/offsets.
                let source_dacl = query(handle.raw().0, DACL)?;
                let expected_dacl = acl(&source_dacl, 16)?;
                let mut native = parsed[..20].to_vec();
                native[4..20].fill(0);
                let control = u16::from_le_bytes([parsed[2], parsed[3]]) | SE_DACL_PRESENT;
                native[2..4].copy_from_slice(&control.to_le_bytes());
                let sacl = acl(parsed, 12)?;
                native[12..16].copy_from_slice(&20u32.to_le_bytes());
                native.extend_from_slice(&sacl);
                let offset = native.len() as u32;
                native[16..20].copy_from_slice(&offset.to_le_bytes());
                native.extend_from_slice(&expected_dacl);

                let roundtrip = |sd: &[u8]| -> io::Result<AclChunk> {
                    let mut payload = vec![3u8];
                    payload.extend_from_slice(sd);
                    let original = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                    original.validate()?;
                    let mut bytes = Vec::new();
                    {
                        let mut archive = Archive::write_header(&mut bytes)?;
                        let mut builder = FileEntryBuilder::new("mixed.txt".into())?;
                        builder.add_extra_chunk(original.clone().into_raw_chunk());
                        archive.add_entry(builder.build()?)?;
                        archive.finalize()?;
                    }
                    let mut archive = Archive::read_header(&bytes[..])?;
                    let entry = archive.entries().skip_solid().next().unwrap()?;
                    let decoded = entry.acl_chunk()?.expect("mixed ACL in archive");
                    assert_eq!(decoded, original);
                    Ok(decoded)
                };
                let decoded = roundtrip(&native)?;
                assert_eq!(sacl_aces(&decoded.payload()[1..])?, expected);
                assert_eq!(acl(&decoded.payload()[1..], 16)?, expected_dacl);
                eprintln!("mixed representation: exact bytes, order and duplicate preserved");

                let align = |sd: &[u8]| {
                    let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                    // SAFETY: the allocation is aligned and large enough.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            sd.as_ptr(),
                            aligned.as_mut_ptr().cast::<u8>(),
                            sd.len(),
                        );
                    }
                    aligned
                };
                let aligned = align(&decoded.payload()[1..]);
                let base = aligned.as_ptr().cast::<c_void>();
                // SAFETY: base points to the live aligned descriptor.
                let validity = unsafe {
                    (
                        IsValidSecurityDescriptor(base) != 0,
                        RtlValidRelativeSecurityDescriptor(base, native.len() as u32, DACL | SACL)
                            != 0,
                    )
                };
                eprintln!("mixed native validity: {validity:?}");
                assert_eq!(validity, (true, true));

                // Apply only to disposable files. Open inspection handles
                // before application so a changed ACL cannot make the
                // verification itself fail at reopening the file.
                let mixed_source = folder.join("mixed-source.tmp");
                let mixed_destination = folder.join("mixed-destination.tmp");
                std::fs::write(&mixed_source, b"ACL")?;
                std::fs::write(&mixed_destination, b"ACL")?;
                let source_read = open_read_acl(&mixed_source, true, true)?;
                let source_write = open_write_acl(&mixed_source, true, true)?;
                let dest_read = open_read_acl(&mixed_destination, true, true)?;
                let dest_write = open_write_acl(&mixed_destination, true, true)?;
                // SAFETY: the descriptor and handle remain live.
                if unsafe { SetKernelObjectSecurity(source_write.raw().0, MIXED, base) } == 0 {
                    return Err(at("install mixed descriptor", io::Error::last_os_error()));
                }
                let observed = query(source_read.raw().0, MIXED)?;
                let observed_aces = sacl_aces(&observed)?;
                let observed_dacl = acl(&observed, 16)?;
                eprintln!(
                    "mixed native installation: SACL exact={}, DACL exact={}",
                    observed_aces == expected,
                    observed_dacl == expected_dacl
                );

                // Distinguish reordering from loss, deduplication or changed
                // ACE bytes. Counts alone cannot prove semantic preservation.
                let mut sorted_input = expected.clone();
                let mut sorted_observed = observed_aces.clone();
                sorted_input.sort();
                sorted_observed.sort();
                sorted_input.dedup();
                sorted_observed.dedup();
                let input_types: Vec<_> = expected.iter().map(|ace| ace[0]).collect();
                let observed_types: Vec<_> = observed_aces.iter().map(|ace| ace[0]).collect();
                let mut input_multiset = expected.clone();
                let mut observed_multiset = observed_aces.clone();
                input_multiset.sort();
                observed_multiset.sort();
                eprintln!(
                    "mixed native normalization: input={input_types:?}, observed={observed_types:?}, multiset_equal={}, distinct_bytes_equal={}",
                    input_multiset == observed_multiset,
                    sorted_input == sorted_observed
                );

                // A kernel-normalized source is independently a valid native
                // capture. Compare against that actual state, not a guessed
                // canonical order from the initial fixture.
                let decoded = roundtrip(&observed)?;
                let aligned = align(&decoded.payload()[1..]);
                // SAFETY: the archived descriptor and handle remain live.
                if unsafe {
                    SetKernelObjectSecurity(dest_write.raw().0, MIXED, aligned.as_ptr().cast())
                } == 0
                {
                    return Err(at("restore mixed descriptor", io::Error::last_os_error()));
                }
                let restored = query(dest_read.raw().0, MIXED)?;
                assert_eq!(sacl_aces(&restored)?, observed_aces);
                assert_eq!(acl(&restored, 16)?, observed_dacl);
                eprintln!("mixed native archive roundtrip: exact observed SACL and DACL");
                Ok(())
            })();
            eprintln!("mixed five-category archive roundtrip: {mixed_probe:?}");

            // W4: distinguish descriptor states from what the filesystem
            // actually persists. Each case starts with an audit ACE and
            // uses an independent disposable source and destination.
            let sacl_state = |sd: &[u8]| -> io::Result<(u16, Option<Vec<Vec<u8>>>)> {
                let control = u16::from_le_bytes([sd[2], sd[3]]);
                let offset = u32::from_le_bytes(sd[12..16].try_into().unwrap());
                let aces = if offset == 0 {
                    None
                } else {
                    Some(sacl_aces(sd)?)
                };
                // PRESENT, DEFAULTED, AUTO_INHERIT_REQ, AUTO_INHERITED, PROTECTED.
                Ok((control & 0x2a30, aces))
            };
            let archive_state = |sd: &[u8]| -> io::Result<AclChunk> {
                let mut payload = vec![2u8];
                payload.extend_from_slice(sd);
                let chunk = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                chunk.validate()?;
                let mut bytes = Vec::new();
                {
                    let mut archive = Archive::write_header(&mut bytes)?;
                    let mut builder = FileEntryBuilder::new("state.txt".into())?;
                    builder.add_extra_chunk(chunk.clone().into_raw_chunk());
                    archive.add_entry(builder.build()?)?;
                    archive.finalize()?;
                }
                let mut archive = Archive::read_header(&bytes[..])?;
                let entry = archive.entries().skip_solid().next().unwrap()?;
                let decoded = entry.acl_chunk()?.expect("recorded SACL state");
                assert_eq!(decoded, chunk);
                Ok(decoded)
            };
            for (name, control, empty, mask) in [
                ("absent", 0x8000u16, false, SACL),
                ("null", 0x8010, false, SACL),
                ("empty", 0x8010, true, SACL),
                ("protected-empty", 0xa010, true, SACL | PROTECTED_SACL),
            ] {
                let outcome = (|| -> io::Result<()> {
                    let mut sd = vec![0u8; 20];
                    sd[0] = 1;
                    sd[2..4].copy_from_slice(&control.to_le_bytes());
                    if empty {
                        sd[12..16].copy_from_slice(&20u32.to_le_bytes());
                        sd.extend_from_slice(&[2, 0, 8, 0, 0, 0, 0, 0]);
                    }

                    archive_state(&sd)?;
                    let requested = sacl_state(&sd)?;
                    eprintln!("{name}: SACL state archive fixture passed");

                    let source = folder.join(format!("state-{name}-source.tmp"));
                    let dest = folder.join(format!("state-{name}-dest.tmp"));
                    std::fs::write(&source, b"ACL")?;
                    std::fs::write(&dest, b"ACL")?;
                    let source_read = open_read_acl(&source, true, true)?;
                    let source_write = open_write_acl(&source, true, true)?;
                    let dest_read = open_read_acl(&dest, true, true)?;
                    let dest_write = open_write_acl(&dest, true, true)?;
                    // SAFETY: all handles and the native audit descriptor are live.
                    for h in [&source_write, &dest_write] {
                        if unsafe {
                            SetKernelObjectSecurity(h.raw().0, SACL, descriptor.0.cast_const())
                        } == 0
                        {
                            return Err(at("seed audit ACL", io::Error::last_os_error()));
                        }
                    }
                    let prior = sacl_state(&query(source_read.raw().0, SACL)?)?;
                    assert!(prior.1.as_ref().is_some_and(|aces| !aces.is_empty()));

                    let set_state = |h: *mut c_void, info: u32, sd: &[u8]| -> io::Result<()> {
                        let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                        // SAFETY: storage is aligned and large enough.
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                sd.as_ptr(),
                                aligned.as_mut_ptr().cast::<u8>(),
                                sd.len(),
                            );
                        }
                        // SAFETY: h and the aligned descriptor remain live.
                        if unsafe { SetKernelObjectSecurity(h, info, aligned.as_ptr().cast()) } == 0
                        {
                            return Err(io::Error::last_os_error());
                        }
                        Ok(())
                    };
                    set_state(source_write.raw().0, mask, &sd)
                        .map_err(|e| at("apply SACL state", e))?;
                    let observed = query(source_read.raw().0, SACL)?;
                    let state = sacl_state(&observed)?;
                    eprintln!("{name}: SACL requested={requested:?}, observed={state:?}");
                    let decoded = archive_state(&observed)?;
                    let replay_mask = if state.0 & SE_SACL_PROTECTED != 0 {
                        SACL | PROTECTED_SACL
                    } else {
                        SACL
                    };
                    set_state(dest_write.raw().0, replay_mask, &decoded.payload()[1..])
                        .map_err(|e| at("replay observed SACL state", e))?;
                    let restored = sacl_state(&query(dest_read.raw().0, SACL)?)?;
                    eprintln!(
                        "{name}: SACL observed-state restore exact={}",
                        restored == state
                    );
                    Ok(())
                })();
                eprintln!("{name}: SACL persistent state probe: {outcome:?}");
            }

            // W4: test a genuinely inherited nonempty SACL, not just
            // a synthetic descriptor with the inherited flag set.
            let inheritance = (|| -> io::Result<()> {
                let parent = folder.join("inheritance-parent");
                let other_parent = folder.join("inheritance-other-parent");
                std::fs::create_dir_all(&parent)?;
                std::fs::create_dir_all(&other_parent)?;
                let text: Vec<u16> = "S:(AU;OICISA;FR;;;WD)\0".encode_utf16().collect();
                let mut raw = std::ptr::null_mut();
                // SAFETY: the native parser receives a terminated string.
                if unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        text.as_ptr(),
                        1,
                        &mut raw,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(at(
                        "parse inheritable audit ACL",
                        io::Error::last_os_error(),
                    ));
                }
                let parent_acl = Descriptor(raw);
                let parent_handle = open_write_acl(&parent, true, true)?;
                // SAFETY: the handle and descriptor are live.
                if unsafe {
                    SetKernelObjectSecurity(parent_handle.raw().0, SACL, parent_acl.0.cast_const())
                } == 0
                {
                    return Err(at("set parent audit ACL", io::Error::last_os_error()));
                }
                let parent_read = open_read_acl(&parent, true, true)?;
                let parent_state = sacl_state(&query(parent_read.raw().0, SACL)?)?;
                eprintln!("inheritance parent observed: {parent_state:?}");
                // Use the native file-object setter as a separate propagation
                // experiment; the kernel setter alone did not yield an inherited ACE.
                let parent_sd = query(parent_read.raw().0, SACL)?;
                let offset = u32::from_le_bytes(parent_sd[12..16].try_into().unwrap()) as usize;
                if offset == 0 {
                    return Err(io::Error::other("parent SACL missing after installation"));
                }
                let mut aligned_parent = vec![0u32; parent_sd.len().div_ceil(4)];
                // SAFETY: destination allocation is aligned and large enough.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        parent_sd.as_ptr(),
                        aligned_parent.as_mut_ptr().cast::<u8>(),
                        parent_sd.len(),
                    );
                }
                // SAFETY: the queried ACL offset points into the live descriptor.
                let status = unsafe {
                    SetSecurityInfo(
                        parent_handle.raw(),
                        SE_FILE_OBJECT,
                        OBJECT_SECURITY_INFORMATION(SACL),
                        None,
                        None,
                        None,
                        Some(aligned_parent.as_ptr().cast::<u8>().add(offset).cast()),
                    )
                };
                eprintln!("inheritance file-object setter status={}", status.0);
                let source = parent.join("child.tmp");
                std::fs::write(&source, b"ACL")?;
                let read = open_read_acl(&source, true, true)?;
                let native = query(read.raw().0, SACL)?;
                let state = sacl_state(&native)?;
                // A child can receive an ACE without INHERITED_ACE being
                // set (as observed with the kernel setter). Compare bytes
                // after removing inheritance-only flags; do not infer ID.
                let mut expected_child = parent_state.1.clone().unwrap_or_default();
                for ace in &mut expected_child {
                    ace[1] &= !0x1f;
                }
                let mut actual_child = state.1.clone().unwrap_or_default();
                let inherited_mark = actual_child.iter().any(|ace| ace[1] & 0x10 != 0);
                for ace in &mut actual_child {
                    ace[1] &= !0x1f;
                }
                if expected_child.is_empty() || expected_child != actual_child {
                    return Err(io::Error::other("child did not receive parent audit ACE"));
                }
                eprintln!("inheritance child observed: {state:?}, ID={inherited_mark}");
                let combined = query(read.raw().0, DACL | COMPLETE_SACL)?;
                eprintln!(
                    "inherited SACL: control={:#06x}, combined state exact={}",
                    state.0,
                    sacl_state(&combined)? == state
                );
                let decoded = archive_state(&native)?;
                assert_eq!(sacl_state(&decoded.payload()[1..])?, state);
                let sd = &decoded.payload()[1..];
                let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                // SAFETY: the allocation is aligned and large enough.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        sd.as_ptr(),
                        aligned.as_mut_ptr().cast::<u8>(),
                        sd.len(),
                    );
                }
                for (name, target_parent) in
                    [("same-parent", &parent), ("other-parent", &other_parent)]
                {
                    let target = target_parent.join("replayed.tmp");
                    std::fs::write(&target, b"ACL")?;
                    let read = open_read_acl(&target, true, true)?;
                    let write = open_write_acl(&target, true, true)?;
                    let before = sacl_state(&query(read.raw().0, SACL)?)?;
                    // SAFETY: write and the archived descriptor remain live.
                    let status = unsafe {
                        SetKernelObjectSecurity(write.raw().0, SACL, aligned.as_ptr().cast())
                    };
                    if status == 0 {
                        eprintln!(
                            "{name}: inherited SACL replay failed: {:?}",
                            io::Error::last_os_error()
                        );
                        continue;
                    }
                    let after = sacl_state(&query(read.raw().0, SACL)?)?;
                    eprintln!(
                        "{name}: inherited SACL before={before:?}, after={after:?}, exact={}",
                        after == state
                    );
                }
                Ok(())
            })();
            eprintln!("inherited SACL native probe: {inheritance:?}");

            // Independently exercise the representation of explicit ID
            // and AUTO_INHERITED flags even when native inheritance does
            // not mark the child's ACE as inherited.
            let marked_probe = (|| -> io::Result<()> {
                let text: Vec<u16> = "S:AI(AU;IDSA;FR;;;WD)\0".encode_utf16().collect();
                let mut raw = std::ptr::null_mut();
                // SAFETY: the native parser receives a terminated string.
                if unsafe {
                    ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        text.as_ptr(),
                        1,
                        &mut raw,
                        std::ptr::null_mut(),
                    )
                } == 0
                {
                    return Err(at("parse inherited SACL flags", io::Error::last_os_error()));
                }
                let parsed = Descriptor(raw);
                // SAFETY: parsed owns a native descriptor.
                let length = unsafe { GetSecurityDescriptorLength(parsed.0.cast_const()) };
                if length < 20 {
                    return Err(io::Error::other("invalid marked descriptor length"));
                }
                // SAFETY: the native API supplies the descriptor length.
                let sd =
                    unsafe { std::slice::from_raw_parts(parsed.0.cast::<u8>(), length as usize) };
                let state = sacl_state(sd)?;
                assert_ne!(state.0 & 0x0800, 0);
                assert!(
                    state
                        .1
                        .as_ref()
                        .is_some_and(|aces| { aces.iter().any(|ace| ace[1] & 0x10 != 0) })
                );
                let decoded = archive_state(sd)?;
                assert_eq!(sacl_state(&decoded.payload()[1..])?, state);
                // SAFETY: parsed remains aligned and live.
                let valid = unsafe {
                    (
                        IsValidSecurityDescriptor(parsed.0.cast_const()) != 0,
                        RtlValidRelativeSecurityDescriptor(parsed.0.cast_const(), length, SACL)
                            != 0,
                    )
                };
                eprintln!("marked SACL archive exact, native validity={valid:?}");
                assert_eq!(valid, (true, true));
                let target = folder.join("marked-sacl.tmp");
                std::fs::write(&target, b"ACL")?;
                let read = open_read_acl(&target, true, true)?;
                let write = open_write_acl(&target, true, true)?;
                // SAFETY: the handle and descriptor are live.
                if unsafe { SetKernelObjectSecurity(write.raw().0, SACL, parsed.0.cast_const()) }
                    == 0
                {
                    return Err(at("apply marked SACL", io::Error::last_os_error()));
                }
                let observed = sacl_state(&query(read.raw().0, SACL)?)?;
                eprintln!("marked SACL requested={state:?}, observed={observed:?}");
                Ok(())
            })();
            eprintln!("marked SACL probe: {marked_probe:?}");

            // Archive the actual DACL even if the runner's parent did not
            // supply an inherited marker. Separately exercise a marked copy
            // of that descriptor, retaining the existing access policy.
            let inherited_dacl = (|| -> io::Result<()> {
                let path = folder.join("inherited-dacl.tmp");
                std::fs::write(&path, b"ACL")?;
                let read = open_read_acl(&path, true, false)?;
                let sd = query(read.raw().0, DACL)?;
                let offset = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
                let dacl_state = |sd: &[u8]| -> io::Result<(u16, Vec<Vec<u8>>)> {
                    let control = u16::from_le_bytes([sd[2], sd[3]]);
                    let mut projected = sd.to_vec();
                    projected[12..16].copy_from_slice(&sd[16..20]);
                    Ok((control, sacl_aces(&projected)?))
                };
                let (control, aces) = dacl_state(&sd)?;
                let inherited = aces.iter().filter(|ace| ace[1] & 0x10 != 0).count();
                eprintln!(
                    "native child DACL: control={control:#06x}, offset={offset}, inherited={inherited}"
                );
                if aces.is_empty() {
                    return Err(io::Error::other("empty source DACL"));
                }

                let mut marked = sd.clone();
                let marked_control = control | 0x0400; // SE_DACL_AUTO_INHERITED
                marked[2..4].copy_from_slice(&marked_control.to_le_bytes());
                marked[offset + 8 + 1] |= 0x10; // INHERITED_ACE on the first ACE

                for (name, input) in [("observed", &sd), ("marked", &marked)] {
                    let expected = dacl_state(input)?;
                    let mut payload = vec![1u8];
                    payload.extend_from_slice(input);
                    let original = AclChunk::new(pna::acl::WINDOWS_NT, payload)?;
                    original.validate()?;
                    let mut bytes = Vec::new();
                    {
                        let mut archive = Archive::write_header(&mut bytes)?;
                        let mut builder = FileEntryBuilder::new("inherited-dacl.txt".into())?;
                        builder.add_extra_chunk(original.clone().into_raw_chunk());
                        archive.add_entry(builder.build()?)?;
                        archive.finalize()?;
                    }
                    let mut archive = Archive::read_header(&bytes[..])?;
                    let entry = archive.entries().skip_solid().next().unwrap()?;
                    let decoded = entry.acl_chunk()?.expect("inherited DACL in archive");
                    assert_eq!(decoded, original);
                    assert_eq!(dacl_state(&decoded.payload()[1..])?, expected);

                    let descriptor = &decoded.payload()[1..];
                    let mut aligned = vec![0u32; descriptor.len().div_ceil(4)];
                    // SAFETY: the destination is aligned and large enough.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            descriptor.as_ptr(),
                            aligned.as_mut_ptr().cast::<u8>(),
                            descriptor.len(),
                        );
                    }
                    let base = aligned.as_ptr().cast::<c_void>();
                    // SAFETY: base points to a live aligned descriptor.
                    let valid = unsafe {
                        (
                            IsValidSecurityDescriptor(base) != 0,
                            RtlValidRelativeSecurityDescriptor(base, descriptor.len() as u32, DACL)
                                != 0,
                        )
                    };
                    eprintln!("{name}: DACL archive exact, native validity={valid:?}");
                    assert_eq!(valid, (true, true));

                    let destination = folder.join(format!("dacl-{name}-replay.tmp"));
                    std::fs::write(&destination, b"ACL")?;
                    let read = open_read_acl(&destination, true, false)?;
                    let write = open_write_acl(&destination, true, false)?;
                    let mask = if expected.0 & SE_DACL_PROTECTED != 0 {
                        DACL | PROTECTED_DACL
                    } else {
                        DACL
                    };
                    // SAFETY: the target handle and descriptor remain live.
                    if unsafe { SetKernelObjectSecurity(write.raw().0, mask, base) } == 0 {
                        eprintln!(
                            "{name}: DACL replay failed: {:?}",
                            io::Error::last_os_error()
                        );
                        continue;
                    }
                    let after = dacl_state(&query(read.raw().0, DACL)?)?;
                    eprintln!(
                        "{name}: DACL replay ACE exact={}, control {:#06x}->{:#06x}",
                        after.1 == expected.1,
                        expected.0,
                        after.0
                    );
                }
                Ok(())
            })();
            eprintln!("native and marked DACL probe: {inherited_dacl:?}");

            let captured = capture(&source, true)?.expect("captured source ACL");
            let original = AclChunk::from_bytes(captured.data())?;
            assert_eq!(
                original.payload()[0],
                3,
                "full SACL capture fell back to DACL"
            );
            assert_eq!(sacl_aces(&original.payload()[1..])?, expected);

            let mut bytes = Vec::new();
            {
                let mut archive = Archive::write_header(&mut bytes)?;
                let mut builder = FileEntryBuilder::new("sacl.txt".into())?;
                builder.add_extra_chunk(captured);
                archive.add_entry(builder.build()?)?;
                archive.finalize()?;
            }
            let mut archive = Archive::read_header(&bytes[..])?;
            let entry = archive.entries().skip_solid().next().unwrap()?;
            let decoded = entry.acl_chunk()?.expect("archived DACL and SACL");
            assert_eq!(decoded, original);
            if let Err(error) = restore(&destination, &decoded, true) {
                // The fixture succeeded with SetKernelObjectSecurity(SACL |
                // LABEL), while restore requests every SACL category via
                // SetSecurityInfo. Isolate the setter and information-mask
                // variables on fresh objects rather than dropping categories.
                let sd = &decoded.payload()[1..];
                let mut aligned = vec![0u32; sd.len().div_ceil(4)];
                // SAFETY: the allocation contains at least sd.len() bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        sd.as_ptr(),
                        aligned.as_mut_ptr().cast::<u8>(),
                        sd.len(),
                    );
                }
                let base = aligned.as_ptr().cast::<u8>();
                let dacl_offset = u32::from_le_bytes(sd[16..20].try_into().unwrap()) as usize;
                let sacl_offset = u32::from_le_bytes(sd[12..16].try_into().unwrap()) as usize;
                assert!(dacl_offset >= 20 && sacl_offset >= 20);
                // SAFETY: decoded is a validated descriptor with non-NULL ACLs.
                let dacl = Some(unsafe { base.add(dacl_offset).cast::<Win32Acl>() });
                let sacl = Some(unsafe { base.add(sacl_offset).cast::<Win32Acl>() });
                for (index, mask) in [
                    DACL | COMPLETE_SACL,
                    DACL | SACL | LABEL,
                    SACL | LABEL,
                    DACL | SACL | LABEL | ATTRIBUTE,
                    DACL | SACL | LABEL | SCOPE,
                    DACL | SACL | LABEL | PROCESS_TRUST_LABEL,
                    DACL | SACL | LABEL | ACCESS_FILTER,
                ]
                .into_iter()
                .enumerate()
                {
                    for kernel_setter in [false, true] {
                        let probe = folder.join(format!("probe-{index}-{kernel_setter}.tmp"));
                        std::fs::write(&probe, b"ACL")?;
                        let handle = open_write_acl(&probe, true, true)?;
                        // SAFETY: the descriptor and its ACL pointers remain live.
                        let status = unsafe {
                            if kernel_setter {
                                if SetKernelObjectSecurity(handle.raw().0, mask, base.cast()) == 0 {
                                    GetLastError()
                                } else {
                                    0
                                }
                            } else {
                                SetSecurityInfo(
                                    handle.raw(),
                                    SE_FILE_OBJECT,
                                    OBJECT_SECURITY_INFORMATION(mask),
                                    None,
                                    None,
                                    if mask & DACL != 0 { dacl } else { None },
                                    sacl,
                                )
                                .0
                            }
                        };
                        let observed = if status == 0 {
                            open_read_acl(&probe, true, true)
                                .and_then(|h| query(h.raw().0, DACL | COMPLETE_SACL))
                                .and_then(|sd| sacl_aces(&sd))
                                .map(|aces| aces == expected)
                        } else {
                            Ok(false)
                        };
                        eprintln!(
                            "SACL setter probe: kernel={kernel_setter}, mask={mask:#010x}, status={status}, same_sacl={observed:?}"
                        );
                    }
                }
                return Err(at("restore full ACL", error));
            }
            let after = capture(&destination, true)?.expect("restored destination ACL");
            let after = AclChunk::from_bytes(after.data())?;
            assert_eq!(after.payload()[0], 3, "restored SACL coverage missing");
            assert_eq!(
                sacl_aces(&after.payload()[1..])?,
                expected,
                "native SACL changed"
            );
            Ok(())
        })();
        let cleanup = std::fs::remove_dir_all(folder);
        // Preserve the experimental error if cleanup also fails.
        result.and(cleanup)
    }

    #[test]
    fn native_windows_file_dacl_roundtrip() -> io::Result<()> {
        let folder =
            std::env::temp_dir().join(format!("pna-acl-draft-windows-{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        let original_file = folder.join("original.tmp");
        let restored_file = folder.join("restored.tmp");
        std::fs::write(&original_file, b"ACL")?;
        std::fs::write(&restored_file, b"ACL")?;
        let result = (|| {
            let encoded = capture(&original_file, true)
                .map_err(|e| {
                    io::Error::new(e.kind(), format!("capture original Windows ACL: {e}"))
                })?
                .expect("Windows file DACL");
            use pna::{Archive, Chunk, FileEntryBuilder};
            let original = AclChunk::from_bytes(encoded.data())?;
            original.validate()?;
            let mut bytes = Vec::new();
            {
                let mut archive = Archive::write_header(&mut bytes)?;
                let mut builder = FileEntryBuilder::new("windows.txt".into())?;
                builder.add_extra_chunk(encoded);
                archive.add_entry(builder.build()?)?;
                archive.finalize()?;
            }
            let mut archive = Archive::read_header(&bytes[..])?;
            let entry = archive.entries().skip_solid().next().unwrap()?;
            let chunk = entry.acl_chunk()?.expect("aCLS in PNA file");
            assert_eq!(chunk.format_id(), pna::acl::WINDOWS_NT);
            chunk.validate()?;
            assert_eq!(chunk, original, "PNA must preserve the native ACL payload");
            restore(&restored_file, &chunk, true)
                .map_err(|e| io::Error::new(e.kind(), format!("restore Windows ACL: {e}")))?;
            let after = capture(&restored_file, true)
                .map_err(|e| {
                    io::Error::new(e.kind(), format!("capture restored Windows ACL: {e}"))
                })?
                .expect("restored Windows DACL");
            let after = AclChunk::from_bytes(after.data())?;
            assert_eq!(after.format_id(), pna::acl::WINDOWS_NT);
            after.validate()?;
            assert_eq!(
                after, original,
                "native DACL changed after PNA roundtrip onto a different file"
            );
            Ok(())
        })();
        std::fs::remove_dir_all(folder)?;
        result
    }
}
