//! Entry decryption and decompression reading.

use crate::{
    ChunkType, CipherMode, Compression, Encryption,
    cipher::{
        Ctr128BEReader, DecryptCbcAes256Reader, DecryptCbcCamellia256Reader,
        DecryptGcmAes256Reader, DecryptGcmCamellia256Reader, DecryptReader, STREAM_HEADER_LEN,
        StreamHeader, derive_stream_key,
    },
    compress::DecompressReader,
    entry::{KdfCostLimits, KeyCache, ReadOption},
    error::AeadError,
    hash::derive_password_hash,
};
use aes::Aes256;
use camellia::Camellia256;
use crypto_common::BlockSizeUser;
use password_hash::phc::Output;
use std::io::{self, Read};

// Resolves the cipher key for a PHC string, reusing a previously derived
// key when the cache holds one.
//
// The KDF runs outside the cache lock: concurrent readers may derive the
// same key more than once on first contact, but the result is
// deterministic so the race is benign.
fn resolve_key(
    phsf: &str,
    password: &[u8],
    key_cache: Option<&KeyCache>,
    limits: KdfCostLimits,
) -> io::Result<Output> {
    if let Some(cache) = key_cache
        && let Some(key) = cache.get(phsf)
    {
        return Ok(key);
    }
    let key = derive_password_hash(phsf, password, limits)?;
    if let Some(cache) = key_cache {
        cache.insert(phsf, key);
    }
    Ok(key)
}

#[inline]
fn derive_key(
    phsf: &str,
    password: Option<&[u8]>,
    key_cache: Option<&KeyCache>,
    limits: KdfCostLimits,
) -> io::Result<Output> {
    let password = password
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "password was not provided"))?;
    resolve_key(phsf, password, key_cache, limits)
}

/// Decrypt reader according to an encryption type.
///
/// `header_chunk_type` and `header_chunk_data` are the `FHED`/`SHED` Type and
/// Data fields; both feed AEAD (GCM) stream-key derivation and are ignored by
/// the block/stream cipher modes.
pub(crate) fn decrypt_reader<R: Read, O: ReadOption>(
    mut reader: R,
    encryption: Encryption,
    cipher_mode: CipherMode,
    phsf: Option<&str>,
    options: O,
    header_chunk_type: ChunkType,
    header_chunk_data: &[u8],
) -> io::Result<DecryptReader<R>> {
    let password = options.password();
    let key_cache = options.key_cache();
    let limits = options.kdf_cost_limits();
    Ok(match encryption {
        Encryption::NO => DecryptReader::No(reader),
        encryption @ (Encryption::AES | Encryption::CAMELLIA) => {
            let s = phsf.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "`PHSF` chunk not found")
            })?;
            match (encryption, cipher_mode) {
                (Encryption::AES, CipherMode::CBC) => {
                    let key = derive_key(s, password, key_cache, limits)?;
                    let mut iv = vec![0; Aes256::block_size()];
                    reader.read_exact(&mut iv)?;
                    DecryptReader::CbcAes(DecryptCbcAes256Reader::new(reader, key.as_bytes(), &iv)?)
                }
                (Encryption::AES, CipherMode::CTR) => {
                    let key = derive_key(s, password, key_cache, limits)?;
                    let mut iv = vec![0u8; Aes256::block_size()];
                    reader.read_exact(&mut iv)?;
                    DecryptReader::CtrAes(Ctr128BEReader::new(reader, key.as_bytes(), &iv)?)
                }
                (Encryption::CAMELLIA, CipherMode::CBC) => {
                    let key = derive_key(s, password, key_cache, limits)?;
                    let mut iv = vec![0; Camellia256::block_size()];
                    reader.read_exact(&mut iv)?;
                    DecryptReader::CbcCamellia(DecryptCbcCamellia256Reader::new(
                        reader,
                        key.as_bytes(),
                        &iv,
                    )?)
                }
                (Encryption::CAMELLIA, CipherMode::CTR) => {
                    let key = derive_key(s, password, key_cache, limits)?;
                    let mut iv = vec![0u8; Camellia256::block_size()];
                    reader.read_exact(&mut iv)?;
                    DecryptReader::CtrCamellia(Ctr128BEReader::new(reader, key.as_bytes(), &iv)?)
                }
                (enc, CipherMode::GCM) => {
                    let mut header = [0u8; STREAM_HEADER_LEN];
                    reader.read_exact(&mut header).map_err(|e| {
                        if e.kind() == io::ErrorKind::UnexpectedEof {
                            AeadError::Malformed("datastream shorter than the stream header").into()
                        } else {
                            e
                        }
                    })?;
                    // Parsed (and the segment size range-checked) before the
                    // password KDF runs, so a malformed stream fails without
                    // paying for the deliberately expensive KDF that `PHSF`
                    // records.
                    let header = StreamHeader::try_from_bytes(&header)?;
                    let k_master = derive_key(s, password, key_cache, limits)?;
                    if k_master.as_bytes().len() != 32 {
                        return Err(AeadError::Malformed("K_master is not 32 bytes").into());
                    }
                    // Segments are only reachable once the password is known to
                    // match the recorded KDF parameters, so a tag failure below
                    // means tampering rather than a wrong password.
                    if !header.confirms_key(k_master.as_bytes()) {
                        return Err(AeadError::KeyMismatch.into());
                    }
                    let k_stream = derive_stream_key(
                        k_master.as_bytes(),
                        &header,
                        header_chunk_type,
                        header_chunk_data,
                        s.as_bytes(),
                    );
                    match enc {
                        Encryption::AES => DecryptReader::GcmAes(DecryptGcmAes256Reader::new(
                            reader, &k_stream, &header,
                        )),
                        Encryption::CAMELLIA => DecryptReader::GcmCamellia(
                            DecryptGcmCamellia256Reader::new(reader, &k_stream, &header),
                        ),
                        _ => {
                            return Err(io::Error::new(
                                io::ErrorKind::Unsupported,
                                format!("unsupported encryption algorithm for GCM: {enc:?}"),
                            ));
                        }
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("unsupported cipher mode: {cipher_mode:?}"),
                    ));
                }
            }
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported encryption method: {encryption:?}"),
            ));
        }
    })
}

