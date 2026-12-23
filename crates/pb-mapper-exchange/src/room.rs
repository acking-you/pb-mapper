use super::*;
use arraydeque::{ArrayDeque, Wrapping};
use pb_mapper_desktop_transport::security;
use ring::digest::{Context, SHA256};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{Mutex, Semaphore, SemaphorePermit},
};
use tokio_util::sync::CancellationToken;

/// One host run owns this switch. Revoking closes all of the run's
/// streams, including streams taken over by SSH.
#[derive(Default)]
pub struct Slot(parking_lot::Mutex<Option<Arc<Room>>>);

impl Slot {
    pub fn get(&self) -> Option<Arc<Room>> {
        self.0.lock().clone().filter(|room| room.active())
    }
    pub fn replace(&self, room: Option<Arc<Room>>) {
        let mut current = self.0.lock();
        if let Some(old) = current.take() {
            old.close();
        }
        *current = room;
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.replace(None);
    }
}

struct Blob {
    handle: Mutex<fs::File>,
    // Unix can unlink the open file immediately. Other systems need
    // the path until the last read or write finishes.
    #[cfg(not(unix))]
    path: PathBuf,
}
#[cfg(not(unix))]
impl Drop for Blob {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct Entry {
    file: File,
    blob: Arc<Blob>,
    offset: u64,
    writing: Option<Context>,
    last: Instant,
}
#[derive(Default)]
struct State {
    revision: u64,
    messages: ArrayDeque<Text, MAX_MESSAGES, Wrapping>,
    clipboard: Option<Text>,
    /// The owner takes no clipboard text from the other ends.
    clipboard_withheld: bool,
    entries: Vec<Entry>,
}
impl State {
    fn prune(&mut self) {
        self.entries
            .retain(|e| e.writing.is_none() || e.last.elapsed() < Duration::from_secs(300));
    }
}

/// Reserve a request slot before the acceptance reply. An SSH upgrade
/// trades it for a separate slot so long-lived streams cannot starve files,
/// conversation or clipboard requests. Dropping either permit releases it.
pub struct Admission<'a> {
    room: &'a Room,
    sender: Sender,
    permit: SemaphorePermit<'a>,
}

impl Admission<'_> {
    /// Cancel the future if the control grant or turn expires.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(self, stream: &mut S) -> Result<()> {
        tokio::select! {
            biased;
            () = self.room.cancelled() => Ok(()),
            result = self.room.requests(stream, self.sender, self.permit) => result,
        }
    }
}

pub struct Room {
    session: String,
    state: parking_lot::Mutex<State>,
    directory: PathBuf,
    cancel: CancellationToken,
    capacity: Semaphore,
    /// None while the owner withholds SSH.
    ssh: parking_lot::RwLock<Option<Arc<ssh::Access>>>,
}

/// A controller keeps one stream while it follows the room: the most
/// viewers a desktop admits, and the most operators beside them.
const MAX_REQUESTS: usize = 12;

impl Room {
    /// The application supplies a private cache directory. Only random
    /// names are created here, always with exclusive creation.
    pub fn create(directory: impl AsRef<Path>, ssh: bool) -> Result<Arc<Self>> {
        let directory = directory.as_ref();
        if !directory.is_dir() {
            return Err(Refusal::Storage.into());
        }
        let room = Self {
            session: security::secret()?,
            state: parking_lot::Mutex::default(),
            directory: directory.to_owned(),
            capacity: Semaphore::new(MAX_REQUESTS),
            cancel: CancellationToken::new(),
            ssh: Default::default(),
        };
        room.allow_ssh(ssh);
        Ok(Arc::new(room))
    }

    /// Offers SSH, or withholds it from now on: every SSH stream then ends,
    /// and the shared files and messages stay. A phone serves none.
    pub fn allow_ssh(&self, allow: bool) {
        let allow = allow && !cfg!(any(target_os = "android", target_os = "ios"));
        let mut access = self.ssh.write();
        if access.is_some() == allow {
            return;
        }
        if let Some(withheld) = access.take() {
            withheld.cancel.cancel();
        }
        *access = allow.then(|| Arc::new(ssh::Access::new()));
        drop(access);
        self.state.lock().revision += 1;
    }

