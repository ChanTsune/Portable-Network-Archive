use crate::{
    cli::{
        ArchiveInputArgs, FileOperands, PasswordArgs, PrivateChunkType,
        SolidEntriesTransformStrategyArgs, kdf_cost_limits,
    },
    command::{
        Command, ask_password,
        core::{
            Umask, resolve_rewrite_output,
            rewrite::{EntryTransform, execute_archive_transform},
        },
    },
    utils::GlobPatterns,
};
use clap::{ArgAction, ArgGroup, Args, Parser, ValueHint};
use pna::{Metadata, NormalEntry, RawChunk, prelude::*};
use std::{borrow::Cow, io, path::PathBuf};

#[derive(Args, Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) struct StripOptions {
    #[arg(
        long = "preserve-timestamps",
        visible_alias = "keep-timestamp",
        help = "Preserve file timestamps"
    )]
    keep_timestamp: bool,
    #[arg(
        long = "preserve-permissions",
        visible_alias = "keep-permission",
        help = "Preserve file permissions"
    )]
    keep_permission: bool,
    #[arg(
        long = "preserve-xattrs",
        visible_alias = "keep-xattr",
        help = "Preserve extended attributes"
    )]
    keep_xattr: bool,
    #[arg(
        long = "preserve-acls",
        visible_alias = "keep-acl",
        help = "Preserve ACLs"
    )]
    keep_acl: bool,
    #[arg(long = "preserve-private-chunks", visible_alias = "keep-private", alias = "preserve-private_chunks", value_name = "CHUNK_TYPE", help = "Preserve private chunks. If no CHUNK_TYPE is specified, all private chunks are preserved", value_delimiter = ',', num_args = 0..)]
    pub(crate) keep_private: Option<Vec<PrivateChunkType>>,
}

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[command(
    group(ArgGroup::new("kdf-cost-limit").args(["limit_kdf", "no_limit_kdf"])),
    group(ArgGroup::new("overwrite-destination").args(["file", "output"]).multiple(true)),
)]
pub(crate) struct StripCommand {
    #[command(flatten)]
    pub(crate) strip_options: StripOptions,
    #[command(flatten)]
    transform_strategy: SolidEntriesTransformStrategyArgs,
    #[arg(long, help = "Output file path (defaults to standard output when reading from standard input)", value_hint = ValueHint::AnyPath)]
    pub(crate) output: Option<PathBuf>,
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
    pub(crate) password: PasswordArgs,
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
    #[command(flatten)]
    pub(crate) archive: ArchiveInputArgs,
    #[command(flatten)]
    pub(crate) files: FileOperands,
}

impl Command for StripCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        strip_metadata(self, ctx.umask())
    }
}

#[hooq::hooq(anyhow)]
fn strip_metadata(args: StripCommand, umask: Umask) -> anyhow::Result<()> {
    let limits = kdf_cost_limits(args.limit_kdf);
    let password = ask_password(args.password)?;
    let archive = args.archive.file;
    let destination = resolve_rewrite_output(archive.as_deref(), args.output, args.overwrite)?;
    let globs = if args.files.files.is_empty() {
        None
    } else {
        Some(GlobPatterns::new(
            args.files.files.iter().map(String::as_str),
        )?)
    };
    execute_archive_transform(
        archive.as_deref(),
        destination,
        umask,
        password.as_deref(),
        limits,
        args.transform_strategy.strategy(),
        StripTransform {
            options: args.strip_options,
            globs,
        },
    )
}

struct StripTransform<'g> {
    options: StripOptions,
    /// `None` selects every entry.
    globs: Option<GlobPatterns<'g>>,
}

impl EntryTransform for StripTransform<'_> {
    fn transform<'d>(
        &mut self,
        entry: NormalEntry<Cow<'d, [u8]>>,
    ) -> io::Result<Option<NormalEntry<Cow<'d, [u8]>>>> {
        let selected = match &mut self.globs {
            Some(globs) => globs.matches_any(entry.name()),
            None => true,
        };
        Ok(Some(if selected {
            strip_entry_metadata(entry, &self.options)
        } else {
            entry
        }))
    }

    fn patterns(&self) -> Option<&GlobPatterns<'_>> {
        self.globs.as_ref()
    }
}

#[inline]
fn strip_entry_metadata<T>(mut entry: NormalEntry<T>, options: &StripOptions) -> NormalEntry<T>
where
    T: Clone,
    RawChunk<T>: Chunk,
{
    let mut metadata = Metadata::new().with_link_target_type(entry.metadata().link_target_type());
    if options.keep_permission {
        let own = crate::ext::ResolvedOwnership::from_metadata(entry.metadata());
        metadata =
            metadata
                .with_owner_uid(own.uid.map(pna::OwnerUid::from))
                .with_owner_gid(own.gid.map(pna::OwnerGid::from))
                .with_owner_user_name(
                    own.uname
                        .as_deref()
                        .and_then(crate::command::core::permission::owner_name_opt),
                )
                .with_owner_group_name(
                    own.gname
                        .as_deref()
                        .and_then(crate::command::core::permission::owner_group_name_opt),
                )
                .with_permission_mode(own.mode.map(pna::PermissionMode::from))
                .with_owner_user_sid(own.user_sid.map(|s| {
                    pna::OwnerUserSid::new(s).expect("rescued sid within owner-facet bound")
                }))
                .with_owner_group_sid(own.group_sid.map(|s| {
                    pna::OwnerGroupSid::new(s).expect("rescued sid within owner-facet bound")
                }));
    }
    if options.keep_timestamp {
        metadata = metadata.with_accessed(entry.metadata().accessed());
        metadata = metadata.with_created(entry.metadata().created());
        metadata = metadata.with_modified(entry.metadata().modified());
    }
    if options.keep_xattr {
        metadata = metadata.with_xattrs(entry.metadata().xattrs().to_vec());
    }
    entry = entry.with_metadata(metadata);
    let keep_private_all = options
        .keep_private
        .as_ref()
        .is_some_and(|it| it.is_empty());
    let mut keep_private_chunks = Vec::new();
    if options.keep_acl {
        keep_private_chunks.push(crate::chunk::faCl);
        keep_private_chunks.push(crate::chunk::faCe);
    }
    if let Some(chunks) = &options.keep_private {
        keep_private_chunks.extend(chunks.iter().map(|it| it.0))
    }
    let filtered = entry
        .extra_chunks()
        .iter()
        .filter(|it| keep_private_all || keep_private_chunks.contains(&it.ty()))
        .cloned()
        .collect::<Vec<_>>();
    entry.with_extra_chunks(filtered)
}
