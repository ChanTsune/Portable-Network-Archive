use crate::{
    cli::{
        ArchiveInputArgs, PasswordArgs, SolidEntriesTransformStrategy,
        SolidEntriesTransformStrategyArgs, kdf_cost_limits,
    },
    command::{
        Command, ask_password,
        core::{
            ArchiveEntrySource, RewriteDestination, SplitArchiveReader, StagedArchive, Umask,
            collect_split_archives, resolve_rewrite_output,
        },
    },
};
use clap::{ArgAction, ArgGroup, Parser, ValueHint};
use pna::{Archive, KdfCostLimits, NormalEntry, ReadEntry, SolidEntryBuilder, WriteOptions};
use std::{
    borrow::Cow,
    fmt::{self, Display, Formatter},
    io::{self, Write},
    path::PathBuf,
    str::FromStr,
};

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) enum SortBy {
    Name,
    Ctime,
    Mtime,
    Atime,
}

impl Display for SortBy {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SortBy::Name => "name",
            SortBy::Ctime => "ctime",
            SortBy::Mtime => "mtime",
            SortBy::Atime => "atime",
        })
    }
}

impl FromStr for SortBy {
    type Err = String;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "name" => Ok(Self::Name),
            "ctime" => Ok(Self::Ctime),
            "mtime" => Ok(Self::Mtime),
            "atime" => Ok(Self::Atime),
            _ => Err("allowed values: name, ctime, mtime, atime".into()),
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) enum SortOrder {
    Asc,
    Desc,
}

impl Display for SortOrder {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SortOrder::Asc => "asc",
            SortOrder::Desc => "desc",
        })
    }
}

impl FromStr for SortOrder {
    type Err = String;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "asc" => Ok(Self::Asc),
            "desc" => Ok(Self::Desc),
            _ => Err("only allowed `asc` or `desc`".into()),
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) struct SortKey {
    by: SortBy,
    order: SortOrder,
}

impl Default for SortKey {
    fn default() -> Self {
        Self {
            by: SortBy::Name,
            order: SortOrder::Asc,
        }
    }
}

impl Display for SortKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.order == SortOrder::Asc {
            write!(f, "{}", self.by)
        } else {
            write!(f, "{}:{}", self.by, self.order)
        }
    }
}

impl FromStr for SortKey {
    type Err = String;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (by, order) = match s.split_once(':') {
            None => (s, SortOrder::Asc),
            Some((b, "")) => (b, SortOrder::Asc),
            Some((b, o)) => (b, SortOrder::from_str(o)?),
        };
        let by = SortBy::from_str(by)?;
        Ok(Self { by, order })
    }
}

#[derive(Parser, Clone, Eq, PartialEq, Hash, Debug)]
#[command(
    group(ArgGroup::new("kdf-cost-limit").args(["limit_kdf", "no_limit_kdf"])),
    group(ArgGroup::new("overwrite-destination").args(["file", "output"]).multiple(true)),
)]
pub(crate) struct SortCommand {
    #[command(flatten)]
    archive: ArchiveInputArgs,
    #[arg(long, help = "Output archive file path (defaults to standard output when reading from standard input)", value_hint = ValueHint::FilePath)]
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
        long = "by",
        value_name = "KEY",
        num_args = 1..,
        default_values_t = [SortKey::default()],
        help = "Sort key in format KEY[:ORDER] (e.g., name, mtime:desc) [keys: name, ctime, mtime, atime] [orders: asc, desc]"
    )]
    by: Vec<SortKey>,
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

impl Command for SortCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        sort_archive(self, ctx.umask())
    }
}

#[hooq::hooq(anyhow)]
fn sort_archive(args: SortCommand, umask: Umask) -> anyhow::Result<()> {
    let limits = kdf_cost_limits(args.limit_kdf);
    let password = ask_password(args.password)?;
    let archive = args.archive.file.as_deref();
    let destination = || resolve_rewrite_output(archive, args.output, args.overwrite);
    match archive {
        Some(path) => sort_to_destination(
            SplitArchiveReader::new(collect_split_archives(path)?)?,
            &args.by,
            password.as_deref(),
            limits,
            args.transform_strategy.strategy(),
            umask,
            destination,
        ),
        None => {
            let destination = destination()?;
            sort_to_destination(
                io::stdin().lock(),
                &args.by,
                password.as_deref(),
                limits,
                args.transform_strategy.strategy(),
                umask,
                || Ok(destination),
            )
        }
    }
}

#[hooq::hooq(anyhow)]
fn sort_to_destination(
    mut source: impl ArchiveEntrySource,
    keys: &[SortKey],
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    strategy: SolidEntriesTransformStrategy,
    umask: Umask,
    destination: impl FnOnce() -> anyhow::Result<RewriteDestination>,
) -> anyhow::Result<()> {
    let sorted = collect_sorted_entries(&mut source, keys, password, limits, strategy)?;
    match destination()? {
        RewriteDestination::File { path, overwrite } => {
            let mut staged = StagedArchive::new(path, umask, overwrite)?;
            write_sorted_entries(staged.as_file_mut(), sorted)?;
            drop(source);
            staged.commit()?;
        }
        RewriteDestination::Stdout => {
            write_sorted_entries(io::stdout().lock(), sorted)?.flush()?;
        }
    }
    Ok(())
}

