//! Native Windows extended attributes.
use super::open_path;
use pna::{ExtendedAttribute, XattrName, XattrValue};
use std::{collections::HashSet, io, path::Path};
use windows::{
    Wdk::Storage::FileSystem::{NtQueryEaFile, NtSetEaFile},
    Win32::{
        Foundation::{
            NTSTATUS, RtlNtStatusToDosError, STATUS_EAS_NOT_SUPPORTED,
            STATUS_INVALID_DEVICE_REQUEST, STATUS_NO_EAS_ON_FILE, STATUS_NO_MORE_EAS,
            STATUS_SUCCESS,
        },
        Storage::FileSystem::{FILE_READ_EA, FILE_WRITE_EA},
        System::IO::IO_STATUS_BLOCK,
    },
};

// FILE_FULL_EA_INFORMATION: offset, flags, name length, value length.
const EA_HEADER_LEN: usize = 8;
const EA_NAME_MAX_LEN: usize = u8::MAX as usize;
const EA_VALUE_MAX_LEN: usize = u16::MAX as usize;
const EA_ALIGNMENT: usize = 4;
const FILE_NEED_EA: u8 = 0x80;
const EA_BUFFER_LEN: usize =
    (EA_HEADER_LEN + EA_NAME_MAX_LEN + 1 + EA_VALUE_MAX_LEN).next_multiple_of(EA_ALIGNMENT);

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

fn decode_ea(data: &[u8]) -> io::Result<ExtendedAttribute> {
    let (header, data) = data
        .split_first_chunk::<EA_HEADER_LEN>()
        .ok_or(io::ErrorKind::InvalidData)?;
    // The query requests one entry, so NextEntryOffset must be zero.
    let [0, 0, 0, 0, flags, name_len, value_lo, value_hi] = *header else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let (name, data) = data
        .split_at_checked(usize::from(name_len))
        .ok_or(io::ErrorKind::InvalidData)?;
    let data = data.strip_prefix(&[0]).ok_or(io::ErrorKind::InvalidData)?;
    let name = std::str::from_utf8(name).map_err(|_| io::ErrorKind::InvalidData)?;
    let value_len = usize::from(u16::from_le_bytes([value_lo, value_hi]));
    let value = data.get(..value_len).ok_or(io::ErrorKind::InvalidData)?;
    Ok(ExtendedAttribute::new(
        XattrName::try_from(name).map_err(|_| io::ErrorKind::InvalidData)?,
        XattrValue::try_from(value).map_err(|_| io::ErrorKind::InvalidData)?,
    )
    .with_flags(flags))
}

pub(crate) fn get_xattrs(path: &Path, follow_links: bool) -> io::Result<Vec<ExtendedAttribute>> {
    let handle = open_path(path, FILE_READ_EA.0, follow_links)?;
    let mut buffer = EaBuffer([0; EA_BUFFER_LEN]);
    let mut result = Vec::new();
    let mut restart = true;
    loop {
        let mut iosb = IO_STATUS_BLOCK::default();
        let status = unsafe {
            NtQueryEaFile(
                handle.raw(),
                &mut iosb,
                buffer.0.as_mut_ptr().cast(),
                EA_BUFFER_LEN as u32,
                1,
                None,
                0,
                None,
                u8::from(restart),
            )
        };
        restart = false;
        if matches!(status, STATUS_NO_MORE_EAS | STATUS_NO_EAS_ON_FILE) {
            return Ok(result);
        }
        check_status(status)?;
        let bytes = buffer
            .0
            .get(..iosb.Information)
            .ok_or(io::ErrorKind::InvalidData)?;
        result.push(decode_ea(bytes)?);
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= EA_NAME_MAX_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii() && b >= 0x20 && !b"\\/:*?\"<>|,+=[];".contains(&b))
}

