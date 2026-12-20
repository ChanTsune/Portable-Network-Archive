//! Archive reading and entry iteration.

mod slice;

#[cfg(feature = "unstable-async")]
use std::task::{Context, Poll, ready};

use crate::{
    archive::{Archive, ArchiveHeader},
    chunk::{Chunk, ChunkType, RawChunk},
    entry::{Entry, NormalEntry, RawEntry, ReadEntry, ReadOptions, SolidIntoEntries},
};
use std::{
    io::{self, Read, Seek},
    mem,
};

/// Completed chunks may span archive parts; only a suspended read can
/// leave the underlying reader in the middle of a chunk.
pub(super) enum ReadContinuation {
    Chunks(Vec<RawChunk>),
    #[cfg(feature = "unstable-async")]
    Reading(Box<PartialEntry>),
}

#[cfg(feature = "unstable-async")]
pub(super) struct PartialEntry {
    chunks: Vec<RawChunk>,
    reader: crate::async_io::ChunkReader,
}

impl ReadContinuation {
    fn take(&mut self) -> Self {
        mem::replace(self, Self::Chunks(Vec::new()))
    }

    fn into_chunks(self) -> io::Result<Vec<RawChunk>> {
        match self {
            Self::Chunks(chunks) => Ok(chunks),
            #[cfg(feature = "unstable-async")]
            Self::Reading(_) => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "incomplete chunk",
            )),
        }
    }

    fn check_limit(&self, _limit: u32) -> io::Result<()> {
        match self {
            Self::Chunks(_) => Ok(()),
            #[cfg(feature = "unstable-async")]
            Self::Reading(partial) => partial.reader.check_limit(_limit),
        }
    }
}

/// Verifies that `next` is the archive that follows `current` as its next part.
fn verify_next_archive_number(current: &ArchiveHeader, next: &ArchiveHeader) -> io::Result<()> {
    let expected = current
        .archive_number
        .checked_add(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "archive number overflow"))?;
    if expected != next.archive_number {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "next archive number must be {expected} (expected previous + 1, detected: {})",
                next.archive_number
            ),
        ));
    }
    Ok(())
}

impl<R: Read> Archive<R> {
    /// Reads the archive header and creates a reader for its entries.
    ///
    /// # Errors
    ///
    /// Returns an error if the archive signature or header is invalid or incomplete,
    /// or if reading fails.
    #[inline]
    pub fn read_header(reader: R) -> io::Result<Self> {
        Self::read_header_with_buffer(reader, Default::default())
    }

