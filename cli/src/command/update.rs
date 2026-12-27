use crate::{
    cli::{
        ArchiveInputArgs, CipherAlgorithmArgs, CompressionAlgorithmArgs, DateTime, FileOperands,
        HashAlgorithmArgs, MissingTimePolicy, PasswordArgs, SolidEntriesTransformStrategy,
        SolidEntriesTransformStrategyArgs, kdf_cost_limits,
    },
    command::{
        Command, ask_password,
        core::{
            AclStrategy, ArchiveEntrySource, CollectOptions, CollectedEntry, CreateOptions,
            FflagsStrategy, KeepOptions, MacMetadataStrategy, PathFilter, PathTransformers,
            PathnameEditor, PermissionStrategyResolver, RewriteDestination, SplitArchiveReader,
            StagedArchive, TimeFilterResolver, TimestampStrategyResolver, TransformContext,
            TransformStrategy, TransformStrategyKeepSolid, TransformStrategyUnSolid, Umask,
            XattrStrategy, cmp_at_stored_precision, collect_items_from_paths,
            collect_split_archives, create_entry, entry_option,
            iter::ReorderByIndex,
            re::{bsd::SubstitutionRule, gnu::TransformRule},
            read_paths, read_paths_stdin, resolve_rewrite_output,
        },
    },
    utils::{VCS_FILES, fs::HardlinkResolver},
};
use clap::{ArgAction, ArgGroup, Parser, ValueHint, builder::ArgPredicate};
use indexmap::IndexMap;
use pna::prelude::SystemTimeDurationExt;
use pna::{Archive, EntryName, KdfCostLimits, Metadata};
use std::{
    cmp::Ordering,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Parser, Clone, Debug)]
