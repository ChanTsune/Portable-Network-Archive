use crate::{
    chunk,
    cli::{ArchiveFileArgs, ColorChoice, DateTime, FileOperands, MissingTimePolicy, PasswordArgs},
    command::{
        Command, ask_password,
        core::{
            PathFilter, ProcessAction, SplitArchiveReader, TimeFilterResolver, TimeFilters,
            collect_split_archives, read_paths, run_read_entries_readers,
            run_read_entries_readers_stoppable,
        },
    },
    ext::*,
    utils::{BsdGlobMatcher, VCS_FILES},
};
use clap::{
    ArgAction, ArgGroup, Parser, ValueEnum, ValueHint,
    builder::{
        ArgPredicate,
        styling::{AnsiColor, Color as Colour, Style},
    },
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use pna::{
    ChunkType, Compression, DataKind, Encryption, EntryContent, ExtendedAttribute, NormalEntry,
    RawChunk, ReadEntry, ReadOptions, SolidHeader, prelude::*,
};
use rayon::prelude::*;
use serde::{Serialize, Serializer};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    fmt::{self, Display, Formatter},
    io::{self, prelude::*},
    path::PathBuf,
    time::{Duration, SystemTime},
};
use tabled::{
    builder::Builder as TableBuilder,
    settings::{
        Alignment, Color, Modify, Padding, PaddingColor, Style as TableStyle,
        object::{Rows, Segment},
        themes::Colorization,
    },
};

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[clap(disable_help_flag = true)]
#[command(
    group(ArgGroup::new("null-requires").arg("null").requires("exclude_from")),
    group(ArgGroup::new("ctime-older-than-source").args(["older_ctime", "older_ctime_than"])),
    group(ArgGroup::new("ctime-newer-than-source").args(["newer_ctime", "newer_ctime_than"])),
    group(ArgGroup::new("mtime-older-than-source").args(["older_mtime", "older_mtime_than"])),
    group(ArgGroup::new("mtime-newer-than-source").args(["newer_mtime", "newer_mtime_than"])),
    group(ArgGroup::new("time-filter").args(["older_ctime", "older_ctime_than", "newer_ctime", "newer_ctime_than", "older_mtime", "older_mtime_than", "newer_mtime", "newer_mtime_than"]).multiple(true)),
)]
pub(crate) struct ListCommand {
    #[arg(short, long, help = "Display extended file metadata as a table")]
    pub(crate) long: bool,
    #[arg(short, long, help = "Add a header row to each column")]
    pub(crate) header: bool,
    #[arg(long, help = "Show entries that are compressed together")]
    solid: bool,
    #[arg(short = '@', help = "Display extended file attributes in a table")]
    pub(crate) show_xattr: bool,
    #[arg(
        short = 'e',
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Display ACLs in a table"
    )]
    show_acl: bool,
    #[arg(
        short = 'O',
        long = "show-fflags",
        help = "Display file flags (uchg, nodump, hidden, etc.)"
    )]
    show_fflags: bool,
    #[arg(
        long = "private",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Display private chunks in a table"
    )]
    pub(crate) show_private: bool,
    #[arg(
        long,
        help = "Display user id and group id instead of user name and group name"
    )]
    numeric_owner: bool,
    #[arg(
        short = 'T',
        help = "When used with the -l option, display complete time information for the entry, including month, day, hour, minute, second, and year"
    )]
    pub(crate) long_time: bool,
    #[arg(long, help = "Display format [unstable: jsonl, bsdtar, csv, tsv]")]
    format: Option<Format>,
    #[arg(
        long,
        help = "Which timestamp field to list (modified, accessed, created)"
    )]
    time: Option<TimeField>,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified date. This compares ctime entries."
    )]
    older_ctime: Option<DateTime>,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified date. This compares mtime entries."
    )]
    older_mtime: Option<DateTime>,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified date. This compares ctime entries."
    )]
    newer_ctime: Option<DateTime>,
    #[arg(
        long,
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified date. This compares mtime entries."
    )]
    newer_mtime: Option<DateTime>,
    #[arg(
        long,
        value_name = "file",
        requires = "unstable",
        visible_alias = "newer-than",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified file. This compares ctime entries."
    )]
    newer_ctime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "file",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories newer than the specified file. This compares mtime entries."
    )]
    newer_mtime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "file",
        requires = "unstable",
        visible_alias = "older-than",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified file. This compares ctime entries."
    )]
    older_ctime_than: Option<PathBuf>,
    #[arg(
        long,
        value_name = "file",
        requires = "unstable",
        help_heading = "Unstable Options",
        help = "Only include files and directories older than the specified file. This compares mtime entries."
    )]
    older_mtime_than: Option<PathBuf>,
    #[arg(
        long,
        requires_all = ["unstable", "time-filter"],
        help_heading = "Unstable Options",
        help = "Behavior for entries missing a timestamp needed by the time filters (unstable). Values: include, exclude, now, epoch, or a datetime. [default: epoch]"
    )]
    missing_time: Option<MissingTimePolicy>,
    #[arg(
        short = 'q',
        help = "Force printing of non-graphic characters in file names as the character '?'"
    )]
    hide_control_chars: bool,
    #[arg(
        long,
        help = "Append file type indicators (/ for directories, @ for symlinks)"
    )]
    classify: bool,
    #[arg(
        long,
        visible_alias = "recursion",
        help = "Operate recursively on the content of directories (default)",
        default_value_t = true,
        default_value_if("no_recursive", ArgPredicate::Equals("true".into()), "false"),
        conflicts_with = "no_recursive"
    )]
    recursive: bool,
    #[arg(
        short = 'n',
        long = "no-recursive",
        visible_aliases = ["norecurse", "no-recursion"],
        action = ArgAction::SetTrue,
        help = "Do not operate recursively on the content of directories"
    )]
    no_recursive: (),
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
        long,
        help = "Filenames or patterns are separated by null characters, not by newlines"
    )]
    null: bool,
    #[command(flatten)]
    pub(crate) password: PasswordArgs,
    #[command(flatten)]
    pub(crate) archive: ArchiveFileArgs,
    #[command(flatten)]
    pub(crate) files: FileOperands,
    #[arg(long, action = clap::ArgAction::Help, help = "Print help")]
    help: (),
}

impl Command for ListCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        list_archive(ctx, self)
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug, ValueEnum)]
#[value(rename_all = "lower")]
pub(crate) enum Format {
    Line,
    Table,
    JsonL,
    Tree,
    BsdTar,
    Csv,
    Tsv,
}

impl Format {
    /// Returns true if this format is unstable and requires --unstable flag
    #[inline]
    const fn is_unstable(self) -> bool {
        matches!(self, Self::JsonL | Self::BsdTar | Self::Csv | Self::Tsv)
    }
}

