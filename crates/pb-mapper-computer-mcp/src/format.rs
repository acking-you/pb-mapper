//! How results read to a model: short, regular text, and images.

use crate::reply::{Image, Part, Reply};
use pb_mapper_computer_agent::{ActionReport, Shot, Tier};
use pb_mapper_computer_agent::{Match, TextBox};
use pb_mapper_computer_fleet::Summary;
use pb_mapper_computer_proto::{
    EntryKind, ExecReply, JobInfo, JobOutputReply, ListDirReply, UiTree, WindowInfo,
};
use std::fmt::Write;

/// `bytes` as text when they are UTF-8 but for a character cut at the end,
/// or, when `cut_front`, at the start: how many leading bytes belong to a
/// character begun before them, and the text of the whole characters.
pub(super) fn utf8_window(bytes: &[u8], cut_front: bool) -> Option<(usize, &str)> {
    let skipped = if cut_front {
        bytes
            .iter()
            .take(3)
            .take_while(|&&byte| byte & 0xc0 == 0x80)
            .count()
    } else {
        0
    };
    let rest = bytes.get(skipped..)?;
    match std::str::from_utf8(rest) {
        Ok(text) => Some((skipped, text)),
        // Cut at the end: keep what is whole.
        Err(error) if error.error_len().is_none() => Some((
            skipped,
            std::str::from_utf8(rest.get(..error.valid_up_to())?).ok()?,
        )),
        Err(_) => None,
    }
}

/// What `list_computers` answers: a line a computer, and where to add one
/// when there is none.
pub(super) fn computers(computers: &[Summary]) -> Reply {
    let mut text = String::new();
    for computer in computers {
        let paths = match (computer.native, computer.desktop) {
            (true, true) => "computer service, remote desktop as its fallback",
            (true, false) => "computer service",
            (false, true) => "remote desktop, and its computer service where it serves one",
            (false, false) => "no invitation",
        };
        let _ = writeln!(
            text,
            "{} · {} · {} · {paths}{}",
            computer.id,
            computer.name,
            computer.source.as_str(),
            if computer.connected {
                " · connected"
            } else {
                ""
            }
        );
    }
    if computers.is_empty() {
        text = "no computers yet: in pb-mapper, open Remote desktop and, under AI agents, let agents use this computer or add one".into();
    }
    Reply::new(serde_json::json!({ "computers": computers }), text)
}

fn tier(tier: Tier) -> &'static str {
    match tier {
        Tier::Native => "computer service",
        Tier::Desktop => "remote desktop",
    }
}

/// The picture, then what it is.
pub(super) fn shot(shot: &Shot) -> Vec<Part> {
    let mut caption = format!(
        "capture {} · {}x{} · via {}",
        shot.capture,
        shot.width,
        shot.height,
        tier(shot.tier)
    );
    if let Some(reason) = &shot.fallback {
        let _ = write!(caption, " (fell back: {reason})");
    }
    caption.push_str(" · x/y in other tools are pixels of this picture");
    vec![
        Part::Image(Image {
            mime: shot.format.mime(),
            bytes: shot.bytes.clone(),
        }),
        Part::Text(caption),
    ]
}

pub(super) fn report(report: &ActionReport) -> String {
    let mut line = format!("done · via {} · {}", tier(report.tier), report.route);
    if let Some(detail) = &report.detail {
        let _ = write!(line, " · {detail}");
    }
    if let Some(reason) = &report.fallback {
        let _ = write!(line, " · fell back: {reason}");
    }
    line
}

pub(super) fn tree(tree: &UiTree, bounds: bool) -> String {
    let mut out = String::new();
    match &tree.window {
        Some(window) => {
            let _ = writeln!(
                out,
                "window {} {:?} — {} (pid {}) · snapshot {} · {} elements{}",
                window.id,
                window.title,
                window.app,
                window.pid,
                tree.snapshot,
                tree.nodes.len(),
                if tree.truncated { " (truncated)" } else { "" }
            );
        }
        None => {
            let _ = writeln!(
                out,
                "snapshot {} · {} elements{}",
                tree.snapshot,
                tree.nodes.len(),
                if tree.truncated { " (truncated)" } else { "" }
            );
        }
    }
    for node in &tree.nodes {
        let indent = "  ".repeat(usize::from(node.depth.min(30)));
        let _ = write!(out, "{indent}- [{}] {}", node.id, node.role);
        if !node.name.is_empty() {
            let _ = write!(out, " {:?}", node.name);
        }
        if let Some(value) = &node.value {
            let _ = write!(out, " = {value:?}");
        }
        if !node.enabled {
            out.push_str(" (disabled)");
        }
        if node.focused {
            out.push_str(" (focused)");
        }
        if !node.actions.is_empty() {
            let actions: Vec<String> = node
                .actions
                .iter()
                .map(|action| {
                    serde_json::to_value(action)
                        .ok()
                        .and_then(|v| v.as_str().map(String::from))
                        .unwrap_or_default()
                })
                .collect();
            let _ = write!(out, " [{}]", actions.join(","));
        }
        if bounds && let Some(b) = node.bounds {
            let _ = write!(
                out,
                " @{:.0},{:.0} {:.0}x{:.0}",
                b.x, b.y, b.width, b.height
            );
        }
        out.push('\n');
    }
    out
}