    fn read_header_with_buffer(mut reader: R, buf: Vec<RawChunk>) -> io::Result<Self> {
        crate::io::read_signature(&mut reader)?;
        let chunk = crate::io::read_chunk(&mut reader, u32::MAX)?;
        if chunk.ty != ChunkType::AHED {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected chunk `{}`", chunk.ty),
            ));
        }
        let header = ArchiveHeader::try_from_bytes(chunk.data())?;
        Ok(Self::with_buffer(reader, header, buf))
    }

    /// Reads the next raw entry (from `FHED` to `FEND` chunk) from the archive.
    ///
    /// Returns `Ok(None)` when no more entries remain.
    ///
    /// # Errors
    ///
    /// Returns an error if an I/O error occurs while reading from the archive.
    fn next_raw_item(&mut self) -> io::Result<Option<RawEntry>> {
        let max_chunk_size = self.max_chunk_size.map_or(u32::MAX, |max| max.get());
        self.continuation.check_limit(max_chunk_size)?;
        let (mut chunks, mut first) = match self.continuation.take() {
            ReadContinuation::Chunks(chunks) => (chunks, None),
            #[cfg(feature = "unstable-async")]
            ReadContinuation::Reading(partial) => (
                partial.chunks,
                Some(partial.reader.finish(&mut self.inner, max_chunk_size)?),
            ),
        };
        loop {
            let chunk = match first.take() {
                Some(chunk) => chunk,
                None => crate::io::read_chunk(&mut self.inner, max_chunk_size)?,
            };
            match chunk.ty {
                ChunkType::FEND | ChunkType::SEND => {
                    chunks.push(chunk);
                    break;
                }
                ChunkType::ANXT => self.next_archive = true,
                ChunkType::AEND => {
                    self.continuation = ReadContinuation::Chunks(chunks);
                    return Ok(None);
                }
                _ => chunks.push(chunk),
            }
        }
        Ok(Some(RawEntry(chunks)))
    }

    /// Reads the next entry from the archive.
    ///
    /// Returns `Ok(None)` when no more entries remain.
    ///
    /// # Errors
    ///
    /// Returns an error if an I/O error occurs while reading from the archive.
    fn read_entry(&mut self) -> io::Result<Option<ReadEntry>> {
        self.next_raw_item()?.map(TryInto::try_into).transpose()
    }

    /// Returns an iterator over raw entries in the archive.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use std::io;
    /// use libpna::Archive;
    /// use std::fs::File;
    ///
    /// # fn main() -> io::Result<()> {
    /// let mut src = Archive::read_header(File::open("foo.pna")?)?;
    /// let mut dist = Archive::write_header(File::create("bar.pna")?)?;
    /// for entry in src.raw_entries() {
    ///     dist.add_entry(entry?)?;
    /// }
    /// dist.finalize()?;
    /// # Ok(())
    /// # }
    /// ```
    #[inline]
    pub fn raw_entries(&mut self) -> impl Iterator<Item = io::Result<impl Entry + Sized>> + '_ {
        RawEntries(self)
    }

    /// Returns an iterator over normal entries, including those in solid entries.
    ///
    /// Solid entries are decoded using `options`. Normal entry payloads are not
    /// decoded.
    #[inline]
    pub fn entries_with_options<'a>(
        &'a mut self,
        options: &ReadOptions,
    ) -> impl Iterator<Item = io::Result<NormalEntry>> + 'a {
        self.entries().extract_solid_entries(options)
    }

    /// Reads the next part of a split archive from `reader`.
    ///
    /// Read entries to the end of the current part before calling this method.
    ///
    /// # Errors
    ///
    /// Returns an error if the next part has an invalid or incomplete header, its
    /// archive number does not follow this part, or reading fails.
    #[inline]
    pub fn read_next_archive<OR: Read>(self, reader: OR) -> io::Result<Archive<OR>> {
        let mut next =
            Archive::<OR>::read_header_with_buffer(reader, self.continuation.into_chunks()?)?;
        next.max_chunk_size = self.max_chunk_size;
        verify_next_archive_number(&self.header, &next.header)?;
        Ok(next)
    }

    /// Reads the next part of a split archive from the same reader.
    ///
    /// Read entries to the end of the current part before calling this method.
    /// Use [`Self::read_next_archive`] when each part has a separate reader.
    ///
    /// # Errors
    ///
    /// Returns an error if the next part has an invalid or incomplete header, its
    /// archive number does not follow this part, or reading fails.
    #[inline]
    pub fn read_next_archive_in_stream(self) -> io::Result<Self> {
        let Self {
            inner,
            header,
            max_chunk_size,
            continuation,
            ..
        } = self;
        let mut next = Self::read_header_with_buffer(inner, continuation.into_chunks()?)?;
        next.max_chunk_size = max_chunk_size;
        verify_next_archive_number(&header, &next.header)?;
        Ok(next)
    }
}

impl<R> Archive<R> {
    /// Returns an iterator over the entries in the archive.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use libpna::{Archive, ReadEntry};
    /// use std::fs;
    /// # use std::io;
    ///
    /// # fn main() -> io::Result<()> {
    /// let file = fs::File::open("foo.pna")?;
    /// let mut archive = Archive::read_header(file)?;
    /// for entry in archive.entries() {
    ///     match entry? {
    ///         ReadEntry::Solid(_solid_entry) => {
    ///             // handle solid entry
    ///         }
    ///         ReadEntry::Normal(_entry) => {
    ///             // handle normal entry
    ///         }
    ///     }
    /// }
    /// #    Ok(())
    /// # }
    /// ```
    #[inline]
    pub const fn entries(&mut self) -> Entries<'_, R> {
        Entries::new(self)
    }
}

