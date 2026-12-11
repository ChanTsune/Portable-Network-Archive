//! Windows extended-attribute helpers for test fixtures.

use pna::ExtendedAttribute;
use std::{
    fs, io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::Path,
};
use windows::{
    Wdk::Storage::FileSystem::NtSetEaFile,
    Win32::{
        Foundation::{
            HANDLE, NTSTATUS, RtlNtStatusToDosError, STATUS_EAS_NOT_SUPPORTED,
            STATUS_INVALID_DEVICE_REQUEST, STATUS_SUCCESS,
        },
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_EA},
        System::IO::IO_STATUS_BLOCK,
    },
};

// FILE_FULL_EA_INFORMATION: offset, flags, name length, value length.
const EA_HEADER_LEN: usize = 8;
const EA_ALIGNMENT: usize = 4;
const EA_BUFFER_LEN: usize =
    (EA_HEADER_LEN + u8::MAX as usize + 1 + u16::MAX as usize).next_multiple_of(EA_ALIGNMENT);

#[repr(align(4))]
struct EaBuffer([u8; EA_BUFFER_LEN]);

fn check_status(status: NTSTATUS) -> io::Result<()> {
    match status {
        STATUS_SUCCESS => Ok(()),
        STATUS_EAS_NOT_SUPPORTED | STATUS_INVALID_DEVICE_REQUEST => {
            Err(io::ErrorKind::Unsupported.into())
        }
        _ => Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        )),
    }
}

/// Writes extended attributes, including their flags, to a file or directory.
///
/// Test fixture helper mirroring the native EA format; every attribute must
/// satisfy the NTFS EA name and value limits.
pub fn set_eas(path: &Path, attrs: &[ExtendedAttribute]) -> io::Result<()> {
    let mut buffer = EaBuffer([0; EA_BUFFER_LEN]);
    let mut end = 0usize;
    let mut previous: Option<usize> = None;
    for attr in attrs {
        let start = end.next_multiple_of(EA_ALIGNMENT);
        let name = attr.name().as_bytes();
        let value = attr.value();
        let len = EA_HEADER_LEN + name.len() + 1 + value.len();
        let entry = buffer
            .0
            .get_mut(start..start + len)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let (header, entry) = entry.split_at_mut(EA_HEADER_LEN);
        let [value_lo, value_hi] = (value.len() as u16).to_le_bytes();
        header.copy_from_slice(&[
            0,
            0,
            0,
            0,
            attr.flags(),
            name.len() as u8,
            value_lo,
            value_hi,
        ]);
        let (name_field, entry) = entry.split_at_mut(name.len());
        name_field.copy_from_slice(name);
        entry[0] = 0;
        entry[1..].copy_from_slice(value);
        buffer.0[end..start].fill(0);
        if let Some(previous) = previous {
            buffer.0[previous..previous + 4]
                .copy_from_slice(&((start - previous) as u32).to_le_bytes());
        }
        previous = Some(start);
        end = start + len;
    }
    let file = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_EA.0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    let mut iosb = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtSetEaFile(
            HANDLE(file.as_raw_handle()),
            &mut iosb,
            buffer.0.as_ptr().cast(),
            end as u32,
        )
    };
    check_status(status)
}