impl fmt::Display for Format {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.to_possible_value().unwrap().get_name())
    }
}

#[derive(Debug)]
enum EntryType {
    File(String),
    Directory(String),
    SymbolicLink(String, String),
    HardLink(String, String),
    Unknown(String, DataKind),
}

impl EntryType {
    #[inline]
    fn name(&self) -> &str {
        match self {
            EntryType::File(name)
            | EntryType::Directory(name)
            | EntryType::SymbolicLink(name, _)
            | EntryType::HardLink(name, _)
            | EntryType::Unknown(name, _) => name,
        }
    }

    #[inline]
    fn bsd_long_style_display(&self) -> EntryTypeBsdLongStyleDisplay<'_> {
        EntryTypeBsdLongStyleDisplay(self)
    }
}

struct EntryTypeBsdLongStyleDisplay<'a>(&'a EntryType);

impl Display for EntryTypeBsdLongStyleDisplay<'_> {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self.0 {
            EntryType::File(name) => Display::fmt(&name, f),
            EntryType::Directory(name) if name.ends_with('/') => Display::fmt(&name, f),
            EntryType::Directory(name) => write!(f, "{name}/"),
            EntryType::SymbolicLink(name, link_to) => {
                write!(f, "{name} -> {link_to}")
            }
            EntryType::HardLink(name, link_to) => {
                write!(f, "{name} link to {link_to}")
            }
            EntryType::Unknown(name, _) => Display::fmt(&name, f),
        }
    }
}

/// Configuration for what metadata to collect in TableRow.
/// Using a dedicated struct avoids collecting expensive data when not needed.
#[derive(Copy, Clone, Debug, Default)]
struct CollectOptions {
    xattrs: bool,
    acl: bool,
    privates: bool,
    fflags: bool,
    link_target: bool,
}

impl CollectOptions {
    #[inline]
    const fn from_list_options(opts: &ListOptions) -> Self {
        // Link targets only needed for Table/long and BsdTar formats
        // which display "name -> target". Other formats only show filename.
        let link_target = match opts.format {
            Some(Format::Table) | Some(Format::BsdTar) => true,
            Some(_) => false,  // Line, Tree, JsonL, Csv, Tsv don't need it
            None => opts.long, // Default: depends on -l flag
        };
        Self {
            xattrs: opts.show_xattr,
            acl: opts.show_acl,
            privates: opts.show_private,
            fflags: opts.show_fflags,
            link_target,
        }
    }
}

struct TableRow {
    encryption: String,
    compression: String,
    ownership: crate::ext::ResolvedOwnership,
    raw_size: Option<u128>,
    compressed_size: usize,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
    accessed: Option<SystemTime>,
    entry_type: EntryType,
    xattrs: Vec<ExtendedAttribute>,
    acl: HashMap<chunk::AcePlatform, Vec<chunk::Ace>>,
    acl_chunk: Option<pna::AclChunk>,
    privates: Vec<(ChunkType, usize)>,
    fflags: Vec<String>,
}

impl TableRow {
    #[inline]
    fn has_acl(&self) -> bool {
        self.acl_chunk.is_some() || !self.acl.is_empty()
    }

    #[inline]
    fn permission_mode(&self) -> u16 {
        self.ownership.mode.unwrap_or(0)
    }

    /// Construct a TableRow from an entry, only collecting expensive metadata when needed.
    #[inline]
    fn from_entry<T>(
        entry: &NormalEntry<T>,
        read_options: &ReadOptions,
        solid: Option<&SolidHeader>,
        collect: CollectOptions,
    ) -> io::Result<Self>
    where
        T: AsRef<[u8]> + Clone,
        RawChunk<T>: Chunk,
    {
        let metadata = entry.metadata();
        let acl_chunk = if collect.acl {
            entry.acl_chunk()?
        } else {
            None
        };
        let acl = if let Some(chunk) = acl_chunk.as_ref().filter(|acl| acl.is_supported()) {
            crate::utils::acl::legacy::view(chunk)?
                .into_iter()
                .collect()
        } else if collect.acl {
            entry.acl()?
        } else {
            HashMap::new()
        };
        Ok(Self {
            encryption: match solid.map_or_else(
                || (entry.encryption(), entry.cipher_mode()),
                |s| (s.encryption(), s.cipher_mode()),
            ) {
                (Encryption::NO, _) => "-".into(),
                (encryption, cipher_mode) => {
                    format!("{encryption:?}({cipher_mode:?})").to_ascii_lowercase()
                }
            },
            compression: match (
                solid.map_or(entry.compression(), |s| s.compression()),
                solid,
            ) {
                (Compression::NO, None) => "-".into(),
                (Compression::NO, Some(_)) => "-(solid)".into(),
                (method, None) => format!("{method:?}").to_ascii_lowercase(),
                (method, Some(_)) => format!("{method:?}(solid)").to_ascii_lowercase(),
            },
            ownership: crate::ext::ResolvedOwnership::from_metadata(metadata),
            raw_size: metadata.raw_file_size(),
            compressed_size: metadata.compressed_size(),
            created: metadata.saturating_created_time(),
            modified: metadata.saturating_modified_time(),
            accessed: metadata.saturating_accessed_time(),
            entry_type: match entry.data_kind() {
                DataKind::SYMBOLIC_LINK => EntryType::SymbolicLink(
                    entry.name().to_string(),
                    // Only read link target if needed (requires decompression)
                    if collect.link_target {
                        match entry.content(read_options) {
                            Ok(EntryContent::SymbolicLink(target)) => target.to_string(),
                            _ => "-".into(),
                        }
                    } else {
                        String::new()
                    },
                ),
                DataKind::HARD_LINK => EntryType::HardLink(
                    entry.name().to_string(),
                    // Only read link target if needed (requires decompression)
                    if collect.link_target {
                        match entry.content(read_options) {
                            Ok(EntryContent::HardLink(target)) => target.to_string(),
                            _ => "-".into(),
                        }
                    } else {
                        String::new()
                    },
                ),
                DataKind::DIRECTORY => EntryType::Directory(entry.name().to_string()),
                DataKind::FILE => EntryType::File(entry.name().to_string()),
                kind => EntryType::Unknown(entry.name().to_string(), kind),
            },
            // Only collect xattrs if needed
            xattrs: if collect.xattrs {
                entry.metadata().xattrs().to_vec()
            } else {
                Vec::new()
            },
            acl,
            acl_chunk,
            // Only collect private chunks if needed
            privates: if collect.privates {
                entry
                    .extra_chunks()
                    .iter()
                    .filter(|it| {
                        it.ty() != chunk::faCe
                            && it.ty() != chunk::faCl
                            && it.ty() != ChunkType::aCLS
                    })
                    .map(|it| (it.ty(), it.data().len()))
                    .collect()
            } else {
                Vec::new()
            },
            // Only collect fflags if needed
            fflags: if collect.fflags {
                entry.fflags()
            } else {
                Vec::new()
            },
        })
    }
}

