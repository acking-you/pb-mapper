//! Paths an agent names on the host.

use crate::Failure;
use std::path::PathBuf;

/// `path` as the host takes it: `~` is the home directory of the user the
/// host runs as, and a relative path is taken from it too.
pub fn resolve_path(path: &str) -> Result<PathBuf, Failure> {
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
