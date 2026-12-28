//! Builder for regular file entries.
use crate::entry::builder::OpaqueEntryBuilder;
use crate::{
    DataKind, Metadata, NormalEntry, WriteOptions,
    chunk::RawChunk,
    entry::{EntryName, WriteOption},
};
#[cfg(feature = "unstable-async")]
use futures_io::AsyncWrite;
use std::{
    io::{self, Write},
    num::NonZeroU32,
};
#[cfg(feature = "unstable-async")]
use std::{
    pin::Pin,
    task::{Context, Poll},
};

/// A builder for creating a regular file [`NormalEntry`].
///
/// Data written via the [`Write`] trait is compressed and encrypted
/// according to the write options given at construction time.
///
/// # Examples
///
/// ```
/// # use std::io::{self, Write};
/// use libpna::FileEntryBuilder;
///
/// # fn main() -> io::Result<()> {
/// let mut builder = FileEntryBuilder::new("file.txt".into())?;
/// builder.write_all(b"content")?;
/// let entry = builder.build()?;
/// # Ok(())
/// # }
/// ```
pub struct FileEntryBuilder {
    inner: OpaqueEntryBuilder,
}

impl FileEntryBuilder {
    /// Creates a builder that stores data without compression or encryption.
    ///
    /// # Errors
    ///
    /// Returns an error if initialization fails.
    #[inline]
    pub fn new(name: EntryName) -> io::Result<Self> {
        Self::new_with_options(name, WriteOptions::store())
    }

    /// Creates a builder with the given write options.
    ///
    /// # Errors
    ///
    /// Returns an error if the compression or encryption writer cannot be initialized.
    #[inline]
    pub fn new_with_options(name: EntryName, option: impl WriteOption) -> io::Result<Self> {
        Ok(Self {
            inner: OpaqueEntryBuilder::new_with_options(name, DataKind::FILE, option)?,
        })
    }

    /// Sets the metadata of the entry, replacing any previously set metadata.
    ///
    /// The raw file size and compressed size recorded in the given metadata
    /// are ignored; [`build()`](Self::build) computes them from the written
    /// data.
    #[inline]
    pub fn metadata(&mut self, metadata: Metadata) -> &mut Self {
        self.inner.metadata(metadata);
        self
    }

    /// Adds an extra chunk to the entry.
    #[inline]
    pub fn add_extra_chunk<T: Into<RawChunk>>(&mut self, chunk: T) -> &mut Self {
        self.inner.add_extra_chunk(chunk);
        self
    }

    /// Sets the maximum chunk size for data written to this entry.
    ///
    /// The default is [`u32::MAX`] bytes.
    #[inline]
    pub fn max_chunk_size(&mut self, size: NonZeroU32) -> &mut Self {
        self.inner.max_chunk_size(size);
        self
    }

    /// Sets whether to store the raw file size in the entry metadata.
    ///
    /// When `true` (the default), the raw file size is recorded; when
    /// `false`, it is omitted.
    #[inline]
    pub fn store_file_size(&mut self, store: bool) -> &mut Self {
        self.inner.store_file_size(store);
        self
    }

    /// Consumes this builder and returns the constructed [`NormalEntry`].
    ///
    /// # Errors
    ///
    /// Returns an error if the compression or encryption stream cannot be finalized.
    #[inline]
    #[must_use = "building an entry without using it is wasteful"]
    pub fn build(self) -> io::Result<NormalEntry> {
        self.inner.build()
    }
}

impl Write for FileEntryBuilder {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(feature = "unstable-async")]
impl AsyncWrite for FileEntryBuilder {
    #[inline]
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    #[inline]
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    #[inline]
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_close(cx)
    }
}