#[hooq::hooq(anyhow)]
fn list_archive(ctx: &crate::cli::GlobalContext, args: ListCommand) -> anyhow::Result<()> {
    if let Some(format) = args.format
        && format.is_unstable()
        && !ctx.unstable()
    {
        anyhow::bail!(
            "The '--format {}' option is unstable and requires --unstable flag",
            format
        );
    }
    let password = ask_password(args.password)?;
    let time_filters = TimeFilterResolver {
        newer_ctime_than: args.newer_ctime_than.as_deref(),
        older_ctime_than: args.older_ctime_than.as_deref(),
        newer_ctime: args.newer_ctime.map(|it| it.to_system_time()),
        older_ctime: args.older_ctime.map(|it| it.to_system_time()),
        newer_mtime_than: args.newer_mtime_than.as_deref(),
        older_mtime_than: args.older_mtime_than.as_deref(),
        newer_mtime: args.newer_mtime.map(|it| it.to_system_time()),
        older_mtime: args.older_mtime.map(|it| it.to_system_time()),
        missing_ctime: args.missing_time.unwrap_or_default(),
        missing_mtime: args.missing_time.unwrap_or_default(),
    }
    .resolve()?;

    let options = ListOptions {
        long: args.long,
        header: args.header,
        solid: args.solid,
        show_xattr: args.show_xattr,
        show_acl: args.show_acl,
        show_fflags: args.show_fflags,
        show_private: args.show_private,
        time_format: if args.long_time {
            TimeFormat::Long
        } else {
            TimeFormat::Auto(SystemTime::now())
        },
        time_field: args.time.unwrap_or_default(),
        numeric_owner: args.numeric_owner,
        hide_control_chars: args.hide_control_chars,
        classify: args.classify,
        dir_trailing_slash: false,
        format: args.format,
        out_to_stderr: false,
        color: ctx.color(),
        time_filters,
        line_ending: LineEnding::default(),
    };
    let archive = args.archive.file;
    let files = args.files.files;
    let files_globs =
        BsdGlobMatcher::new(files.iter().map(|it| it.as_str())).with_no_recursive(!args.recursive);

    let mut exclude = args.exclude;
    if let Some(p) = args.exclude_from {
        exclude.extend(read_paths(p, args.null)?);
    }
    let vcs_patterns = args
        .exclude_vcs
        .then(|| VCS_FILES.iter().copied())
        .into_iter()
        .flatten();
    let filter = PathFilter::new(
        args.include.iter().map(|s| s.as_str()),
        exclude.iter().map(|s| s.as_str()).chain(vcs_patterns),
    );

    let mut source = SplitArchiveReader::new(collect_split_archives(&archive)?)?;
    let password = password.as_deref();
    let read_options = ReadOptions::with_password(password);
    let mut entries = Vec::new();
    let collect_opts = CollectOptions::from_list_options(&options);
    source.for_each_read_entry(
        #[hooq::skip_all]
        |entry| {
        match entry? {
            ReadEntry::Solid(solid) if options.solid => {
                for entry in solid.entries(&read_options)? {
                    entries.push(TableRow::from_entry(
                        &entry?,
                        &read_options,
                        Some(solid.header()),
                        collect_opts,
                    )?)
                }
            }
            ReadEntry::Solid(_) => {
                log::warn!(
                    "This archive contain solid mode entry. if you need to show it use --solid option."
                );
            }
            ReadEntry::Normal(item) => {
                entries.push(TableRow::from_entry(&item, &read_options, None, collect_opts)?)
            }
        }
            Ok(())
        },
        false,
    )?;
    print_entries(entries, files_globs, filter, options)
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

impl LineEnding {
    #[inline]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::Crlf => "\r\n",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum TimeFormat {
    Auto(SystemTime),
    Long,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, ValueEnum)]
#[value(rename_all = "lower")]
pub(crate) enum TimeField {
    Created,
    #[default]
    Modified,
    Accessed,
}

impl TimeField {
    #[inline]
    const fn as_str(&self) -> &'static str {
        match self {
            TimeField::Created => "Created",
            TimeField::Modified => "Modified",
            TimeField::Accessed => "Accessed",
        }
    }
}

pub(crate) struct ListOptions {
    pub(crate) long: bool,
    pub(crate) header: bool,
    pub(crate) solid: bool,
    pub(crate) show_xattr: bool,
    pub(crate) show_acl: bool,
    pub(crate) show_fflags: bool,
    pub(crate) show_private: bool,
    pub(crate) time_format: TimeFormat,
    pub(crate) time_field: TimeField,
    pub(crate) numeric_owner: bool,
    pub(crate) hide_control_chars: bool,
    pub(crate) classify: bool,
    pub(crate) dir_trailing_slash: bool,
    pub(crate) format: Option<Format>,
    pub(crate) out_to_stderr: bool,
    pub(crate) color: ColorChoice,
    pub(crate) time_filters: TimeFilters,
    pub(crate) line_ending: LineEnding,
}

