use crate::bytes::read_chunk;
use crate::{Chunk, ChunkType, RawChunk};
use std::{fmt, io};

/// Returns an iterator over the chunks that follow the archive signature in a
/// byte slice.
///
/// The slice must start at the first chunk's length field. This function does
/// not read, skip, or validate the archive signature; call
/// [`read_signature`](crate::bytes::read_signature) first. Archive-level chunk
/// ordering is not validated.
///
/// `max_data_len` is an inclusive upper bound for each chunk's data length.
/// Pass [`u32::MAX`] to allow the full range representable by the PNA format.
///
/// Chunk data borrows from the input slice. The iterator includes the
/// archive-end ([`ChunkType::AEND`]) chunk and returns `None` after yielding
/// it. If parsing a chunk fails, the error is yielded once and the iterator
/// then returns `None`. Each chunk has the error semantics of
/// [`read_chunk`](crate::bytes::read_chunk), subject to `max_data_len`.
///
/// # Examples
///
/// ```
/// use libpna::{Chunk, bytes as pna_bytes};
/// use std::io;
///
/// fn inspect_archive(archive: &[u8]) -> io::Result<&[u8]> {
///     let rest = pna_bytes::read_signature(archive)?;
///
///     let mut chunks = pna_bytes::read_chunks(rest, u32::MAX);
///     for chunk in chunks.by_ref() {
///         let chunk = chunk?;
///         println!("{}", chunk.ty());
///     }
///
///     Ok(chunks.as_slice())
/// }
/// ```
#[inline]
pub fn read_chunks(bytes: &[u8], max_data_len: u32) -> ReadChunks<'_> {
    ReadChunks {
        bytes,
        max_data_len,
        done: false,
    }
}

/// An iterator over the chunks of a PNA archive in a byte slice.
///
/// This iterator is created by [`read_chunks`].
#[must_use = "iterators are lazy and do nothing unless consumed"]
pub struct ReadChunks<'a> {
    bytes: &'a [u8],
    max_data_len: u32,
    done: bool,
}

impl<'a> ReadChunks<'a> {
    /// Returns the bytes following the last successfully read chunk.
    ///
    /// Before the first chunk, this is the entire input. After an
    /// [`AEND`](ChunkType::AEND) chunk, this is the data following the archive.
    /// If reading a chunk fails, the slice still starts at that chunk.
    #[inline]
    pub fn as_slice(&self) -> &'a [u8] {
        self.bytes
    }
}

impl fmt::Debug for ReadChunks<'_> {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadChunks")
            .field("remaining_bytes", &self.bytes.len())
            .field("max_data_len", &self.max_data_len)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

impl<'a> Iterator for ReadChunks<'a> {
    type Item = io::Result<RawChunk<&'a [u8]>>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        Some(match read_chunk(self.bytes, self.max_data_len) {
            Ok((chunk, bytes)) => {
                self.done = chunk.ty() == ChunkType::AEND;
                self.bytes = bytes;
                Ok(chunk)
            }
            Err(error) => {
                self.done = true;
                Err(error)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytes::read_signature;
    use crate::chunk::test_support::{raw_chunk_bytes, valid_chunk_bytes};
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test as test;

    #[test]
    fn read_chunks_starts_at_the_current_position() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let types: Vec<_> = read_chunks(&input, u32::MAX)
            .map(|chunk| chunk.unwrap().ty())
            .collect();

        assert_eq!(types, [ChunkType::FDAT, ChunkType::AEND]);
    }

    #[test]
    fn read_chunks_borrows_chunk_data_from_the_input() {
        let input = raw_chunk_bytes(*b"FDAT", b"data");

        let chunk = read_chunks(&input, u32::MAX).next().unwrap().unwrap();

        assert_eq!(chunk.data(), b"data");
        assert_eq!(chunk.data().as_ptr(), input[8..12].as_ptr());
    }

    #[test]
    fn read_chunks_stops_after_aend() {
        let mut input = raw_chunk_bytes(*b"AEND", &[]);
        input.extend_from_slice(&valid_chunk_bytes());

        let types: Vec<_> = read_chunks(&input, u32::MAX)
            .map(|chunk| chunk.unwrap().ty())
            .collect();

        assert_eq!(types, [ChunkType::AEND]);
    }

    #[test]
    fn read_chunks_yields_the_first_error_once_and_stops() {
        let mut input = valid_chunk_bytes();
        *input.last_mut().unwrap() ^= 0xFF;
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let mut chunks = read_chunks(&input, u32::MAX);

        assert!(chunks.next().unwrap().is_err());
        assert!(chunks.next().is_none());
    }

    #[test]
    fn as_slice_tracks_successful_chunks_and_retains_the_tail_after_aend() {
        let mut input = valid_chunk_bytes();
        let first_end = input.len();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));
        let archive_end = input.len();
        input.extend_from_slice(b"tail");

        let tail = {
            let mut chunks: crate::bytes::ReadChunks<'_> = read_chunks(&input, u32::MAX);
            assert!(std::ptr::eq(chunks.as_slice(), input.as_slice()));

            assert_eq!(chunks.next().unwrap().unwrap().ty(), ChunkType::FDAT);
            assert!(std::ptr::eq(chunks.as_slice(), &input[first_end..]));

            assert_eq!(chunks.next().unwrap().unwrap().ty(), ChunkType::AEND);
            let tail = chunks.as_slice();
            assert!(chunks.next().is_none());
            assert!(chunks.next().is_none());
            assert!(std::ptr::eq(chunks.as_slice(), tail));
            tail
        };
        assert!(std::ptr::eq(tail, &input[archive_end..]));
    }

    #[test]
    fn as_slice_keeps_the_failed_chunk_and_everything_after_it() {
        let mut input = valid_chunk_bytes();
        let failed_start = input.len();
        input.extend_from_slice(&valid_chunk_bytes());
        *input.last_mut().unwrap() ^= 0xFF;
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let mut chunks = read_chunks(&input, u32::MAX);
        assert!(chunks.next().unwrap().is_ok());
        assert!(chunks.next().unwrap().is_err());
        assert!(std::ptr::eq(chunks.as_slice(), &input[failed_start..]));
        assert!(chunks.next().is_none());
        assert!(std::ptr::eq(chunks.as_slice(), &input[failed_start..]));
    }

    #[test]
    fn read_chunks_reads_an_archive_after_its_signature() {
        let archive = include_bytes!("../../../resources/test/zstd.pna");
        let rest = read_signature(archive).unwrap();

        let types: Vec<_> = read_chunks(rest, u32::MAX)
            .map(|chunk| chunk.unwrap().ty())
            .collect();

        assert_eq!(types.first(), Some(&ChunkType::AHED));
        assert_eq!(types.last(), Some(&ChunkType::AEND));
    }
}
