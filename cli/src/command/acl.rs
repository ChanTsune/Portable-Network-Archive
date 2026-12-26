use crate::{
    chunk::{Ace, AcePlatform, Flag, Identifier, OwnerType, Permission},
    cli::{ArchiveFileArgs, FileOperands, PasswordArgs, SolidEntriesTransformStrategyArgs},
    command::{
        Command, ask_password,
        core::{
            SplitArchiveReader, Umask, collect_split_archives, resolve_rewrite_output,
            rewrite::{EntryTransform, execute_archive_transform},
        },
    },
    ext::{Acls, NormalEntryExt},
    utils::{GlobPatterns, acl::legacy},
};
use clap::{ArgAction, ArgGroup, Parser, ValueHint};
use nom::{
    Parser as _,
    branch::alt,
    bytes::complete::{tag, take_while},
    character::complete::char,
    combinator::{map, opt},
};
use pna::{AclChunk, Chunk, ChunkType, NormalEntry, RawChunk, ReadOptions};
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    fs, io,
    path::PathBuf,
    str::FromStr,
};

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[command(args_conflicts_with_subcommands = true, arg_required_else_help = true)]
pub(crate) struct AclCommand {
    #[command(subcommand)]
    command: AclCommands,
}

impl Command for AclCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        match self.command {
            AclCommands::Get(cmd) => cmd.execute(ctx),
            AclCommands::Set(cmd) => cmd.execute(ctx),
        }
    }
}

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[allow(clippy::large_enum_variant)]
pub(crate) enum AclCommands {
    #[command(about = "Get acl of entries")]
    Get(GetAclCommand),
    #[command(about = "Set acl of entries")]
    Set(SetAclCommand),
}

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) struct GetAclCommand {
    #[arg(long, help = "Display specified ACL platform", value_delimiter = ',')]
    platform: Vec<AcePlatform>,
    #[arg(short, long, help = "List numeric user and group IDs")]
    numeric: bool,
    #[command(flatten)]
    archive: ArchiveFileArgs,
    #[command(flatten)]
    files: FileOperands,
    #[command(flatten)]
    password: PasswordArgs,
}

impl Command for GetAclCommand {
    #[inline]
    fn execute(self, _ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        archive_get_acl(self)
    }
}

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[command(
    group(ArgGroup::new("set-flags").args(["set", "modify"])),
    group(ArgGroup::new("restore-source").args(["restore", "restore_from_stdin"])),
)]
pub(crate) struct SetAclCommand {
    #[command(flatten)]
    archive: ArchiveFileArgs,
    #[command(flatten)]
    files: FileOperands,
    #[arg(
        long,
        value_name = "ENTRIES",
        value_parser = AclEntries::updates,
        help = "Replace the ACL with comma-separated entries (e.g. 'u::rwx,g::r-x,o::---'). Separate permissions with '|'"
    )]
    set: Option<AclEntries>,
    #[arg(
        short = 'm',
        long,
        value_name = "ENTRIES",
        value_parser = AclEntries::updates,
        help = "Add or modify comma-separated ACL entries. Separate permissions with '|'"
    )]
    modify: Option<AclEntries>,
    #[arg(
        short = 'x',
        long,
        value_name = "ENTRIES",
        value_parser = AclEntries::removals,
        help = "Remove comma-separated ACL entries without permissions (e.g. 'u:alice,g:staff')"
    )]
    remove: Option<AclEntries>,
    #[arg(
        long,
        help = "Target ACL platform",
        default_value_t = AcePlatform::General
    )]
    platform: AcePlatform,
    #[arg(
        long,
        help = "Restore an ACL dump from a file. Use one entry per line and '|' between permissions or flags",
        value_hint = ValueHint::FilePath
    )]
    restore: Option<PathBuf>,
    #[arg(
        long,
        help = "Restore a permission backup created by `pna acl get *` or similar from standard input"
    )]
    restore_from_stdin: bool,
    #[arg(long, help = "Output file path", value_hint = ValueHint::FilePath)]
    output: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "no_overwrite",
        help = "Overwrite the output file (rewrite in place when --output is omitted)"
    )]
    overwrite: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        help = "Do not overwrite output file. This is the inverse option of --overwrite",
        requires = "output"
    )]
    no_overwrite: (),
    #[command(flatten)]
    transform_strategy: SolidEntriesTransformStrategyArgs,
    #[command(flatten)]
    password: PasswordArgs,
}

impl Command for SetAclCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        archive_set_acl(self, ctx.umask())
    }
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct AclEntries(Vec<AclEntry>);