pub(crate) fn run_list_archive<'a>(
    archive_provider: impl IntoIterator<Item = impl Read>,
    password: Option<&[u8]>,
    files_globs: BsdGlobMatcher,
    filter: PathFilter<'a>,
    args: ListOptions,
    fast_read: bool,
    allow_concatenated_archives: bool,
) -> anyhow::Result<()> {
    let collect_opts = CollectOptions::from_list_options(&args);
    let read_options = ReadOptions::with_password(password);

    if !fast_read || files_globs.is_empty() {
        let mut entries = Vec::new();
        run_read_entries_readers(
            archive_provider,
            |entry| {
                match entry? {
                    ReadEntry::Solid(solid) if args.solid => {
                        for entry in solid.entries(&read_options)? {
                            entries.push(TableRow::from_entry(
                                &entry?,
                                &read_options,
                                Some(solid.header()),
                                collect_opts,
                            )?)
                        }
                    }
                    ReadEntry::Solid(_) => {
                        log::warn!(
                            "This archive contain solid mode entry. if you need to show it use --solid option."
                        );
                    }
                    ReadEntry::Normal(item) => entries.push(TableRow::from_entry(
                        &item,
                        &read_options,
                        None,
                        collect_opts,
                    )?),
                }
                Ok(())
            },
            allow_concatenated_archives,
        )?;
        return print_entries(entries, files_globs, filter, args);
    }

    let mut entries = Vec::new();
    let mut globs = files_globs;
    let filter_ref = &filter;
    run_read_entries_readers_stoppable(
        archive_provider,
        |entry| {
            match entry? {
                ReadEntry::Solid(solid) if args.solid => {
                    for entry in solid.entries(&read_options)? {
                        let entry = entry?;
                        let entry_path = entry.name().to_string();
                        if !globs.matches_any_pattern(&entry_path) {
                            continue;
                        }
                        let row = TableRow::from_entry(
                            &entry,
                            &read_options,
                            Some(solid.header()),
                            collect_opts,
                        )?;
                        let time_ok = args.time_filters.matches(row.created, row.modified);
                        if time_ok && !filter_ref.excluded(row.entry_type.name()) {
                            globs.mark_satisfied(&entry_path);
                            entries.push(row);
                        }
                        if globs.all_matched() {
                            return Ok(ProcessAction::Stop);
                        }
                    }
                }
                ReadEntry::Solid(_) => {
                    log::warn!(
                        "This archive contain solid mode entry. if you need to show it use --solid option."
                    );
                }
                ReadEntry::Normal(item) => {
                    let entry_path = item.name().to_string();
                    if !globs.matches_any_pattern(&entry_path) {
                        return Ok(ProcessAction::Continue);
                    }
                    let row = TableRow::from_entry(&item, &read_options, None, collect_opts)?;
                    let time_ok = args.time_filters.matches(row.created, row.modified);
                    if time_ok && !filter_ref.excluded(row.entry_type.name()) {
                        globs.mark_satisfied(&entry_path);
                        entries.push(row);
                    }
                    if globs.all_matched() {
                        return Ok(ProcessAction::Stop);
                    }
                }
            }
            Ok(ProcessAction::Continue)
        },
        allow_concatenated_archives,
    )?;

    globs.ensure_all_matched()?;
    if args.out_to_stderr {
        let out = anstream::AutoStream::new(io::stderr().lock(), args.color.into());
        print_formatted_entries(entries, &args, out)?;
    } else {
        let out = anstream::AutoStream::new(io::stdout().lock(), args.color.into());
        print_formatted_entries(entries, &args, out)?;
    }
    Ok(())
}

fn print_entries<'a>(
    entries: Vec<TableRow>,
    mut globs: BsdGlobMatcher,
    filter: PathFilter<'a>,
    options: ListOptions,
) -> anyhow::Result<()> {
    let entries = entries
        .into_iter()
        .filter(|r| {
            let matched = globs.is_empty() || globs.matches(r.entry_type.name());
            let time_ok = options.time_filters.matches(r.created, r.modified);
            matched && time_ok && !filter.excluded(r.entry_type.name())
        })
        .collect::<Vec<_>>();
    globs.ensure_all_matched()?;
    if options.out_to_stderr {
        let stream = anstream::AutoStream::new(io::stderr().lock(), options.color.into());
        let out = io::BufWriter::new(stream);
        print_formatted_entries(entries, &options, out)
    } else {
        let stream = anstream::AutoStream::new(io::stdout().lock(), options.color.into());
        let out = io::BufWriter::new(stream);
        print_formatted_entries(entries, &options, out)
    }
}

fn print_formatted_entries(
    entries: Vec<TableRow>,
    options: &ListOptions,
    out: impl Write,
) -> anyhow::Result<()> {
    match options.format {
        Some(Format::Line) => simple_list_entries_to(entries, options, out)?,
        Some(Format::JsonL) => json_line_entries_to(entries, options, out)?,
        Some(Format::Table) => detail_list_entries_to(entries, options, out)?,
        Some(Format::Tree) => tree_entries_to(entries, options, out)?,
        Some(Format::BsdTar) => bsd_tar_list_entries_to(entries, options, out)?,
        Some(Format::Csv) => csv_entries_to(entries, options, out)?,
        Some(Format::Tsv) => tsv_entries_to(entries, options, out)?,
        None if options.long => detail_list_entries_to(entries, options, out)?,
        None => simple_list_entries_to(entries, options, out)?,
    };
    Ok(())
}

/// True when the resolved ownership carries a displayable user/group identity
/// (a uid/gid, or a non-empty user/group name). A `permission_mode`-only or
/// SID-only entry has no POSIX owner/group to show and must render blank
/// rather than a synthesized uid/gid `0`.
#[inline]
fn has_owner_group_identity(o: &crate::ext::ResolvedOwnership) -> bool {
    o.uid.is_some()
        || o.gid.is_some()
        || o.uname.as_deref().is_some_and(|v| !v.is_empty())
        || o.gname.as_deref().is_some_and(|v| !v.is_empty())
}

fn bsd_tar_list_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    mut out: impl Write,
) -> io::Result<()> {
    let now = SystemTime::now();
    let tz = TimeZone::system();
    let mut u_width = 6usize;
    let mut gs_width = 13usize;
    for row in entries {
        let nlink = 0; // BSD tar show always 0
        let permission = row.permission_mode();
        let has_acl = row.has_acl();
        let perm = PermissionDisplay::bsdtar(&row.entry_type, permission, has_acl);
        let size = row.raw_size.unwrap_or(0);
        let mtime = bsd_tar_time(now, &tz, row.modified.unwrap_or(now));
        let (uname, gname): (Cow<str>, Cow<str>) = if !has_owner_group_identity(&row.ownership) {
            (Cow::default(), Cow::default())
        } else {
            let o = &row.ownership;
            (
                if options.numeric_owner || o.uname.as_deref().unwrap_or("").is_empty() {
                    o.uid
                        .map_or_else(Cow::default, |uid| Cow::Owned(format!("{uid} ")))
                } else {
                    Cow::Owned(o.uname.clone().unwrap_or_default())
                },
                if options.numeric_owner || o.gname.as_deref().unwrap_or("").is_empty() {
                    o.gid
                        .map_or_else(Cow::default, |gid| Cow::Owned(gid.to_string()))
                } else {
                    Cow::Owned(o.gname.clone().unwrap_or_default())
                },
            )
        };
        let name = row.entry_type.bsd_long_style_display();
        u_width = u_width.max(uname.len());
        let gname_len = gname.len();
        let size_str = size.to_string();
        gs_width = gs_width.max(gname_len + size_str.len() + 1);
        let size_width = gs_width - gname_len;

        // permission nlink uname gname size mtime name link
        // ex: -rw-r--r--  0 1000   1000        0 Jan  1  1980 f
        write!(
            out,
            "{perm} {nlink} {uname:<u_width$} {gname}{size_str:>size_width$} {mtime} {name}{}",
            options.line_ending.as_str()
        )?;
    }
    Ok(())
}

#[inline]
fn bsd_tar_time(now: SystemTime, tz: &TimeZone, time: SystemTime) -> String {
    datetime(TimeFormat::Auto(now), tz, time)
}

struct SimpleListDisplay<'a> {
    entries: &'a [TableRow],
    options: &'a ListOptions,
}

