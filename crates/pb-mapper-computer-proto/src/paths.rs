//! Paths an agent names on the host.

use crate::Failure;
use std::path::{Path, PathBuf};

/// `path` as the host takes it: `~` is `home`, the home directory of the
/// user the host runs as, and a relative path is taken from it too. The host
/// looks `home` up; this only reads the path.
pub fn resolve_path(path: &str, home: Option<&Path>) -> Result<PathBuf, Failure> {
    let path = path.trim();
    if path.is_empty() || path.contains('\0') {
        return Err(Failure::invalid("the path is empty"));
    }
    let home = || {
        home.map(Path::to_path_buf)
            .ok_or_else(|| Failure::failed("this user has no home directory"))
    };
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