fn kernel_ea(name: &str) -> bool {
    const PREFIX: &str = "$Kernel.";
    name.get(..PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
}

fn is_restorable(attr: &ExtendedAttribute) -> bool {
    // An empty value in NtSetEaFile means deletion, not an empty attribute.
    valid_name(attr.name())
        && !kernel_ea(attr.name())
        && !attr.value().is_empty()
        && attr.value().len() <= EA_VALUE_MAX_LEN
        && attr.flags() & !FILE_NEED_EA == 0
}

fn encode_ea(attr: &ExtendedAttribute, buffer: &mut [u8]) -> io::Result<usize> {
    let name = attr.name().as_bytes();
    let value = attr.value();
    if !is_restorable(attr) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let value_len = value.len() as u16;
    let len = EA_HEADER_LEN + name.len() + 1 + value.len();
    let data = buffer.get_mut(..len).ok_or(io::ErrorKind::InvalidInput)?;
    let (header, data) = data.split_at_mut(EA_HEADER_LEN);
    let [value_lo, value_hi] = value_len.to_le_bytes();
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
    let (name_field, data) = data.split_at_mut(name.len());
    name_field.copy_from_slice(name);
    data[0] = 0;
    data[1..].copy_from_slice(value);
    Ok(len)
}

/// Encode a single list with aligned entries so the filesystem validates the
/// whole request before applying it.
fn encode_eas(attrs: &[&ExtendedAttribute], buffer: &mut EaBuffer) -> io::Result<usize> {
    let mut end = 0usize;
    let mut previous = None;
    for attr in attrs {
        let start = end.next_multiple_of(EA_ALIGNMENT);
        let remaining = buffer
            .0
            .get_mut(start..)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let len = encode_ea(attr, remaining)?;
        buffer.0[end..start].fill(0);
        if let Some(previous) = previous {
            let offset = (start - previous) as u32;
            buffer.0[previous..previous + 4].copy_from_slice(&offset.to_le_bytes());
        }
        previous = Some(start);
        end = start + len;
    }
    Ok(end)
}

pub(crate) fn set_xattrs(path: &Path, attrs: &[ExtendedAttribute]) -> io::Result<()> {
    let mut names = HashSet::new();
    let mut buffer = EaBuffer([0; EA_BUFFER_LEN]);
    let mut restorable = Vec::new();
    for attr in attrs {
        if !is_restorable(attr) {
            log::warn!(
                "Cannot restore extended attribute '{}' on '{}'",
                attr.name(),
                path.display()
            );
            continue;
        }
        // Windows treats EA names case-insensitively. Reject collisions before writing.
        if !names.insert(attr.name().to_ascii_uppercase()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "case-insensitive EA name collision",
            ));
        }
        restorable.push(attr);
    }
    if restorable.is_empty() {
        return Ok(());
    }
    let length = encode_eas(&restorable, &mut buffer)?;
    let handle = open_path(path, FILE_WRITE_EA.0, false)?;
    let mut iosb = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtSetEaFile(
            handle.raw(),
            &mut iosb,
            buffer.0.as_ptr().cast(),
            length as u32,
        )
    };
    check_status(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attr(name: &str, flags: u8) -> ExtendedAttribute {
        ExtendedAttribute::new(
            XattrName::try_from(name).unwrap(),
            XattrValue::try_from(b"\x00\xffvalue".as_slice()).unwrap(),
        )
        .with_flags(flags)
    }

    #[test]
    fn native_ea_restore_constraints() {
        assert!(is_restorable(&attr("EXAMPLE", FILE_NEED_EA)));
        for ea in [
            attr("", 0),
            attr("invalid/name", 0),
            attr("$kErNeL.example", 0),
            attr("EXAMPLE", 1),
            ExtendedAttribute::new(XattrName::try_from("EMPTY").unwrap(), XattrValue::default()),
            attr(&"A".repeat(EA_NAME_MAX_LEN + 1), 0),
            ExtendedAttribute::new(
                XattrName::try_from("LARGE").unwrap(),
                XattrValue::try_from(vec![0; EA_VALUE_MAX_LEN + 1]).unwrap(),
            ),
        ] {
            assert!(!is_restorable(&ea));
            assert!(encode_ea(&ea, &mut EaBuffer([0; EA_BUFFER_LEN]).0).is_err());
        }
    }

    #[test]
    fn native_ea_buffer_roundtrip() {
        let mut buffer = EaBuffer([0; EA_BUFFER_LEN]);
        for flags in [0, 0x80] {
            let ea = attr("EXAMPLE", flags);
            let len = encode_ea(&ea, &mut buffer.0).unwrap();
            assert_eq!(decode_ea(&buffer.0[..len]).unwrap(), ea);
            assert!(decode_ea(&buffer.0[..len - 1]).is_err());
        }
    }

    #[test]
    fn native_ea_list_alignment() {
        let mut buffer = EaBuffer([0; EA_BUFFER_LEN]);
        let a = attr("A", 0);
        let b = attr("SECOND", 0x80);
        let length = encode_eas(&[&a, &b], &mut buffer).unwrap();
        let offset = u32::from_le_bytes(buffer.0[..4].try_into().unwrap()) as usize;
        assert_eq!(offset % 4, 0);
        assert!(offset >= EA_HEADER_LEN + a.name().len() + 1 + a.value().len());
        let mut first = buffer.0[..offset].to_vec();
        first[..4].fill(0);
        assert_eq!(decode_ea(&first).unwrap(), a);
        assert_eq!(decode_ea(&buffer.0[offset..length]).unwrap(), b);
    }

    #[test]
    fn windows_eas_roundtrip() {
        let path = std::env::temp_dir().join(format!("pna-ea-test-{}", std::process::id()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        let _cleanup = std::mem::DropGuard::new(&path, |path| {
            let _ = std::fs::remove_file(path);
        });
        let attrs = [attr("PNA_NORMAL", 0), attr("PNA_REQUIRED", 0x80)];
        set_xattrs(&path, &attrs).unwrap();
        let actual = get_xattrs(&path, false).unwrap();
        for ea in attrs {
            assert!(actual.contains(&ea), "{actual:?}");
        }
    }
}