impl<'a> Display for SimpleListDisplay<'a> {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        use core::fmt::Write;
        self.entries.iter().try_for_each(|path| {
            let name = path.entry_type.name();
            if self.options.hide_control_chars {
                Display::fmt(&hide_control_chars(name), f)
            } else {
                Display::fmt(name, f)
            }?;
            match &path.entry_type {
                EntryType::Directory(name)
                    if (self.options.dir_trailing_slash || self.options.classify)
                        && !name.ends_with('/') =>
                {
                    f.write_char('/')?
                }
                EntryType::SymbolicLink(_, _) if self.options.classify => f.write_char('@')?,
                _ => (),
            };
            f.write_str(self.options.line_ending.as_str())
        })
    }
}

fn simple_list_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    mut out: impl Write,
) -> io::Result<()> {
    let display = SimpleListDisplay {
        entries: &entries,
        options,
    };
    write!(out, "{display}")
}

fn detail_list_entries_to(
    entries: impl IntoIterator<Item = TableRow>,
    options: &ListOptions,
    mut out: impl Write,
) -> io::Result<()> {
    let underline = Color::new("\x1B[4m", "\x1B[0m");
    let reset = Color::new("\x1B[8m", "\x1B[0m");
    let tz = TimeZone::system();
    let mut acl_rows = Vec::new();
    let mut xattr_rows = Vec::new();
    let mut builder = TableBuilder::new();
    builder.set_empty(String::new());
    if options.header {
        let header = [
            Some("Encryption"),
            Some("Compression"),
            Some("Permissions"),
            options.show_fflags.then_some("Fflags"),
            Some("Raw Size"),
            Some("Compressed Size"),
            Some("User"),
            Some("Group"),
            Some(options.time_field.as_str()),
            Some("Name"),
        ];
        builder.push_record(header.into_iter().flatten());
    }
    for content in entries {
        let has_acl = content.has_acl();
        let has_xattr = !content.xattrs.is_empty();
        let permission_mode = content.permission_mode();
        let (user, group) = if !has_owner_group_identity(&content.ownership) {
            ("-".to_string(), "-".to_string())
        } else {
            (
                content
                    .ownership
                    .owner_display(options.numeric_owner)
                    .to_string(),
                content
                    .ownership
                    .group_display(options.numeric_owner)
                    .to_string(),
            )
        };
        builder.push_record(
            [
                Some(content.encryption),
                Some(content.compression),
                Some(paint_permission(
                    &content.entry_type,
                    permission_mode,
                    has_xattr,
                    has_acl,
                )),
                options.show_fflags.then(|| {
                    if content.fflags.is_empty() {
                        "-".into()
                    } else {
                        content.fflags.join(",")
                    }
                }),
                Some(
                    content
                        .raw_size
                        .map_or_else(|| "-".into(), |size| size.to_string()),
                ),
                Some(content.compressed_size.to_string()),
                Some(user),
                Some(group),
                Some(
                    match options.time_field {
                        TimeField::Created => content.created,
                        TimeField::Modified => content.modified,
                        TimeField::Accessed => content.accessed,
                    }
                    .map_or_else(|| "-".into(), |d| datetime(options.time_format, &tz, d)),
                ),
                Some(detailed_format_name(content.entry_type, options)),
            ]
            .into_iter()
            .flatten(),
        );
        if options.show_acl {
            if let Some(chunk) = &content.acl_chunk
                && content.acl.is_empty()
            {
                builder.push_record([
                    String::new(),
                    String::new(),
                    format!("aCLS: {}", const_hex::display(&chunk.to_bytes())),
                ]);
                acl_rows.push(builder.count_records());
            }
            let acl = content.acl.into_iter().flat_map(|(platform, ace)| {
                ace.into_iter().map(move |it| chunk::AceWithPlatform {
                    platform: Some(platform.clone()),
                    ace: it,
                })
            });
            for a in acl {
                builder.push_record([String::new(), String::new(), a.to_string()]);
                acl_rows.push(builder.count_records());
            }
        }
        if options.show_xattr {
            for x in &content.xattrs {
                builder.push_record([
                    String::new(),
                    String::new(),
                    if x.flags() == 0 {
                        x.name().into()
                    } else {
                        format!("{} [flags=0x{:02x}]", x.name(), x.flags())
                    },
                    x.value().len().to_string(),
                ]);
                xattr_rows.push(builder.count_records());
            }
        }
        if options.show_private {
            for &(ty, length) in &content.privates {
                builder.push_record([
                    String::new(),
                    String::new(),
                    format!("chunk:{ty}"),
                    length.to_string(),
                ]);
            }
        }
    }
    let mut table = builder.build();
    // Determine size columns for right alignment
    let size_cols_start = if options.show_fflags { 4 } else { 3 };
    let size_cols_end = size_cols_start + 1;
    table
        .with(TableStyle::empty())
        .with(Colorization::columns(
            [
                Some(Color::FG_MAGENTA),                         // Encryption
                Some(Color::FG_BLUE),                            // Compression
                Some(Color::empty()),                            // Permissions
                options.show_fflags.then_some(Color::FG_YELLOW), // Fflags
                Some(Color::FG_GREEN),                           // Raw Size
                Some(Color::FG_GREEN),                           // Compressed Size
                Some(Color::FG_CYAN),                            // User
                Some(Color::FG_CYAN),                            // Group
                Some(Color::FG_CYAN),                            // Time
                Some(Color::empty()),                            // Name
            ]
            .into_iter()
            .flatten(),
        ))
        .with(
            Modify::new(Segment::new(.., size_cols_start..=size_cols_end)).with(Alignment::right()),
        );
    if options.header {
        table.with(Colorization::exact([underline], Rows::first()));
    }
    table.with(Padding::new(0, 1, 0, 0)).with(PaddingColor::new(
        Color::empty(),
        reset,
        Color::empty(),
        Color::empty(),
    ));
    writeln!(out, "{table}")
}

fn detailed_format_name(entry: EntryType, options: &ListOptions) -> String {
    let name = match entry {
        EntryType::Directory(path) if options.classify && !path.ends_with('/') => {
            format!("{path}/")
        }
        EntryType::SymbolicLink(name, link_to) if options.classify => {
            format!("{name}@ -> {link_to}")
        }
        EntryType::File(path) | EntryType::Directory(path) | EntryType::Unknown(path, _) => path,
        EntryType::SymbolicLink(path, link_to) | EntryType::HardLink(path, link_to) => {
            format!("{path} -> {link_to}")
        }
    };
    if options.hide_control_chars {
        hide_control_chars(&name).to_string()
    } else {
        name
    }
}

const DURATION_SIX_MONTH: Duration = Duration::from_secs(60 * 60 * 24 * 30 * 6);

fn within_six_months(now: SystemTime, x: SystemTime) -> bool {
    let six_months_ago = now - DURATION_SIX_MONTH;
    six_months_ago <= x
}