    /// Takes clipboard text from the other ends, as a new room does, or
    /// refuses it from now on and drops what is shared. The owner's own
    /// copies are carried either way: sending one is a choice of its own.
    pub fn allow_clipboard(&self, allow: bool) {
        let mut state = self.state.lock();
        if state.clipboard_withheld != allow {
            return;
        }
        state.clipboard_withheld = !allow;
        if !allow {
            state.clipboard = None;
        }
        state.revision += 1;
    }

    pub(super) fn takes_clipboard(&self) -> bool {
        !self.state.lock().clipboard_withheld
    }

    /// Optional hint chosen on the host. OpenSSH owns login authorization.
    /// A remote exchange has no operation to change the hint or OS settings.
    pub fn suggest_ssh_login(&self, login: Option<String>) -> Result<()> {
        let access = self.ssh.read().clone().ok_or(Refusal::Disabled)?;
        if !self.active() {
            return Err(Refusal::Disabled.into());
        }
        if login.as_deref().is_some_and(|name| !valid_login(name)) {
            return Err(Refusal::Invalid.into());
        }
        *access.login.write() = login;
        Ok(())
    }

    pub fn ssh_login(&self) -> Option<String> {
        self.ssh.read().as_ref()?.login.read().clone()
    }

    pub fn id(&self) -> &str {
        &self.session
    }
    pub fn active(&self) -> bool {
        !self.cancel.is_cancelled()
    }
    pub fn close(&self) {
        self.cancel.cancel();
        if let Some(mut state) = self.state.try_lock() {
            *state = State::default();
        }
    }
    pub async fn cancelled(&self) {
        self.cancel.cancelled().await;
    }

    pub(super) fn snapshot(&self, since: Option<u64>) -> Result<Option<Snapshot>> {
        let mut state = self.state.lock();
        if !self.active() {
            return Err(Refusal::Disabled.into());
        }
        state.prune();
        if Some(state.revision) == since {
            return Ok(None);
        }
        Ok(Some(Snapshot {
            session: self.session.clone(),
            revision: state.revision,
            messages: state.messages.iter().cloned().collect(),
            files: state
                .entries
                .iter()
                .filter(|e| e.writing.is_none())
                .map(|e| e.file.clone())
                .collect(),
            clipboard: state.clipboard.clone(),
            ssh: self.ssh.read().is_some(),
        }))
    }

    fn reserve<S: AsRef<str> + Into<String>>(
        &self,
        state: &mut State,
        sender: Sender,
        upload: Upload<S>,
    ) -> Result<Arc<Blob>> {
        state.prune();
        let entry = match upload.id {
            Some(id) => state
                .entries
                .iter_mut()
                .find(|entry| {
                    entry.file.id == id.as_ref()
                        && entry.file.sender == sender
                        && entry.file.name == upload.name.as_ref()
                        && entry.file.size == upload.size
                        && entry.offset == upload.offset
                        && entry.writing.is_some()
                })
                .ok_or(Refusal::Conflict)?,
            None => {
                if state.entries.len() >= MAX_FILES
                    || state.entries.iter().map(|e| e.file.size).sum::<u64>() + upload.size
                        > MAX_TOTAL
                {
                    return Err(Refusal::Full.into());
                }
                let id = security::secret().map_err(|_| Refusal::Storage)?;
                let path = self
                    .directory
                    .join(security::secret().map_err(|_| Refusal::Storage)?);
                let file = File {
                    id,
                    name: upload.name.into(),
                    size: upload.size,
                    sender,
                    sha256: String::new(),
                };
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                // Keep ownership of the open handle. No later request
                // resolves the file's display name or opens a user path.
                let handle = options
                    .read(true)
                    .open(&path)
                    .map_err(|_| Refusal::Storage)?;
                #[cfg(unix)]
                std::fs::remove_file(&path).map_err(|_| Refusal::Storage)?;
                state.entries.push(Entry {
                    file,
                    blob: Arc::new(Blob {
                        handle: Mutex::new(fs::File::from_std(handle)),
                        #[cfg(not(unix))]
                        path,
                    }),
                    offset: 0,
                    writing: Some(Context::new(&SHA256)),
                    last: Instant::now(),
                });
                state.entries.last_mut().ok_or(Error::Protocol)?
            }
        };
        Ok(entry.blob.clone())
    }

