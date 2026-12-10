//! The out-of-process backend's framing: `u32 BE len | bytes` records over
//! any transport.
use crate::{Result, error};
use serde::{Serialize, de::DeserializeOwned};
use std::io::IoSlice;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The pipes' records are `u32 BE len | bytes`: JSON of at most `MAX_JSON`,
/// or a captured image of at most `MAX_FRAME`.
pub const MAX_JSON: usize = 8192;
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

pub async fn write_json<W: AsyncWrite + Unpin, T: Serialize>(io: &mut W, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_bytes(io, &bytes, MAX_JSON).await
}
pub async fn read_json<R: AsyncRead + Unpin, T: DeserializeOwned>(io: &mut R) -> Result<T> {
    let bytes = read_bytes(io, MAX_JSON).await?;
    serde_json::from_slice(&bytes).map_err(|_| error("invalid desktop message"))
}
/// One record, its length and its bytes in one write.
pub async fn write_bytes<W: AsyncWrite + Unpin>(
    io: &mut W,
    bytes: &[u8],
    limit: usize,
) -> Result<()> {
    let len = prefix(bytes, limit)?;
    write_slices(io, &mut [IoSlice::new(&len), IoSlice::new(bytes)]).await
}
/// The JSON record of `value` and then the byte record `bytes`, as
/// `write_json` and `write_bytes` frame them, in one vectored write: a
/// transport that completes each write on its own, such as an overlapped
/// named pipe, takes one completion for an answer and its image instead of
/// one per length and per body, and no byte is copied to join them. Nothing
/// is written unless both records are within their limits.
pub async fn write_record<W: AsyncWrite + Unpin, T: Serialize>(
    io: &mut W,
    value: &T,
    bytes: &[u8],
) -> Result<()> {
    let json = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    let json_len = prefix(&json, MAX_JSON)?;
    let bytes_len = prefix(bytes, MAX_FRAME)?;
    write_slices(
        io,
        &mut [
            IoSlice::new(&json_len),
            IoSlice::new(&json),
            IoSlice::new(&bytes_len),
            IoSlice::new(bytes),
        ],
    )
    .await
}
pub async fn read_bytes<R: AsyncRead + Unpin>(io: &mut R, limit: usize) -> Result<Vec<u8>> {
    let len = io.read_u32().await? as usize;
    if len > limit {
        return Err(error("desktop message too large"));
    }
    let mut bytes = vec![0; len];
    io.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// The length prefix of `bytes`, a record of at most `limit`.
fn prefix(bytes: &[u8], limit: usize) -> Result<[u8; 4]> {
    match u32::try_from(bytes.len()) {
        Ok(len) if bytes.len() <= limit => Ok(len.to_be_bytes()),
        _ => Err(error("desktop message too large")),
    }
}

/// All of `slices`, in as few writes as `io` takes them: one, unless it takes
/// part, when the rest goes on from where it stopped.
async fn write_slices<W: AsyncWrite + Unpin>(
    io: &mut W,
    mut slices: &mut [IoSlice<'_>],
) -> Result<()> {
    while !slices.is_empty() {
        let written = io.write_vectored(slices).await?;
        if written == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        IoSlice::advance_slices(&mut slices, written);
    }
    io.flush().await
}