fn datetime(format: TimeFormat, tz: &TimeZone, time: SystemTime) -> String {
    let Some(zoned) = system_time_to_local_opt(tz, time) else {
        return UNREPRESENTABLE_TIME_PLACEHOLDER.to_owned();
    };
    let fmt = match format {
        TimeFormat::Auto(now) if within_six_months(now, time) => "%b %e %H:%M",
        TimeFormat::Auto(_) => "%b %e  %Y",
        TimeFormat::Long => "%b %e %H:%M:%S %Y",
    };
    zoned.strftime(fmt).to_string()
}

/// Matches bsdtar's placeholder so unrepresentable values never look like real dates.
const UNREPRESENTABLE_TIME_PLACEHOLDER: &str = "-- -- ----";

#[inline]
fn system_time_to_local_opt(tz: &TimeZone, time: SystemTime) -> Option<ZonedDateTime> {
    let (sec, nsec) = system_time_to_unix_timestamp(time)?;
    unix_timestamp_to_local_opt(tz, sec, nsec)
}

#[inline]
fn system_time_to_unix_timestamp(time: SystemTime) -> Option<(i64, u32)> {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => Some((i64::try_from(d.as_secs()).ok()?, d.subsec_nanos())),
        Err(e) => {
            let d = e.duration();
            let secs = i64::try_from(d.as_secs()).ok()?;
            let (carry, nsec) = match d.subsec_nanos() {
                0 => (0, 0),
                n => (1, 1_000_000_000 - n),
            };
            Some((-secs - carry, nsec))
        }
    }
}

#[inline]
fn unix_timestamp_to_local_opt(tz: &TimeZone, sec: i64, nsec: u32) -> Option<ZonedDateTime> {
    Timestamp::new(sec, nsec as i32)
        .ok()
        .map(|ts| ts.to_zoned_datetime(tz.clone()))
}

#[inline]
fn hide_control_chars(s: &str) -> impl Display + '_ {
    use core::fmt::Write;
    fmt::from_fn(|f| {
        s.chars().try_for_each(|c| {
            if c.is_control() {
                f.write_char('?')
            } else {
                f.write_char(c)
            }
        })
    })
}

#[derive(Clone, Eq, PartialEq, Debug)]
struct StyledDisplay<'s, T> {
    style: &'s Style,
    v: T,
}

impl<T: Display> Display for StyledDisplay<'_, T> {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}{}{:#}", self.style, self.v, self.style)
    }
}

trait StyleExt<T> {
    fn paint(&self, v: T) -> StyledDisplay<'_, T>;
}

impl<T: Display> StyleExt<T> for Style {
    #[inline]
    fn paint(&self, v: T) -> StyledDisplay<'_, T> {
        StyledDisplay { style: self, v }
    }
}

const STYLE_READ: Style = Style::new().fg_color(Some(Colour::Ansi(AnsiColor::Yellow)));
const STYLE_WRITE: Style = Style::new().fg_color(Some(Colour::Ansi(AnsiColor::Red)));
const STYLE_EXEC: Style = Style::new().fg_color(Some(Colour::Ansi(AnsiColor::Blue)));
const STYLE_DIR: Style = Style::new().fg_color(Some(Colour::Ansi(AnsiColor::Magenta)));
const STYLE_LINK: Style = Style::new().fg_color(Some(Colour::Ansi(AnsiColor::Cyan)));
const STYLE_HYPHEN: Style = Style::new();

fn kind_paint(kind: &EntryType) -> impl Display + 'static {
    match kind {
        EntryType::File(_) | EntryType::HardLink(_, _) => STYLE_HYPHEN.paint('.'),
        EntryType::Directory(_) => STYLE_DIR.paint('d'),
        EntryType::SymbolicLink(_, _) => STYLE_LINK.paint('l'),
        EntryType::Unknown(_, _) => STYLE_HYPHEN.paint('?'),
    }
}

fn paint_permission(kind: &EntryType, permission: u16, has_xattr: bool, has_acl: bool) -> String {
    let paint = |style: &'static Style, c: char, bit: u16| {
        if permission & bit != 0 {
            style.paint(c)
        } else {
            STYLE_HYPHEN.paint('-')
        }
    };

    format!(
        "{}{}{}{}{}{}{}{}{}{}{}",
        kind_paint(kind),
        paint(&STYLE_READ, 'r', 0b100000000),  // owner_read
        paint(&STYLE_WRITE, 'w', 0b010000000), // owner_write
        paint(&STYLE_EXEC, 'x', 0b001000000),  // owner_exec
        paint(&STYLE_READ, 'r', 0b000100000),  // group_read
        paint(&STYLE_WRITE, 'w', 0b000010000), // group_write
        paint(&STYLE_EXEC, 'x', 0b000001000),  // group_exec
        paint(&STYLE_READ, 'r', 0b000000100),  // other_read
        paint(&STYLE_WRITE, 'w', 0b000000010), // other_write
        paint(&STYLE_EXEC, 'x', 0b000000001),  // other_exec
        STYLE_HYPHEN.paint(if has_xattr {
            '@'
        } else if has_acl {
            '+'
        } else {
            ' '
        }),
    )
}

const fn kind_char(kind: &EntryType) -> char {
    match kind {
        EntryType::File(_) | EntryType::HardLink(_, _) => '-',
        EntryType::Directory(_) => 'd',
        EntryType::SymbolicLink(_, _) => 'l',
        EntryType::Unknown(_, _) => '?',
    }
}

struct PermissionDisplay {
    kind: char,
    permission: u16,
    indicator: char,
}

impl PermissionDisplay {
    const fn new(kind: &EntryType, permission: u16, has_xattr: bool, has_acl: bool) -> Self {
        Self {
            kind: kind_char(kind),
            permission,
            indicator: if has_xattr {
                '@'
            } else if has_acl {
                '+'
            } else {
                ' '
            },
        }
    }

    /// Match bsdtar's `archive_entry_strmode`: `'h'` for hardlinks,
    /// only `'+'` for ACL (no `'@'` for xattr).
    const fn bsdtar(kind: &EntryType, permission: u16, has_acl: bool) -> Self {
        Self {
            kind: match kind {
                EntryType::File(_) => '-',
                EntryType::HardLink(_, _) => 'h',
                EntryType::Directory(_) => 'd',
                EntryType::SymbolicLink(_, _) => 'l',
                EntryType::Unknown(_, _) => '?',
            },
            permission,
            indicator: if has_acl { '+' } else { ' ' },
        }
    }
}