impl FromStr for AclEntries {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.split(',')
            .map(|entry| {
                if entry.is_empty() {
                    return Err("empty ACL entry".into());
                }
                entry.parse()
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }
}

impl AclEntries {
    fn updates(s: &str) -> Result<Self, String> {
        let entries = Self::from_str(s)?;
        if entries.0.iter().any(|entry| entry.permissions.is_none()) {
            return Err(
                "each ACL entry requires permissions. Use '|' between permissions and ',' between entries".into(),
            );
        }
        Ok(entries)
    }

    fn removals(s: &str) -> Result<Self, String> {
        let entries = Self::from_str(s)?;
        if entries.0.iter().any(|entry| entry.permissions.is_some()) {
            return Err("omit permissions when removing ACL entries".into());
        }
        Ok(entries)
    }
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct AclEntry {
    default: bool,
    allow: Option<bool>,
    owner: OwnerType,
    permissions: Option<Vec<String>>,
}

impl AclEntry {
    fn is_match(&self, ace: &Ace) -> bool {
        if self.default != ace.flags.contains(Flag::DEFAULT) {
            return false;
        }
        if self.owner != ace.owner_type {
            return false;
        }
        if let Some(allow) = self.allow
            && allow != ace.allow
        {
            return false;
        }
        true
    }

    fn to_ace(&self) -> Ace {
        Ace {
            flags: if self.default {
                Flag::DEFAULT
            } else {
                Flag::empty()
            },
            owner_type: self.owner.clone(),
            allow: self.allow.unwrap_or(true),
            permission: if let Some(permissions) = &self.permissions {
                let permissions: HashSet<_> =
                    HashSet::from_iter(permissions.iter().map(|it| it.as_str()));
                let mut permission = Permission::empty();
                for (f, names) in Permission::PERMISSION_NAME_MAP {
                    if names.iter().any(|it| permissions.contains(it)) {
                        permission.insert(*f);
                    }
                }
                permission
            } else {
                Permission::empty()
            },
        }
    }
}

impl FromStr for AclEntry {
    type Err = String;

    /// `"[d[efault]:] [u[ser]:]uid [:(allow|deny)] [:perms]"`
    /// `"[d[efault]:] g[roup]:gid [:(allow|deny)] [:perms]"`
    /// `"[d[efault]:] m[ask][:] [:(allow|deny)] [:perms]"`
    /// `"[d[efault]:] o[ther][:] [:(allow|deny)] [:perms]"`
    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        fn kw_default(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('d'), opt(tag("efault"))).parse(s)
        }
        fn kw_allow(s: &str) -> nom::IResult<&str, &str> {
            tag("allow").parse(s)
        }
        fn kw_deny(s: &str) -> nom::IResult<&str, &str> {
            tag("deny").parse(s)
        }
        fn kw_user(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('u'), opt(tag("ser"))).parse(s)
        }
        fn kw_group(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('g'), opt(tag("roup"))).parse(s)
        }
        fn kw_other(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('o'), opt(tag("ther"))).parse(s)
        }
        fn kw_everyone(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('e'), opt(tag("veryone"))).parse(s)
        }
        fn kw_mask(s: &str) -> nom::IResult<&str, (char, Option<&str>)> {
            (char('m'), opt(tag("ask"))).parse(s)
        }
        static RWX: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
            Regex::from_str("^([\\-r]?)([\\-w]?)([\\-x]?)$").expect("invalid 'rwx' regex")
        });
        let (p, v) = map(
            (
                opt(map((kw_default, char(':')), |_| true)),
                alt((
                    map((kw_other, opt(char(':'))), |_| OwnerType::Other),
                    map((kw_everyone, opt(char(':'))), |_| OwnerType::Everyone),
                    map((kw_mask, opt(char(':'))), |_| OwnerType::Mask),
                    map(
                        (kw_group, char(':'), take_while(|c| c != ':')),
                        |(_, _, gid)| {
                            if gid.is_empty() {
                                OwnerType::OwnerGroup
                            } else {
                                OwnerType::Group(Identifier(gid.into()))
                            }
                        },
                    ),
                    map(
                        (opt((kw_user, char(':'))), take_while(|c| c != ':')),
                        |(_, uid)| {
                            if uid.is_empty() {
                                OwnerType::Owner
                            } else {
                                OwnerType::User(Identifier(uid.into()))
                            }
                        },
                    ),
                )),
                map(
                    opt((
                        char(':'),
                        alt((map(kw_allow, |_| true), map(kw_deny, |_| false))),
                    )),
                    |a| a.map(|(_, a)| a),
                ),
                opt(map(
                    (char(':'), take_while(|_| true)),
                    |(_, c): (_, &str)| {
                        if c.is_empty() {
                            Vec::new()
                        } else {
                            c.split('|')
                                .flat_map(|it| {
                                    if !it.is_empty()
                                        && let Some(cap) = RWX.captures(it)
                                    {
                                        cap.iter()
                                            .skip(1)
                                            .flatten()
                                            .map(|it| it.as_str().to_string())
                                            .filter(|it| !it.is_empty() && *it != "-")
                                            .collect()
                                    } else {
                                        vec![it.to_string()]
                                    }
                                })
                                .collect()
                        }
                    },
                )),
            ),
            |(d, owner, allow, permissions)| AclEntry {
                default: d.unwrap_or_default(),
                allow,
                owner,
                permissions,
            },
        )
        .parse_complete(s)
        .map_err(|it| it.to_string())?;
        if !p.is_empty() {
            return Err(format!("unexpected value: {p}"));
        }
        if let Some(permissions) = &v.permissions {
            for permission in permissions {
                if !Permission::PERMISSION_NAME_MAP
                    .iter()
                    .any(|(_, names)| names.contains(&permission.as_str()))
                {
                    return Err(format!("unknown ACL permission: {permission}"));
                }
            }
        }
        Ok(v)
    }
}