#[cfg(feature = "unstable-async")]
impl<R: futures_io::AsyncRead + Unpin> Archive<R> {
    /// Reads the archive header and creates a reader for its entries.
    /// This API is unstable.
    ///
    /// # Errors
    ///
    /// Returns an error if the archive signature or header is invalid or incomplete,
    /// or if reading fails.
    #[inline]
    pub async fn read_header_async(reader: R) -> io::Result<Self> {
        Self::read_header_with_buffer_async(reader, Default::default()).await
    }

    async fn read_header_with_buffer_async(mut reader: R, buf: Vec<RawChunk>) -> io::Result<Self> {
        crate::async_io::read_signature(&mut reader).await?;
        let chunk = crate::async_io::read_chunk(&mut reader, u32::MAX).await?;
        if chunk.ty != ChunkType::AHED {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected chunk `{}`", chunk.ty),
            ));
        }
        let header = ArchiveHeader::try_from_bytes(chunk.data())?;
        Ok(Self::with_buffer(reader, header, buf))
    }

    fn poll_raw_entry(&mut self, cx: &mut Context<'_>) -> Poll<Option<io::Result<RawEntry>>> {
        let max_chunk_size = self.max_chunk_size.map_or(u32::MAX, |max| max.get());
        self.continuation.check_limit(max_chunk_size)?;
        let (mut chunks, mut first) = match &mut self.continuation {
            ReadContinuation::Chunks(chunks) => (mem::take(chunks), None),
            ReadContinuation::Reading(partial) => {
                let result = ready!(
                    partial
                        .reader
                        .poll_read(cx, &mut self.inner, max_chunk_size)
                );
                let chunks = mem::take(&mut partial.chunks);
                self.continuation = ReadContinuation::Chunks(Vec::new());
                (chunks, Some(result?))
            }
        };
        loop {
            let chunk = if let Some(chunk) = first.take() {
                chunk
            } else {
                let mut reader = crate::async_io::ChunkReader::new();
                match reader.poll_read(cx, &mut self.inner, max_chunk_size) {
                    Poll::Ready(result) => result?,
                    Poll::Pending => {
                        self.continuation = if reader.consumed() == 0 {
                            ReadContinuation::Chunks(chunks)
                        } else {
                            ReadContinuation::Reading(Box::new(PartialEntry { chunks, reader }))
                        };
                        return Poll::Pending;
                    }
                }
            };
            match chunk.ty {
                ChunkType::FEND | ChunkType::SEND => {
                    chunks.push(chunk);
                    return Poll::Ready(Some(Ok(RawEntry(chunks))));
                }
                ChunkType::ANXT => self.next_archive = true,
                ChunkType::AEND => {
                    self.continuation = ReadContinuation::Chunks(chunks);
                    return Poll::Ready(None);
                }
                _ => chunks.push(chunk),
            }
        }
    }

    /// Reads the next entry from the archive.
    ///
    /// Returns `Ok(None)` at the end of the current archive part.
    /// If cancelled, a subsequent entry read resumes the incomplete entry.
    /// This also works with synchronous entry reads when both interfaces
    /// share the same underlying cursor.
    ///
    /// This API is unstable.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry is invalid or incomplete, a chunk exceeds
    /// the configured size limit, or reading fails.
    #[inline]
    pub async fn read_entry_async(&mut self) -> io::Result<Option<ReadEntry>> {
        use futures_util::TryStreamExt;
        self.entries().try_next().await
    }
}

pub(crate) struct RawEntries<'r, R>(&'r mut Archive<R>);

impl<R: Read> Iterator for RawEntries<'_, R> {
    type Item = io::Result<RawEntry>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next_raw_item().transpose()
    }
}

#[cfg(feature = "unstable-async")]
impl<R: futures_io::AsyncRead + Unpin> futures_util::Stream for RawEntries<'_, R> {
    type Item = io::Result<RawEntry>;

    #[inline]
    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.get_mut().0.poll_raw_entry(cx)
    }
}

/// An iterator over the entries in the archive.
pub struct Entries<'r, R> {
    reader: &'r mut Archive<R>,
}