#[command(
    group(ArgGroup::new("overwrite-destination").args(["file", "output"]).multiple(true)),
    group(ArgGroup::new("path-transform").args(["substitutions", "transforms"])),
    group(ArgGroup::new("read-files-from").args(["files_from", "files_from_stdin"])),
    group(
        ArgGroup::new("from-input")
            .args(["files_from", "files_from_stdin", "exclude_from"])
            .multiple(true)
    ),
    group(ArgGroup::new("null-requires").arg("null").requires("from-input")),
    group(ArgGroup::new("store-uname").args(["uname"]).requires("keep_permission")),
    group(ArgGroup::new("store-gname").args(["gname"]).requires("keep_permission")),
    group(ArgGroup::new("store-numeric-owner").args(["numeric_owner"]).requires("keep_permission")),
    group(ArgGroup::new("user-flag").args(["numeric_owner", "uname"])),
    group(ArgGroup::new("group-flag").args(["numeric_owner", "gname"])),
    group(ArgGroup::new("keep-timestamp-flag").args(["keep_timestamp", "no_keep_timestamp"])),
    group(ArgGroup::new("ctime-older-than-source").args(["older_ctime", "older_ctime_than"])),
    group(ArgGroup::new("ctime-newer-than-source").args(["newer_ctime", "newer_ctime_than"])),
    group(ArgGroup::new("mtime-older-than-source").args(["older_mtime", "older_mtime_than"])),
    group(ArgGroup::new("mtime-newer-than-source").args(["newer_mtime", "newer_mtime_than"])),
    group(ArgGroup::new("kdf-cost-limit").args(["limit_kdf", "no_limit_kdf"])),
)]
pub(crate) struct UpdateCommand {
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
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Stay in the same file system when collecting files"
    )]
    one_file_system: bool,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Exclude files with the nodump flag"
    )]
    nodump: bool,
    #[arg(
        short,
        long,
        visible_alias = "recursion",
        help = "Add the directory to the archive recursively",
        default_value_t = true,
        default_value_if("no_recursive", ArgPredicate::Equals("true".into()), "false"),
        conflicts_with = "no_recursive"
    )]
    recursive: bool,
    #[arg(
        long,
        visible_alias = "no-recursion",
        action = ArgAction::SetTrue,
        help = "Do not recursively add directories to the archives. This is the inverse option of --recursive"
    )]
    no_recursive: (),
    #[arg(
        long,
        help = "Include directories in archive (default)",
        default_value_t = true,
        default_value_if("no_keep_dir", ArgPredicate::Equals("true".into()), "false"),
        conflicts_with = "no_keep_dir"
    )]
    keep_dir: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        help = "Do not archive directories. This is the inverse option of --keep-dir"
    )]
    no_keep_dir: (),
    #[arg(
        long = "preserve-timestamps",
        visible_alias = "keep-timestamp",
        default_value_t = false,
        default_value_if("no_keep_timestamp", ArgPredicate::Equals("true".into()), "false"),
        default_value_if("mtime", ArgPredicate::IsPresent, "true"),
        default_value_if("ctime", ArgPredicate::IsPresent, "true"),
        default_value_if("atime", ArgPredicate::IsPresent, "true"),
        help = "Preserve file timestamps"
    )]
    keep_timestamp: bool,
    #[arg(
        long = "no-preserve-timestamps",
        visible_alias = "no-keep-timestamp",
        action = ArgAction::SetTrue,
        help = "Do not archive timestamp of files. This is the inverse option of --preserve-timestamps"
    )]
    no_keep_timestamp: (),
    #[arg(
        long = "preserve-permissions",
        visible_alias = "keep-permission",
        conflicts_with = "no_keep_permission",
        help = "Preserve file permissions"
    )]
    #[cfg_attr(windows, arg(requires = "unstable", help_heading = "Unstable Options"))]
    keep_permission: bool,
    #[arg(
        long = "no-preserve-permissions",
        visible_alias = "no-keep-permission",
        action = ArgAction::SetTrue,
        help = "Do not archive permissions of files. This is the inverse option of --preserve-permissions"
    )]
    #[cfg_attr(windows, arg(requires = "unstable", help_heading = "Unstable Options"))]
    no_keep_permission: (),
    #[arg(
        long = "preserve-xattrs",
        visible_alias = "keep-xattr",
        conflicts_with = "no_keep_xattr",
        help = "Preserve extended attributes"
    )]
    keep_xattr: bool,
    #[arg(
        long = "no-preserve-xattrs",
        visible_alias = "no-keep-xattr",
        action = ArgAction::SetTrue,
        help = "Do not archive extended attributes of files. This is the inverse option of --preserve-xattrs"
    )]
    pub(crate) no_keep_xattr: (),
    #[arg(
        long = "preserve-acls",
        visible_alias = "keep-acl",
        requires = "unstable",
        help_heading = "Unstable Options",
        conflicts_with = "no_keep_acl",
        help = "Preserve ACLs"
    )]
    keep_acl: bool,
    #[arg(
        long = "no-preserve-acls",
        visible_alias = "no-keep-acl",
        requires = "unstable",
        help_heading = "Unstable Options",
        action = ArgAction::SetTrue,
        help = "Do not archive ACLs. This is the inverse option of --preserve-acls"
    )]
    no_keep_acl: (),
    #[arg(long, value_name = "NAME", help = "Set user name for archive entries")]
    uname: Option<String>,
    #[arg(long, value_name = "NAME", help = "Set group name for archive entries")]
    gname: Option<String>,
    #[arg(
        long,
        value_name = "ID",
        help = "Overrides the user id read from disk; if --uname is not also specified, the user name will be set to match the user id"
    )]
    uid: Option<u32>,
    #[arg(
        long,
        value_name = "ID",
        help = "Overrides the group id read from disk; if --gname is not also specified, the group name will be set to match the group id"
    )]
    gid: Option<u32>,
    #[arg(
        long,
        value_name = "N",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Remove the specified number of leading path elements when storing paths"
    )]
    strip_components: Option<usize>,
    #[arg(
        long,
        help = "This is equivalent to --uname \"\" --gname \"\". It causes user and group names to not be stored in the archive"
    )]
    numeric_owner: bool,
    #[arg(
        long,
        value_name = "DATETIME",
        help = "Overrides the creation time read from disk"
    )]
    ctime: Option<DateTime>,
    #[arg(
        long,
        requires = "ctime",
        help = "Clamp the creation time of the entries to the specified time by --ctime"
    )]
    clamp_ctime: bool,
    #[arg(
        long,
        value_name = "DATETIME",
        help = "Overrides the access time read from disk"
    )]
    atime: Option<DateTime>,
    #[arg(
        long,
        requires = "atime",
        help = "Clamp the access time of the entries to the specified time by --atime"
    )]
    clamp_atime: bool,
    #[arg(
        long,
        value_name = "DATETIME",
        help = "Overrides the modification time read from disk"
    )]
    mtime: Option<DateTime>,
    #[arg(
        long,
        requires = "mtime",
        help = "Clamp the modification time of the entries to the specified time by --mtime"
    )]
    clamp_mtime: bool,
    #[arg(
        long,
        value_name = "DATETIME",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified date. This compares ctime entries."
    )]
    older_ctime: Option<DateTime>,
    #[arg(
        long,
        value_name = "DATETIME",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified date. This compares mtime entries."
    )]
    older_mtime: Option<DateTime>,
    #[arg(
        long,
        value_name = "DATETIME",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified date. This compares ctime entries."
    )]
    newer_ctime: Option<DateTime>,
    #[arg(
        long,
        value_name = "DATETIME",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified date. This compares mtime entries."
    )]
    newer_mtime: Option<DateTime>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified file. This compares ctime entries."
    )]
    newer_ctime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified file. This compares mtime entries."
    )]
    newer_mtime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified file. This compares ctime entries."
    )]
    older_ctime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified file. This compares mtime entries."
    )]
    older_mtime_than: Option<PathBuf>,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Behavior when a timestamp needed for time filtering or update staleness judgment is missing (unstable). Values: include, exclude, now, epoch, or a datetime. [default: epoch]"
    )]
    missing_time: Option<MissingTimePolicy>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Read archiving files from given path",
        value_hint = ValueHint::FilePath
    )]
    files_from: Option<PathBuf>,
    #[arg(
        long,
        requires_all = ["unstable", "file"],
        help_heading = "Unstable Options",
        help = "Read archiving files from stdin"
    )]
    files_from_stdin: bool,
    #[arg(
        long,
        value_name = "PATTERN",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Process only files or directories that match the specified pattern. Note that exclusions specified with --exclude take precedence over inclusions"
    )]
    include: Vec<String>,
    #[arg(
        long,
        value_name = "PATTERN",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Exclude path glob",
        value_hint = ValueHint::AnyPath
    )]
    exclude: Vec<String>,
    #[arg(
        long,
        value_name = "FILE",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Read exclude files from given path",
        value_hint = ValueHint::FilePath
    )]
    exclude_from: Option<PathBuf>,
    #[arg(
        long,
        help = "Exclude files or directories internally used by version control systems (`Arch`, `Bazaar`, `CVS`, `Darcs`, `Mercurial`, `RCS`, `SCCS`, `SVN`, `git`)"
    )]
    exclude_vcs: bool,
    #[arg(
        short = 's',
        value_name = "PATTERN",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Modify file or archive member names according to a pattern like the BSD tar -s option"
    )]
    substitutions: Option<Vec<SubstitutionRule>>,
    #[arg(
        long = "transform",
        visible_alias = "xform",
        value_name = "PATTERN",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Modify file or archive member names according to a pattern like the GNU tar --transform option"
    )]
    transforms: Option<Vec<TransformRule>>,
    #[command(flatten)]
    pub(crate) compression: CompressionAlgorithmArgs,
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
    pub(crate) cipher: CipherAlgorithmArgs,
    #[command(flatten)]
    pub(crate) hash: HashAlgorithmArgs,
    #[command(flatten)]
    pub(crate) transform_strategy: SolidEntriesTransformStrategyArgs,
    #[command(flatten)]
    pub(crate) archive: ArchiveInputArgs,
    #[command(flatten)]
    pub(crate) files: FileOperands,
    #[arg(
        long,
        help = "Filenames or patterns are separated by null characters, not by newlines"
    )]
    null: bool,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Ignore files from .gitignore"
    )]
    gitignore: bool,
    #[arg(long, visible_aliases = ["dereference"], help = "Follow symbolic links")]
    follow_links: bool,
    #[arg(
        short = 'H',
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Follow symbolic links named on the command line"
    )]
    follow_command_links: bool,
    // Transformed names cannot be mapped back to a filesystem path, so --sync's
    // existence check would treat files that still exist as missing and prune them.
    #[arg(
        long,
        conflicts_with_all = ["substitutions", "transforms", "strip_components"],
        help = "Synchronize archive with source: replace updated entries instead of appending, and remove entries for files that no longer exist on disk."
    )]
    sync: bool,
}

