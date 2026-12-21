//! Traversal of the normal entries in a streamed solid block.

use super::{
    ArchiveSource, Budget, Decoded, EntryCompletion, Frame, Framed, Frames, NoParts, Normal,
    PartProvider, Payload, PayloadPhase, State, StreamLimits, collect_frame,
};
use crate::{
    Chunk, ChunkType, EntryHeader, RawChunk, ReadOption, SolidHeader,
    entry::{EntryReader, parse_solid_header},
};
use std::io::{self, Read};

/// A solid block whose body has not yet been read.
#[must_use = "read or skip the solid block before advancing the cursor"]
pub struct SolidEntrySession<'a, R, P = NoParts> {
    header: SolidHeader,
    header_chunk: RawChunk,
    payload: Payload<'a, ArchiveSource<R, P>>,
    state: &'a mut State,
}

impl<'a, R: Read, P: PartProvider<R>> SolidEntrySession<'a, R, P> {
    pub(super) fn new(
        source: &'a mut ArchiveSource<R, P>,
        state: &'a mut State,
        limits: StreamLimits,
        frame: Frame,
    ) -> io::Result<Self> {
        let mut budget = Budget::new(limits);
        budget.take(frame.0)?;
        let header_chunk = collect_frame(source, frame)?;
        let header = parse_solid_header(header_chunk.data())?;
        *state = State::Entry;
        Ok(Self {
            header,
            header_chunk,
            payload: Payload::new(source, limits, budget, ChunkType::SDAT, ChunkType::SEND),
            state,
        })
    }

    /// Returns the solid block header.
    #[inline]
    pub fn header(&self) -> &SolidHeader {
        &self.header
    }

    /// Opens the sequence of normal entries encoded in the solid block.
    ///
    /// # Errors
    ///
    /// Returns an error if framing or decoder initialization fails, including
    /// unsupported methods or invalid read options.
    #[inline]
    pub fn entries(self, options: impl ReadOption) -> io::Result<StreamingSolidEntries<'a, R, P>> {
        let Self {
            header,
            header_chunk,
            mut payload,
            state,
        } = self;
        payload.advance()?;
        let phsf = payload.phsf.take();
        let limits = payload.limits;
        let reader = EntryReader::with_limits(
            payload,
            (
                header.compression(),
                header.encryption(),
                header.cipher_mode(),
            ),
            phsf.as_deref(),
            options,
            header_chunk,
            Some((limits.zstd_window_log, limits.xz_memlimit)),
        )?;
        Ok(StreamingSolidEntries {
            framed: Framed {
                input: reader,
                max_wire: u32::MAX,
                body: None,
                pending: Default::default(),
            },
            header,
            limits,
            inner_state: State::Ready,
            outer_state: state,
        })
    }

    /// Validates physical framing and skips the block without decoding it.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid framing, a limit violation, or underlying I/O.
    #[inline]
    pub fn skip(mut self) -> io::Result<SolidCompletion> {
        io::copy(&mut self.payload, &mut io::sink())?;
        let completed = solid_completion(self.header, self.payload)?;
        *self.state = State::Ready;
        Ok(completed)
    }
}

/// The header and additional chunks from a completed solid block.
#[derive(Debug)]
pub struct SolidCompletion {
    header: SolidHeader,
    extra: Vec<RawChunk>,
}

impl SolidCompletion {
    /// Returns the solid block header.
    #[inline]
    pub fn header(&self) -> &SolidHeader {
        &self.header
    }

    /// Returns the solid block's additional chunks.
    #[inline]
    pub fn extra_chunks(&self) -> &[RawChunk] {
        &self.extra
    }
}

fn solid_completion<S: Frames>(
    header: SolidHeader,
    payload: Payload<'_, S>,
) -> io::Result<SolidCompletion> {
    if payload.phase != PayloadPhase::Complete {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "solid block did not reach SEND",
        ));
    }
    Ok(SolidCompletion {
        header,
        extra: payload.extra,
    })
}

type SolidFrames<'a, R, P> = Framed<EntryReader<Payload<'a, ArchiveSource<R, P>>>>;

