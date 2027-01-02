//! Archive reading and entry iteration.

mod slice;

use crate::{
    archive::{Archive, ArchiveHeader},
    chunk::{Chunk, ChunkType, RawChunk},
    entry::{Entry, NormalEntry, RawEntry, ReadEntry, ReadOptions, SolidIntoEntries},
};
use std::{
    io::{self, Read, Seek},
    task::Poll,
};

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
        let result = self.poll_raw_entry(|archive, limit| {
            #[cfg(feature = "unstable-async")]
            if archive.pending_chunk.is_some() {
                return crate::async_io::ChunkDecoder::poll_read(
                    &mut archive.pending_chunk,
                    limit,
                    |buf| Poll::Ready(archive.inner.read_exact(buf).map(|()| buf.len())),
                );
            }
            Poll::Ready(crate::io::read_chunk(&mut archive.inner, limit))
        });
        match result {
            Poll::Ready(item) => item.transpose(),
            Poll::Pending => unreachable!("synchronous reads never yield Pending"),
        }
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
        let mut next = Archive::<OR>::read_header_with_buffer(reader, self.buf)?;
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
            buf,
            ..
        } = self;
        let mut next = Self::read_header_with_buffer(inner, buf)?;
        next.max_chunk_size = max_chunk_size;
        verify_next_archive_number(&header, &next.header)?;
        Ok(next)
    }
}

impl<R> Archive<R> {
    fn poll_raw_entry(
        &mut self,
        mut read_chunk: impl FnMut(&mut Self, u32) -> Poll<io::Result<RawChunk>>,
    ) -> Poll<Option<io::Result<RawEntry>>> {
        if self.terminal_entry_error {
            return Poll::Ready(None);
        }
        let limit = self.max_chunk_size.map_or(u32::MAX, |max| max.get());
        loop {
            let chunk = std::task::ready!(read_chunk(self, limit)).inspect_err(|_| {
                #[cfg(feature = "unstable-async")]
                if self.pending_chunk.is_some() {
                    return;
                }
                self.buf = Vec::new();
            })?;
            match chunk.ty {
                ChunkType::FEND | ChunkType::SEND => {
                    self.buf.push(chunk);
                    return Poll::Ready(Some(Ok(RawEntry(std::mem::take(&mut self.buf)))));
                }
                ChunkType::ANXT => self.next_archive = true,
                ChunkType::AEND => {
                    let chunks = std::mem::take(&mut self.buf);
                    self.verify_archive_end(&chunks)?;
                    self.buf = chunks;
                    return Poll::Ready(None);
                }
                _ => self.buf.push(chunk),
            }
        }
    }