#[hooq::hooq(anyhow)]
fn archive_get_acl(args: GetAclCommand) -> anyhow::Result<()> {
    let password = ask_password(args.password)?;
    if args.files.files.is_empty() {
        return Ok(());
    }
    let files = args.files.files;
    let mut globs = GlobPatterns::new(files.iter().map(|it| it.as_str()))?;
    let platforms = args.platform.into_iter().collect::<HashSet<_>>();
    let numeric_owner = args.numeric;

    let mut source = SplitArchiveReader::new(collect_split_archives(args.archive.file)?)?;
    let read_options = ReadOptions::with_password(password.as_deref());

    source.for_each_entry(
        &read_options,
        #[hooq::skip_all]
        |entry| {
            let entry = entry?;
            let name = entry.name();
            if globs.matches_any(name) {
                let ownership = crate::ext::ResolvedOwnership::from_metadata(entry.metadata());
                println!("# file: {name}");
                if ownership.is_empty() {
                    println!("# owner: ");
                    println!("# group: ");
                } else {
                    println!("# owner: {}", ownership.owner_display(numeric_owner));
                    println!("# group: {}", ownership.group_display(numeric_owner));
                }
                let current = entry.acl_chunk()?;
                let display = match current {
                    Some(acl) if acl.is_supported() => {
                        if platforms.is_empty()
                            || platforms.iter().any(|p| legacy::matches_platform(&acl, p))
                        {
                            match legacy::view(&acl)? {
                                Some((platform, entries)) => HashMap::from([(platform, entries)]),
                                None => {
                                    println!("# aCLS: {}", const_hex::display(&acl.to_bytes()));
                                    Acls::new()
                                }
                            }
                        } else {
                            Acls::new()
                        }
                    }
                    unknown => {
                        let acls = entry
                            .acl()?
                            .into_iter()
                            .filter(|(platform, _)| {
                                platforms.is_empty() || platforms.contains(platform)
                            })
                            .collect::<Acls>();
                        if acls.is_empty()
                            && platforms.is_empty()
                            && let Some(acl) = unknown
                        {
                            println!("# aCLS: {}", const_hex::display(&acl.to_bytes()));
                        }
                        acls
                    }
                };
                for (platform, acl) in display {
                    println!("# platform: {platform}");
                    for ace in acl {
                        println!("{ace}");
                    }
                }
                println!();
            }
            Ok(())
        },
    )?;
    globs.ensure_all_matched()?;
    Ok(())
}

#[hooq::hooq(anyhow)]
fn archive_set_acl(args: SetAclCommand, umask: Umask) -> anyhow::Result<()> {
    let password = ask_password(args.password)?;
    let files = args.files.files;
    let set_strategy = if args.restore_from_stdin {
        SetAclsStrategy::Restore(parse_acl_dump(io::stdin().lock())?)
    } else if let Some(path) = args.restore.as_deref() {
        SetAclsStrategy::Restore(parse_acl_dump(io::BufReader::new(fs::File::open(path)?))?)
    } else if files.is_empty() {
        return Ok(());
    } else {
        let globs = GlobPatterns::new(files.iter().map(|it| it.as_str()))?;
        SetAclsStrategy::Apply {
            globs,
            set: args.set,
            modify: args.modify,
            remove: args.remove,
            platform: args.platform,
        }
    };

    let destination = resolve_rewrite_output(&args.archive.file, args.output, args.overwrite)?;
    execute_archive_transform(
        &args.archive.file,
        destination,
        umask,
        password.as_deref(),
        args.transform_strategy.strategy(),
        set_strategy,
    )
}

