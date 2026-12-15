//! The controller side of computer use: what an agent on one machine uses to
//! work another.
//!
//! [`Driver`] reaches a computer host (`pb-mapper-computer-host`) through
//! the relay, peer to peer where it can, and keeps the remote desktop of the
//! same machine as its fallback:
//!
//! ```text
//! 1. accessibility   element actions on the host (AX on macOS, UI Automation on Windows)
//! 2. native          the host's own screenshots and input, in its screen space
//! 3. remote desktop  the desktop session's pictures (JPEG) and input, and text
//!                    recognition on this machine to find what to click
//! ```
//!
//! A step falls to the next when the host is unreachable, a permission is
//! missing, or another desktop (UAC, the lock screen) owns the screen. Every
//! result says which step served it. `pb-mapper-computer-mcp` serves the
//! driver to an agent as MCP tools over stdio.

mod desktop;
mod driver;
mod remote;

pub use actions::{ActionReceipt, ActionStatus, Caller};
pub use pb_mapper_computer_actions as actions;
pub use pb_mapper_computer_ocr as ocr;
pub use pb_mapper_computer_sessions::{ApplicationState, PictureState, Recovery};

pub use desktop::{DesktopLink, jpeg_size};
pub use driver::{
    ActionReport, AgentConnector, AgentExchange, AgentProxy, Driver, Gesture, Shot, Submitted,
    Target, Tier, Via,
};
pub use ocr::{Match, TextBox};
pub use remote::{CallError, Remote};