fn write_sorted_entries<W: Write>(
    writer: W,
    entries: Vec<ReadEntry<Cow<'_, [u8]>>>,
) -> io::Result<W> {
    let mut archive = Archive::write_header(writer)?;
    for entry in entries {
        archive.add_entry(entry)?;
    }
    archive.finalize()
}

fn collect_sorted_entries<'s>(
    source: &'s mut impl ArchiveEntrySource,
    keys: &[SortKey],
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    strategy: SolidEntriesTransformStrategy,
) -> io::Result<Vec<ReadEntry<Cow<'s, [u8]>>>> {
    let read_options = crate::command::read_options(password, limits);
    let unsolid = strategy == SolidEntriesTransformStrategy::UnSolid;
    let mut entries = Vec::<NormalEntry<_>>::new();
    let mut sorted = Vec::<ReadEntry<_>>::new();
    source.for_each_read_entry(
        |entry| {
            match entry? {
                ReadEntry::Normal(entry) => entries.push(entry),
                ReadEntry::Solid(entry) => {
                    if unsolid {
                        for entry in entry.entries(&read_options)? {
                            entries.push(entry?.into());
                        }
                    } else {
                        sort_entries(&mut entries, keys);
                        sorted.extend(entries.drain(..).map(ReadEntry::Normal));
                        let mut inner = entry
                            .entries(&read_options)?
                            .collect::<io::Result<Vec<_>>>()?;
                        sort_entries(&mut inner, keys);
                        let header = entry.header();
                        let options = WriteOptions::builder()
                            .compression(header.compression())
                            .encryption(header.encryption())
                            .cipher_mode(header.cipher_mode())
                            .password(password)
                            .build();
                        let mut solid = SolidEntryBuilder::new(options)?;
                        for chunk in entry.extra_chunks() {
                            solid.add_extra_chunk(chunk.clone());
                        }
                        for entry in inner {
                            solid.add_entry(entry)?;
                        }
                        sorted.push(ReadEntry::Solid(solid.build()?.into()));
                    }
                }
            }
            Ok(())
        },
        false,
    )?;

    sort_entries(&mut entries, keys);
    sorted.extend(entries.into_iter().map(ReadEntry::Normal));
    Ok(sorted)
}

fn sort_entries<T>(entries: &mut [NormalEntry<T>], keys: &[SortKey]) {
    entries.sort_by(|a, b| {
        for key in keys {
            let ord = match key.by {
                SortBy::Name => a.name().cmp(b.name()),
                SortBy::Ctime => a.metadata().created().cmp(&b.metadata().created()),
                SortBy::Mtime => a.metadata().modified().cmp(&b.metadata().modified()),
                SortBy::Atime => a.metadata().accessed().cmp(&b.metadata().accessed()),
            };
            if ord != std::cmp::Ordering::Equal {
                return match key.order {
                    SortOrder::Asc => ord,
                    SortOrder::Desc => ord.reverse(),
                };
            }
        }
        std::cmp::Ordering::Equal
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_sorted_entries_from_reader() {
        let first = pna::FileEntryBuilder::new("a.txt".into())
            .unwrap()
            .build()
            .unwrap();
        let second = pna::FileEntryBuilder::new("b.txt".into())
            .unwrap()
            .build()
            .unwrap();
        let mut input = Archive::write_header(Vec::new()).unwrap();
        input.add_entry(second.clone()).unwrap();
        input.add_entry(first.clone()).unwrap();
        let input = input.finalize().unwrap();
        let mut source = input.as_slice();

        let entries = collect_sorted_entries(
            &mut source,
            &[SortKey::default()],
            None,
            KdfCostLimits::unbounded(),
            SolidEntriesTransformStrategy::KeepSolid,
        )
        .unwrap();
        let mut output = Archive::write_header(Vec::new()).unwrap();
        for entry in entries {
            output.add_entry(entry).unwrap();
        }

        let mut expected = Archive::write_header(Vec::new()).unwrap();
        expected.add_entry(first).unwrap();
        expected.add_entry(second).unwrap();
        assert_eq!(output.finalize().unwrap(), expected.finalize().unwrap());
        assert!(source.is_empty());
    }

    #[test]
    fn parse_sort_key_default_order() {
        assert_eq!(
            SortKey::from_str("name").unwrap(),
            SortKey {
                by: SortBy::Name,
                order: SortOrder::Asc,
            }
        );
        assert_eq!(
            SortKey::from_str("name:").unwrap(),
            SortKey {
                by: SortBy::Name,
                order: SortOrder::Asc,
            }
        );
    }

    #[test]
    fn parse_sort_key_explicit_orders() {
        assert_eq!(
            SortKey::from_str("name:asc").unwrap(),
            SortKey {
                by: SortBy::Name,
                order: SortOrder::Asc,
            }
        );
        assert_eq!(
            SortKey::from_str("name:desc").unwrap(),
            SortKey {
                by: SortBy::Name,
                order: SortOrder::Desc,
            }
        );
    }

    #[test]
    fn parse_sort_key_invalid() {
        assert!(SortKey::from_str("name:foo").is_err());
        assert!(SortKey::from_str("foo").is_err());
    }
}
