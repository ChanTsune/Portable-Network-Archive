use super::{
    ArchiveEntrySource, RewriteDestination, SplitArchiveReader, StagedArchive, TransformContext,
    TransformStrategyKeepSolid, TransformStrategyUnSolid, Umask, collect_split_archives,
    transform_entries,
};
use crate::{cli::SolidEntriesTransformStrategy, utils::GlobPatterns};
use pna::{Archive, KdfCostLimits, NormalEntry};
use std::{
    borrow::Cow,
    io::{self, Write},
    path::Path,
};

/// The per-entry step of a command that rewrites an archive.
///
/// Returning `None` drops the entry from the output.
pub(crate) trait EntryTransform {
    fn transform<'d>(
        &mut self,
        entry: NormalEntry<Cow<'d, [u8]>>,
    ) -> io::Result<Option<NormalEntry<Cow<'d, [u8]>>>>;

    /// The patterns the run was asked to match, when the command takes any.
    /// A pattern that matched nothing aborts the rewrite before the original is replaced.
    fn patterns(&self) -> Option<&GlobPatterns<'_>>;
}

/// Rewrites `archive` into `destination` through `transform`, one entry at a time.
///
/// A destination resolved without `--overwrite` refuses at commit time to replace
/// an existing file instead of renaming over it.
#[hooq::hooq(anyhow)]
pub(crate) fn execute_archive_transform(
    archive: Option<&Path>,
    destination: RewriteDestination,
    umask: Umask,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    strategy: SolidEntriesTransformStrategy,
    transform: impl EntryTransform,
) -> anyhow::Result<()> {
    match archive {
        Some(path) => transform_to_destination(
            SplitArchiveReader::new(collect_split_archives(path)?)?,
            destination,
            umask,
            password,
            limits,
            strategy,
            transform,
        ),
        None => transform_to_destination(
            io::stdin().lock(),
            destination,
            umask,
            password,
            limits,
            strategy,
            transform,
        ),
    }
}

#[hooq::hooq(anyhow)]
fn transform_to_destination(
    mut source: impl ArchiveEntrySource,
    destination: RewriteDestination,
    umask: Umask,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    strategy: SolidEntriesTransformStrategy,
    mut transform: impl EntryTransform,
) -> anyhow::Result<()> {
    match destination {
        RewriteDestination::File { path, overwrite } => {
            let mut staged = StagedArchive::new(path, umask, overwrite)?;
            let output = transform_archive(
                &mut source,
                staged.as_file_mut(),
                password,
                limits,
                strategy,
                &mut transform,
            )?;
            output.finalize()?;
            drop(source);
            if let Some(patterns) = transform.patterns() {
                patterns.ensure_all_matched()?;
            }
            staged.commit()?;
        }
        RewriteDestination::Stdout => {
            let output = transform_archive(
                &mut source,
                io::stdout().lock(),
                password,
                limits,
                strategy,
                &mut transform,
            )?;
            // Do not emit an archive-end chunk if a requested entry was missing.
            if let Some(patterns) = transform.patterns() {
                patterns.ensure_all_matched()?;
            }
            output.finalize()?.flush()?;
        }
    }
    Ok(())
}

#[hooq::hooq(anyhow)]
fn transform_archive<W: Write>(
    source: &mut impl ArchiveEntrySource,
    writer: W,
    password: Option<&[u8]>,
    limits: KdfCostLimits,
    strategy: SolidEntriesTransformStrategy,
    transform: &mut impl EntryTransform,
) -> anyhow::Result<Archive<W>> {
    let context = TransformContext::new(password, limits);
    let mut output = Archive::write_header(writer)?;
    match strategy {
        SolidEntriesTransformStrategy::UnSolid => transform_entries(
            source,
            &mut output,
            &context,
            #[hooq::skip_all]
            |entry| transform.transform(entry?),
            TransformStrategyUnSolid,
        ),
        SolidEntriesTransformStrategy::KeepSolid => transform_entries(
            source,
            &mut output,
            &context,
            #[hooq::skip_all]
            |entry| transform.transform(entry?),
            TransformStrategyKeepSolid,
        ),
    }?;
    Ok(output)
}

#[cfg(test)]
#[cfg(not(target_family = "wasm"))]
mod tests {
    use super::*;
    use pna::{Archive, FileEntryBuilder};
    use std::{fs, path::PathBuf};

    /// Drops every entry so a committed rewrite is distinguishable from the original bytes.
    struct DropAll<'s>(GlobPatterns<'s>);

    impl EntryTransform for DropAll<'_> {
        fn transform<'d>(
            &mut self,
            entry: NormalEntry<Cow<'d, [u8]>>,
        ) -> io::Result<Option<NormalEntry<Cow<'d, [u8]>>>> {
            self.0.matches_any(entry.name());
            Ok(None)
        }

        fn patterns(&self) -> Option<&GlobPatterns<'_>> {
            Some(&self.0)
        }
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("pna_rewrite_test").join(name);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_archive(path: &Path) -> Vec<u8> {
        let mut archive = Archive::write_header(Vec::new()).unwrap();
        archive
            .add_entry(
                FileEntryBuilder::new("present.txt".into())
                    .unwrap()
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let bytes = archive.finalize().unwrap();
        fs::write(path, &bytes).unwrap();
        bytes
    }

    fn entries_beside(dir: &Path, archive: &str) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != archive)
            .collect()
    }

    fn rewrite(archive: &Path, pattern: &str) -> anyhow::Result<()> {
        execute_archive_transform(
            Some(archive),
            RewriteDestination::File {
                path: archive.to_path_buf(),
                overwrite: true,
            },
            Umask::new(0o022),
            None,
            KdfCostLimits::unbounded(),
            SolidEntriesTransformStrategy::UnSolid,
            DropAll(GlobPatterns::new([pattern]).unwrap()),
        )
    }

    #[test]
    fn unmatched_pattern_refuses_the_rewrite_and_keeps_the_original() {
        let dir = test_dir("unmatched");
        let archive = dir.join("archive.pna");
        let original = write_archive(&archive);

        assert!(rewrite(&archive, "absent").is_err());
        assert_eq!(fs::read(&archive).unwrap(), original);
        assert!(entries_beside(&dir, "archive.pna").is_empty());
    }

    #[test]
    fn matched_pattern_replaces_the_original() {
        let dir = test_dir("matched");
        let archive = dir.join("archive.pna");
        let original = write_archive(&archive);

        rewrite(&archive, "present.txt").unwrap();
        assert_ne!(fs::read(&archive).unwrap(), original);
        assert!(entries_beside(&dir, "archive.pna").is_empty());
    }
}
