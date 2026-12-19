use super::{Reader, invalid};
use std::{collections::HashSet, io};

/// POSIX.1e access control entry type.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum PosixTag {
    /// The object owner.
    UserObj,
    /// A named user.
    User,
    /// The owning group.
    GroupObj,
    /// A named group.
    Group,
    /// The group-class mask.
    Mask,
    /// Others.
    Other,
}

impl TryFrom<u8> for PosixTag {
    type Error = io::Error;

    #[inline]
    fn try_from(value: u8) -> io::Result<Self> {
        match value {
            0 => Ok(Self::UserObj),
            1 => Ok(Self::User),
            2 => Ok(Self::GroupObj),
            3 => Ok(Self::Group),
            4 => Ok(Self::Mask),
            5 => Ok(Self::Other),
            _ => Err(invalid("invalid POSIX ACL tag")),
        }
    }
}

/// An entry of a POSIX.1e access or default ACL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PosixAce {
    /// The entry type.
    pub tag: PosixTag,
    /// Permission bits (read: 4, write: 2, execute: 1).
    pub permissions: u8,
    /// Numeric UID or GID, present only for named users and groups.
    pub qualifier: Option<u64>,
    /// Principal name bytes, present only for named users and groups.
    pub name: Vec<u8>,
}

/// Recorded POSIX.1e access and default ACL components.
#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct PosixAcl {
    /// The access ACL entries, or empty when not recorded.
    pub access: Vec<PosixAce>,
    /// The default ACL entries, or empty when not recorded.
    pub default: Vec<PosixAce>,
}

impl PosixAcl {
    /// Reads a POSIX.1e ACL v1 payload.
    ///
    /// # Errors
    ///
    /// Returns an error if the payload does not encode a valid POSIX.1e ACL.
    #[inline]
    pub fn decode(payload: &[u8]) -> io::Result<Self> {
        let mut r = Reader(payload);
        let access = decode_list(&mut r)?;
        let default = decode_list(&mut r)?;
        r.finish()?;
        Ok(Self { access, default })
    }

    /// Encodes a POSIX.1e ACL v1 payload.
    ///
    /// # Errors
    ///
    /// Returns an error if a component is invalid or cannot be encoded.
    #[inline]
    pub fn encode(&self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        encode_list(&mut out, &self.access)?;
        encode_list(&mut out, &self.default)?;
        Ok(out)
    }
}

fn decode_list(r: &mut Reader<'_>) -> io::Result<Vec<PosixAce>> {
    let count = r.u32()? as usize;
    if count > r.0.len() / 2 {
        return Err(invalid("POSIX ACL count exceeds payload"));
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let tag = PosixTag::try_from(r.u8()?)?;
        let permissions = r.u8()?;
        let (qualifier, name) = if matches!(tag, PosixTag::User | PosixTag::Group) {
            let id = r.u64()?;
            let len = r.u16()? as usize;
            (Some(id), r.take(len)?.to_vec())
        } else {
            (None, Vec::new())
        };
        entries.push(PosixAce {
            tag,
            permissions,
            qualifier,
            name,
        });
    }
    validate_list(&entries)?;
    Ok(entries)
}

fn encode_list(out: &mut Vec<u8>, entries: &[PosixAce]) -> io::Result<()> {
    validate_list(entries)?;
    let count = u32::try_from(entries.len()).map_err(|_| invalid("too many POSIX ACL entries"))?;
    out.extend(count.to_be_bytes());
    for entry in entries {
        out.push(entry.tag as u8);
        out.push(entry.permissions);
        if let Some(id) = entry.qualifier {
            let length = u16::try_from(entry.name.len())
                .map_err(|_| invalid("POSIX ACL name exceeds wire size"))?;
            out.extend(id.to_be_bytes());
            out.extend(length.to_be_bytes());
            out.extend(&entry.name);
        }
    }
    Ok(())
}

fn validate_list(entries: &[PosixAce]) -> io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut singletons = [false; 6];
    let mut named = HashSet::new();
    for entry in entries {
        if entry.permissions & !7 != 0 {
            return Err(invalid("invalid POSIX ACL permissions"));
        }
        match entry.tag {
            PosixTag::User | PosixTag::Group => {
                let id = entry
                    .qualifier
                    .ok_or_else(|| invalid("missing POSIX ACL qualifier"))?;
                if !named.insert((entry.tag as u8, id)) {
                    return Err(invalid("duplicate named POSIX ACL principal"));
                }
            }
            tag => {
                let present = &mut singletons[tag as usize];
                if *present || entry.qualifier.is_some() || !entry.name.is_empty() {
                    return Err(invalid("invalid POSIX ACL singleton"));
                }
                *present = true;
            }
        }
    }
    if ![PosixTag::UserObj, PosixTag::GroupObj, PosixTag::Other]
        .iter()
        .all(|tag| singletons[*tag as usize])
        || (!named.is_empty() && !singletons[PosixTag::Mask as usize])
    {
        return Err(invalid("missing POSIX ACL singleton"));
    }
    Ok(())
}