pub(super) fn found(capture: u32, query: Option<&str>, boxes: &[TextBox]) -> String {
    if boxes.is_empty() {
        return match query {
            Some(query) => format!("no {query:?} in capture {capture}"),
            None => format!("no text in capture {capture}"),
        };
    }
    let mut out = format!("capture {capture}:\n");
    for found in boxes.iter().take(200) {
        let (x, y) = found.center();
        let quality = match found.quality {
            Some(Match::Exact) => " · exact",
            Some(Match::Word) => " · word",
            Some(Match::Part) => " · inside a longer word",
            None => "",
        };
        let _ = writeln!(
            out,
            "{:?} at ({x:.0}, {y:.0}) · box {:.0},{:.0} {:.0}x{:.0} · confidence {:.2}{quality}",
            found.text, found.x, found.y, found.width, found.height, found.confidence
        );
    }
    out
}

pub(super) fn windows(windows: &[WindowInfo]) -> String {
    if windows.is_empty() {
        return "no windows on screen".into();
    }
    let mut out = String::new();
    for window in windows {
        let process = if window.process.is_empty() || window.process == window.app {
            String::new()
        } else {
            format!(" [{}]", window.process)
        };
        let _ = writeln!(
            out,
            "window {} · {}{process} (pid {}) · {:?} · {:.0},{:.0} {:.0}x{:.0}{}",
            window.id,
            window.app,
            window.pid,
            window.title,
            window.bounds.x,
            window.bounds.y,
            window.bounds.width,
            window.bounds.height,
            if window.focused { " · focused" } else { "" }
        );
    }
    out
}

pub(super) fn exec(reply: &ExecReply) -> String {
    let status = match (reply.exit_code, reply.timed_out) {
        (_, true) => "timed out, killed".to_string(),
        (Some(code), false) => format!("exit {code}"),
        (None, false) => "killed by a signal".to_string(),
    };
    let mut out = format!("{status} · {:.1} s\n", reply.duration_ms as f64 / 1000.0);
    if !reply.stdout.is_empty() {
        let _ = write!(out, "--- stdout ---\n{}\n", reply.stdout.trim_end());
    }
    if !reply.stderr.is_empty() {
        let _ = write!(out, "--- stderr ---\n{}\n", reply.stderr.trim_end());
    }
    out
}

pub(super) fn jobs(jobs: &[JobInfo]) -> String {
    if jobs.is_empty() {
        return "no jobs".into();
    }
    let mut out = String::new();
    for job in jobs {
        let state = match (job.running, job.exit_code) {
            (true, _) => "running".to_string(),
            (false, Some(code)) => format!("exited {code}"),
            (false, None) => "killed".to_string(),
        };
        let _ = writeln!(
            out,
            "job {} · {state} · {} bytes of output · {}",
            job.job, job.output, job.command
        );
    }
    out
}

pub(super) fn job_output(reply: &JobOutputReply) -> String {
    let state = match (reply.running, reply.exit_code) {
        (true, _) => "running".to_string(),
        (false, Some(code)) => format!("exited {code}"),
        (false, None) => "killed".to_string(),
    };
    format!(
        "job {} · {state} · bytes {}..{} (next offset {})\n{}",
        reply.job, reply.offset, reply.next, reply.next, reply.data
    )
}

pub(super) fn listing(reply: &ListDirReply) -> String {
    let mut out = format!("{}\n", reply.path);
    for entry in &reply.entries {
        let _ = match entry.kind {
            EntryKind::Dir => writeln!(out, "d {}/", entry.name),
            EntryKind::Link => writeln!(out, "l {}", entry.name),
            EntryKind::File | EntryKind::Other => {
                writeln!(out, "f {} ({} B)", entry.name, entry.size)
            }
        };
    }
    if reply.truncated {
        out.push_str("… (more entries)\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::utf8_window;

    #[test]
    fn a_chunk_keeps_whole_characters() {
        let text = "中文 log";
        let bytes = text.as_bytes();
        assert_eq!(utf8_window(bytes, false), Some((0, text)));
        // Cut inside 文 at the end, then inside 中 at the start.
        assert_eq!(utf8_window(&bytes[..4], false), Some((0, "中")));
        assert_eq!(utf8_window(&bytes[1..], true), Some((2, "文 log")));
        // Invalid in the middle: binary.
        assert_eq!(utf8_window(&[b'a', 0xff, b'b'], false), None);
        assert_eq!(utf8_window(b"", true), Some((0, "")));
    }
}
