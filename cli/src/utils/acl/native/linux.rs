use pna::{
    AclChunk,
    acl::{POSIX1E, PosixAce, PosixAcl, PosixTag},
};
use std::{io, os::unix::fs::PermissionsExt, path::Path};

const ACCESS: &str = "system.posix_acl_access";
const DEFAULT: &str = "system.posix_acl_default";
const VERSION: [u8; 4] = 2u32.to_le_bytes();

pub(crate) fn capture(path: &Path, follow_links: bool) -> io::Result<Option<AclChunk>> {
    let metadata = if follow_links {
        path.metadata()?
    } else {
        path.symlink_metadata()?
    };
    if metadata.file_type().is_symlink() {
        return Ok(None);
    }
    let read = |name| {
        if follow_links {
            xattr::get_deref(path, name)
        } else {
            xattr::get(path, name)
        }
    };
    let access = match read(ACCESS)? {
        Some(raw) => read_xattr(&raw)?,
        None => {
            let mode = metadata.permissions().mode();
            [
                (PosixTag::UserObj, 6),
                (PosixTag::GroupObj, 3),
                (PosixTag::Other, 0),
            ]
            .map(|(tag, shift)| PosixAce {
                tag,
                permissions: ((mode >> shift) & 7) as u8,
                qualifier: None,
                name: Vec::new(),
            })
            .to_vec()
        }
    };
    let default = if metadata.is_dir() {
        read(DEFAULT)?
            .map(|raw| read_xattr(&raw))
            .transpose()?
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    AclChunk::new(POSIX1E, PosixAcl { access, default }.encode()?).map(Some)
}

pub(crate) fn restore(path: &Path, follow_links: bool, acl: &AclChunk) -> io::Result<()> {
    let metadata = if follow_links {
        path.metadata()?
    } else {
        path.symlink_metadata()?
    };
    if metadata.file_type().is_symlink() {
        return Err(super::unsupported(
            "Linux does not support ACLs on symbolic links",
        ));
    }
    let acl = PosixAcl::decode(acl.payload())?;
    if !acl.default.is_empty() && !metadata.is_dir() {
        return Err(super::unsupported("default POSIX ACL requires a directory"));
    }
    let default = write_xattr(acl.default)?;
    let access = write_xattr(acl.access)?;
    for (name, data) in [(DEFAULT, default), (ACCESS, access)] {
        if let Some(data) = data {
            if follow_links {
                xattr::set_deref(path, name, &data)?;
            } else {
                xattr::set(path, name, &data)?;
            }
        }
    }
    Ok(())
}

fn read_xattr(data: &[u8]) -> io::Result<Vec<PosixAce>> {
    let Some(data) = data.strip_prefix(&VERSION) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Linux ACL xattr header",
        ));
    };
    let (entries, remainder) = data.as_chunks::<8>();
    if !remainder.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete Linux ACL xattr entry",
        ));
    }
    entries
        .iter()
        .map(|e| {
            let tag = match u16::from_le_bytes([e[0], e[1]]) {
                1 => PosixTag::UserObj,
                2 => PosixTag::User,
                4 => PosixTag::GroupObj,
                8 => PosixTag::Group,
                16 => PosixTag::Mask,
                32 => PosixTag::Other,
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid Linux ACL tag",
                    ));
                }
            };
            let permissions = u16::from_le_bytes([e[2], e[3]]);
            if permissions & !7 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Linux ACL permissions",
                ));
            }
            let qualifier = matches!(tag, PosixTag::User | PosixTag::Group)
                .then(|| u32::from_le_bytes(e[4..].try_into().unwrap()).into());
            Ok(PosixAce {
                tag,
                permissions: permissions as u8,
                qualifier,
                name: Vec::new(),
            })
        })
        .collect()
}

fn write_xattr(mut entries: Vec<PosixAce>) -> io::Result<Option<Vec<u8>>> {
    if entries.is_empty() {
        return Ok(None);
    }
    entries.sort_unstable_by_key(|ace| (ace.tag as u8, ace.qualifier));
    let mut out = VERSION.to_vec();
    for ace in entries {
        let tag = 1u16 << (ace.tag as u8);
        let id = match ace.qualifier {
            Some(id) if id < u64::from(u32::MAX) => id as u32,
            Some(_) => {
                return Err(super::unsupported(
                    "POSIX ACL ID is outside the Linux range",
                ));
            }
            None => u32::MAX,
        };
        out.extend(tag.to_le_bytes());
        out.extend(u16::from(ace.permissions).to_le_bytes());
        out.extend(id.to_le_bytes());
    }
    Ok(Some(out))
}
