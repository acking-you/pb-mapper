//! Files, in chunks that fit one reply: `~` is the home directory of the
//! user the host runs as, and a relative path is taken from it too.

use pb_mapper_computer_proto::{
    DirEntry, EntryKind, Failure, FailureKind, ListDirReply, ListDirRequest, MAX_FILE_CHUNK,
    ReadFileReply, ReadFileRequest, WriteFileReply, WriteFileRequest,
};
use std::io::SeekFrom;
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

const DEFAULT_ENTRIES: u32 = 500;
const MAX_ENTRIES: u32 = 5000;

/// A path an agent named, against the home directory of the user the host
/// runs as.
pub(crate) fn resolve(path: &str) -> Result<PathBuf, Failure> {
    pb_mapper_computer_proto::resolve_path(path, dirs::home_dir().as_deref())
}

fn io_failure(what: &str, path: &std::path::Path, error: std::io::Error) -> Failure {
    let kind = match error.kind() {
        std::io::ErrorKind::NotFound => FailureKind::NotFound,
        std::io::ErrorKind::PermissionDenied => FailureKind::PermissionDenied,
        _ => FailureKind::Failed,
    };
    Failure::new(kind, format!("cannot {what} {}: {error}", path.display()))
}

pub async fn read(request: &ReadFileRequest) -> Result<(ReadFileReply, Vec<u8>), Failure> {
    let path = resolve(&request.path)?;
    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|e| io_failure("open", &path, e))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| io_failure("read", &path, e))?
        .len();
    let max = request
        .max_bytes
        .unwrap_or(1024 * 1024)
        .clamp(1, MAX_FILE_CHUNK) as u64;
    let offset = request.offset.min(size);
    file.seek(SeekFrom::Start(offset))
        .await
        .map_err(|e| io_failure("seek in", &path, e))?;
    let mut bytes = Vec::new();
    file.take(max)
        .read_to_end(&mut bytes)
        .await
        .map_err(|e| io_failure("read", &path, e))?;
    let eof = offset + bytes.len() as u64 >= size;
    Ok((ReadFileReply { size, offset, eof }, bytes))
}

pub async fn write(request: &WriteFileRequest, bytes: &[u8]) -> Result<WriteFileReply, Failure> {
    write_while(request, bytes, || Ok(())).await
}

/// Recheck permission across filesystem waits. Once submitted, await the
/// write and flush so that cleanup never races an abandoned blocking task.
pub async fn write_while(
    request: &WriteFileRequest,
    bytes: &[u8],
    allowed: impl Fn() -> Result<(), Failure>,
) -> Result<WriteFileReply, Failure> {
    allowed()?;
    let path = resolve(&request.path)?;
    if bytes.len() > MAX_FILE_CHUNK as usize {
        return Err(Failure::invalid(
            "write at most 3 MiB per call; append the rest",
        ));
    }
    if request.create_dirs
        && let Some(parent) = path.parent()
    {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| io_failure("create", parent, e))?;
    }
    allowed()?;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(request.append)
        .truncate(!request.append)
        .open(&path)
        .await
        .map_err(|e| io_failure("open", &path, e))?;
    allowed()?;
    file.write_all(bytes)
        .await
        .map_err(|e| io_failure("write", &path, e))?;
    file.flush()
        .await
        .map_err(|e| io_failure("write", &path, e))?;
    Ok(WriteFileReply {
        written: bytes.len() as u64,
    })
}

pub async fn list(request: &ListDirRequest) -> Result<ListDirReply, Failure> {
    let path = resolve(&request.path)?;
    let max = request
        .max_entries
        .unwrap_or(DEFAULT_ENTRIES)
        .clamp(1, MAX_ENTRIES) as usize;
    let mut reader = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| io_failure("list", &path, e))?;
    let mut entries = Vec::new();
    let mut truncated = false;
    while let Some(entry) = reader
        .next_entry()
        .await
        .map_err(|e| io_failure("list", &path, e))?
    {
        if entries.len() == max {
            truncated = true;
            break;
        }
        let Ok(metadata) = tokio::fs::symlink_metadata(entry.path()).await else {
            continue;
        };
        let kind = if metadata.is_symlink() {
            EntryKind::Link
        } else if metadata.is_dir() {
            EntryKind::Dir
        } else if metadata.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };
        entries.push(DirEntry {
            name: entry.file_name().to_string_lossy().into_owned(),
            kind,
            size: metadata.len(),
            modified: metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|age| age.as_secs()),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(ListDirReply {
        path: path.display().to_string(),
        entries,
        truncated,
    })
}