impl Command for UpdateCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        update_archive(self, ctx.umask())
    }
}

#[hooq::hooq(anyhow)]
fn update_archive(args: UpdateCommand, umask: Umask) -> anyhow::Result<()> {
    let transform_strategy = args.transform_strategy.strategy();
    let sync = args.sync;
    if args.archive.file.is_none()
        && args.files.files.is_empty()
        && args.files_from.is_none()
        && !sync
    {
        anyhow::bail!(
            "at least one update source is required when reading the archive from standard input without --sync"
        );
    }
    let limits = kdf_cost_limits(args.limit_kdf);
    let password = ask_password(args.password)?;
    let archive_path = args.archive.file.as_deref();
    if let Some(path) = archive_path
        && !path.exists()
    {
        anyhow::bail!("{} is not exists", path.display());
    }
    let password = password.as_deref();
    let option = entry_option(args.compression, args.cipher, args.hash, password);
    let (mode_strategy, owner_strategy) = PermissionStrategyResolver {
        keep_permission: args.keep_permission,
        same_owner: true, // Creation always stores ownership; same_owner only matters for extraction.
        uname: args.uname,
        gname: args.gname,
        uid: args.uid,
        gid: args.gid,
        numeric_owner: args.numeric_owner,
    }
    .resolve();
    let keep_options = KeepOptions {
        timestamp_strategy: TimestampStrategyResolver {
            keep_timestamp: args.keep_timestamp,
            mtime: args.mtime.map(|it| it.to_system_time()),
            clamp_mtime: args.clamp_mtime,
            ctime: args.ctime.map(|it| it.to_system_time()),
            clamp_ctime: args.clamp_ctime,
            atime: args.atime.map(|it| it.to_system_time()),
            clamp_atime: args.clamp_atime,
        }
        .resolve(),
        mode_strategy,
        owner_strategy,
        xattr_strategy: XattrStrategy::from_flag(args.keep_xattr),
        acl_strategy: AclStrategy::from_flag(args.keep_acl),
        fflags_strategy: FflagsStrategy::Never,
        mac_metadata_strategy: MacMetadataStrategy::Never,
    };
    let missing_ctime = args.missing_time.unwrap_or_default();
    let missing_mtime = args.missing_time.unwrap_or_default();
    let time_filters = TimeFilterResolver {
        newer_ctime_than: args.newer_ctime_than.as_deref(),
        older_ctime_than: args.older_ctime_than.as_deref(),
        newer_ctime: args.newer_ctime.map(|it| it.to_system_time()),
        older_ctime: args.older_ctime.map(|it| it.to_system_time()),
        newer_mtime_than: args.newer_mtime_than.as_deref(),
        older_mtime_than: args.older_mtime_than.as_deref(),
        newer_mtime: args.newer_mtime.map(|it| it.to_system_time()),
        older_mtime: args.older_mtime.map(|it| it.to_system_time()),
        missing_ctime,
        missing_mtime,
    }
    .resolve()?;
    let create_options = CreateOptions {
        option,
        keep_options,
        pathname_editor: PathnameEditor::new(
            args.strip_components,
            PathTransformers::new(args.substitutions, args.transforms),
            false,
            false,
        ),
    };

    let archives = archive_path.map(collect_split_archives).transpose()?;

    let mut files = args.files.files;
    if args.files_from_stdin {
        files.extend(read_paths_stdin(args.null)?);
    } else if let Some(path) = args.files_from {
        files.extend(read_paths(path, args.null)?);
    }

    let mut exclude = args.exclude;
    if let Some(p) = args.exclude_from {
        exclude.extend(read_paths(p, args.null)?);
    }
    let vcs_patterns = if args.exclude_vcs { VCS_FILES } else { &[] }
        .iter()
        .copied();
    let filter = PathFilter::new(
        args.include.iter().map(|s| s.as_str()),
        exclude.iter().map(|s| s.as_str()).chain(vcs_patterns),
    );

    let collect_options = CollectOptions {
        recursive: args.recursive,
        keep_dir: args.keep_dir,
        gitignore: args.gitignore,
        nodump: args.nodump,
        follow_links: args.follow_links,
        follow_command_links: args.follow_command_links,
        one_file_system: args.one_file_system,
        filter: &filter,
        time_filters: &time_filters,
    };
    let mut resolver = HardlinkResolver::default();
    let target_items = collect_items_from_paths(&files, &collect_options, &mut resolver)?;

    let destination = resolve_rewrite_output(archive_path, args.output, args.overwrite)?;
    match archives {
        Some(archives) => update_to_destination(
            || SplitArchiveReader::new(archives),
            destination,
            umask,
            password,
            limits,
            &create_options,
            target_items,
            sync,
            missing_mtime,
            transform_strategy,
        ),
        None => update_to_destination(
            || Ok(io::stdin().lock()),
            destination,
            umask,
            password,
            limits,
            &create_options,
            target_items,
            sync,
            missing_mtime,
            transform_strategy,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
#[hooq::hooq(anyhow)]
fn update_to_destination<S: ArchiveEntrySource>(
    source: impl FnOnce() -> io::Result<S>,
    destination: RewriteDestination,
    umask: Umask,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    create_options: &CreateOptions,
    target_items: Vec<CollectedEntry>,
    sync: bool,
    missing_mtime: MissingTimePolicy,
    strategy: SolidEntriesTransformStrategy,
) -> anyhow::Result<()> {
    match destination {
        RewriteDestination::File { path, overwrite } => {
            let mut staged = StagedArchive::new(path, umask, overwrite)?;
            update_to_writer(
                source,
                staged.as_file_mut(),
                password,
                limits,
                create_options,
                target_items,
                sync,
                missing_mtime,
                strategy,
            )?;
            staged.commit()?;
        }
        RewriteDestination::Stdout => {
            update_to_writer(
                source,
                io::stdout().lock(),
                password,
                limits,
                create_options,
                target_items,
                sync,
                missing_mtime,
                strategy,
            )?
            .flush()?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[hooq::hooq(anyhow)]
fn update_to_writer<S: ArchiveEntrySource, W: Write>(
    source: impl FnOnce() -> io::Result<S>,
    writer: W,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    create_options: &CreateOptions,
    target_items: Vec<CollectedEntry>,
    sync: bool,
    missing_mtime: MissingTimePolicy,
    strategy: SolidEntriesTransformStrategy,
) -> anyhow::Result<W> {
    let mut out_archive = Archive::write_header(writer)?;

    let mut source = source()?;
    match strategy {
        SolidEntriesTransformStrategy::UnSolid => run_update_archive(
            &mut source,
            password,
            limits,
            create_options,
            target_items,
            sync,
            missing_mtime,
            &mut out_archive,
            TransformStrategyUnSolid,
            false,
            false,
        ),
        SolidEntriesTransformStrategy::KeepSolid => run_update_archive(
            &mut source,
            password,
            limits,
            create_options,
            target_items,
            sync,
            missing_mtime,
            &mut out_archive,
            TransformStrategyKeepSolid,
            false,
            false,
        ),
    }?;
    let writer = out_archive.finalize()?;
    drop(source);

    Ok(writer)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_update_archive<Strategy, W>(
    source: &mut impl ArchiveEntrySource,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    create_options: &CreateOptions,
    target_items: Vec<CollectedEntry>,
    sync: bool,
    missing_time: MissingTimePolicy,
    out_archive: &mut Archive<W>,
    _strategy: Strategy,
    verbose: bool,
    allow_concatenated_archives: bool,
) -> anyhow::Result<()>
where
    Strategy: TransformStrategy,
    W: io::Write,
{
    let (tx, rx) = std::sync::mpsc::channel();
    let context = TransformContext::new(password, limits);

    // Overlapping source arguments (e.g. a directory and a file within it)
    // routinely collect the same path spelling twice; that case is
    // idempotent and not worth a warning. Only warn when two *different*
    // source paths collapse onto the same archive entry name, since one of
    // them silently loses.
    // The value is `Option`-wrapped so a match can be taken out in O(1) via
    // `Option::take` (below) instead of `shift_remove`, which is O(n) per
    // call and made archive-side matching quadratic in the number of entries.
    let mut target_files_mapping: IndexMap<EntryName, Option<(usize, CollectedEntry)>> =
        IndexMap::with_capacity(target_items.len());
    for (idx, item) in target_items.into_iter().enumerate() {
        match target_files_mapping.entry(EntryName::from_lossy(&item.path)) {
            indexmap::map::Entry::Occupied(mut occupied) => {
                // Matching against archive entries happens after this loop,
                // so `occupied.get()` is always `Some` here; guard
                // defensively rather than assume it.
                if let Some((_, old)) = occupied.get()
                    && old.path != item.path
                {
                    log::warn!(
                        "Multiple update sources map to the same archive entry \"{}\": \"{}\" is used, \"{}\" is discarded",
                        occupied.key(),
                        item.path.display(),
                        old.path.display(),
                    );
                }
                occupied.insert(Some((idx, item)));
            }
            indexmap::map::Entry::Vacant(vacant) => {
                vacant.insert(Some((idx, item)));
            }
        }
    }

    rayon::in_place_scope_fifo(|s| -> anyhow::Result<()> {
        source.for_each_read_entry(
            |entry| {
                Strategy::transform(out_archive, &context, entry, |entry| {
                    let entry = entry?;
                    if let Some((idx, item)) = target_files_mapping
                        .get_mut(entry.header().path())
                        .and_then(Option::take)
                    {
                        let need_update =
                            is_newer_than_archive(missing_time, &item.metadata, entry.metadata());
                        if need_update {
                            let tx = tx.clone();
                            s.spawn_fifo(move |_| {
                                log::debug!("Updating: {}", item.path.display());
                                tx.send((idx, create_entry(&item, create_options)))
                                    .unwrap_or_else(|_| {
                                        unreachable!("receiver is held by scope owner")
                                    });
                            });
                            // `--sync` controls whether the archive is forcibly
                            // realigned to the disk state. With sync the old
                            // archive entry is dropped and replaced by the new
                            // one (PNA-native semantics). Without sync the old
                            // entry is preserved and the new one is appended,
                            // matching bsdtar's append-only `-u` behavior
                            // (duplicate entries are allowed; later wins on
                            // extraction).
                            if sync { Ok(None) } else { Ok(Some(entry)) }
                        } else {
                            Ok(Some(entry))
                        }
                    } else if sync && !exists_on_disk(entry.header().path().as_path()) {
                        log::debug!("Removing (sync): {}", entry.header().path());
                        Ok(None)
                    } else {
                        Ok(Some(entry))
                    }
                })
            },
            allow_concatenated_archives,
        )?;

        // Add entries that were never matched against an archive entry above.
        for (idx, item) in target_files_mapping.into_values().flatten() {
            let tx = tx.clone();
            s.spawn_fifo(move |_| {
                log::debug!("Adding: {}", item.path.display());
                tx.send((idx, create_entry(&item, create_options)))
                    .unwrap_or_else(|_| unreachable!("receiver is held by scope owner"));
            });
        }
        drop(tx);
        Ok(())
    })?;

    for entry in ReorderByIndex::new(rx.into_iter()) {
        if let Some(entry) = entry? {
            if verbose {
                eprintln!("a {}", entry.name());
            }
            out_archive.add_entry(entry)?;
        }
    }

    Ok(())
}

// Ambiguous errors such as PermissionDenied count as existing, so pruning
// never risks data loss.
fn exists_on_disk(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(e) => !matches!(
            e.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename
        ),
    }
}

// The missing-time policy applies to whichever side lacks an mtime: the
// filesystem side (unreadable metadata) as well as the archive side (no mTIM
// chunk). With `Assume(t)` and both sides missing, the two compare equal and
// never update.
#[inline]
fn is_newer_than_archive(
    missing_time: MissingTimePolicy,
    fs_meta: &fs::Metadata,
    metadata: &Metadata,
) -> bool {
    let fs_mtime = match (fs_meta.modified(), missing_time) {
        (Ok(t), _) => t,
        (Err(_), MissingTimePolicy::Include) => return true,
        (Err(_), MissingTimePolicy::Exclude) => return false,
        (Err(_), MissingTimePolicy::Assume(t)) => t,
    };
    let archive_mtime = match (metadata.modified(), missing_time) {
        (Some(d), _) => Some(d),
        (None, MissingTimePolicy::Include) => return true,
        (None, MissingTimePolicy::Exclude) => return false,
        (None, MissingTimePolicy::Assume(t)) => t.try_duration_since_unix_epoch_signed().ok(),
    };
    // A time outside the representable range cannot be compared, so the entry is
    // refreshed rather than silently kept.
    match (
        archive_mtime,
        fs_mtime.try_duration_since_unix_epoch_signed().ok(),
    ) {
        (Some(archived), Some(fs)) => cmp_at_stored_precision(archived, fs) == Ordering::Less,
        _ => true,
    }
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use super::*;
    use crate::command::core::{ModeStrategy, OwnerStrategy, TimestampStrategy};
    use pna::{Duration, FileEntryBuilder, WriteOptions};
    use std::time::{Duration as StdDuration, SystemTime};

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("pna_update").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Returns [`None`] when the filesystem cannot hold the requested precision.
    fn file_with_mtime(name: &str, mtime: SystemTime) -> Option<PathBuf> {
        let file = test_dir(name).join("file.txt");
        fs::write(&file, "content").unwrap();
        filetime::set_file_mtime(&file, filetime::FileTime::from_system_time(mtime)).unwrap();
        (fs::metadata(&file).unwrap().modified().unwrap() == mtime).then_some(file)
    }

    fn archived(mtime: Duration) -> Metadata {
        Metadata::new().with_modified(Some(mtime))
    }

    #[test]
    fn update_archive_from_reader_to_writer() {
        let options = CreateOptions {
            option: WriteOptions::store(),
            keep_options: KeepOptions {
                timestamp_strategy: TimestampStrategy::NoPreserve,
                mode_strategy: ModeStrategy::Never,
                owner_strategy: OwnerStrategy::Never,
                xattr_strategy: XattrStrategy::Never,
                acl_strategy: AclStrategy::Never,
                fflags_strategy: FflagsStrategy::Never,
                mac_metadata_strategy: MacMetadataStrategy::Never,
            },
            pathname_editor: PathnameEditor::new(None, None, false, false),
        };
        let mut builder = FileEntryBuilder::new("file.txt".into()).unwrap();
        io::Write::write_all(&mut builder, b"content").unwrap();
        let mut archive = Archive::write_header(Vec::new()).unwrap();
        archive.add_entry(builder.build().unwrap()).unwrap();
        let input = archive.finalize().unwrap();
        let mut source = input.as_slice();
        let mut output = Archive::write_header(Vec::new()).unwrap();
        run_update_archive(
            &mut source,
            None,
            KdfCostLimits::unbounded(),
            &options,
            Vec::new(),
            false,
            MissingTimePolicy::default(),
            &mut output,
            TransformStrategyUnSolid,
            false,
            false,
        )
        .unwrap();
        assert_eq!(output.finalize().unwrap(), input);
        assert!(source.is_empty());
    }

    #[test]
    fn exists_on_disk_regular_file() {
        let dir = test_dir("regular_file");
        let file = dir.join("file.txt");
        fs::write(&file, "content").unwrap();
        assert!(exists_on_disk(&file));
    }

    #[test]
    fn exists_on_disk_directory() {
        let dir = test_dir("directory");
        assert!(exists_on_disk(&dir));
    }

    #[test]
    fn exists_on_disk_missing_path() {
        let dir = test_dir("missing");
        assert!(!exists_on_disk(&dir.join("no_such_file")));
    }

    #[test]
    fn exists_on_disk_regular_file_as_parent() {
        let dir = test_dir("regular_file_as_parent");
        let file = dir.join("file.txt");
        fs::write(&file, "content").unwrap();
        assert!(!exists_on_disk(&file.join("child")));
    }

    #[test]
    fn is_newer_than_archive_ignores_subsecond_when_archive_has_whole_second_mtime() {
        let whole_second = SystemTime::UNIX_EPOCH + StdDuration::from_secs(86400);
        let Some(file) = file_with_mtime(
            "mtime_whole_second_entry",
            whole_second + StdDuration::from_nanos(123_456_700),
        ) else {
            return;
        };

        assert!(!is_newer_than_archive(
            MissingTimePolicy::Include,
            &fs::metadata(&file).unwrap(),
            &archived(Duration::seconds(86400)),
        ));
    }

    #[test]
    fn is_newer_than_archive_updates_when_filesystem_reaches_next_second() {
        let next_second = SystemTime::UNIX_EPOCH + StdDuration::from_secs(86401);
        let Some(file) = file_with_mtime("mtime_next_second", next_second) else {
            return;
        };

        assert!(is_newer_than_archive(
            MissingTimePolicy::Include,
            &fs::metadata(&file).unwrap(),
            &archived(Duration::seconds(86400)),
        ));
    }

    #[cfg(unix)]
    #[test]
    fn exists_on_disk_broken_symlink() {
        let dir = test_dir("broken_symlink");
        let link = dir.join("link");
        std::os::unix::fs::symlink(dir.join("no_such_target"), &link).unwrap();
        assert!(!link.exists());
        assert!(exists_on_disk(&link));
    }
}
