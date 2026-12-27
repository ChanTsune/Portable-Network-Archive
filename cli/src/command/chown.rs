use crate::{
    cli::{ArchiveInputArgs, PasswordArgs, SolidEntriesTransformStrategyArgs, kdf_cost_limits},
    command::{
        Command, ask_password,
        core::{
            Umask, resolve_rewrite_output,
            rewrite::{EntryTransform, execute_archive_transform},
        },
    },
    utils::{
        GlobPatterns,
        fs::{Group, User},
    },
};
use clap::{ArgAction, ArgGroup, Parser, ValueHint, builder::ArgPredicate};
use pna::NormalEntry;
use std::{borrow::Cow, io, ops::Not, path::PathBuf, str::FromStr};

#[derive(Parser, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
#[command(
    group(ArgGroup::new("kdf-cost-limit").args(["limit_kdf", "no_limit_kdf"])),
    group(ArgGroup::new("overwrite-destination").args(["file", "output"]).multiple(true)),
)]
pub(crate) struct ChownCommand {
    #[command(flatten)]
    archive: ArchiveInputArgs,
    #[arg(help = "owner[:group]|:group")]
    owner: RawOwnership,
    #[arg(long, help = "force numeric owner and group IDs (no name resolution)")]
    numeric_owner: bool,
    #[arg(
        long,
        help = "resolve user and group (default)",
        default_value_t = true,
        default_value_if("no_owner_lookup", ArgPredicate::Equals("true".into()), "false"),
        conflicts_with = "no_owner_lookup"
    )]
    owner_lookup: bool,
    #[arg(long, action = ArgAction::SetTrue, help = "do not resolve user and group")]
    no_owner_lookup: (),
    #[arg(value_hint = ValueHint::AnyPath)]
    files: Vec<String>,
    #[arg(long, help = "Output file path (defaults to standard output when reading from standard input)", value_hint = ValueHint::FilePath)]
    output: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "no_overwrite",
        requires = "overwrite-destination",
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
    #[arg(
        long,
        help = "Limit key derivation cost when reading encrypted entries"
    )]
    limit_kdf: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        help = "Do not limit key derivation cost. This is the inverse option of --limit-kdf"
    )]
    no_limit_kdf: (),
}

impl Command for ChownCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        archive_chown(self, ctx.umask())
    }
}

#[hooq::hooq(anyhow)]
fn archive_chown(args: ChownCommand, umask: Umask) -> anyhow::Result<()> {
    let no_targets = args.files.is_empty();
    if no_targets && args.archive.file.is_none() {
        anyhow::bail!(
            "at least one target is required when reading the archive from standard input"
        );
    }
    let limits = kdf_cost_limits(args.limit_kdf);
    let password = ask_password(args.password)?;
    if no_targets {
        return Ok(());
    }
    let globs = GlobPatterns::new(args.files.iter().map(|p| p.as_ref()))?;

    let owner = args
        .owner
        .lookup_platform_owner(args.numeric_owner, args.owner_lookup)?;
    let destination =
        resolve_rewrite_output(args.archive.file.as_deref(), args.output, args.overwrite)?;
    execute_archive_transform(
        args.archive.file.as_deref(),
        destination,
        umask,
        password.as_deref(),
        limits,
        args.transform_strategy.strategy(),
        ChownTransform { globs, owner },
    )
}

struct ChownTransform<'g> {
    globs: GlobPatterns<'g>,
    owner: Ownership,
}

impl EntryTransform for ChownTransform<'_> {
    fn transform<'d>(
        &mut self,
        entry: NormalEntry<Cow<'d, [u8]>>,
    ) -> io::Result<Option<NormalEntry<Cow<'d, [u8]>>>> {
        Ok(Some(if self.globs.matches_any(entry.name()) {
            transform_entry(entry, &self.owner)
        } else {
            entry
        }))
    }

    fn patterns(&self) -> Option<&GlobPatterns<'_>> {
        Some(&self.globs)
    }
}