#[allow(clippy::large_enum_variant)]
enum SetAclsStrategy<'s> {
    Restore(HashMap<String, DumpAcl>),
    Apply {
        globs: GlobPatterns<'s>,
        set: Option<AclEntries>,
        modify: Option<AclEntries>,
        remove: Option<AclEntries>,
        platform: AcePlatform,
    },
}

impl SetAclsStrategy<'_> {
    /// The patterns the requested entries were selected with, or `None` when the strategy
    /// selects entries by name.
    #[inline]
    fn globs(&self) -> Option<&GlobPatterns<'_>> {
        match self {
            Self::Apply { globs, .. } => Some(globs),
            Self::Restore(_) => None,
        }
    }

    fn transform_entry<T>(&mut self, entry: NormalEntry<T>) -> io::Result<NormalEntry<T>>
    where
        T: Clone,
        RawChunk<T>: Chunk + From<RawChunk>,
    {
        let replacement = match self {
            Self::Restore(restore) => {
                let Some(acl) = restore.get(entry.name().as_str()) else {
                    return Ok(entry);
                };
                if let Some(raw) = &acl.raw {
                    Some(raw.clone())
                } else {
                    legacy::encode(acl.legacy.clone())?
                }
            }
            Self::Apply {
                globs,
                set,
                modify,
                remove,
                platform,
            } => {
                if !globs.matches_any(entry.name())
                    || [set.as_ref(), modify.as_ref(), remove.as_ref()]
                        .iter()
                        .all(|it| it.is_none())
                {
                    return Ok(entry);
                }
                let mut existing = entry.acl()?;
                let mut platform = platform.clone();
                if let Some(current) = entry.acl_chunk()? {
                    if platform != AcePlatform::General
                        && !legacy::matches_platform(&current, &platform)
                    {
                        return Err(legacy::refused(
                            "requested ACL platform differs from the recorded model",
                        ));
                    }
                    let Some((p, entries)) = legacy::view(&current)? else {
                        return Err(legacy::refused(
                            "recorded ACL cannot be represented in editable ACL text",
                        ));
                    };
                    platform = p;
                    existing = HashMap::from([(platform.clone(), entries)]);
                } else if platform == AcePlatform::General && existing.len() == 1 {
                    platform = existing.keys().next().unwrap().clone();
                }
                let mut modified = transform_acl(
                    existing,
                    &platform,
                    set.as_ref(),
                    modify.as_ref(),
                    remove.as_ref(),
                );
                modified.retain(|_, entries| !entries.is_empty());
                legacy::encode(modified)?
            }
        };
        let current = entry.acl_chunk()?;
        let old = legacy::of_entry(&entry)?;
        if let (Some(old), Some(current)) = (old, current.as_ref())
            && !legacy::equivalent(&old, current)?
        {
            return Err(legacy::refused("existing aCLS and legacy ACL do not agree"));
        }
        if current.as_ref().is_some_and(|acl| !acl.is_supported()) {
            return Err(legacy::refused("unsupported ACL cannot be edited"));
        }
        let extra = entry
            .extra_chunks()
            .iter()
            .filter(|chunk| chunk.ty() != ChunkType::aCLS && !legacy::is_legacy(chunk.ty()))
            .cloned()
            .chain(replacement.map(|acl| acl.into_raw_chunk().into()))
            .collect::<Vec<_>>();
        Ok(entry.with_extra_chunks(extra))
    }
}

impl EntryTransform for SetAclsStrategy<'_> {
    fn transform<'d>(
        &mut self,
        entry: NormalEntry<Cow<'d, [u8]>>,
    ) -> io::Result<Option<NormalEntry<Cow<'d, [u8]>>>> {
        let name = entry.name().to_string();
        self.transform_entry(entry)
            .map(Some)
            .map_err(|e| io::Error::new(e.kind(), format!("cannot edit ACL for '{name}': {e}")))
    }

    fn patterns(&self) -> Option<&GlobPatterns<'_>> {
        self.globs()
    }
}