impl fmt::Display for PermissionDisplay {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        #[inline(always)]
        const fn paint(permission: u16, c: char, bit: u16) -> char {
            if permission & bit != 0 { c } else { '-' }
        }
        use core::fmt::Write;
        let p = self.permission;
        f.write_char(self.kind)?;
        f.write_char(paint(p, 'r', 0b100000000))?; // owner_read
        f.write_char(paint(p, 'w', 0b010000000))?; // owner_write
        f.write_char(paint(p, 'x', 0b001000000))?; // owner_exec
        f.write_char(paint(p, 'r', 0b000100000))?; // group_read
        f.write_char(paint(p, 'w', 0b000010000))?; // group_write
        f.write_char(paint(p, 'x', 0b000001000))?; // group_exec
        f.write_char(paint(p, 'r', 0b000000100))?; // other_read
        f.write_char(paint(p, 'w', 0b000000010))?; // other_write
        f.write_char(paint(p, 'x', 0b000000001))?; // other_exec
        f.write_char(self.indicator)
    }
}

#[derive(Serialize, Debug)]
struct FileInfo<'a> {
    filename: &'a str,
    permissions: String,
    owner: &'a str,
    group: &'a str,
    raw_size: u128,
    size: usize,
    encryption: &'a str,
    compression: &'a str,
    created: String,
    modified: String,
    accessed: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fflags: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acl: Option<Vec<AclEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acl_chunk: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    xattr: Option<Vec<XAttr<'a>>>,
}

#[derive(Serialize, Debug)]
struct AclEntry {
    platform: String,
    entries: Vec<String>,
}

#[derive(Debug)]
struct Base64Value<'a> {
    value: &'a [u8],
}

impl Serialize for Base64Value<'_> {
    #[inline]
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&base64::display::Base64Display::new(
            self.value,
            &base64::engine::general_purpose::STANDARD,
        ))
    }
}

#[derive(Serialize, Debug)]
struct XAttr<'a> {
    key: &'a str,
    value: Base64Value<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flags: Option<u8>,
}

fn json_line_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    mut out: impl Write,
) -> anyhow::Result<()> {
    let show_fflags = options.show_fflags;
    let show_acl = options.show_acl;
    let show_xattr = options.show_xattr;
    let tz = TimeZone::system();
    let entries = entries
        .par_iter()
        .map(|it| {
            let permission_mode = it.permission_mode();
            let owner = it.ownership.uname.as_deref().unwrap_or("");
            let group = it.ownership.gname.as_deref().unwrap_or("");
            FileInfo {
                filename: it.entry_type.name(),
                permissions: PermissionDisplay::new(
                    &it.entry_type,
                    permission_mode,
                    !it.xattrs.is_empty(),
                    it.has_acl(),
                )
                .to_string(),
                owner,
                group,
                raw_size: it.raw_size.unwrap_or_default(),
                size: it.compressed_size,
                encryption: &it.encryption,
                compression: &it.compression,
                created: it
                    .created
                    .map_or_else(String::new, |d| datetime(TimeFormat::Long, &tz, d)),
                modified: it
                    .modified
                    .map_or_else(String::new, |d| datetime(TimeFormat::Long, &tz, d)),
                accessed: it
                    .accessed
                    .map_or_else(String::new, |d| datetime(TimeFormat::Long, &tz, d)),
                fflags: show_fflags.then_some(it.fflags.as_slice()),
                acl: show_acl.then(|| {
                    it.acl
                        .iter()
                        .map(|(platform, ace)| AclEntry {
                            platform: platform.to_string(),
                            entries: ace.iter().map(|it| it.to_string()).collect(),
                        })
                        .collect()
                }),
                acl_chunk: if show_acl && it.acl.is_empty() {
                    it.acl_chunk
                        .as_ref()
                        .map(|chunk| const_hex::encode(chunk.to_bytes()))
                } else {
                    None
                },
                xattr: show_xattr.then(|| {
                    it.xattrs
                        .iter()
                        .map(|x| XAttr {
                            key: x.name(),
                            value: Base64Value { value: x.value() },
                            flags: (x.flags() != 0).then_some(x.flags()),
                        })
                        .collect()
                }),
            }
        })
        .collect::<Vec<_>>();

    for line in entries {
        serde_json::to_writer(&mut out, &line)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn csv_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    out: impl Write,
) -> io::Result<()> {
    delimited_entries_to(entries, options, csv::Writer::from_writer(out))
}

fn tsv_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    out: impl Write,
) -> io::Result<()> {
    delimited_entries_to(
        entries,
        options,
        csv::WriterBuilder::new().delimiter(b'\t').from_writer(out),
    )
}

fn delimited_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    mut wtr: csv::Writer<impl Write>,
) -> io::Result<()> {
    wtr.write_record(
        [
            Some("filename"),
            Some("permissions"),
            Some("owner"),
            Some("group"),
            Some("raw_size"),
            Some("compressed_size"),
            Some("encryption"),
            Some("compression"),
            options.show_fflags.then_some("fflags"),
            Some(options.time_field.as_str()),
        ]
        .into_iter()
        .flatten(),
    )?;

    let tz = TimeZone::system();
    let rows = entries
        .par_iter()
        .map(|row| {
            let permission_mode = row.permission_mode();
            let (owner, group) = if !has_owner_group_identity(&row.ownership) {
                (String::new(), String::new())
            } else {
                (
                    row.ownership
                        .owner_display(options.numeric_owner)
                        .to_string(),
                    row.ownership
                        .group_display(options.numeric_owner)
                        .to_string(),
                )
            };
            let time = match options.time_field {
                TimeField::Created => row.created,
                TimeField::Modified => row.modified,
                TimeField::Accessed => row.accessed,
            }
            .map_or_else(String::new, |d| datetime(TimeFormat::Long, &tz, d));

            [
                Some(row.entry_type.name().to_string()),
                Some(
                    PermissionDisplay::new(
                        &row.entry_type,
                        permission_mode,
                        !row.xattrs.is_empty(),
                        row.has_acl(),
                    )
                    .to_string(),
                ),
                Some(owner),
                Some(group),
                Some(row.raw_size.unwrap_or(0).to_string()),
                Some(row.compressed_size.to_string()),
                Some(row.encryption.clone()),
                Some(row.compression.clone()),
                options.show_fflags.then(|| row.fflags.join(",")),
                Some(time),
            ]
            .into_iter()
            .flatten()
        })
        .collect::<Vec<_>>();

    for row in rows {
        wtr.write_record(row)?;
    }

    wtr.flush()?;
    Ok(())
}

#[derive(Default)]
struct FileTree<'s> {
    kind: Option<DataKind>,
    children: BTreeMap<&'s str, FileTree<'s>>,
}

impl<'s> FileTree<'s> {
    #[inline]
    fn insert(&mut self, path: &'s str, kind: DataKind) {
        let mut parts = path.split('/').filter(|p| !p.is_empty());
        let Some(first) = parts.next() else { return };
        let mut node = self.children.entry(first).or_default();
        for part in parts {
            node = node.children.entry(part).or_default();
        }
        node.kind = Some(kind);
    }
}

