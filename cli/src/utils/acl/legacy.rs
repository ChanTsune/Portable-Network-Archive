use crate::{
    chunk::{Ace, AcePlatform, AceWithPlatform, Flag, OwnerType, Permission},
    ext::{Acls, NormalEntryExt},
};
use pna::{
    AclChunk, Chunk, ChunkType, NormalEntry, RawChunk,
    acl::{
        DARWIN, NFS4, NfsAce, NfsPrincipal, POSIX1E, PosixAce, PosixAcl, PosixTag, WINDOWS_NT,
        encode_nfs_acl,
    },
};
use std::io;

pub(crate) fn of_entry<T>(entry: &NormalEntry<T>) -> io::Result<Option<AclChunk>>
where
    RawChunk<T>: Chunk,
{
    let mut group = None;
    for chunk in entry.extra_chunks() {
        match chunk.ty() {
            crate::chunk::faCl => {
                reject_empty_group(group.take())?;
                let platform = AcePlatform::try_from(chunk.data()).map_err(io::Error::other)?;
                group = Some((platform, false));
            }
            crate::chunk::faCe => {
                check_legacy_ace(chunk.data())?;
                let ace = AceWithPlatform::try_from(chunk.data()).map_err(io::Error::other)?;
                if let Some((platform, seen)) = &mut group
                    && ace.platform.as_ref().is_none_or(|p| p == platform)
                {
                    *seen = true;
                }
            }
            _ => {}
        }
    }
    reject_empty_group(group)?;
    let acl = entry.acl()?;
    if acl.contains_key(&AcePlatform::General) {
        return Err(refused(
            "platform-independent legacy ACL cannot select one standard model",
        ));
    }
    encode(acl)
}

fn reject_empty_group(group: Option<(AcePlatform, bool)>) -> io::Result<()> {
    if group.is_some_and(|(_, seen)| !seen) {
        return Err(refused(
            "empty legacy ACL group does not identify a recorded ACL state",
        ));
    }
    Ok(())
}

pub(crate) fn is_legacy(ty: ChunkType) -> bool {
    matches!(ty, crate::chunk::faCl | crate::chunk::faCe)
}

pub(crate) fn check_legacy_ace(data: &[u8]) -> io::Result<()> {
    let s = str::from_utf8(data).map_err(io::Error::other)?;
    let mut fields = s.rsplit(':');
    let permissions = fields.next().unwrap_or_default();
    let flags = fields.nth(3).ok_or_else(|| refused("invalid legacy ACE"))?;
    let separator = |s: &str| if s.contains(',') { ',' } else { '|' };
    if permissions.split(separator(permissions)).any(|token| {
        !token.is_empty()
            && !Permission::PERMISSION_NAME_MAP
                .iter()
                .any(|(_, names)| names.contains(&token))
    }) || flags.split(separator(flags)).any(|token| {
        !token.is_empty()
            && !Flag::FLAG_NAME_MAP
                .iter()
                .any(|(_, names)| names.contains(&token))
    }) {
        return Err(refused("unknown legacy ACL permission or flag"));
    }
    Ok(())
}

pub(crate) fn encode(acls: Acls) -> io::Result<Option<AclChunk>> {
    if acls.len() > 1 {
        return Err(refused(
            "multiple legacy ACL models cannot share one aCLS chunk",
        ));
    }
    let Some((platform, aces)) = acls.into_iter().next() else {
        return Ok(None);
    };
    let (format, payload) = match platform {
        AcePlatform::General | AcePlatform::Linux => (POSIX1E, posix(&aces)?.encode()?),
        AcePlatform::FreeBSD => {
            let posix_evidence = aces.iter().any(|ace| {
                ace.flags.contains(Flag::DEFAULT)
                    || ace.owner_type == OwnerType::Mask
                    || ace
                        .permission
                        .intersects(Permission::READ | Permission::WRITE)
            });
            let nfs_evidence = aces.iter().any(|ace| {
                !ace.allow
                    || ace.owner_type == OwnerType::Everyone
                    || !(ace.flags - Flag::DEFAULT).is_empty()
                    || !(ace.permission
                        - (Permission::READ | Permission::WRITE | Permission::EXECUTE))
                        .is_empty()
            });
            match (posix_evidence, nfs_evidence) {
                (true, false) => (POSIX1E, posix(&aces)?.encode()?),
                (false, true) => (NFS4, nfs(&aces)?),
                _ => return Err(refused("cannot determine one legacy FreeBSD ACL model")),
            }
        }
        AcePlatform::MacOs => {
            return Err(refused(
                "legacy Darwin principal names do not identify archived UUIDs",
            ));
        }
        AcePlatform::Windows => (WINDOWS_NT, windows(&aces)?),
        AcePlatform::Unknown(_) => return Err(refused("unknown legacy ACL platform")),
    };
    AclChunk::new(format, payload).map(Some)
}