fn transform_acl(
    mut acls: Acls,
    platform: &AcePlatform,
    set: Option<&AclEntries>,
    modify: Option<&AclEntries>,
    remove: Option<&AclEntries>,
) -> Acls {
    let acl = acls.entry(platform.clone()).or_default();

    if let Some(set) = set {
        acl.clear();
        acl.extend(set.0.iter().map(AclEntry::to_ace));
    }
    for modify in modify.into_iter().flat_map(|entries| &entries.0) {
        let ace = modify.to_ace();
        let item = acl.iter_mut().find(|it| modify.is_match(it));
        if let Some(item) = item {
            log::debug!("Modifying ace {item} to {ace}");
            item.permission = ace.permission;
        } else {
            log::debug!("Adding ace {ace} ");
            acl.push(ace);
        }
    }
    if let Some(remove) = remove {
        acl.retain(|ace| !remove.0.iter().any(|entry| entry.is_match(ace)));
    }
    acls
}

#[derive(Default)]
struct DumpAcl {
    legacy: Acls,
    raw: Option<AclChunk>,
}

fn parse_acl_dump(reader: impl io::BufRead) -> io::Result<HashMap<String, DumpAcl>> {
    let mut result = HashMap::<String, DumpAcl>::new();
    let mut current_file = None;
    let mut current_platform = AcePlatform::General;
    let mut empty_group = false;
    let empty = || legacy::refused("ACL dump contains an empty platform group");
    for line in reader.lines() {
        let line = line?;
        if line.is_empty() || line.starts_with("# owner: ") || line.starts_with("# group: ") {
            continue;
        }
        if let Some(path) = line.strip_prefix("# file: ") {
            if empty_group {
                return Err(empty());
            }
            current_file = Some(path.to_owned());
            current_platform = AcePlatform::General;
        } else if let Some(platform) = line.strip_prefix("# platform: ") {
            if empty_group || current_file.is_none() {
                return Err(empty());
            }
            empty_group = true;
            current_platform = AcePlatform::from_str(platform).expect("Infallible error occurred");
        } else if let Some(file) = &current_file {
            let dst = result.entry(file.clone()).or_default();
            if let Some(raw) = line.strip_prefix("# aCLS: ") {
                let bytes = const_hex::decode(raw).map_err(io::Error::other)?;
                let acl = AclChunk::from_bytes(&bytes)?;
                if empty_group
                    || !acl.is_supported()
                    || !dst.legacy.is_empty()
                    || dst.raw.replace(acl).is_some()
                {
                    return Err(legacy::refused(
                        "ACL dump contains unsupported or conflicting representations",
                    ));
                }
            } else {
                if dst.raw.is_some() {
                    return Err(legacy::refused(
                        "ACL dump contains conflicting representations",
                    ));
                }
                legacy::check_dump_ace(&line)?;
                empty_group = false;
                let ace = Ace::from_str(&line).map_err(io::Error::other)?;
                dst.legacy
                    .entry(current_platform.clone())
                    .or_default()
                    .push(ace);
            }
        }
    }
    if empty_group {
        return Err(empty());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_acl_user() {
        assert_eq!(
            AclEntry::from_str("uname").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::User(Identifier("uname".into())),
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("user:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Owner,
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("uname:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::User(Identifier("uname".into())),
                permissions: Some(Vec::new()),
            }
        );
    }

    #[test]
    fn parse_acl_group() {
        assert_eq!(
            AclEntry::from_str("g:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::OwnerGroup,
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("group:gname").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Group(Identifier("gname".into())),
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("g::").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::OwnerGroup,
                permissions: Some(Vec::new()),
            }
        );
        assert_eq!(
            AclEntry::from_str("group:gname:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Group(Identifier("gname".into())),
                permissions: Some(Vec::new()),
            }
        );
    }

    #[test]
    fn parse_acl_mask() {
        assert_eq!(
            AclEntry::from_str("m:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Mask,
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("mask:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Mask,
                permissions: None,
            }
        );
    }

    #[test]
    fn parse_acl_everyone() {
        for source in ["e:", "everyone:"] {
            assert_eq!(
                AclEntry::from_str(source).unwrap(),
                AclEntry {
                    default: false,
                    allow: None,
                    owner: OwnerType::Everyone,
                    permissions: None,
                }
            );
        }
    }

    #[test]
    fn parse_acl_other() {
        assert_eq!(
            AclEntry::from_str("o:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Other,
                permissions: None,
            }
        );
        assert_eq!(
            AclEntry::from_str("other:").unwrap(),
            AclEntry {
                default: false,
                allow: None,
                owner: OwnerType::Other,
                permissions: None,
            }
        );
    }

    #[test]
    fn parse_acl_rwx() {
        assert_eq!(
            AclEntry::from_str("d:u::rwx").unwrap(),
            AclEntry {
                default: true,
                allow: None,
                owner: OwnerType::Owner,
                permissions: Some(vec!["r".into(), "w".into(), "x".into()]),
            }
        );
        assert_eq!(
            AclEntry::from_str("d:u::rw-").unwrap(),
            AclEntry {
                default: true,
                allow: None,
                owner: OwnerType::Owner,
                permissions: Some(vec!["r".into(), "w".into()]),
            }
        );
        assert_eq!(
            AclEntry::from_str("d:u::r-x").unwrap(),
            AclEntry {
                default: true,
                allow: None,
                owner: OwnerType::Owner,
                permissions: Some(vec!["r".into(), "x".into()]),
            }
        );
        assert_eq!(
            AclEntry::from_str("d:u::-w-").unwrap(),
            AclEntry {
                default: true,
                allow: None,
                owner: OwnerType::Owner,
                permissions: Some(vec!["w".into()]),
            }
        );
        assert_eq!(
            AclEntry::from_str("d:u::---").unwrap(),
            AclEntry {
                default: true,
                allow: None,
                owner: OwnerType::Owner,
                permissions: Some(vec![]),
            }
        );
    }

    #[test]
    fn transform_acl_set() {
        let mut acls = Acls::new();
        acls.insert(
            AcePlatform::Linux,
            vec![Ace {
                flags: Flag::empty(),
                owner_type: OwnerType::Owner,
                allow: true,
                permission: Permission::READ,
            }],
        );

        let actual = transform_acl(
            acls,
            &AcePlatform::Linux,
            Some(&AclEntries::from_str("u::rw-").unwrap()),
            None,
            None,
        );
        let expected = {
            let mut acls = Acls::new();
            acls.insert(
                AcePlatform::Linux,
                vec![Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::Owner,
                    allow: true,
                    permission: Permission::READ | Permission::WRITE,
                }],
            );
            acls
        };

        assert_eq!(actual, expected);
    }

    #[test]
    fn transform_acl_add() {
        let acls = Acls::new();
        let actual = transform_acl(
            acls,
            &AcePlatform::Linux,
            None,
            Some(&AclEntries::from_str("u::rw-").unwrap()),
            None,
        );
        let expected = {
            let mut acls = Acls::new();
            acls.insert(
                AcePlatform::Linux,
                vec![Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::Owner,
                    allow: true,
                    permission: Permission::READ | Permission::WRITE,
                }],
            );
            acls
        };

        assert_eq!(actual, expected);
    }

    #[test]
    fn transform_acl_modify() {
        let mut acls = Acls::new();
        acls.insert(
            AcePlatform::Linux,
            vec![Ace {
                flags: Flag::empty(),
                owner_type: OwnerType::Owner,
                allow: true,
                permission: Permission::READ,
            }],
        );
        let actual = transform_acl(
            acls,
            &AcePlatform::Linux,
            None,
            Some(&AclEntries::from_str("u::rwx").unwrap()),
            None,
        );
        let expected = {
            let mut acls = Acls::new();
            acls.insert(
                AcePlatform::Linux,
                vec![Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::Owner,
                    allow: true,
                    permission: Permission::READ | Permission::WRITE | Permission::EXECUTE,
                }],
            );
            acls
        };

        assert_eq!(actual, expected);
    }

    #[test]
    fn transform_acl_remove() {
        let mut acls = Acls::new();
        acls.insert(
            AcePlatform::Linux,
            vec![
                Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::Owner,
                    allow: true,
                    permission: Permission::READ | Permission::WRITE,
                },
                Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::User(Identifier("test".into())),
                    allow: true,
                    permission: Permission::READ,
                },
            ],
        );
        let actual = transform_acl(
            acls,
            &AcePlatform::Linux,
            None,
            None,
            Some(&AclEntries::from_str("u:").unwrap()),
        );
        let expected = {
            let mut acls = Acls::new();
            acls.insert(
                AcePlatform::Linux,
                vec![Ace {
                    flags: Flag::empty(),
                    owner_type: OwnerType::User(Identifier("test".into())),
                    allow: true,
                    permission: Permission::READ,
                }],
            );
            acls
        };
        assert_eq!(actual, expected);
    }
}
