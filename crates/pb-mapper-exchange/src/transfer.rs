use super::*;
use ring::digest::{Context, SHA256};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};

pub(super) fn hash(context: Context) -> String {
    let mut hex = String::with_capacity(64);
    for b in context.finish().as_ref() {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Remove incomplete downloads on error or cancellation. A save never
/// follows an existing symlink or overwrites the recipient's other files.
struct Pending(Option<PathBuf>);
impl Drop for Pending {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// After the first acknowledgement we can reclaim an interrupted upload
/// promptly. The host also expires unacknowledged or disconnected uploads.
struct PartialUpload<'a, C: Connector> {
    endpoint: &'a Endpoint<C>,
    id: Option<String>,
}

impl<C: Connector> Drop for PartialUpload<'_, C> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let endpoint = self.endpoint.clone();
            runtime.spawn(async move {
                let _ = endpoint.call(Request::Abort { id: &id }, &[]).await;
            });
        }
    }
}

/// The first block carries the metadata. Only release the final block
/// after checking the digest over all bytes and the original length.
pub struct Download<C: Connector> {
    endpoint: Endpoint<C>,
    file: File,
    first: Option<Bytes>,
    context: Option<Context>,
    verified: bool,
    offset: u64,
}

impl<C: Connector> Download<C> {
    pub fn file(&self) -> &File {
        &self.file
    }

    pub fn complete(&self) -> bool {
        self.verified
    }

    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>> {
        if self.verified {
            return Ok(None);
        }
        let context = self.context.as_mut().ok_or(Error::Protocol)?;
        let data = if let Some(first) = self.first.take() {
            first
        } else {
            let (file, data) = self
                .endpoint
                .get(&self.file.id, self.offset, MAX_CHUNK as u32)
                .await?;
            if file != self.file {
                return Err(Error::Protocol);
            }
            data
        };
        context.update(&data);
        self.offset += data.len() as u64;
        if self.offset == self.file.size {
            let digest = self.context.take().ok_or(Error::Protocol)?;
            if hash(digest) != self.file.sha256 {
                return Err(Error::Protocol);
            }
            self.verified = true;
        }
        Ok(Some(data))
    }
}

impl<C: Connector> Endpoint<C> {
    pub async fn download(&self, id: &str) -> Result<Download<C>> {
        let (file, first) = self.get(id, 0, MAX_CHUNK as u32).await?;
        Ok(Download {
            endpoint: self.clone(),
            file,
            first: Some(first),
            context: Some(Context::new(&SHA256)),
            verified: false,
            offset: 0,
        })
    }

    pub async fn put(
        &self,
        upload: Upload<&str>,
        data: &[u8],
    ) -> Result<(String, u64, Option<File>)> {
        let (Response::Stored { id, next, file }, _) =
            self.call(Request::Put(upload), data).await?
        else {
            return Err(Error::Protocol);
        };
        if !valid_id(&id)
            || upload.id.is_some_and(|prev| prev != id)
            || next != upload.offset + data.len() as u64
            || file.is_some() != (next == upload.size)
            || file.as_ref().is_some_and(|f| {
                !f.valid() || f.id != id || f.name != upload.name || f.size != upload.size
            })
        {
            return Err(Error::Protocol);
        }
        Ok((id, next, file))
    }

    pub async fn get(&self, id: &str, offset: u64, limit: u32) -> Result<(File, Bytes)> {
        let (Response::Chunk { file, offset: at }, data) =
            self.call(Request::Get { id, offset, limit }, &[]).await?
        else {
            return Err(Error::Protocol);
        };
        if file.id != id
            || !file.valid()
            || offset != at
            || file.size.checked_sub(offset).map(|n| n.min(limit as u64)) != Some(data.len() as u64)
        {
            return Err(Error::Protocol);
        }
        Ok((file, data))
    }

    /// Send only a file explicitly selected by the local user. For mobile
    /// pickers, the display name and the path of the temporary copy differ.
    pub async fn send_file(
        &self,
        path: &Path,
        name: &str,
        progress: impl Fn(u64, u64),
    ) -> Result<File> {
        if !valid_name(name) {
            return Err(Refusal::Invalid.into());
        }
        let meta = fs::metadata(path).await?;
        if !meta.is_file() || meta.len() > MAX_TOTAL {
            return Err(Refusal::Invalid.into());
        }
        self.send_reader(fs::File::open(path).await?, name, meta.len(), progress)
            .await
    }

    /// Stream a finite source of exactly the declared size. Only one file
    /// block is buffered. Cancelling aborts any acknowledged partial upload.
    pub async fn send_reader(
        &self,
        mut source: impl AsyncRead + Unpin,
        name: &str,
        size: u64,
        progress: impl Fn(u64, u64),
    ) -> Result<File> {
        if !valid_name(name) || size > MAX_TOTAL {
            return Err(Refusal::Invalid.into());
        }
        let mut context = Context::new(&SHA256);
        let mut data = vec![0; size.min(MAX_CHUNK as u64) as usize];
        let mut partial = PartialUpload {
            endpoint: self,
            id: None,
        };
        let mut offset = 0;
        loop {
            let length = (size - offset).min(data.len() as u64) as usize;
            let bytes = &mut data[..length];
            source.read_exact(bytes).await?;
            // A chunked HTTP stream has no transport-level length check.
            // Confirm EOF before the host can publish even an empty file.
            if offset + length as u64 == size && source.read(&mut [0]).await? != 0 {
                return Err(Refusal::Invalid.into());
            }
            context.update(bytes);
            let upload = Upload {
                id: partial.id.as_deref(),
                name,
                size,
                offset,
            };
            let (id, next, file) = self.put(upload, bytes).await?;
            partial.id = Some(id);
            progress(next, size);
            if let Some(file) = file {
                partial.id = None;
                if file.sha256 != hash(context) {
                    return Err(Error::Protocol);
                }
                return Ok(file);
            }
            offset = next;
        }
    }

    /// The path belongs to the local save dialog. The remote display
    /// name is metadata only and is never joined to a destination.
    pub async fn save_file(
        &self,
        id: &str,
        path: &Path,
        progress: impl Fn(u64, u64),
    ) -> Result<File> {
        let mut options = std::fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let handle = options.open(path)?;
        let mut pending = Pending(Some(path.to_owned()));
        let mut out = fs::File::from_std(handle);
        let mut source = self.download(id).await?;
        while let Some(data) = source.next_chunk().await? {
            out.write_all(&data).await?;
            progress(source.offset, source.file.size);
        }
        out.flush().await?;
        pending.0 = None;
        Ok(source.file)
    }
}