    fn verify_archive_end<D>(&mut self, chunks: &[RawChunk<D>]) -> io::Result<()> {
        // Archive-level ancillary chunks may remain outside an entry.
        if !self.next_archive
            && let Some(tailer) = chunks.iter().find_map(|chunk| match chunk.ty {
                ChunkType::FHED => Some(ChunkType::FEND),
                ChunkType::SHED => Some(ChunkType::SEND),
                _ => None,
            })
        {
            // AEND has already been consumed; another read cannot recover this entry.
            self.terminal_entry_error = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unterminated entry: `{tailer}` chunk not found"),
            ));
        }
        Ok(())
    }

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

    /// Reads the next entry from the archive.
    ///
    /// Returns `Ok(None)` at the end of the current archive part.
    /// Dropping the future or the entry stream while pending preserves progress
    /// in this archive. Synchronous entry reads can also resume if both interfaces
    /// share the same cursor.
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
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.get_mut().0.poll_raw_entry(|archive, limit| {
            crate::async_io::ChunkDecoder::poll_read(&mut archive.pending_chunk, limit, |buf| {
                std::pin::Pin::new(&mut archive.inner).poll_read(cx, buf)
            })
        })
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
    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let mut raw = RawEntries(self.get_mut().reader);
        std::pin::Pin::new(&mut raw)
            .poll_next(cx)
            .map(|item| item.map(|entry| entry.and_then(TryInto::try_into)))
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
        if let Some(decoder) = &self.pending_chunk {
            if decoder.consumed() != 0 {
                self.inner.seek_relative(-(decoder.consumed() as i64))?;
            }
            self.pending_chunk = None;
            self.buf = Vec::new();
        }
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

    const NORMAL_ENTRY: [(ChunkType, &[u8]); 3] = [
        (ChunkType::FHED, b"\0\0\0\0\0\0file"),
        (ChunkType::FDAT, b"data"),
        (ChunkType::FEND, b""),
    ];

    fn solid_data() -> Vec<u8> {
        NORMAL_ENTRY.into_iter().flat_map(chunk_bytes).collect()
    }

    fn solid_entry(data: &[u8]) -> [(ChunkType, &[u8]); 3] {
        [
            (ChunkType::SHED, b"\0\0\0\0\0"),
            (ChunkType::SDAT, data),
            (ChunkType::SEND, b""),
        ]
    }

    fn archive_part(number: u32, chunks: &[(ChunkType, &[u8])]) -> Vec<u8> {
        let mut bytes = crate::PNA_SIGNATURE.to_vec();
        bytes.extend(chunk_bytes((
            ChunkType::AHED,
            ArchiveHeader::new(0, 0, number).to_bytes(),
        )));
        bytes.extend(chunks.iter().copied().flat_map(chunk_bytes));
        bytes.extend(chunk_bytes((ChunkType::AEND, [])));
        bytes
    }

    fn incomplete_archive(entry: &[(ChunkType, &[u8]); 3]) -> Vec<u8> {
        let ancillary = (
            ChunkType::private(*b"abCd").unwrap(),
            b"archive metadata".as_slice(),
        );
        archive_part(0, &[&NORMAL_ENTRY[..], &[ancillary], &entry[..2]].concat())
    }

    fn assert_unterminated<T>(entry: Option<io::Result<T>>, tailer: ChunkType) {
        let error = entry
            .expect("incomplete entry should be reported")
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            error.to_string(),
            format!("unterminated entry: `{tailer}` chunk not found")
        );
    }

    fn error_after_entry<T>(
        mut entries: impl Iterator<Item = io::Result<T>>,
    ) -> (Option<(io::ErrorKind, String)>, bool) {
        assert!(entries.next().unwrap().is_ok());
        let error = entries
            .next()
            .and_then(Result::err)
            .map(|e| (e.kind(), e.to_string()));
        (error, entries.next().is_none())
    }

    fn assert_unterminated_reads(entry: &[(ChunkType, &[u8]); 3], tailer: ChunkType) {
        let mut bytes = incomplete_archive(entry);
        let remaining = [0; 4];
        bytes.extend(remaining);
        let mut reader = Archive::read_header(bytes.as_slice()).unwrap();
        let mut raw_reader = Archive::read_header(bytes.as_slice()).unwrap();
        let mut slice_reader = Archive::read_header_from_slice(&bytes).unwrap();
        let mut raw_slice_reader = Archive::read_header_from_slice(&bytes).unwrap();
        assert_eq!(
            [
                error_after_entry(reader.entries()),
                error_after_entry(raw_reader.raw_entries()),
                error_after_entry(slice_reader.entries_slice()),
                error_after_entry(raw_slice_reader.raw_entries_slice()),
            ],
            std::array::from_fn(|_| (
                Some((
                    io::ErrorKind::InvalidData,
                    format!("unterminated entry: `{tailer}` chunk not found")
                )),
                true
            )),
        );
        assert_eq!(
            [
                reader.into_inner(),
                raw_reader.into_inner(),
                slice_reader.into_inner(),
                raw_slice_reader.into_inner()
            ],
            [remaining.as_slice(); 4],
        );
    }

    #[test]
    fn rejects_unterminated_normal_entry_at_archive_end() {
        assert_unterminated_reads(&NORMAL_ENTRY, ChunkType::FEND);
    }

    #[test]
    fn rejects_unterminated_solid_entry_at_archive_end() {
        assert_unterminated_reads(&solid_entry(&solid_data()), ChunkType::SEND);
    }

    #[test]
    fn archive_end_allows_archive_ancillary_chunks() {
        let ancillary = (
            ChunkType::private(*b"abCd").unwrap(),
            b"archive metadata".as_slice(),
        );
        let mut bytes = archive_part(0, &[&NORMAL_ENTRY[..], &[ancillary]].concat());
        bytes.extend(b"remaining bytes");

        let mut reader = Archive::read_header(bytes.as_slice()).unwrap();
        assert!(reader.entries().next().unwrap().is_ok());
        assert!(reader.entries().next().is_none());
        assert_eq!(reader.into_inner(), b"remaining bytes");

        let mut reader = Archive::read_header_from_slice(&bytes).unwrap();
        assert!(reader.entries_slice().next().unwrap().is_ok());
        assert!(reader.entries_slice().next().is_none());
        assert_eq!(reader.into_inner(), b"remaining bytes");
    }

    #[test]
    fn entry_reader_reports_unexpected_eof_without_archive_end() {
        let mut bytes = archive_part(0, &NORMAL_ENTRY[..2]);
        bytes.truncate(bytes.len() - crate::chunk::MIN_CHUNK_BYTES_SIZE);
        let mut reader = Archive::read_header(bytes.as_slice()).unwrap();
        assert_eq!(
            reader.entries().next().unwrap().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut reader = Archive::read_header_from_slice(&bytes).unwrap();
        assert_eq!(
            reader.entries_slice().next().unwrap().unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    fn split_archive(entry: &[(ChunkType, &[u8]); 3]) -> Vec<u8> {
        archive_part(0, &[entry[0], entry[1], (ChunkType::ANXT, b"")])
    }

    fn assert_split_entry(entry: &[(ChunkType, &[u8]); 3], tailer: ChunkType) {
        let first = split_archive(entry);
        let complete = archive_part(1, &[entry[2]]);
        let incomplete = archive_part(1, &[]);
        let single = archive_part(0, entry);
        let mut complete_reader = Archive::read_header(single.as_slice()).unwrap();
        let expected = complete_reader.entries().next().unwrap().unwrap();

        let mut reader = Archive::read_header(first.as_slice()).unwrap();
        assert!(reader.entries().next().is_none());
        assert!(reader.has_next_archive());
        let mut reader = reader.read_next_archive(complete.as_slice()).unwrap();
        assert_eq!(reader.entries().next().unwrap().unwrap(), expected);
        assert!(reader.entries().next().is_none());
        assert!(!reader.has_next_archive());

        let mut reader = Archive::read_header(first.as_slice()).unwrap();
        assert!(reader.entries().next().is_none());
        let mut reader = reader.read_next_archive(incomplete.as_slice()).unwrap();
        assert_unterminated(reader.entries().next(), tailer);
        assert!(reader.entries().next().is_none());

        let mut reader = Archive::read_header_from_slice(&first).unwrap();
        assert!(reader.entries_slice().next().is_none());
        assert!(reader.has_next_archive());
        let mut reader = reader.read_next_archive_from_slice(&complete).unwrap();
        assert_eq!(
            ReadEntry::<Vec<u8>>::from(reader.entries_slice().next().unwrap().unwrap()),
            expected
        );
        assert!(reader.entries_slice().next().is_none());
        assert!(!reader.has_next_archive());

        let mut reader = Archive::read_header_from_slice(&first).unwrap();
        assert!(reader.entries_slice().next().is_none());
        let mut reader = reader.read_next_archive_from_slice(&incomplete).unwrap();
        assert_unterminated(reader.entries_slice().next(), tailer);
        assert!(reader.entries_slice().next().is_none());
    }

    #[test]
    fn archive_end_preserves_split_normal_entry() {
        assert_split_entry(&NORMAL_ENTRY, ChunkType::FEND);
    }

    #[test]
    fn archive_end_preserves_split_solid_entry() {
        assert_split_entry(&solid_entry(&solid_data()), ChunkType::SEND);
    }

    #[cfg(feature = "unstable-async")]
    async fn assert_async_entry(entry: &[(ChunkType, &[u8]); 3], tailer: ChunkType) {
        let mut bytes = incomplete_archive(entry);
        let remaining = [0; 4];
        bytes.extend(remaining);
        let mut reader = Archive::read_header_async(bytes.as_slice()).await.unwrap();
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert_unterminated(reader.read_entry_async().await.transpose(), tailer);
        assert!(reader.read_entry_async().await.unwrap().is_none());
        assert_eq!(reader.into_inner(), remaining);

        let first = split_archive(entry);
        let complete = archive_part(1, &[entry[2]]);
        let incomplete = archive_part(1, &[]);
        let single = archive_part(0, entry);
        let mut complete_reader = Archive::read_header(single.as_slice()).unwrap();
        let expected = complete_reader.entries().next().unwrap().unwrap();

        let mut reader = Archive::read_header_async(first.as_slice()).await.unwrap();
        assert!(reader.read_entry_async().await.unwrap().is_none());
        assert!(reader.has_next_archive());
        let mut reader = reader.read_next_archive(complete.as_slice()).unwrap();
        assert_eq!(reader.read_entry_async().await.unwrap().unwrap(), expected);
        assert!(reader.read_entry_async().await.unwrap().is_none());
        assert!(!reader.has_next_archive());

        let mut reader = Archive::read_header_async(first.as_slice()).await.unwrap();
        assert!(reader.read_entry_async().await.unwrap().is_none());
        let mut reader = reader.read_next_archive(incomplete.as_slice()).unwrap();
        assert_unterminated(reader.read_entry_async().await.transpose(), tailer);
        assert!(reader.read_entry_async().await.unwrap().is_none());
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn async_archive_end_rejects_unterminated_normal_entry() {
        assert_async_entry(&NORMAL_ENTRY, ChunkType::FEND).await;
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn async_archive_end_rejects_unterminated_solid_entry() {
        assert_async_entry(&solid_entry(&solid_data()), ChunkType::SEND).await;
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn async_terminal_entry_error_does_not_wait_for_eof() {
        use futures_util::{FutureExt, TryStreamExt, io::AsyncReadExt};
        use std::{
            pin::Pin,
            task::{Context, Poll},
        };

        struct PendingReader<'a>(&'a std::cell::Cell<usize>);
        impl futures_io::AsyncRead for PendingReader<'_> {
            fn poll_read(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                self.0.set(self.0.get() + 1);
                Poll::Pending
            }
        }

        for (entry, tailer) in [
            (NORMAL_ENTRY, ChunkType::FEND),
            (solid_entry(&solid_data()), ChunkType::SEND),
        ] {
            let bytes = incomplete_archive(&entry);
            let polls = std::cell::Cell::new(0);
            let mut reader = Archive::read_header_async(AsyncReadExt::chain(
                bytes.as_slice(),
                PendingReader(&polls),
            ))
            .await
            .unwrap();
            assert!(reader.read_entry_async().await.unwrap().is_some());
            assert_unterminated(reader.entries().try_next().await.transpose(), tailer);
            assert_eq!(
                reader.read_entry_async().now_or_never().unwrap().unwrap(),
                None
            );
            assert_eq!(
                RawEntries(&mut reader)
                    .try_next()
                    .now_or_never()
                    .unwrap()
                    .unwrap(),
                None
            );
            assert_eq!(polls.get(), 0);
        }
    }

    #[cfg(feature = "unstable-async")]
    #[tokio::test]
    async fn async_archive_end_allows_archive_ancillary_chunks() {
        let ancillary = (
            ChunkType::private(*b"abCd").unwrap(),
            b"archive metadata".as_slice(),
        );
        let mut bytes = archive_part(0, &[&NORMAL_ENTRY[..], &[ancillary]].concat());
        bytes.extend(b"remaining bytes");
        let mut reader = Archive::read_header_async(bytes.as_slice()).await.unwrap();
        assert!(reader.read_entry_async().await.unwrap().is_some());
        assert!(reader.read_entry_async().await.unwrap().is_none());
        assert_eq!(reader.into_inner(), b"remaining bytes");
    }

    #[cfg(all(feature = "unstable-async", not(target_family = "wasm")))]
    mod streams {
        use super::*;
        use futures_util::{FutureExt, TryStreamExt};
        use std::{
            io::BufRead,
            ops::Range,
            pin::Pin,
            task::{Context, Poll},
        };

        struct Input<'a> {
            cursor: io::Cursor<&'a [u8]>,
            pauses: Range<u64>,
            polls: usize,
        }

        impl Read for Input<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.cursor.read(buf)
            }
        }

        impl Seek for Input<'_> {
            fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
                self.cursor.seek(pos)
            }
        }

        impl futures_io::AsyncRead for Input<'_> {
            fn poll_read(
                mut self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                self.polls += 1;
                let mut len = buf.len();
                if !self.pauses.is_empty() {
                    let until = self.pauses.start - self.cursor.position();
                    if until == 0 {
                        self.pauses.next();
                        cx.waker().wake_by_ref();
                        return Poll::Pending;
                    }
                    len = len.min(until as usize);
                }
                Poll::Ready(self.read(&mut buf[..len]))
            }
        }

        fn paused(bytes: &[u8], pauses: Range<u64>) -> Archive<Input<'_>> {
            let mut archive = Archive::read_header(Input {
                cursor: io::Cursor::new(bytes),
                pauses,
                polls: 0,
            })
            .unwrap();
            archive.set_max_chunk_size(1024.try_into().unwrap());
            archive
        }

        #[tokio::test]
        async fn streams_resume_between_bytes_in_entry_order() -> io::Result<()> {
            let data = solid_data();
            let solid = solid_entry(&data);
            let mut bytes = archive_part(0, &[NORMAL_ENTRY, solid].concat());
            let end = bytes.len() as u64;
            bytes.extend(b"tail");
            let mut expected = Archive::read_header_from_slice(&bytes)?;
            let mut reader = paused(&bytes, 29..end);
            let mut entries = reader.entries();
            let mut expected = expected.entries_slice();
            assert_eq!(
                entries.try_next().await?.unwrap(),
                expected.next().unwrap()?.into()
            );
            assert_eq!(
                entries.try_next().await?.unwrap(),
                expected.next().unwrap()?.into()
            );
            assert_eq!(entries.try_next().await?, None);
            assert_eq!(reader.inner.cursor.position(), end);
            assert_eq!(reader.inner.cursor.fill_buf()?, b"tail");

            let mut reader = paused(&bytes, 29..end);
            let mut raw = RawEntries(&mut reader);
            assert_eq!(
                raw.try_next().await?.unwrap().0,
                NORMAL_ENTRY.map(RawChunk::from)
            );
            assert_eq!(raw.try_next().await?.unwrap().0, solid.map(RawChunk::from));
            assert_eq!(raw.try_next().await?, None);
            assert_eq!(reader.inner.cursor.position(), end);
            Ok(())
        }

        #[tokio::test]
        async fn cancelled_reads_resume_at_each_byte() -> io::Result<()> {
            let bytes = archive_part(0, &NORMAL_ENTRY);
            let end = (bytes.len() - crate::MIN_CHUNK_BYTES_SIZE) as u64;
            let expected = ReadEntry::<Vec<u8>>::from(
                Archive::read_header_from_slice(&bytes)?
                    .entries_slice()
                    .next()
                    .unwrap()?,
            );
            for pos in 28..end {
                let mut reader = paused(&bytes, pos..pos + 1);
                assert!(reader.read_entry_async().now_or_never().is_none());
                assert_eq!(reader.inner.cursor.position(), pos);
                assert_eq!(reader.entries().try_next().await?.unwrap(), expected);
                assert_eq!(reader.inner.cursor.position(), end);

                let mut reader = paused(&bytes, pos..pos + 1);
                assert!(RawEntries(&mut reader).try_next().now_or_never().is_none());
                assert_eq!(Iterator::next(&mut reader.entries()).unwrap()?, expected);
                assert_eq!(reader.inner.cursor.position(), end);
            }
            Ok(())
        }

        #[tokio::test]
        async fn resumed_errors_stop_at_the_failing_field() -> io::Result<()> {
            let mut bytes = archive_part(0, &NORMAL_ENTRY);
            bytes[65] ^= 1;
            let mut reader = paused(&bytes, 51..66);
            let error = reader.entries().try_next().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "broken chunk");
            assert_eq!(reader.inner.cursor.position(), 66);

            bytes[57] = b'1';
            let mut reader = paused(&bytes, 51..58);
            let error = RawEntries(&mut reader).try_next().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "all characters must be ASCII alphabetic");
            assert_eq!(reader.inner.cursor.position(), 58);

            bytes.truncate(50);
            bytes.extend(1025u32.to_be_bytes());
            bytes.extend(chunk_bytes((ChunkType::AEND, [])));
            let mut reader = paused(&bytes, 51..54);
            let error = reader.entries().try_next().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(
                error.to_string(),
                "chunk data length 1025 exceeds limit 1024"
            );
            assert_eq!(reader.inner.cursor.position(), 54);
            assert_eq!(reader.read_entry_async().await?, None);
            assert_eq!(reader.inner.cursor.position(), 66);

            let bytes = archive_part(0, &NORMAL_ENTRY);
            for cut in 50..66 {
                let mut reader = paused(&bytes[..cut], 29..cut as u64);
                assert_eq!(
                    reader.entries().try_next().await.unwrap_err().kind(),
                    io::ErrorKind::UnexpectedEof
                );
                assert_eq!(reader.inner.cursor.position(), cut as u64);
            }
            Ok(())
        }

        #[tokio::test]
        async fn pending_chunk_uses_current_limit_until_completed() -> io::Result<()> {
            let bytes = archive_part(0, &NORMAL_ENTRY);
            for (pauses, stop, extra_polls) in [
                (50..51, 54, 1),
                (52..54, 54, 3),
                (54..55, 54, 0),
                (56..57, 56, 0),
                (59..60, 59, 0),
                (64..65, 64, 0),
            ] {
                let mut reader = paused(&bytes, pauses);
                assert!(reader.entries().try_next().now_or_never().is_none());
                let polls = reader.inner.polls;
                reader.set_max_chunk_size(3.try_into().unwrap());
                let error = reader.read_entry_async().await.unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                assert_eq!(error.to_string(), "chunk data length 4 exceeds limit 3");
                assert_eq!(reader.inner.polls, polls + extra_polls);
                assert_eq!(reader.inner.cursor.position(), stop);
                assert_eq!(
                    reader.next_raw_item().unwrap_err().kind(),
                    io::ErrorKind::InvalidData
                );
                assert_eq!(reader.inner.cursor.position(), stop);
                reader.set_max_chunk_size(4.try_into().unwrap());
                assert_eq!(
                    RawEntries(&mut reader).try_next().await?.unwrap().0,
                    NORMAL_ENTRY.map(RawChunk::from)
                );
            }
            Ok(())
        }

        #[tokio::test]
        async fn only_a_lowered_limit_allows_retry_after_a_partial_length() -> io::Result<()> {
            let entry = [
                NORMAL_ENTRY[0],
                (ChunkType::FDAT, b"123456789abcdef"),
                NORMAL_ENTRY[2],
            ];
            let bytes = archive_part(0, &entry);
            let mut reader = paused(&bytes, 51..52);
            reader.set_max_chunk_size(10.try_into().unwrap());
            assert!(reader.read_entry_async().now_or_never().is_none());
            let error = reader.read_entry_async().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "chunk data length 15 exceeds limit 10");
            assert_eq!(reader.inner.cursor.position(), 54);
            assert_eq!(reader.inner.cursor.fill_buf()?, &bytes[54..]);
            reader.set_max_chunk_size(100.try_into().unwrap());
            assert_eq!(
                reader.read_entry_async().await.unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );

            let mut reader = paused(&bytes, 51..52);
            reader.set_max_chunk_size(100.try_into().unwrap());
            assert!(reader.read_entry_async().now_or_never().is_none());
            reader.set_max_chunk_size(10.try_into().unwrap());
            let error = reader.next_raw_item().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "chunk data length 15 exceeds limit 10");
            assert_eq!(reader.inner.cursor.position(), 54);
            reader.set_max_chunk_size(100.try_into().unwrap());
            assert_eq!(
                reader.next_raw_item()?.unwrap().0,
                entry.map(RawChunk::from)
            );
            assert_eq!(reader.inner.cursor.position(), 89);
            Ok(())
        }

        #[tokio::test]
        async fn cancelled_split_markers_preserve_the_entry_and_next_part() -> io::Result<()> {
            let mut bytes = split_archive(&NORMAL_ENTRY);
            let boundary = bytes.len() as u64;
            bytes.extend(archive_part(1, &[NORMAL_ENTRY[2]]));
            for pos in boundary - 24..boundary {
                let mut reader = paused(&bytes, pos..pos + 1);
                assert!(reader.entries().try_next().now_or_never().is_none());
                assert_eq!(reader.read_entry_async().await?, None);
                assert!(reader.has_next_archive());
                assert_eq!(reader.inner.cursor.position(), boundary);
                let mut reader = reader.read_next_archive_in_stream()?;
                assert_eq!(
                    RawEntries(&mut reader).try_next().await?.unwrap().0,
                    NORMAL_ENTRY.map(RawChunk::from)
                );
                assert_eq!(reader.read_entry_async().await?, None);
                assert!(!reader.has_next_archive());
                assert_eq!(reader.inner.cursor.position(), bytes.len() as u64);
            }
            Ok(())
        }

        #[tokio::test]
        async fn seek_after_cancellation_stops_at_start_of_aend() -> io::Result<()> {
            let bytes = split_archive(&NORMAL_ENTRY);
            for pos in [59, 71, 85] {
                let mut reader = paused(&bytes, pos..pos + 1);
                assert!(reader.read_entry_async().now_or_never().is_none());
                reader.seek_to_end()?;
                assert!(reader.has_next_archive());
                assert_eq!(reader.inner.cursor.position(), 78);
                assert_eq!(reader.read_entry_async().await?, None);
                assert_eq!(reader.inner.cursor.position(), 90);
            }
            Ok(())
        }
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