impl<'r, R> Entries<'r, R> {
    #[inline]
    pub(crate) const fn new(reader: &'r mut Archive<R>) -> Self {
        Self { reader }
    }

    /// Returns an iterator over normal entries, including those in solid entries.
    ///
    /// Solid entries are decoded using `options`. Normal entry payloads are not
    /// decoded.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use libpna::{Archive, ReadEntry, ReadOptions};
    /// use std::fs;
    /// # use std::io;
    ///
    /// # fn main() -> io::Result<()> {
    /// let file = fs::File::open("foo.pna")?;
    /// let mut archive = Archive::read_header(file)?;
    /// let options = ReadOptions::with_password(Some(b"password"));
    /// for entry in archive.entries().extract_solid_entries(&options) {
    ///     let mut reader = entry?.reader(ReadOptions::builder().build());
    ///     // process the entry
    /// }
    /// #    Ok(())
    /// # }
    /// ```
    #[inline]
    pub fn extract_solid_entries(self, options: &ReadOptions) -> NormalEntries<'r, R> {
        NormalEntries::new(self.reader, options)
    }
}

impl<'r, R: Read> Entries<'r, R> {
    /// Returns an iterator over the entries in the archive, excluding entries in solid mode.
    #[inline]
    pub fn skip_solid(self) -> impl Iterator<Item = io::Result<NormalEntry>> + 'r {
        self.filter_map(|it| match it {
            Ok(e) => match e {
                ReadEntry::Solid(_) => None,
                ReadEntry::Normal(r) => Some(Ok(r)),
            },
            Err(e) => Some(Err(e)),
        })
    }
}

impl<R: Read> Iterator for Entries<'_, R> {
    type Item = io::Result<ReadEntry>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.reader.read_entry().transpose()
    }
}

#[cfg(feature = "unstable-async")]
impl<R: futures_io::AsyncRead + Unpin> futures_util::Stream for Entries<'_, R> {
    type Item = io::Result<ReadEntry>;

    #[inline]
    fn poll_next(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let raw = ready!(self.get_mut().reader.poll_raw_entry(cx)).transpose()?;
        Poll::Ready(raw.map(TryInto::try_into))
    }
}

/// An iterator over the entries in the archive.
pub struct NormalEntries<'r, R>(ExtractSolidEntries<Entries<'r, R>, Vec<u8>>);

impl<'r, R> NormalEntries<'r, R> {
    #[inline]
    pub(crate) fn new(reader: &'r mut Archive<R>, options: &ReadOptions) -> Self {
        Self(ExtractSolidEntries::new(Entries::new(reader), options))
    }
}

impl<R: Read> Iterator for NormalEntries<'_, R> {
    type Item = io::Result<NormalEntry>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }
}

/// An iterator adapter that yields normal entries from an entry source,
/// decoding each solid entry into its inner entries on the fly.
pub(crate) struct ExtractSolidEntries<I, T: AsRef<[u8]>> {
    entries: I,
    read_options: ReadOptions,
    solid_iter: Option<SolidIntoEntries<T>>,
}

impl<I, T: AsRef<[u8]>> ExtractSolidEntries<I, T> {
    #[inline]
    pub(crate) fn new(entries: I, options: &ReadOptions) -> Self {
        Self {
            entries,
            read_options: options.clone(),
            solid_iter: None,
        }
    }
}

impl<I, T> Iterator for ExtractSolidEntries<I, T>
where
    I: Iterator<Item = io::Result<ReadEntry<T>>>,
    T: AsRef<[u8]>,
    NormalEntry<T>: From<NormalEntry>,
{
    type Item = io::Result<NormalEntry<T>>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(iter) = &mut self.solid_iter {
                if let Some(item) = iter.next() {
                    return Some(item.map(Into::into));
                }
                self.solid_iter = None;
            }

            match self.entries.next()? {
                Ok(ReadEntry::Normal(entry)) => return Some(Ok(entry)),
                Ok(ReadEntry::Solid(entry)) => {
                    match entry.into_entries_with_options(&self.read_options) {
                        Ok(iter) => {
                            self.solid_iter = Some(iter);
                        }
                        Err(e) => return Some(Err(e)),
                    }
                }
                Err(e) => return Some(Err(e)),
            }
        }
    }
}

