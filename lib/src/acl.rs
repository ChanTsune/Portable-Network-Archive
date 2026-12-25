//! ACL representations stored in the public `aCLS` chunk.

mod nfs;
mod posix;

pub use nfs::{NfsAce, NfsPrincipal, decode_nfs_acl, encode_nfs_acl};
pub use posix::{PosixAce, PosixAcl, PosixTag};

use crate::{Chunk, ChunkType, NormalEntry, RawChunk};
use std::io;

/// POSIX.1e ACL v1.
pub const POSIX1E: u16 = 1;
/// PNA Extended NFSv4 ACL v1.
pub const NFS4: u16 = 2;
/// Windows NT ACL v1.
pub const WINDOWS_NT: u16 = 3;
/// Darwin ACL v1.
pub const DARWIN: u16 = 4;
/// PNA Extended NFSv4.1 ACL v1.
pub const NFS41: u16 = 5;

/// Recorded access control information, independent of any filesystem or principal lookup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AclChunk {
    format_id: u16,
    payload: Vec<u8>,
    supported: bool,
}

impl AclChunk {
    /// Constructs an ACL from the format identifier and model-specific bytes.
    ///
    /// # Errors
    ///
    /// Returns an error for a reserved identifier of zero or invalid data in a known format.
    #[inline]
    pub fn new(format_id: u16, payload: impl Into<Vec<u8>>) -> io::Result<Self> {
        let payload = payload.into();
        let supported = match format_id {
            0 => return Err(invalid("reserved ACL format identifier")),
            POSIX1E => {
                PosixAcl::decode(&payload)?;
                true
            }
            NFS4 | NFS41 => match nfs::validate(format_id, &payload) {
                Ok(()) => true,
                Err(e) if e.kind() == io::ErrorKind::Unsupported => false,
                Err(e) => return Err(e),
            },
            WINDOWS_NT => {
                validate_windows(&payload)?;
                true
            }
            DARWIN => {
                validate_darwin(&payload)?;
                true
            }
            _ => false,
        };
        Ok(Self {
            format_id,
            payload,
            supported,
        })
    }

    /// Reads the data of an `aCLS` chunk.
    ///
    /// # Errors
    ///
    /// Returns an error if the format identifier is missing or zero, or if data in a
    /// known format is invalid.
    #[inline]
    pub fn from_bytes(data: &[u8]) -> io::Result<Self> {
        let mut reader = Reader(data);
        Self::new(reader.u16()?, reader.0)
    }

    /// Returns the format identifier.
    #[inline]
    pub const fn format_id(&self) -> u16 {
        self.format_id
    }

    /// Returns the model-specific payload without its format identifier.
    #[inline]
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Returns whether the payload has an understood layout.
    ///
    /// Unknown format identifiers and unknown NFS principal discriminators are opaque.
    /// A supported layout can still contain uninterpreted values.
    #[inline]
    pub const fn is_supported(&self) -> bool {
        self.supported
    }

    /// Encodes the chunk data, including the format identifier.
    #[inline]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut data = Vec::with_capacity(2 + self.payload.len());
        data.extend(self.format_id.to_be_bytes());
        data.extend(&self.payload);
        data
    }

    /// Encodes the public `aCLS` chunk.
    #[inline]
    pub fn into_raw_chunk(self) -> RawChunk {
        RawChunk::from_data(ChunkType::aCLS, self.to_bytes())
    }
}

impl<T> NormalEntry<T>
where
    RawChunk<T>: Chunk,
{
    /// Returns the recorded ACL, retaining unsupported formats without interpretation.
    ///
    /// # Errors
    ///
    /// Returns an error if more than one `aCLS` occurs or the chunk is malformed. The
    /// rest of the entry can be read independently of its ACL.
    #[inline]
    pub fn acl_chunk(&self) -> io::Result<Option<AclChunk>> {
        let mut chunks = self
            .extra_chunks()
            .iter()
            .filter(|chunk| chunk.ty() == ChunkType::aCLS);
        let first = chunks.next();
        if chunks.next().is_some() {
            return Err(invalid("duplicate aCLS chunks"));
        }
        first
            .map(|chunk| AclChunk::from_bytes(chunk.data()))
            .transpose()
    }
}

fn validate_windows(descriptor: &[u8]) -> io::Result<()> {
    let header = descriptor
        .first_chunk::<20>()
        .ok_or_else(|| invalid("truncated Windows ACL descriptor header"))?;
    let control = u16::from_le_bytes([header[2], header[3]]);
    if header[0] != 1 || control & 0x8000 == 0 || header[4..12] != [0; 8] {
        return Err(invalid("invalid Windows ACL descriptor header"));
    }
    for (offset, present) in [(&header[12..16], 0x10), (&header[16..20], 0x04)] {
        let offset = u32::from_le_bytes(offset.try_into().unwrap()) as usize;
        if offset == 0 {
            continue;
        }
        if control & present == 0 || offset < 20 || !offset.is_multiple_of(4) {
            return Err(invalid("invalid Windows ACL descriptor offset"));
        }
        let acl = descriptor
            .get(offset..)
            .ok_or_else(|| invalid("Windows ACL descriptor offset outside payload"))?;
        let header = acl
            .first_chunk::<8>()
            .ok_or_else(|| invalid("truncated Windows ACL header"))?;
        let size = u16::from_le_bytes([header[2], header[3]]) as usize;
        let aces = acl
            .get(8..size)
            .ok_or_else(|| invalid("invalid Windows ACL size"))?;
        let count = u16::from_le_bytes([header[4], header[5]]);
        let mut reader = Reader(aces);
        for _ in 0..count {
            let h = reader.take(4)?;
            let size = u16::from_le_bytes([h[2], h[3]]) as usize;
            if size < 4 || !size.is_multiple_of(4) {
                return Err(invalid("invalid Windows ACE size"));
            }
            reader.take(size - 4)?;
        }
    }
    Ok(())
}

fn validate_darwin(payload: &[u8]) -> io::Result<()> {
    let mut reader = Reader(payload);
    let count = reader.u32()?;
    reader.u32()?;
    if count != u32::MAX {
        for _ in 0..count {
            // The kind has the same layout for all values.
            reader.take(25)?;
            match reader.u8()? {
                0 => {}
                1 => {
                    reader.u64()?;
                }
                _ => return Err(invalid("invalid Darwin ACL ID discriminator")),
            }
            let length = reader.u16()? as usize;
            reader.take(length)?;
        }
    }
    reader.finish()
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let (head, tail) = self
            .0
            .split_at_checked(len)
            .ok_or_else(|| invalid("truncated ACL payload"))?;
        self.0 = tail;
        Ok(head)
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn finish(self) -> io::Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(invalid("trailing ACL data"))
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