    async fn store<S: AsRef<str> + Into<String>>(
        &self,
        sender: Sender,
        upload: Upload<S>,
        bytes: &[u8],
    ) -> Result<Response> {
        let first = upload.id.is_none();
        let offset = upload.offset;
        let blob;
        let mut out = {
            // Check the offset and claim the writer together. Only the file
            // stays locked across I/O, so chat and other files can progress.
            let mut state = self.state.lock();
            blob = self.reserve(&mut state, sender, upload)?;
            blob.handle.try_lock().map_err(|_| Refusal::Busy)?
        };
        // Until the first write succeeds the sender has no ID to abort.
        // Roll back on error or cancellation, keeping later chunks resumable.
        let rollback = scopeguard::guard((), |()| {
            if first {
                self.state
                    .lock()
                    .entries
                    .retain(|e| !Arc::ptr_eq(&e.blob, &blob));
            }
        });
        out.seek(io::SeekFrom::Start(offset)).await?;
        out.write_all(bytes).await?;
        out.flush().await?;

        let mut state = self.state.lock();
        let entry = state
            .entries
            .iter_mut()
            .find(|e| Arc::ptr_eq(&e.blob, &blob))
            .ok_or(Refusal::Conflict)?;
        let id = entry.file.id.clone();
        let digest = entry.writing.as_mut().ok_or(Error::Protocol)?;
        digest.update(bytes);
        entry.offset += bytes.len() as u64;
        entry.last = Instant::now();
        let next = entry.offset;
        let file = if next == entry.file.size {
            entry.file.sha256 = super::transfer::hash(entry.writing.take().ok_or(Error::Protocol)?);
            let file = entry.file.clone();
            state.revision += 1;
            Some(file)
        } else {
            None
        };
        scopeguard::ScopeGuard::into_inner(rollback);
        Ok(Response::Stored { id, next, file })
    }

    async fn chunk(&self, id: &str, offset: u64, limit: u32) -> Result<(Response, Bytes)> {
        let (file, blob) = {
            let state = self.state.lock();
            let entry = state
                .entries
                .iter()
                .find(|e| e.file.id == id && e.writing.is_none())
                .ok_or(Refusal::Missing)?;
            (entry.file.clone(), entry.blob.clone())
        };
        let len = file
            .size
            .checked_sub(offset)
            .ok_or(Refusal::Invalid)?
            .min(limit as u64) as usize;
        let mut bytes = vec![0; len];
        let mut input = blob.handle.lock().await;
        input.seek(io::SeekFrom::Start(offset)).await?;
        input.read_exact(&mut bytes).await?;
        Ok((Response::Chunk { file, offset }, bytes.into()))
    }

    pub(super) async fn handle<S: AsRef<str> + Into<String>>(
        &self,
        sender: Sender,
        request: Request<S>,
        bytes: &[u8],
    ) -> Result<(Response, Bytes)> {
        tokio::select! {
            biased;
            () = self.cancelled() => Err(Refusal::Disabled.into()),
            reply = self.process(sender, request, bytes) => reply,
        }
    }

