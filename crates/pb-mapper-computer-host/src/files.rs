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

pub(crate) fn resolve(path: &str) -> Result<PathBuf, Failure> {
    let path = path.trim();
    if path.is_empty() || path.contains('\0') {
        return Err(Failure::invalid("the path is empty"));
    }
    let home =
        || dirs::home_dir().ok_or_else(|| Failure::failed("this user has no home directory"));
    if path == "~" {
        return home();
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return Ok(home()?.join(rest));
    }
    let path = PathBuf::from(path);
    Ok(if path.is_absolute() {
        path
    } else {
        home()?.join(path)
    })
}

fn io_failure(what: &str, path: &std::path::Path, error: std::io::Error) -> Failure {
    let kind = match error.kind() {
        std::io::ErrorKind::NotFound => FailureKind::NotFound,
        std::io::ErrorKind::PermissionDenied => FailureKind::PermissionDenied,
        _ => FailureKind::Failed,
    };
    Failure::new(kind, format!("cannot {what} {}: {error}", path.display()))
}

pub(crate) async fn read(request: &ReadFileRequest) -> Result<(ReadFileReply, Vec<u8>), Failure> {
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

pub(crate) async fn write(
    request: &WriteFileRequest,
    bytes: &[u8],
) -> Result<WriteFileReply, Failure> {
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
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(request.append)
        .truncate(!request.append)
        .open(&path)
        .await
        .map_err(|e| io_failure("open", &path, e))?;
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

pub(crate) async fn list(request: &ListDirRequest) -> Result<ListDirReply, Failure> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn write_read_list_round_trip() {
        let dir = std::env::temp_dir().join(format!("pb-computer-files-{}", std::process::id()));
        let file = dir.join("nested/a.txt");
        let path = file.display().to_string();
        let written = write(
            &WriteFileRequest {
                path: path.clone(),
                append: false,
                create_dirs: true,
            },
            b"hello ",
        )
        .await
        .unwrap();
        assert_eq!(written.written, 6);
        write(
            &WriteFileRequest {
                path: path.clone(),
                append: true,
                create_dirs: false,
            },
            b"world",
        )
        .await
        .unwrap();
        let (reply, bytes) = read(&ReadFileRequest {
            path: path.clone(),
            offset: 6,
            max_bytes: Some(3),
        })
        .await
        .unwrap();
        assert_eq!((reply.size, reply.offset, reply.eof), (11, 6, false));
        assert_eq!(bytes, b"wor");
        let listing = list(&ListDirRequest {
            path: dir.join("nested").display().to_string(),
            max_entries: None,
        })
        .await
        .unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].kind, EntryKind::File);
        let missing = read(&ReadFileRequest {
            path: dir.join("missing").display().to_string(),
            ..Default::default()
        })
        .await
        .unwrap_err();
        assert_eq!(missing.kind, FailureKind::NotFound);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn home_relative_paths() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(resolve("~").unwrap(), home);
        assert_eq!(resolve("~/x").unwrap(), home.join("x"));
        assert_eq!(resolve("x/y").unwrap(), home.join("x/y"));
        assert!(resolve("  ").is_err());
    }
}
