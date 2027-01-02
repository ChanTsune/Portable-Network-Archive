use std::borrow::Cow;
use std::{fs, io};

use pna::{NormalEntry, ReadEntry, ReadOptions};

pub(crate) trait ArchiveEntrySource {
    fn for_each_read_entry<'s>(
        &'s mut self,
        processor: impl FnMut(io::Result<ReadEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
        allow_concatenated_archives: bool,
    ) -> io::Result<()>;

    fn for_each_entry<'s>(
        &'s mut self,
        read_options: &ReadOptions,
        processor: impl FnMut(io::Result<NormalEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
    ) -> io::Result<()>;
}

impl<R: io::Read> ArchiveEntrySource for R {
    fn for_each_read_entry<'s>(
        &'s mut self,
        mut processor: impl FnMut(io::Result<ReadEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
        allow_concatenated_archives: bool,
    ) -> io::Result<()> {
        super::run_read_entries_readers(
            std::iter::once(self),
            |entry| processor(entry.map(Into::into)),
            allow_concatenated_archives,
        )
    }

    fn for_each_entry<'s>(
        &'s mut self,
        read_options: &ReadOptions,
        mut processor: impl FnMut(io::Result<NormalEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
    ) -> io::Result<()> {
        super::run_process_archive_readers(
            std::iter::once(self),
            read_options,
            |entry| processor(entry.map(Into::into)),
            false,
        )
    }
}

pub(crate) struct SplitArchiveReader {
    #[cfg(feature = "memmap")]
    mmaps: Vec<crate::utils::mmap::Mmap>,
    #[cfg(not(feature = "memmap"))]
    files: Vec<fs::File>,
}

impl SplitArchiveReader {
    pub(crate) fn new(files: Vec<fs::File>) -> io::Result<Self> {
        #[cfg(feature = "memmap")]
        {
            let mmaps = files
                .into_iter()
                .map(crate::utils::mmap::Mmap::try_from)
                .collect::<io::Result<Vec<_>>>()?;
            Ok(Self { mmaps })
        }
        #[cfg(not(feature = "memmap"))]
        {
            Ok(Self { files })
        }
    }
}

impl ArchiveEntrySource for SplitArchiveReader {
    #[cfg(not(feature = "memmap"))]
    fn for_each_entry<'s>(
        &'s mut self,
        read_options: &ReadOptions,
        mut processor: impl FnMut(io::Result<NormalEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
    ) -> io::Result<()> {
        super::run_process_archive_readers(
            self.files.drain(..),
            read_options,
            |entry| processor(entry.map(Into::into)),
            false,
        )
    }

    #[cfg(feature = "memmap")]
    fn for_each_entry<'s>(
        &'s mut self,
        read_options: &ReadOptions,
        processor: impl FnMut(io::Result<NormalEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
    ) -> io::Result<()> {
        super::run_process_archive_bytes(
            self.mmaps.iter().map(|m| m.as_ref()),
            read_options,
            processor,
        )
    }

    #[cfg(not(feature = "memmap"))]
    fn for_each_read_entry<'s>(
        &'s mut self,
        mut processor: impl FnMut(io::Result<ReadEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
        allow_concatenated_archives: bool,
    ) -> io::Result<()> {
        super::run_read_entries_readers(
            self.files.drain(..),
            |entry| processor(entry.map(Into::into)),
            allow_concatenated_archives,
        )
    }

    #[cfg(feature = "memmap")]
    fn for_each_read_entry<'s>(
        &'s mut self,
        processor: impl FnMut(io::Result<ReadEntry<Cow<'s, [u8]>>>) -> io::Result<()>,
        allow_concatenated_archives: bool,
    ) -> io::Result<()> {
        super::run_read_entries_bytes(
            self.mmaps.iter().map(|m| m.as_ref()),
            processor,
            allow_concatenated_archives,
        )
    }
}