struct TreeLabel<'a> {
    name: &'a str,
    kind: DataKind,
    classify: bool,
    hide_control_chars: bool,
}

impl TreeLabel<'_> {
    #[inline]
    fn root() -> Self {
        Self {
            name: ".",
            kind: DataKind::FILE,
            classify: false,
            hide_control_chars: false,
        }
    }
}

impl Display for TreeLabel<'_> {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        use core::fmt::Write as _;
        if self.hide_control_chars {
            Display::fmt(&hide_control_chars(self.name), f)?;
        } else {
            f.write_str(self.name)?;
        }
        match self.kind {
            DataKind::DIRECTORY if self.classify => f.write_char('/')?,
            DataKind::SYMBOLIC_LINK if self.classify => f.write_char('@')?,
            _ => {}
        }
        Ok(())
    }
}

fn tree_entries_to(
    entries: Vec<TableRow>,
    options: &ListOptions,
    mut out: impl Write,
) -> io::Result<()> {
    let mut files = FileTree::default();
    for it in &entries {
        let (name, kind) = match &it.entry_type {
            EntryType::File(name) => (name.as_str(), DataKind::FILE),
            EntryType::Directory(name) => (name.as_str(), DataKind::DIRECTORY),
            EntryType::SymbolicLink(name, _) => (name.as_str(), DataKind::SYMBOLIC_LINK),
            EntryType::HardLink(name, _) => (name.as_str(), DataKind::HARD_LINK),
            EntryType::Unknown(name, kind) => (name.as_str(), *kind),
        };
        files.insert(name, kind);
    }
    let mut tree = termtree::Tree::new(TreeLabel::root());
    append_tree_children(&mut tree, &files, options);
    writeln!(out, "{tree}")
}

fn append_tree_children<'a, 's>(
    parent: &mut termtree::Tree<TreeLabel<'a>>,
    node: &'a FileTree<'s>,
    options: &ListOptions,
) where
    's: 'a,
{
    for (name, child) in &node.children {
        let kind = child.kind.unwrap_or(DataKind::DIRECTORY);
        let mut term = termtree::Tree::new(TreeLabel {
            name,
            kind,
            classify: options.classify,
            hide_control_chars: options.hide_control_chars,
        });
        append_tree_children(&mut term, child, options);
        parent.push(term);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_epoch_is_representable() {
        assert!(system_time_to_local_opt(&TimeZone::UTC, SystemTime::UNIX_EPOCH).is_some());
        assert_eq!(
            system_time_to_unix_timestamp(SystemTime::UNIX_EPOCH),
            Some((0, 0))
        );
    }

    #[test]
    fn pre_epoch_subsecond_borrows_one_second() {
        assert_eq!(
            system_time_to_unix_timestamp(SystemTime::UNIX_EPOCH - Duration::from_millis(1)),
            Some((-1, 999_000_000))
        );
    }

    #[test]
    fn pre_epoch_whole_second_keeps_zero_subsecond() {
        assert_eq!(
            system_time_to_unix_timestamp(SystemTime::UNIX_EPOCH - Duration::from_secs(1)),
            Some((-1, 0))
        );
    }

    #[test]
    fn jiff_window_inclusive_boundaries_are_representable() {
        assert!(
            unix_timestamp_to_local_opt(&TimeZone::UTC, Timestamp::MIN.as_second(), 0).is_some()
        );
        assert!(
            unix_timestamp_to_local_opt(&TimeZone::UTC, Timestamp::MAX.as_second(), 0).is_some()
        );
    }

    #[test]
    fn one_second_past_jiff_max_is_unrepresentable() {
        assert!(
            unix_timestamp_to_local_opt(&TimeZone::UTC, Timestamp::MAX.as_second() + 1, 0)
                .is_none()
        );
    }

    #[test]
    fn unknown_entry_type_does_not_render_as_file() {
        let entry_type =
            EntryType::Unknown("private-entry".into(), DataKind::new_private(128).unwrap());

        assert_eq!(entry_type.name(), "private-entry");
        assert_eq!(
            entry_type.bsd_long_style_display().to_string(),
            "private-entry"
        );
        assert_eq!(kind_char(&entry_type), '?');
        assert_eq!(
            PermissionDisplay::new(&entry_type, 0o644, false, false).to_string(),
            "?rw-r--r-- "
        );
        assert_eq!(
            PermissionDisplay::bsdtar(&entry_type, 0o644, false).to_string(),
            "?rw-r--r-- "
        );
    }

    #[test]
    fn i64_max_seconds_exceed_jiff_window() {
        assert!(unix_timestamp_to_local_opt(&TimeZone::UTC, i64::MAX, 0).is_none());
    }

    #[test]
    fn i64_min_seconds_exceed_jiff_window() {
        assert!(unix_timestamp_to_local_opt(&TimeZone::UTC, i64::MIN, 0).is_none());
    }

    #[test]
    fn system_time_past_jiff_max_renders_placeholder() {
        let past_jiff_window =
            SystemTime::UNIX_EPOCH + Duration::from_secs(Timestamp::MAX.as_second() as u64 + 1);
        let now = SystemTime::UNIX_EPOCH;
        let tz = TimeZone::UTC;
        assert_eq!(bsd_tar_time(now, &tz, past_jiff_window), "-- -- ----");
        assert_eq!(
            datetime(TimeFormat::Auto(now), &tz, past_jiff_window),
            "-- -- ----"
        );
        assert_eq!(
            datetime(TimeFormat::Long, &tz, past_jiff_window),
            "-- -- ----"
        );
    }

    #[test]
    fn line_ending_lf_as_str() {
        assert_eq!(LineEnding::Lf.as_str(), "\n");
    }

    #[test]
    fn line_ending_crlf_as_str() {
        assert_eq!(LineEnding::Crlf.as_str(), "\r\n");
    }

    #[test]
    fn line_ending_default_is_lf() {
        assert_eq!(LineEnding::default(), LineEnding::Lf);
    }

    #[test]
    fn xattr_json_serializes_empty_value() {
        let xattr = XAttr {
            key: "user.empty",
            value: Base64Value { value: b"" },
            flags: None,
        };

        assert_eq!(
            serde_json::to_string(&xattr).unwrap(),
            r#"{"key":"user.empty","value":""}"#
        );
    }

    #[test]
    fn xattr_json_serializes_arbitrary_bytes_with_stable_fields() {
        let xattr = XAttr {
            key: r#"user."quoted"\path"#,
            value: Base64Value {
                value: &[0, 1, 2, 0xff],
            },
            flags: None,
        };

        assert_eq!(
            serde_json::to_string(&xattr).unwrap(),
            r#"{"key":"user.\"quoted\"\\path","value":"AAEC/w=="}"#
        );
    }
}
