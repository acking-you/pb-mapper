//! A transparent, non-interactive SVG for a full display.
//!
//! Keep the original picture untouched. Use the latest roster for this
//! sharing run, discard it on session or display changes and redraw when
//! hints expire. No connection, text input or image decoder is involved.
use pb_mapper_desktop_proto::{
    access::{MAX_OPERATORS, OperatorKind, OperatorView},
    activity::{Kind, LIFETIME_MS},
};
use std::{fmt::Write as _, time::Duration};

/// A full display at the output picture's pixel size. For a crop, clip
/// the entire layer using the same transform as the original image.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Overlay {
    pub display: u32,
    pub width: u32,
    pub height: u32,
    /// Include the local participant, identified by a ring.
    pub show_self: bool,
    /// Show roles and numbers. Hides coordinates and verbs when off.
    pub labels: bool,
    /// Include physical display coordinates in each label.
    pub coordinates: bool,
    /// Show recent actions and click feedback.
    pub activity: bool,
    /// Time since receiving the snapshot, additional to its reported age.
    pub elapsed: Duration,
}

impl Overlay {
    /// Include all visible participants, labels, positions and recent activity.
    pub fn new(display: u32, width: u32, height: u32) -> Self {
        Self {
            display,
            width,
            height,
            show_self: true,
            labels: true,
            coordinates: true,
            activity: true,
            elapsed: Duration::ZERO,
        }
    }

    /// No layer for an invalid roster or when no pointer belongs on this
    /// display. Each visible group has a numeric data-participant attribute.
    pub fn render(&self, view: &OperatorView) -> Option<String> {
        if self.width == 0 || self.height == 0 || !view.valid() {
            return None;
        }
        // Keep labels readable when viewing a high-resolution desktop.
        let scale = (f64::from(self.height) / 900.0).max(1.0);
        let w = f64::from(self.width) / scale;
        let h = f64::from(self.height) / scale;
        let mut used = [false; PALETTE.len()];
        let mut markers = Vec::new();
        for member in &view.roster.operators {
            let id = member.participant;
            let mut index = id as usize % PALETTE.len();
            while used[index] {
                index = (index + 1) % PALETTE.len();
            }
            // Allocate even hidden colours in roster order, as the app does.
            used[index] = true;
            let mine = view.me == Some(id);
            let Some(p) = member.position else { continue };
            if !member.connected || p.display != self.display || (mine && !self.show_self) {
                continue;
            }
            let x = f64::from(p.x) * w / f64::from(p.width);
            let y = f64::from(p.y) * h / f64::from(p.height);
            let action = member.activity.and_then(|a| {
                let age = u128::from(a.age_ms) + self.elapsed.as_millis();
                (self.activity && age < u128::from(LIFETIME_MS)).then_some((a.kind, age))
            });
            let label = self.labels.then(|| {
                let role = match member.kind {
                    OperatorKind::Agent => "Agent",
                    OperatorKind::Human if member.owner => "Owner",
                    OperatorKind::Human => "Person",
                };
                let mut text = format!("{role} #{id}");
                if let Some((kind, _)) = action {
                    let _ = write!(text, " {}", verb(kind));
                }
                if self.coordinates {
                    let _ = write!(text, "  {},{}", p.x, p.y);
                }
                text
            });
            markers.push(Marker {
                x,
                y,
                id,
                mine,
                click: matches!(action, Some((Kind::Click, 0..480))),
                color: PALETTE[index],
                label,
            });
        }
        if markers.is_empty() {
            return None;
        }
        let mut svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{}" height="{}" viewBox="0 0 {w:.3} {h:.3}" pointer-events="none">"#,
            self.width, self.height
        );
        let mut boxes = Vec::new();
        for (i, marker) in markers.iter().enumerate() {
            let nearby = markers[..i]
                .iter()
                .filter(|m| (marker.x - m.x).abs() < 12.0 && (marker.y - m.y).abs() < 12.0)
                .count();
            let label = marker.place(w, h, &markers, &boxes);
            marker.draw(&mut svg, nearby, w, h, label.as_ref());
            if let Some(rect) = label {
                boxes.push(rect);
            }
        }
        svg.push_str("</svg>");
        Some(svg)
    }
}