pub(crate) fn equivalent(legacy: &AclChunk, current: &AclChunk) -> io::Result<bool> {
    if legacy.format_id() != current.format_id() {
        return Ok(false);
    }
    if legacy.format_id() != POSIX1E {
        return Ok(legacy == current);
    }
    let l = PosixAcl::decode(legacy.payload())?;
    let r = PosixAcl::decode(current.payload())?;
    Ok([(l.access, r.access), (l.default, r.default)]
        .into_iter()
        .all(|(mut l, mut r)| {
            l.sort_unstable_by_key(|ace| (ace.tag as u8, ace.qualifier));
            r.sort_unstable_by_key(|ace| (ace.tag as u8, ace.qualifier));
            l.len() == r.len()
                && l.iter().zip(&r).all(|(l, r)| {
                    l.tag == r.tag
                        && l.permissions == r.permissions
                        && l.qualifier == r.qualifier
                        && (l.name.is_empty() || l.name == r.name)
                })
        }))
}

fn posix(aces: &[Ace]) -> io::Result<PosixAcl> {
    let mut acl = PosixAcl::default();
    for ace in aces {
        if !ace.allow
            || !(ace.flags - Flag::DEFAULT).is_empty()
            || !(ace.permission - (Permission::READ | Permission::WRITE | Permission::EXECUTE))
                .is_empty()
        {
            return Err(refused("legacy ACE is not a POSIX.1e ACL entry"));
        }
        let tag = match &ace.owner_type {
            OwnerType::Owner => PosixTag::UserObj,
            OwnerType::OwnerGroup => PosixTag::GroupObj,
            OwnerType::Mask => PosixTag::Mask,
            OwnerType::Other => PosixTag::Other,
            OwnerType::User(_) | OwnerType::Group(_) => {
                return Err(refused(
                    "legacy POSIX principal does not identify an archived UID or GID",
                ));
            }
            OwnerType::Everyone => return Err(refused("NFSv4 Everyone is not POSIX Other")),
        };
        let permissions = (4 * u8::from(ace.permission.contains(Permission::READ)))
            | (2 * u8::from(ace.permission.contains(Permission::WRITE)))
            | u8::from(ace.permission.contains(Permission::EXECUTE));
        let entries = if ace.flags.contains(Flag::DEFAULT) {
            &mut acl.default
        } else {
            &mut acl.access
        };
        entries.push(PosixAce {
            tag,
            permissions,
            qualifier: None,
            name: Vec::new(),
        });
    }
    Ok(acl)
}

const NFS_RIGHTS: [(Permission, u32); 14] = [
    (Permission::READ_DATA, 1),
    (Permission::WRITE_DATA, 2),
    (Permission::APPEND, 4),
    (Permission::READEXTATTR, 8),
    (Permission::WRITEEXTATTR, 16),
    (Permission::EXECUTE, 32),
    (Permission::DELETE_CHILD, 64),
    (Permission::READATTR, 128),
    (Permission::WRITEATTR, 256),
    (Permission::DELETE, 0x10000),
    (Permission::READSECURITY, 0x20000),
    (Permission::WRITESECURITY, 0x40000),
    (Permission::CHOWN, 0x80000),
    (Permission::SYNC, 0x100000),
];

const INHERITANCE: [(Flag, u8); 5] = [
    (Flag::FILE_INHERIT, 1),
    (Flag::DIRECTORY_INHERIT, 2),
    (Flag::LIMIT_INHERIT, 4),
    (Flag::ONLY_INHERIT, 8),
    (Flag::INHERITED, 16),
];

fn access_mask(permissions: Permission, mapping: &[(Permission, u32)]) -> io::Result<u32> {
    let mut remaining = permissions;
    let mut result = 0;
    for &(bit, wire) in mapping {
        if permissions.contains(bit) {
            remaining.remove(bit);
            result |= wire;
        }
    }
    if remaining.is_empty() {
        Ok(result)
    } else {
        Err(refused(
            "legacy permission has no equivalent in the ACL format",
        ))
    }
}