/// The cursor over normal entries inside a solid block.
#[must_use = "finish the solid block before advancing the archive cursor"]
pub struct StreamingSolidEntries<'a, R: Read, P: PartProvider<R> = NoParts> {
    framed: SolidFrames<'a, R, P>,
    header: SolidHeader,
    limits: StreamLimits,
    inner_state: State,
    outer_state: &'a mut State,
}

impl<'outer, R: Read, P: PartProvider<R>> StreamingSolidEntries<'outer, R, P> {
    /// Reads the next normal entry header.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid entry framing, a previous unfinished entry,
    /// a limit violation, or an I/O or decoding failure.
    #[inline]
    pub fn next_entry(&mut self) -> io::Result<Option<SolidNormalEntrySession<'_, 'outer, R, P>>> {
        match self.inner_state {
            State::End => return Ok(None),
            State::Ready => self.inner_state = State::Failed,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot advance this solid cursor",
                ));
            }
        }
        match self.framed.next_frame()? {
            None => {
                self.inner_state = State::End;
                Ok(None)
            }
            Some(frame @ (_, ChunkType::FHED)) => {
                let session =
                    Normal::new(&mut self.framed, &mut self.inner_state, self.limits, frame)?;
                Ok(Some(SolidNormalEntrySession(session)))
            }
            Some(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a normal entry inside the solid block",
            )),
        }
    }

    /// Skips remaining inner entries and validates the outer block.
    ///
    /// Skipped entries are checked for framing and CRCs only.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid framing, an unfinished entry, an I/O error,
    /// or if the outer decoder fails validation.
    #[inline]
    pub fn finish(mut self) -> io::Result<SolidCompletion> {
        while let Some(entry) = self.next_entry()? {
            entry.skip()?;
        }
        let payload = self.framed.input.finish()?;
        let completed = solid_completion(self.header, payload)?;
        *self.outer_state = State::Ready;
        Ok(completed)
    }
}

/// A normal entry reached inside a solid block.
#[must_use = "read or skip the entry before advancing the cursor"]
pub struct SolidNormalEntrySession<'a, 'outer, R: Read, P: PartProvider<R> = NoParts>(
    Normal<'a, SolidFrames<'outer, R, P>>,
);

impl<'a, 'outer, R: Read, P: PartProvider<R>> SolidNormalEntrySession<'a, 'outer, R, P> {
    /// Returns the inner entry header.
    #[inline]
    pub fn header(&self) -> &EntryHeader {
        &self.0.header
    }

    /// Opens the inner entry's decoded body.
    ///
    /// # Errors
    ///
    /// Returns an error if entry framing or decoder initialization fails,
    /// including unsupported methods or invalid read options.
    #[inline]
    pub fn reader(
        self,
        options: impl ReadOption,
    ) -> io::Result<SolidEntryReader<'a, 'outer, R, P>> {
        self.0.reader(options).map(SolidEntryReader)
    }

    /// Walks the inner entry without decoding its body.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid framing, a limit violation, or an error from
    /// the outer solid decoder.
    #[inline]
    pub fn skip(self) -> io::Result<EntryCompletion> {
        self.0.skip()
    }
}

/// A sequential reader of an entry body inside a solid block.
#[must_use = "finish the reader before advancing the cursor"]
pub struct SolidEntryReader<'a, 'outer, R: Read, P: PartProvider<R> = NoParts>(
    Decoded<'a, SolidFrames<'outer, R, P>>,
);

impl<R: Read, P: PartProvider<R>> SolidEntryReader<'_, '_, R, P> {
    /// Drains unread body data and validates entry completion.
    ///
    /// # Errors
    ///
    /// Returns an error if decoding or validation fails or the encoded size
    /// cannot be represented in [crate::Metadata::compressed_size].
    #[inline]
    pub fn finish(self) -> io::Result<EntryCompletion> {
        self.0.finish()
    }
}

impl<R: Read, P: PartProvider<R>> Read for SolidEntryReader<'_, '_, R, P> {
    #[inline]
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.0.read(output)
    }
}