const PALETTE: [&str; 8] = [
    "#B33474", "#986019", "#7146ED", "#007A70", "#1369C4", "#B03F27", "#397126", "#754085",
];
const _: () = assert!(PALETTE.len() >= MAX_OPERATORS as usize);

fn verb(kind: Kind) -> &'static str {
    match kind {
        Kind::Move => "move",
        Kind::Click => "click",
        Kind::Drag => "drag",
        Kind::Scroll => "scroll",
        Kind::Typing => "typing",
        Kind::Keys => "keys",
        Kind::Accessibility => "accessibility",
        Kind::Focus => "focus",
    }
}

struct Marker {
    id: u32,
    x: f64,
    y: f64,
    mine: bool,
    color: &'static str,
    click: bool,
    label: Option<String>,
}

struct Label {
    x: f64,
    y: f64,
    width: f64,
    text: String,
}

impl Marker {
    fn draw(&self, svg: &mut String, nearby: usize, w: f64, h: f64, label: Option<&Label>) {
        let Self {
            x, y, id, color, ..
        } = *self;
        let _ = write!(
            svg,
            r#"<g data-participant="{id}" fill="{color}"><g transform="translate({x:.3} {y:.3})" stroke="white" stroke-width="1.5">"#
        );
        if self.click {
            let _ = write!(
                svg,
                r#"<circle r="15" fill="none" stroke="{color}" stroke-width="3"/>"#
            );
        }
        if self.mine {
            svg.push_str(r#"<circle r="6" fill="none" stroke-width="5"/>"#);
            let _ = write!(
                svg,
                r#"<circle r="6" fill="none" stroke="{color}" stroke-width="3"/>"#
            );
        } else {
            let start = match (x > w - 20.0, y > h - 20.0) {
                (false, false) => 0,
                (true, false) => 90,
                (true, true) => 180,
                (false, true) => 270,
            };
            // Turn colocated arrows around their common tip.
            let angle = (nearby * 135 + start) % 360;
            let _ = write!(
                svg,
                r#"<path transform="rotate({angle})" stroke-linejoin="round" d="M0 0 L5 19 L9 13 L14 20 L17 18 L12 11 L19 9 Z"/>"#
            );
        }
        svg.push_str("</g>");
        if let Some(Label { x, y, width, text }) = label {
            let _ = write!(
                svg,
                r#"<g transform="translate({x:.3} {y:.3})"><rect width="{width:.1}" height="22" rx="6" stroke="white"/><text x="8" y="15" font-family="monospace" font-size="12" font-weight="bold" fill="white" textLength="{:.1}" lengthAdjust="spacingAndGlyphs">{text}</text></g>"#,
                width - 16.0
            );
        }
        svg.push_str("</g>");
    }

    fn place(&self, w: f64, h: f64, markers: &[Self], boxes: &[Label]) -> Option<Label> {
        let label = self.label.as_ref()?;
        for text in [label, &format!("#{}", self.id)] {
            let width = text.len() as f64 * 7.2 + 16.0;
            if width + 4.0 > w || h < 26.0 {
                continue;
            }
            for row in 0..=markers.len() {
                let offset = 24.0 + 25.0 * row as f64;
                for y in [self.y + offset, self.y - offset - 22.0] {
                    let y = y.clamp(2.0, h - 24.0);
                    for x in [self.x + 22.0, self.x - width - 22.0] {
                        let x = x.clamp(2.0, (w - width - 2.0).max(2.0));
                        if boxes.iter().all(|b| {
                            (b.y - y).abs() >= 24.0
                                || b.x + b.width + 2.0 <= x
                                || x + width + 2.0 <= b.x
                        }) && markers.iter().all(|m| {
                            m.x < x - 19.0
                                || m.x > x + width + 19.0
                                || m.y < y - 19.0
                                || m.y > y + 41.0
                        }) {
                            return Some(Label {
                                x,
                                y,
                                width,
                                text: text.clone(),
                            });
                        }
                    }
                }
            }
        }
        None
    }
}