    async fn process<S: AsRef<str> + Into<String>>(
        &self,
        sender: Sender,
        request: Request<S>,
        bytes: &[u8],
    ) -> Result<(Response, Bytes)> {
        let response = match request {
            Request::List { since } => {
                let Some(snapshot) = self.snapshot(since)? else {
                    return Ok((Response::Unchanged, Bytes::new()));
                };
                let data = serde_json::to_vec(&snapshot).map_err(|_| Error::Protocol)?;
                if data.len() > MAX_SNAPSHOT {
                    return Err(Error::Protocol);
                }
                return Ok((Response::Snapshot, data.into()));
            }
            Request::Get { id, offset, limit } => {
                return self.chunk(id.as_ref(), offset, limit).await;
            }
            Request::Message | Request::Clipboard => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| Refusal::Invalid)?
                    .to_owned();
                let clipboard = matches!(request, Request::Clipboard);
                let mut state = self.state.lock();
                if clipboard && state.clipboard_withheld && sender != Sender::Host {
                    return Err(Refusal::Disabled.into());
                }
                state.revision += 1;
                let seq = state.revision;
                let message = Text { sender, text, seq };
                if clipboard {
                    state.clipboard = (!message.text.is_empty()).then_some(message);
                } else {
                    state.messages.push_back(message);
                }
                Response::Sent { seq }
            }
            Request::Put(upload) => self.store(sender, upload, bytes).await?,
            Request::Abort { id } => {
                // The continuation ID is never listed before completion.
                let mut state = self.state.lock();
                state.entries.retain(|e| {
                    e.file.id != id.as_ref() || e.file.sender != sender || e.writing.is_none()
                });
                Response::Aborted
            }
            Request::SshInfo { .. } | Request::Ssh => return Err(Refusal::Invalid.into()),
        };
        Ok((response, Bytes::new()))
    }

    /// Reserve after authenticating and before accepting the upgrade.
    /// A full room must reject the request before a write can be sent.
    pub fn try_admit(&self, sender: Sender) -> Option<Admission<'_>> {
        Some(Admission {
            room: self,
            sender,
            permit: self.capacity.try_acquire().ok()?,
        })
    }

    async fn requests<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        stream: &mut S,
        sender: Sender,
        permit: SemaphorePermit<'_>,
    ) -> Result<()> {
        let mut channel = Channel::new(stream);
        while let Some(Record {
            header,
            bytes,
            session,
        }) = channel.read::<Request>(Duration::from_secs(75)).await?
        {
            if !header.valid(bytes as usize) {
                return Err(Refusal::Invalid.into());
            }
            let data = channel.payload(bytes).await?;
            if session.as_deref().is_some_and(|id| id != self.session)
                || (matches!(header, Request::SshInfo { .. }) && session.is_none())
            {
                channel.refuse(Refusal::Conflict).await?;
                continue;
            }
            if matches!(header, Request::Ssh | Request::SshInfo { .. }) {
                let Some(access) = self.ssh.read().clone() else {
                    return channel.refuse(Refusal::Disabled).await;
                };
                return tokio::select! {
                    biased;
                    () = access.cancel.cancelled() => Ok(()),
                    result = async {
                        if let Request::SshInfo { watch } = header {
                            access.info(&mut channel, self.id(), watch, permit).await
                        } else {
                            drop(permit);
                            access.bridge(&mut channel).await
                        }
                    } => result,
                };
            }
            // A full List asks for SSH, an incremental one for the
            // clipboard. Withheld, each answer is byte-identical to v1.
            let advertise = match header {
                Request::List { since: None } => self.ssh.read().is_some(),
                Request::List { since: Some(_) } => self.takes_clipboard(),
                _ => false,
            };
            let (reply, data) = match self.handle(sender, header, &data).await {
                Ok(answer) => answer,
                Err(error) => {
                    let reason = match error {
                        Error::Refused(reason) => reason,
                        _ => Refusal::Storage,
                    };
                    (Response::Refused { reason }, Bytes::new())
                }
            };
            let echo = (advertise && matches!(reply, Response::Snapshot | Response::Unchanged))
                .then_some(self.id());
            channel.write(reply, &data, echo).await?;
        }
        Ok(())
    }
}
