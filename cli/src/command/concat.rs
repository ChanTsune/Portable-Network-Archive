#[cfg(feature = "memmap")]
use crate::command::core::run_across_archive_bytes;
use crate::{
    command::{
        Command,
        core::{StagedArchive, Umask, collect_split_archives, run_across_archive_readers},
    },
    utils::PathWithCwd,
};
use anyhow::Context;
use clap::{ArgAction, Parser, ValueHint};
use pna::Archive;
use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

#[derive(Parser, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub(crate) struct ConcatCommand {
    #[arg(
        long,
        conflicts_with = "no_overwrite",
        requires = "output",
        help = "Overwrite file"
    )]
    overwrite: bool,
    #[arg(
        long,
        action = ArgAction::SetTrue,
        requires = "output",
        help = "Do not overwrite files. This is the inverse option of --overwrite"
    )]
    no_overwrite: (),
    #[arg(
        short,
        long,
        help = "Archive files to concatenate (standard input if omitted)",
        value_hint = ValueHint::FilePath
    )]
    files: Vec<PathBuf>,
    #[arg(
        long,
        help = "Output archive file path (standard output if omitted)",
        value_hint = ValueHint::FilePath
    )]
    output: Option<PathBuf>,
}

impl Command for ConcatCommand {
    #[inline]
    fn execute(self, ctx: &crate::cli::GlobalContext) -> anyhow::Result<()> {
        concat_entry(self, ctx.umask())
    }
}

#[hooq::hooq(anyhow)]
fn concat_entry(args: ConcatCommand, umask: Umask) -> anyhow::Result<()> {
    for item in &args.files {
        if !pna::fs::is_pna(item)? {
            anyhow::bail!("{} is not a pna file", item.display());
        }
    }
    if let Some(output) = args.output {
        if !args.overwrite && std::fs::symlink_metadata(&output).is_ok() {
            anyhow::bail!("{} already exists", PathWithCwd::new(&output));
        }
        let mut staged = StagedArchive::new(output.clone(), umask, args.overwrite)
            .with_context(|| format!("failed to create `{}`", PathWithCwd::new(&output)))?;
        concat_archives(&args.files, staged.as_file_mut())?;
        staged.commit()?;
    } else {
        concat_archives(&args.files, io::stdout().lock())?.flush()?;
    }
    Ok(())
}

#[hooq::hooq(anyhow)]
fn concat_archives<W: Write>(files: &[PathBuf], writer: W) -> anyhow::Result<W> {
    let mut archive = Archive::write_header(writer)?;
    if files.is_empty() {
        concat_readers([io::stdin().lock()], &mut archive)?;
    }
    for item in files {
        let archives = collect_split_archives(item)?;
        #[cfg(feature = "memmap")]
        {
            let mmaps = archives
                .into_iter()
                .map(crate::utils::mmap::Mmap::try_from)
                .collect::<io::Result<Vec<_>>>()?;
            let archives = mmaps.iter().map(|m| m.as_ref());
            run_across_archive_bytes(
                archives,
                #[hooq::skip_all]
                |reader| {
                    for entry in reader.raw_entries_slice() {
                        archive.add_entry(entry?)?;
                    }
                    Ok(())
                },
                false,
            )?;
        }
        #[cfg(not(feature = "memmap"))]
        concat_readers(archives, &mut archive)?;
    }
    archive.finalize()
}

fn concat_readers<R: Read, W: Write>(
    readers: impl IntoIterator<Item = R>,
    archive: &mut Archive<W>,
) -> io::Result<()> {
    run_across_archive_readers(
        readers,
        |reader| {
            for entry in reader.raw_entries() {
                archive.add_entry(entry?)?;
            }
            Ok(())
        },
        false,
    )
}