impl<R: Read + Seek> Archive<R> {
    /// Seeks to the start of the end-of-archive marker.
    ///
    /// Chunk data and CRC values are not validated.
    ///
    /// # Errors
    ///
    /// Returns an error if reading or seeking fails, a chunk type is invalid,
    /// or a chunk is incomplete.
    ///
    /// # Examples
    ///
    /// Appends an entry to an existing archive.
    ///
    /// ```no_run
    /// # use std::fs::OpenOptions;
    /// # use std::io;
    /// # use libpna::*;
    ///
    /// # fn main() -> io::Result<()> {
    /// let file = OpenOptions::new().read(true).write(true).open("foo.pna")?;
    /// let mut archive = Archive::read_header(file)?;
    /// archive.seek_to_end()?;
    /// archive.add_entry({
    ///     let entry = DirEntryBuilder::new("dir_entry".into());
    ///     entry.build()?
    /// })?;
    /// archive.finalize()?;
    /// # Ok(())
    /// # }
    /// ```
    #[inline]
    pub fn seek_to_end(&mut self) -> io::Result<()> {
        #[cfg(feature = "unstable-async")]
        if let ReadContinuation::Reading(partial) = &self.continuation {
            self.inner
                .seek_relative(-(partial.reader.consumed() as i64))?;
        }
        self.continuation.take();
        let consumed = loop {
            let (ty, consumed) = crate::io::skip_chunk(&mut self.inner)?;
            if ty == ChunkType::AEND {
                break consumed;
            } else if ty == ChunkType::ANXT {
                self.next_archive = true;
            }
        };
        // `consumed` is at most `u32::MAX + MIN_CHUNK_BYTES_SIZE`, which fits in i64.
        self.inner.seek_relative(-(consumed as i64))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test as test;

    fn chunk_bytes(chunk: impl Chunk) -> Vec<u8> {
        let mut bytes = Vec::new();
        crate::io::write_chunk(&mut bytes, chunk).unwrap();
        bytes
    }

    #[test]
    fn decode() {
        let file_bytes = include_bytes!("../../../resources/test/empty.pna");
        let mut reader = Archive::read_header(&file_bytes[..]).unwrap();
        let mut entries = reader.entries();
        assert!(entries.next().is_none());
    }

    #[test]
    fn read_header_rejects_bad_magic() {
        let mut bytes = include_bytes!("../../../resources/test/empty.pna").to_vec();
        bytes[0] ^= 0xFF;
        let err = Archive::read_header(&bytes[..]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_header_rejects_truncated_header() {
        let bytes = include_bytes!("../../../resources/test/empty.pna");
        let err = Archive::read_header(&bytes[..4]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn read_header_rejects_non_ahed_first_chunk() {
        let mut bytes = crate::PNA_SIGNATURE.to_vec();
        bytes.extend_from_slice(&chunk_bytes((ChunkType::FEND, [])));
        let err = Archive::read_header(&bytes[..]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    fn archive_bytes(header: ArchiveHeader) -> Vec<u8> {
        let mut bytes = crate::PNA_SIGNATURE.to_vec();
        bytes.extend_from_slice(&chunk_bytes((ChunkType::AHED, header.to_bytes())));
        bytes.extend_from_slice(&chunk_bytes((ChunkType::AEND, [])));
        bytes
    }

    #[test]
    fn read_next_archive_accepts_consecutive_number() {
        let first_bytes = archive_bytes(ArchiveHeader::new(0, 0, 0));
        let first = Archive::read_header(&first_bytes[..]).unwrap();
        let next = archive_bytes(ArchiveHeader::new(0, 0, 1));
        assert!(first.read_next_archive(&next[..]).is_ok());
    }

    #[test]
    fn read_next_archive_rejects_non_consecutive_number() {
        let first_bytes = archive_bytes(ArchiveHeader::new(0, 0, 0));
        let first = Archive::read_header(&first_bytes[..]).unwrap();
        let next = archive_bytes(ArchiveHeader::new(0, 0, 5));
        let err = first.read_next_archive(&next[..]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_next_archive_in_stream_reads_the_part_that_follows() {
        use crate::{Metadata, WriteOptions};
        use std::{io::Write, num::NonZeroU32};

        let mut bytes = Vec::new();
        let first = Archive::write_header(&mut bytes).unwrap();
        let mut second = first.split_to_next_archive(Vec::new()).unwrap();
        second
            .write_file(
                "a".into(),
                Metadata::new(),
                WriteOptions::store(),
                |writer| writer.write_all(b"12345678"),
            )
            .unwrap();
        let second_bytes = second.finalize().unwrap();
        bytes.extend_from_slice(&second_bytes);

        let mut first = Archive::read_header(&bytes[..]).unwrap();
        first.set_max_chunk_size(NonZeroU32::new(7).unwrap());
        assert!(first.entries().next().is_none());
        assert!(first.has_next_archive());

        let mut second = first.read_next_archive_in_stream().unwrap();
        assert_eq!(
            second.entries().next().unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn read_next_archive_in_stream_rejects_non_consecutive_number() {
        let mut bytes = archive_bytes(ArchiveHeader::new(0, 0, 0));
        bytes.extend_from_slice(&archive_bytes(ArchiveHeader::new(0, 0, 0)));

        let mut first = Archive::read_header(&bytes[..]).unwrap();
        assert!(first.entries().next().is_none());
        let err = first.read_next_archive_in_stream().err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn read_next_archive_rejects_number_overflow() {
        let first_bytes = archive_bytes(ArchiveHeader::new(0, 0, u32::MAX));
        let first = Archive::read_header(&first_bytes[..]).unwrap();
        let next = archive_bytes(ArchiveHeader::new(0, 0, 0));
        let err = first.read_next_archive(&next[..]).err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn read_header_async_rejects_bad_magic() {
        use tokio_util::compat::TokioAsyncReadCompatExt;

        let mut bytes = include_bytes!("../../../resources/test/empty.pna").to_vec();
        bytes[0] ^= 0xFF;
        let file = io::Cursor::new(bytes).compat();
        let err = Archive::read_header_async(file).await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn read_header_async_rejects_truncated_header() {
        use tokio_util::compat::TokioAsyncReadCompatExt;

        let bytes = include_bytes!("../../../resources/test/empty.pna");
        let file = io::Cursor::new(&bytes[..4]).compat();
        let err = Archive::read_header_async(file).await.err().unwrap();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn decode_async() {
        use tokio_util::compat::TokioAsyncReadCompatExt;

        let input = include_bytes!("../../../resources/test/zstd.pna");
        let file = io::Cursor::new(input).compat();
        let mut reader = Archive::read_header_async(file).await.unwrap();
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_none());
    }

    #[cfg(all(feature = "unstable-async", not(target_family = "wasm")))]
    mod streams {
        use super::*;
        use crate::{Metadata, WriteOptions};
        use futures_util::{StreamExt, TryStreamExt, stream};
        use std::io::Write;

        fn archive_bytes() -> Vec<u8> {
            let mut archive = Archive::write_header(Vec::new()).unwrap();
            archive
                .write_file(
                    "hello.txt".into(),
                    Metadata::new(),
                    WriteOptions::store(),
                    |w| w.write_all(b"hello"),
                )
                .unwrap();
            archive.finalize().unwrap()
        }

        struct PauseAt<'a> {
            cursor: io::Cursor<&'a [u8]>,
            offset: usize,
        }

        impl Read for PauseAt<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.cursor.read(buf)
            }
        }

        impl Seek for PauseAt<'_> {
            fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
                self.cursor.seek(pos)
            }
        }

        impl futures_io::AsyncRead for PauseAt<'_> {
            fn poll_read(
                mut self: std::pin::Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                let remaining = self.offset - self.cursor.position() as usize;
                if remaining == 0 {
                    self.offset = usize::MAX;
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                let len = buf.len().min(remaining);
                Poll::Ready(self.read(&mut buf[..len]))
            }
        }

        fn paused(bytes: &[u8], offset: usize) -> Archive<PauseAt<'_>> {
            Archive::read_header(PauseAt {
                cursor: io::Cursor::new(bytes),
                offset,
            })
            .unwrap()
        }

        #[tokio::test]
        async fn cancelled_reads_resume_synchronously_at_every_byte() -> io::Result<()> {
            let bytes = archive_bytes();
            let start = paused(&bytes, 0).inner.cursor.position() as usize;
            let end = bytes.len() - crate::MIN_CHUNK_BYTES_SIZE;
            for offset in start..bytes.len() {
                let mut archive = paused(&bytes, offset);
                if offset >= end {
                    assert!(archive.read_entry_async().await?.is_some());
                }
                assert!(futures_util::poll!(archive.entries().try_next()).is_pending());
                let mut copy = Archive::write_header(Vec::new())?;
                if offset < end {
                    copy.add_entry(archive.raw_entries().next().unwrap()?)?;
                    assert_eq!(copy.finalize()?, bytes);
                    assert!(archive.read_entry_async().await?.is_none());
                } else {
                    assert!(Iterator::next(&mut archive.entries()).is_none());
                }
                assert_eq!(archive.into_inner().cursor.position() as usize, bytes.len());
            }
            Ok(())
        }

        #[tokio::test]
        async fn cancelling_a_chunk_preserves_seek_and_limit_changes() -> io::Result<()> {
            let bytes = archive_bytes();
            let data = bytes.windows(5).rposition(|w| w == b"hello").unwrap();
            for offset in [data + 1, bytes.len() - 1] {
                let mut archive = paused(&bytes, offset);
                if offset > data + 5 {
                    archive.read_entry_async().await?;
                }
                assert!(futures_util::poll!(Box::pin(archive.read_entry_async())).is_pending());
                archive.seek_to_end()?;
                assert_eq!(
                    archive.into_inner().cursor.position() as usize,
                    bytes.len() - crate::MIN_CHUNK_BYTES_SIZE
                );
            }
            let mut archive = paused(&bytes, data + 1);
            assert!(futures_util::poll!(Box::pin(archive.read_entry_async())).is_pending());
            archive.set_max_chunk_size(1.try_into().unwrap());
            assert_eq!(
                Iterator::next(&mut archive.entries())
                    .unwrap()
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(archive.inner.cursor.position() as usize, data + 1);
            archive.set_max_chunk_size(u32::MAX.try_into().unwrap());
            assert!(Iterator::next(&mut archive.entries()).unwrap().is_ok());
            Ok(())
        }

        #[tokio::test]
        async fn cancelled_split_marker_preserves_entry_across_parts() -> io::Result<()> {
            // Split immediately before FEND, leaving the entry open across ANXT/AEND.
            let single = archive_bytes();
            let start = paused(&single, 0).inner.cursor.position() as usize;
            let end = single.len() - crate::MIN_CHUNK_BYTES_SIZE;
            let split = end - crate::MIN_CHUNK_BYTES_SIZE;
            let mut bytes = Vec::new();
            let first = Archive::write_header(&mut bytes)?;
            first.inner.write_all(&single[start..split])?;
            let mut second = first.split_to_next_archive(Vec::new())?;
            second.inner.write_all(&single[split..end])?;
            second.write_file(
                "second".into(),
                Metadata::new(),
                WriteOptions::store(),
                |w| w.write_all(b"world"),
            )?;
            let boundary = bytes.len();
            bytes.extend(second.finalize()?);
            for offset in boundary - 2 * crate::MIN_CHUNK_BYTES_SIZE..boundary {
                let mut first = paused(&bytes, offset);
                assert!(futures_util::poll!(RawEntries(&mut first).try_next()).is_pending());
                assert!(Iterator::next(&mut first.entries()).is_none());
                assert!(first.has_next_archive());
                let mut second = first.read_next_archive_in_stream()?;
                let ReadEntry::Normal(entry) = Iterator::next(&mut second.entries()).unwrap()?
                else {
                    panic!("normal entry expected")
                };
                let mut content = Vec::new();
                entry
                    .reader(ReadOptions::builder().build())?
                    .read_to_end(&mut content)?;
                assert_eq!(content, b"hello");
                let ReadEntry::Normal(entry) = second.read_entry_async().await?.unwrap() else {
                    panic!("normal entry expected")
                };
                assert_eq!(entry.header().path().as_str(), "second");
                assert!(second.read_entry_async().await?.is_none());
            }
            Ok(())
        }

        fn pending_reader(bytes: &[u8]) -> impl futures_io::AsyncRead + Unpin + '_ {
            Box::pin(
                stream::iter(bytes.chunks(1))
                    .then(|byte| async move {
                        tokio::task::yield_now().await;
                        Ok::<_, io::Error>(byte)
                    })
                    .into_async_read(),
            )
        }

        #[tokio::test]
        async fn entries_resume_after_pending() {
            let bytes = archive_bytes();
            let mut archive = Archive::read_header_async(pending_reader(&bytes))
                .await
                .unwrap();
            let mut entries = archive.entries();
            let ReadEntry::Normal(entry) = entries.try_next().await.unwrap().unwrap() else {
                panic!("expected a normal entry");
            };
            assert_eq!(entry.header().path().as_str(), "hello.txt");
            assert_eq!(
                io::read_to_string(entry.reader(ReadOptions::builder().build()).unwrap()).unwrap(),
                "hello"
            );
            let mut end = entries.try_next();
            assert!(futures_util::poll!(&mut end).is_pending());
            assert!(futures_util::poll!(&mut end).is_pending());
            assert!(archive.read_entry_async().await.unwrap().is_none());
        }

        #[tokio::test]
        async fn raw_entries_resume_after_pending() {
            let bytes = archive_bytes();
            let mut archive = Archive::read_header_async(pending_reader(&bytes))
                .await
                .unwrap();
            let mut entries = RawEntries(&mut archive);
            let mut copy = Archive::write_header(Vec::new()).unwrap();
            copy.add_entry(entries.try_next().await.unwrap().unwrap())
                .unwrap();
            assert_eq!(copy.finalize().unwrap(), bytes);
            assert!(entries.try_next().await.unwrap().is_none());
        }
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn extract_async() -> io::Result<()> {
        use tokio_util::compat::{FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};

        let input = include_bytes!("../../../resources/test/zstd.pna");
        let file = io::Cursor::new(input).compat();
        let mut archive = Archive::read_header_async(file).await?;
        while let Some(entry) = archive.read_entry_async().await? {
            match entry {
                ReadEntry::Solid(solid_entry) => {
                    for entry in solid_entry.entries(ReadOptions::builder().build())? {
                        let entry = entry?;
                        let mut file = io::Cursor::new(Vec::new());
                        let mut reader = entry.reader(ReadOptions::builder().build())?.compat();
                        tokio::io::copy(&mut reader, &mut file).await?;
                    }
                }
                ReadEntry::Normal(entry) => {
                    let mut file = io::Cursor::new(Vec::new());
                    let mut reader = entry.reader(ReadOptions::builder().build())?.compat();
                    tokio::io::copy(&mut reader, &mut file).await?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn seek_to_end_detects_next_archive_marker() {
        let mut part1 = Vec::new();
        let archive = Archive::write_header(&mut part1).unwrap();
        let archive = archive.split_to_next_archive(Vec::new()).unwrap();
        archive.finalize().unwrap();

        let mut archive = Archive::read_header(io::Cursor::new(part1)).unwrap();
        archive.seek_to_end().unwrap();
        assert!(archive.has_next_archive());
    }

    #[test]
    fn seek_to_end_rejects_archives_truncated_inside_the_tail_chunk() {
        let mut bytes = Vec::new();
        Archive::write_header(&mut bytes)
            .unwrap()
            .finalize()
            .unwrap();

        for cut in 1..=8 {
            let truncated = &bytes[..bytes.len() - cut];
            let mut archive = Archive::read_header(io::Cursor::new(truncated)).unwrap();
            assert_eq!(
                archive.seek_to_end().unwrap_err().kind(),
                io::ErrorKind::UnexpectedEof,
                "cut {cut} bytes",
            );
        }
    }
}
