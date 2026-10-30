use crate::{Chunk, ChunkType, RawChunk};
use futures_io::AsyncRead;
use futures_util::{Stream, stream};
use std::{
    future::Future,
    io,
    task::{Poll, ready},
};

/// Returns a stream over the chunks that follow the archive signature.
///
/// The reader must be positioned at the first chunk's length field. This
/// function does not read, skip, or validate the archive signature; call
/// [`read_signature`](crate::async_io::read_signature) first. Archive-level
/// chunk ordering is not validated.
///
/// The stream owns `reader`. Pass `&mut reader` to borrow it instead.
/// The stream implements [`Send`] when the reader does.
///
/// `max_data_len` is an inclusive upper bound for each chunk's data length.
/// Pass [`u32::MAX`] to allow the full range representable by the PNA format.
///
/// The stream includes the archive-end ([`ChunkType::AEND`]) chunk and
/// returns `None` after yielding it. If parsing a chunk fails, the error is
/// yielded once and the stream then returns `None`. Each chunk has the error
/// semantics of [`read_chunk`](crate::async_io::read_chunk), subject to
/// `max_data_len`.
#[inline]
pub fn read_chunks<R: AsyncRead + Unpin>(
    reader: R,
    max_data_len: u32,
) -> impl Stream<Item = io::Result<RawChunk<Vec<u8>>>> {
    let mut reader = Some(reader);
    let mut in_flight = None;
    let mut done = false;

    stream::poll_fn(move |cx| {
        if !done && let Some(mut reader) = reader.take() {
            in_flight = Some(Box::pin(async move {
                let result = crate::async_io::read_chunk(&mut reader, max_data_len).await;
                (reader, result)
            }));
        }

        let Some(future) = in_flight.as_mut() else {
            return Poll::Ready(None);
        };
        let (input, result) = ready!(future.as_mut().poll(cx));
        in_flight = None;
        reader = Some(input);
        done = match &result {
            Ok(chunk) => chunk.ty() == ChunkType::AEND,
            Err(_) => true,
        };
        Poll::Ready(Some(result))
    })
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::async_io::read_signature;
    use crate::chunk::test_support::{raw_chunk_bytes, valid_chunk_bytes};
    use futures_util::{AsyncReadExt, TryStreamExt, io::Cursor};
    use std::{cell::RefCell, pin::Pin, rc::Rc, task::Context};

    fn assert_send<T: Send>(stream: T) -> T {
        stream
    }

    #[tokio::test]
    async fn read_chunks_starts_at_the_current_position() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let reader = Cursor::new(input);
        let mut chunks = assert_send(read_chunks(reader, u32::MAX));

        let mut types = Vec::new();
        while let Some(chunk) = chunks.try_next().await.unwrap() {
            types.push(chunk.ty());
        }

        assert_eq!(types, [ChunkType::FDAT, ChunkType::AEND]);
    }

    #[tokio::test]
    async fn read_chunks_accepts_a_non_send_reader() {
        struct LocalReader(Rc<RefCell<Cursor<Vec<u8>>>>);

        impl AsyncRead for LocalReader {
            fn poll_read(
                self: Pin<&mut Self>,
                cx: &mut Context<'_>,
                buf: &mut [u8],
            ) -> Poll<io::Result<usize>> {
                Pin::new(&mut *self.0.borrow_mut()).poll_read(cx, buf)
            }
        }

        let mut input = raw_chunk_bytes(*b"AEND", &[]);
        let chunk_len = input.len() as u64;
        input.extend_from_slice(b"tail");
        let reader = Rc::new(RefCell::new(Cursor::new(input)));
        let mut chunks = read_chunks(LocalReader(Rc::clone(&reader)), u32::MAX);

        assert_eq!(reader.borrow().position(), 0);
        assert_eq!(
            chunks.try_next().await.unwrap().unwrap().ty(),
            ChunkType::AEND
        );
        assert!(chunks.try_next().await.unwrap().is_none());
        assert!(chunks.try_next().await.unwrap().is_none());
        assert_eq!(reader.borrow().position(), chunk_len);
        assert_eq!(Rc::strong_count(&reader), 2);

        drop(chunks);
        assert_eq!(Rc::strong_count(&reader), 1);
    }

    #[tokio::test]
    async fn read_chunks_stops_after_aend() {
        let mut input = raw_chunk_bytes(*b"AEND", &[]);
        input.extend_from_slice(&valid_chunk_bytes());

        let mut reader = Cursor::new(input);
        let mut chunks = read_chunks(&mut reader, u32::MAX);

        let mut types = Vec::new();
        while let Some(chunk) = chunks.try_next().await.unwrap() {
            types.push(chunk.ty());
        }

        assert_eq!(types, [ChunkType::AEND]);
    }

    #[tokio::test]
    async fn read_chunks_yields_the_first_error_once_and_stops() {
        let mut input = valid_chunk_bytes();
        *input.last_mut().unwrap() ^= 0xFF;
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let mut reader = Cursor::new(input);
        let mut chunks = read_chunks(&mut reader, u32::MAX);

        assert!(chunks.try_next().await.is_err());
        assert!(chunks.try_next().await.unwrap().is_none());
        assert!(chunks.try_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_chunks_reads_an_archive_after_its_signature() {
        let archive = include_bytes!("../../../resources/test/zstd.pna");
        let mut reader = Cursor::new(archive);
        read_signature(&mut reader).await.unwrap();

        let mut chunks = read_chunks(&mut reader, u32::MAX);

        let mut types = Vec::new();
        while let Some(chunk) = chunks.try_next().await.unwrap() {
            types.push(chunk.ty());
        }

        assert_eq!(types.first(), Some(&ChunkType::AHED));
        assert_eq!(types.last(), Some(&ChunkType::AEND));
    }

    struct PendingReader<R> {
        inner: R,
        pending_next: bool,
    }

    impl<R: AsyncRead + Unpin> AsyncRead for PendingReader<R> {
        fn poll_read(
            self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let this = self.get_mut();
            if this.pending_next {
                this.pending_next = false;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            this.pending_next = true;
            Pin::new(&mut this.inner).poll_read(cx, buf)
        }
    }

    #[tokio::test]
    async fn read_chunks_resumes_after_pending() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let reader = PendingReader {
            inner: Cursor::new(input),
            pending_next: false,
        };
        let mut chunks = read_chunks(reader, u32::MAX);

        assert!(futures_util::poll!(chunks.try_next()).is_pending());

        let mut types = Vec::new();
        while let Some(chunk) = chunks.try_next().await.unwrap() {
            types.push(chunk.ty());
        }

        assert_eq!(types, [ChunkType::FDAT, ChunkType::AEND]);
        assert!(chunks.try_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_chunks_returns_none_after_termination() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let mut reader = Cursor::new(input);
        let mut chunks = read_chunks(&mut reader, u32::MAX);

        while chunks.try_next().await.unwrap().is_some() {}

        assert!(chunks.try_next().await.unwrap().is_none());
        assert!(chunks.try_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_chunks_leaves_the_reader_after_aend() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));
        input.extend_from_slice(b"tail");

        let mut reader = Cursor::new(input);

        let types = {
            let mut chunks = read_chunks(&mut reader, u32::MAX);
            let mut types = Vec::new();
            while let Some(chunk) = chunks.try_next().await.unwrap() {
                types.push(chunk.ty());
            }
            types
        };

        assert_eq!(types, [ChunkType::FDAT, ChunkType::AEND]);

        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, b"tail");
    }

    #[tokio::test]
    async fn read_chunks_yields_unexpected_eof_once_for_empty_input() {
        let mut reader = Cursor::new(Vec::new());
        let mut chunks = read_chunks(&mut reader, u32::MAX);

        assert_eq!(
            chunks.try_next().await.err().unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(chunks.try_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_chunks_enforces_max_data_len() {
        let mut reader = Cursor::new(valid_chunk_bytes());
        let mut chunks = read_chunks(&mut reader, 0);

        assert_eq!(
            chunks.try_next().await.err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(chunks.try_next().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn read_chunks_accepts_a_dyn_reader() {
        let mut input = valid_chunk_bytes();
        input.extend_from_slice(&raw_chunk_bytes(*b"AEND", &[]));

        let mut cursor = Cursor::new(input);
        let reader: &mut (dyn AsyncRead + Send + Unpin) = &mut cursor;
        let mut chunks = read_chunks(reader, u32::MAX);

        let mut types = Vec::new();
        while let Some(chunk) = chunks.try_next().await.unwrap() {
            types.push(chunk.ty());
        }

        assert_eq!(types, [ChunkType::FDAT, ChunkType::AEND]);
    }
}

#[cfg(test)]
mod compile_tests {
    use crate::{RawChunk, async_io::read_chunks};
    use futures_io::AsyncRead;
    use futures_util::{Stream, io::Cursor};
    use std::{io, rc::Rc};
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test as test;

    #[test]
    fn read_chunks_preserves_reader_auto_traits() {
        fn send_stream<R: AsyncRead + Unpin + Send>(reader: R) -> impl Send {
            read_chunks(reader, 0)
        }

        fn sync_stream<R: AsyncRead + Unpin + Sync>(reader: R) -> impl Sync {
            read_chunks(reader, 0)
        }

        drop(send_stream(&[][..]));
        drop(sync_stream(&[][..]));
    }

    #[test]
    fn read_chunks_accepts_local_readers() {
        fn stream<R: AsyncRead + Unpin>(
            reader: R,
        ) -> impl Stream<Item = io::Result<RawChunk>> + Unpin {
            read_chunks(reader, 0)
        }

        let input = Rc::<[u8]>::from([]);
        drop(stream(Cursor::new(Rc::clone(&input))));

        let mut reader = Cursor::new(input);
        drop(stream(&mut reader));
    }
}