#[inline]
fn transform_entry<T>(entry: NormalEntry<T>, owner: &Ownership) -> NormalEntry<T> {
    let metadata = entry.metadata().clone();
    let own = crate::ext::ResolvedOwnership::from_metadata(&metadata);
    let (uid, uname, user_sid): (Option<u64>, String, Option<String>) = match owner.user.as_ref() {
        Some(OwnerSpecifier::Name(uname)) => (None, uname.clone(), None),
        Some(OwnerSpecifier::ID(uid)) => (Some(*uid), String::new(), None),
        Some(OwnerSpecifier::System { account: user, sid }) => (
            user.uid(),
            user.name().unwrap_or_default().into(),
            sid.clone(),
        ),
        None => (own.uid, own.uname.unwrap_or_default(), own.user_sid),
    };
    let (gid, gname, group_sid): (Option<u64>, String, Option<String>) = match owner.group.as_ref()
    {
        Some(OwnerSpecifier::Name(gname)) => (None, gname.clone(), None),
        Some(OwnerSpecifier::ID(gid)) => (Some(*gid), String::new(), None),
        Some(OwnerSpecifier::System {
            account: group,
            sid,
        }) => (
            group.gid(),
            group.name().unwrap_or_default().into(),
            sid.clone(),
        ),
        None => (own.gid, own.gname.unwrap_or_default(), own.group_sid),
    };
    let metadata = metadata
        .with_owner_uid(uid.map(pna::OwnerUid::from))
        .with_owner_gid(gid.map(pna::OwnerGid::from))
        .with_owner_user_name(crate::command::core::permission::owner_name_opt(&uname))
        .with_owner_group_name(crate::command::core::permission::owner_group_name_opt(
            &gname,
        ))
        .with_permission_mode(own.mode.map(pna::PermissionMode::from))
        .with_owner_user_sid(
            user_sid.map(|s| pna::OwnerUserSid::new(s).expect("sid within owner-facet bound")),
        )
        .with_owner_group_sid(
            group_sid.map(|s| pna::OwnerGroupSid::new(s).expect("sid within owner-facet bound")),
        );
    entry.with_metadata(metadata)
}

pub(crate) enum OwnerSpecifier<T> {
    Name(String),
    ID(u64),
    System { account: T, sid: Option<String> },
}

pub(crate) struct Ownership {
    user: Option<OwnerSpecifier<User>>,
    group: Option<OwnerSpecifier<Group>>,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) struct RawOwnership {
    user: Option<String>,
    group: Option<String>,
    use_login_group: bool,
}

impl RawOwnership {
    #[inline]
    fn lookup_platform_owner(self, numeric_owner: bool, lookup: bool) -> io::Result<Ownership> {
        if self.use_login_group && !lookup {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot use 'user:' format with --no-owner-lookup",
            ));
        }

        let user = match self.user {
            Some(user) if lookup => {
                let account = if numeric_owner {
                    User::from_uid(
                        user.parse()
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
                    )?
                } else {
                    User::from_name(&user)?
                };
                let sid = account.sid()?;
                Some(OwnerSpecifier::System { account, sid })
            }
            Some(user) => Some(if numeric_owner {
                OwnerSpecifier::ID(
                    user.parse()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
                )
            } else {
                OwnerSpecifier::Name(user)
            }),
            None => None,
        };

        let group = match self.group {
            _ if self.use_login_group => match &user {
                Some(OwnerSpecifier::System { account: user, .. }) => {
                    let account = user.primary_group()?;
                    let sid = account.sid()?;
                    Some(OwnerSpecifier::System { account, sid })
                }
                _ => None,
            },
            Some(group) if lookup => {
                let account = if numeric_owner {
                    Group::from_gid(
                        group
                            .parse()
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
                    )?
                } else {
                    Group::from_name(&group)?
                };
                let sid = account.sid()?;
                Some(OwnerSpecifier::System { account, sid })
            }
            Some(group) => Some(if numeric_owner {
                OwnerSpecifier::ID(
                    group
                        .parse()
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?,
                )
            } else {
                OwnerSpecifier::Name(group)
            }),
            None => None,
        };

        Ok(Ownership { user, group })
    }
}

