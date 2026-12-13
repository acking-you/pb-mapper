//! The work side of pb-mapper's computer-use host: commands, background
//! jobs and files, run as the user the host runs as. A command and all it
//! starts share one process tree that is killed whole: a process group on
//! Unix, a job object on Windows. The OS is named only in `process/`.

mod exec;
pub mod files;
mod jobs;
mod process;

pub use exec::{exec, exec_until};
pub use jobs::Jobs;
pub use process::hostname;