fn inheritance(flags: Flag) -> io::Result<u8> {
    if flags.contains(Flag::DEFAULT) {
        return Err(refused(
            "POSIX default flag has no equivalent in this ACL format",
        ));
    }
    Ok(INHERITANCE
        .iter()
        .filter(|(old, _)| flags.contains(*old))
        .fold(0, |v, (_, wire)| v | wire))
}

fn nfs(aces: &[Ace]) -> io::Result<Vec<u8>> {
    if aces.iter().any(|ace| ace.owner_type == OwnerType::Everyone)
        && aces.iter().any(|ace| ace.owner_type == OwnerType::Other)
    {
        return Err(refused(
            "legacy FreeBSD ACL contains both Other and Everyone",
        ));
    }
    let mut entries = Vec::new();
    for ace in aces {
        let flags = inheritance(ace.flags)?;
        let flags = u32::from(flags & 15)
            | (u32::from(flags & 16) << 3)
            | if matches!(ace.owner_type, OwnerType::Group(_)) {
                0x40
            } else {
                0
            };
        let principal = match &ace.owner_type {
            OwnerType::Owner => NfsPrincipal::Special("OWNER@".into()),
            OwnerType::OwnerGroup => NfsPrincipal::Special("GROUP@".into()),
            OwnerType::Other | OwnerType::Everyone => NfsPrincipal::Special("EVERYONE@".into()),
            OwnerType::User(id) | OwnerType::Group(id) => {
                if id.0.parse::<u32>().is_ok() {
                    return Err(refused(
                        "legacy NFSv4 principal may be a numeric ID or a name",
                    ));
                }
                NfsPrincipal::Principal {
                    id: None,
                    name: id.0.clone(),
                }
            }
            OwnerType::Mask => return Err(refused("POSIX mask cannot be represented by NFSv4")),
        };
        entries.push(NfsAce {
            kind: u32::from(!ace.allow),
            flags,
            access_mask: access_mask(ace.permission, &NFS_RIGHTS)?,
            principal,
        });
    }
    encode_nfs_acl(&entries)
}

const WINDOWS_RIGHTS: [(Permission, u32); 16] = [
    (Permission::READ, 0x120089),
    (Permission::WRITE, 0x120116),
    (Permission::EXECUTE, 0x20),
    (Permission::DELETE, 0x10000),
    (Permission::APPEND, 4),
    (Permission::DELETE_CHILD, 0x40),
    (Permission::READATTR, 0x80),
    (Permission::WRITEATTR, 0x100),
    (Permission::READEXTATTR, 8),
    (Permission::WRITEEXTATTR, 16),
    (Permission::READSECURITY, 0x20000),
    (Permission::WRITESECURITY, 0x40000),
    (Permission::CHOWN, 0x80000),
    (Permission::SYNC, 0x100000),
    (Permission::READ_DATA, 1),
    (Permission::WRITE_DATA, 2),
];

fn windows(aces: &[Ace]) -> io::Result<Vec<u8>> {
    let mut out = vec![
        1, 0, 4, 128, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0,
    ];
    let count = u16::try_from(aces.len()).map_err(|_| refused("too many Windows ACEs"))?;
    for ace in aces {
        let sid = match ace.owner_type {
            OwnerType::Everyone => [1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0],
            OwnerType::Owner | OwnerType::OwnerGroup => {
                return Err(refused(
                    "legacy Windows ACL principal is relative to the destination owner or group",
                ));
            }
            _ => return Err(refused("legacy Windows principal lacks an archived SID")),
        };
        let mut flags = inheritance(ace.flags - Flag::DEFAULT)?;
        if ace.flags.contains(Flag::DEFAULT) {
            flags |= 8;
        }
        out.extend([u8::from(!ace.allow), flags]);
        out.extend(((8 + sid.len()) as u16).to_le_bytes());
        out.extend(access_mask(ace.permission, &WINDOWS_RIGHTS)?.to_le_bytes());
        out.extend(sid);
    }
    let size = u16::try_from(out.len() - 20)
        .map_err(|_| refused("legacy Windows ACL exceeds wire size"))?;
    out[22..24].copy_from_slice(&size.to_le_bytes());
    out[24..26].copy_from_slice(&count.to_le_bytes());
    Ok(out)
}

pub(crate) fn refused(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