const DECOMPRESS_BUFFER_SIZE: usize = 32 * 1024;

/// Decompress reader according to a compression type.
pub(crate) fn decompress_reader<R: Read>(
    reader: R,
    compression: Compression,
    limits: Option<(u32, u64)>,
) -> io::Result<DecompressReader<R>> {
    let reader = io::BufReader::with_capacity(DECOMPRESS_BUFFER_SIZE, reader);
    Ok(match compression {
        Compression::NO => DecompressReader::No(reader),
        Compression::DEFLATE => {
            DecompressReader::Deflate(flate2::bufread::ZlibDecoder::new(reader))
        }
        Compression::ZSTANDARD => {
            let mut decoder = zstd::Decoder::with_buffer(reader)?;
            if let Some((window, _)) = limits {
                decoder.window_log_max(window)?;
            }
            DecompressReader::ZStd(decoder)
        }
        Compression::XZ => {
            let decoder = if let Some((_, memory)) = limits {
                let stream = liblzma::stream::Stream::new_stream_decoder(memory, 0)
                    .map_err(io::Error::other)?;
                liblzma::bufread::XzDecoder::new_stream(reader, stream)
            } else {
                liblzma::bufread::XzDecoder::new(reader)
            };
            DecompressReader::Xz(decoder)
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported compression method: {compression:?}"),
            ));
        }
    })
}

pub(crate) struct EntryReader<R: Read>(pub(crate) DecompressReader<DecryptReader<R>>);

impl<R: Read> EntryReader<R> {
    pub(crate) fn new(
        source: R,
        compression: Compression,
        encryption: Encryption,
        mode: CipherMode,
        phsf: Option<&str>,
        options: impl ReadOption,
        header: impl crate::Chunk,
    ) -> io::Result<Self> {
        Self::with_limits(
            source,
            (compression, encryption, mode),
            phsf,
            options,
            header,
            None,
        )
    }

    pub(crate) fn with_limits(
        source: R,
        (compression, encryption, mode): (Compression, Encryption, CipherMode),
        phsf: Option<&str>,
        options: impl ReadOption,
        header: impl crate::Chunk,
        limits: Option<(u32, u64)>,
    ) -> io::Result<Self> {
        let source = decrypt_reader(
            source,
            encryption,
            mode,
            phsf,
            options,
            header.ty(),
            header.data(),
        )?;
        Ok(Self(decompress_reader(source, compression, limits)?))
    }

    pub(crate) fn finish(self) -> io::Result<R> {
        self.0.finish()?.finish()
    }
}

impl<R: Read> Read for EntryReader<R> {
    #[inline]
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    use wasm_bindgen_test::wasm_bindgen_test as test;

    #[test]
    fn decrypt_reader_rejects_unknown_cipher_mode() {
        let phsf = "$argon2id$v=19$m=8,t=1,p=1$c29tZXNhbHQ";
        let result = decrypt_reader(
            io::Cursor::new(Vec::<u8>::new()),
            Encryption::CAMELLIA,
            CipherMode::from_byte(3),
            Some(phsf),
            crate::ReadOptions::with_password(Some("password")),
            ChunkType::FHED,
            b"",
        );
        assert!(matches!(
            result,
            Err(e) if e.kind() == io::ErrorKind::Unsupported
        ));
    }
}