impl FromStr for RawOwnership {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() || s == ":" {
            return Err("owner must not be empty".into());
        }
        let (user, group, use_login_group) = if let Some((user, group)) = s.split_once(':') {
            (
                user.is_empty().not().then(|| user.into()),
                group.is_empty().not().then(|| group.into()),
                !user.is_empty() && group.is_empty(),
            )
        } else {
            (Some(s.into()), None, false)
        };
        Ok(Self {
            user,
            group,
            use_login_group,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_from_str_user() {
        assert_eq!(
            RawOwnership::from_str("user").unwrap(),
            RawOwnership {
                user: Some("user".into()),
                group: None,
                use_login_group: false,
            }
        );
    }

    #[test]
    fn owner_from_str_user_login_group() {
        assert_eq!(
            RawOwnership::from_str("user:").unwrap(),
            RawOwnership {
                user: Some("user".into()),
                group: None,
                use_login_group: true,
            }
        );
    }

    #[test]
    fn group() {
        assert_eq!(
            RawOwnership::from_str(":group").unwrap(),
            RawOwnership {
                user: None,
                group: Some("group".into()),
                use_login_group: false,
            }
        );
    }

    #[test]
    fn user_group() {
        assert_eq!(
            RawOwnership::from_str("user:group").unwrap(),
            RawOwnership {
                user: Some("user".into()),
                group: Some("group".into()),
                use_login_group: false,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn lookup_user_login_group() {
        let ownership = RawOwnership::from_str("root:")
            .unwrap()
            .lookup_platform_owner(false, true)
            .unwrap();
        match ownership.group {
            Some(OwnerSpecifier::System { account: group, .. }) => {
                assert_eq!(group.gid(), Some(0));
            }
            _ => panic!("login group must resolve to a system group"),
        }
    }

    #[test]
    fn no_lookup_replaces_identity_without_retaining_sids() {
        let metadata = pna::Metadata::new()
            .with_owner_user_name(Some(pna::OwnerUserName::new("old_user").unwrap()))
            .with_owner_group_name(Some(pna::OwnerGroupName::new("old_group").unwrap()))
            .with_owner_user_sid(Some(pna::OwnerUserSid::new("S-1-5-21-1111").unwrap()))
            .with_owner_group_sid(Some(pna::OwnerGroupSid::new("S-1-5-21-2222").unwrap()));

        for (specifier, numeric) in [("new_user:new_group", false), ("1000:2000", true)] {
            let owner = RawOwnership::from_str(specifier)
                .unwrap()
                .lookup_platform_owner(numeric, false)
                .unwrap();
            let mut builder = pna::FileEntryBuilder::new("target.txt".into()).unwrap();
            builder.metadata(metadata.clone());
            let changed = transform_entry(builder.build().unwrap(), &owner);
            let actual = changed.metadata();

            assert!(actual.owner_user_sid().is_none());
            assert!(actual.owner_group_sid().is_none());
            if numeric {
                assert_eq!(actual.owner_uid().map(|id| id.get()), Some(1000));
                assert_eq!(actual.owner_gid().map(|id| id.get()), Some(2000));
                assert!(actual.owner_user_name().is_none());
                assert!(actual.owner_group_name().is_none());
            } else {
                assert_eq!(actual.owner_user_name().unwrap().as_str(), "new_user");
                assert_eq!(actual.owner_group_name().unwrap().as_str(), "new_group");
                assert!(actual.owner_uid().is_none());
                assert!(actual.owner_gid().is_none());
            }
        }
    }

    #[test]
    fn transform_entry_replaces_sid_of_changed_side_only() {
        let metadata = pna::Metadata::new()
            .with_owner_uid(Some(pna::OwnerUid::from(1000)))
            .with_owner_gid(Some(pna::OwnerGid::from(1000)))
            .with_owner_user_name(Some(pna::OwnerUserName::new("user").unwrap()))
            .with_owner_group_name(Some(pna::OwnerGroupName::new("group").unwrap()))
            .with_owner_user_sid(Some(pna::OwnerUserSid::new("S-1-5-21-1111").unwrap()))
            .with_owner_group_sid(Some(pna::OwnerGroupSid::new("S-1-5-21-2222").unwrap()))
            .with_permission_mode(Some(pna::PermissionMode::from(0o644)));

        let mut user_builder = pna::FileEntryBuilder::new("target.txt".into()).unwrap();
        user_builder.metadata(metadata.clone());
        let user_changed = transform_entry(
            user_builder.build().unwrap(),
            &Ownership {
                user: Some(OwnerSpecifier::Name("new_user".into())),
                group: None,
            },
        );
        let m = user_changed.metadata();
        assert_eq!(m.owner_user_name().unwrap().as_str(), "new_user");
        assert!(m.owner_uid().is_none());
        assert!(m.owner_user_sid().is_none());
        assert_eq!(m.owner_group_name().unwrap().as_str(), "group");
        assert_eq!(m.owner_gid().unwrap().get(), 1000);
        assert_eq!(m.owner_group_sid().unwrap().as_str(), "S-1-5-21-2222");

        let mut group_builder = pna::FileEntryBuilder::new("target.txt".into()).unwrap();
        group_builder.metadata(metadata);
        let group_changed = transform_entry(
            group_builder.build().unwrap(),
            &Ownership {
                user: None,
                group: Some(OwnerSpecifier::Name("new_group".into())),
            },
        );
        let m = group_changed.metadata();
        assert_eq!(m.owner_group_name().unwrap().as_str(), "new_group");
        assert!(m.owner_gid().is_none());
        assert!(m.owner_group_sid().is_none());
        assert_eq!(m.owner_user_name().unwrap().as_str(), "user");
        assert_eq!(m.owner_uid().unwrap().get(), 1000);
        assert_eq!(m.owner_user_sid().unwrap().as_str(), "S-1-5-21-1111");
    }
}
