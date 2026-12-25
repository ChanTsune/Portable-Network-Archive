use super::{NFS4, Reader, invalid};
use std::io;

/// An NFSv4 principal in an access control entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NfsPrincipal {
    /// An NFS special identifier, such as `OWNER@`.
    Special(String),
    /// A named or numeric user or group, distinguished by the ACE flags.
    Principal {
        /// Numeric UID or GID, when recorded.
        id: Option<u64>,
        /// Principal name, empty when not recorded.
        name: String,
    },
}

/// An NFSv4 access control entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NfsAce {
    /// The native ACE type value.
    pub kind: u32,
    /// The native flags, including the named group bit.
    pub flags: u32,
    /// The native access mask.
    pub access_mask: u32,
    /// The principal to which the ACE applies.
    pub principal: NfsPrincipal,
}

/// Reads an NFSv4 ACL v1 payload.
///
/// # Errors
///
/// Returns an error if the layout is unsupported or the payload is malformed.
#[inline]
pub fn decode_nfs_acl(payload: &[u8]) -> io::Result<Vec<NfsAce>> {
    let mut reader = Reader(payload);
    let count = reader.u32()?;
    let mut out = Vec::new();
    read_aces(&mut reader, count, |ace| {
        out.push(NfsAce {
            kind: ace.kind,
            flags: ace.flags,
            access_mask: ace.access_mask,
            principal: match ace.principal {
                Principal::Special(s) => NfsPrincipal::Special(s.to_owned()),
                Principal::Named(id, name) => NfsPrincipal::Principal {
                    id,
                    name: name.to_owned(),
                },
            },
        });
        Ok(())
    })?;
    reader.finish()?;
    Ok(out)
}

/// Encodes an NFSv4 ACL v1 payload.
///
/// # Errors
///
/// Returns an error if the ACL cannot be represented as a PNA NFSv4 ACL.
#[inline]
pub fn encode_nfs_acl(aces: &[NfsAce]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let count = u32::try_from(aces.len()).map_err(|_| invalid("too many NFS ACL entries"))?;
    out.extend(count.to_be_bytes());
    for ace in aces {
        out.extend(ace.kind.to_be_bytes());
        out.extend(ace.flags.to_be_bytes());
        out.extend(ace.access_mask.to_be_bytes());
        match &ace.principal {
            NfsPrincipal::Special(s) => {
                out.extend(0u32.to_be_bytes());
                write_xdr_string(&mut out, s)?;
            }
            NfsPrincipal::Principal { id, name } => {
                if id.is_none() && name.is_empty() {
                    return Err(invalid("missing NFS ACL principal identity"));
                }
                out.extend(1u32.to_be_bytes());
                out.extend(u32::from(id.is_some()).to_be_bytes());
                if let Some(id) = id {
                    out.extend(id.to_be_bytes());
                }
                write_xdr_string(&mut out, name)?;
            }
        }
    }
    Ok(out)
}

fn write_xdr_string(out: &mut Vec<u8>, value: &str) -> io::Result<()> {
    let len = u32::try_from(value.len()).map_err(|_| invalid("NFS ACL name exceeds wire size"))?;
    out.extend(len.to_be_bytes());
    out.extend(value.as_bytes());
    out.extend(&[0; 3][..padding(value.len())]);
    Ok(())
}

fn padding(len: usize) -> usize {
    (4 - len % 4) % 4
}

fn read_xdr_string<'a>(reader: &mut Reader<'a>) -> io::Result<&'a str> {
    let len = reader.u32()? as usize;
    let s = str::from_utf8(reader.take(len)?).map_err(|_| invalid("invalid NFS ACL UTF-8"))?;
    if reader.take(padding(len))?.iter().any(|byte| *byte != 0) {
        return Err(invalid("nonzero NFS ACL XDR padding"));
    }
    Ok(s)
}

enum Principal<'a> {
    Special(&'a str),
    Named(Option<u64>, &'a str),
}

struct Ace<'a> {
    kind: u32,
    flags: u32,
    access_mask: u32,
    principal: Principal<'a>,
}

fn read_aces(
    reader: &mut Reader<'_>,
    count: u32,
    mut visit: impl FnMut(Ace<'_>) -> io::Result<()>,
) -> io::Result<()> {
    for _ in 0..count {
        let kind = reader.u32()?;
        let flags = reader.u32()?;
        let access_mask = reader.u32()?;
        let principal = match reader.u32()? {
            0 => Principal::Special(read_xdr_string(reader)?),
            1 => {
                let id = match reader.u32()? {
                    0 => None,
                    1 => Some(reader.u64()?),
                    _ => return Err(invalid("invalid NFS ACL ID discriminator")),
                };
                let name = read_xdr_string(reader)?;
                if id.is_none() && name.is_empty() {
                    return Err(invalid("missing NFS ACL principal identity"));
                }
                Principal::Named(id, name)
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "unknown NFS ACL principal layout",
                ));
            }
        };
        visit(Ace {
            kind,
            flags,
            access_mask,
            principal,
        })?;
    }
    Ok(())
}

pub(super) fn validate(format: u16, payload: &[u8]) -> io::Result<()> {
    let mut reader = Reader(payload);
    if format == NFS4 {
        let count = reader.u32()?;
        read_aces(&mut reader, count, |_| Ok(()))?;
    } else {
        for sacl in [false, true] {
            reader.u32()?;
            let count = reader.u32()?;
            if count != u32::MAX {
                read_aces(&mut reader, count, |ace| {
                    if ace.kind <= 3 && (ace.kind >= 2) != sacl {
                        return Err(invalid("NFSv4.1 ACE type in the wrong ACL component"));
                    }
                    Ok(())
                })?;
            }
        }
    }
    reader.finish()
}
