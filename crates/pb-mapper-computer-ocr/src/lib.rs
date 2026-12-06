//! Text recognition on the controller: the remote desktop's pictures carry
//! no accessibility tree, so text on screen is found where it is drawn.
//! macOS controllers use Vision; elsewhere this is unsupported and the model
//! reads the picture itself.
//!
//! A click on text must not guess: only an exact line or a whole word counts
//! (\"ac\" is not in \"Mac\"), and two equally good matches are refused with
//! their places, for the agent to choose by pixel.

#[cfg(target_os = "macos")]
mod vision;

use pb_mapper_computer_proto::{Failure, FailureKind};
use serde::Serialize;

/// How a line holds the query, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    /// Inside a longer word: \"ac\" in \"Mac\".
    Part,
    /// A whole word of the line.
    Word,
    /// The whole line.
    Exact,
}

/// A line of text, boxed to the part a query matched where possible, in
/// picture pixels.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextBox {
    /// The whole line.
    pub text: String,
    pub confidence: f32,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// How the line holds the query; none without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<Match>,
}

impl TextBox {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// Where `query` (lowercase) is best found in `line` (lowercase): the byte
/// range of the first whole-word occurrence, else of the first one, and how
/// good it is. Words are bounded by anything but ASCII letters and digits on
/// the side where the query has one, so CJK text needs no spaces.
pub fn locate(line: &str, query: &str) -> Option<(usize, usize, Match)> {
    if query.is_empty() {
        return None;
    }
    if line.trim() == query {
        let start = line.find(query)?;
        return Some((start, start + query.len(), Match::Exact));
    }
    let joins = |edge: Option<char>, neighbour: Option<char>| matches!((edge, neighbour), (Some(e), Some(n)) if e.is_ascii_alphanumeric() && n.is_ascii_alphanumeric());
    let (first, last) = (query.chars().next(), query.chars().next_back());
    let mut found = None;
    for (start, _) in line.match_indices(query) {
        let end = start + query.len();
        let before = line.get(..start).and_then(|text| text.chars().next_back());
        let after = line.get(end..).and_then(|text| text.chars().next());
        if !joins(first, before) && !joins(last, after) {
            return Some((start, end, Match::Word));
        }
        found.get_or_insert((start, end, Match::Part));
    }
    found
}

/// Lines of text in `image` (PNG or JPEG) of `width` x `height` pixels;
/// with `query`, only lines holding it, boxed to the match where possible,
/// best first.
#[cfg(target_os = "macos")]
pub fn recognize(
    image: &[u8],
    width: u32,
    height: u32,
    query: Option<&str>,
) -> Result<Vec<TextBox>, Failure> {
    let query = query.map(str::trim).filter(|query| !query.is_empty());
    let boxes = crate::vision::recognize(image, width, height, query)?;
    Ok(rank(boxes))
}

/// Unsupported off macOS.
#[cfg(not(target_os = "macos"))]
pub fn recognize(_: &[u8], _: u32, _: u32, _: Option<&str>) -> Result<Vec<TextBox>, Failure> {
    Err(Failure::unsupported(
        "text recognition runs on a macOS controller; read the screenshot and click its pixels",
    ))
}

/// Best match first, then by confidence.
#[cfg(any(target_os = "macos", test))]
fn rank(mut boxes: Vec<TextBox>) -> Vec<TextBox> {
    boxes.sort_by(|a, b| {
        b.quality
            .cmp(&a.quality)
            .then(b.confidence.total_cmp(&a.confidence))
    });
    boxes
}

fn listed(boxes: &[&TextBox]) -> String {
    boxes
        .iter()
        .take(6)
        .map(|found| {
            let (x, y) = found.center();
            format!("{:?} at ({x:.0}, {y:.0})", found.text)
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The one place to click for `query` among ranked `boxes`: the single best
/// exact or whole-word match. Refuses partial matches and ties, naming them.
pub fn pick<'a>(boxes: &'a [TextBox], query: &str) -> Result<&'a TextBox, Failure> {
    let usable: Vec<&TextBox> = boxes
        .iter()
        .filter(|found| matches!(found.quality, Some(Match::Exact | Match::Word)))
        .collect();
    let Some(best) = usable.iter().map(|found| found.quality).max().flatten() else {
        let partial: Vec<&TextBox> = boxes.iter().collect();
        return Err(Failure::not_found(if partial.is_empty() {
            format!("no text {query:?} on screen")
        } else {
            format!(
                "no word {query:?} on screen, only inside other words: {}; click by x/y instead",
                listed(&partial)
            )
        }));
    };
    let tied: Vec<&TextBox> = usable
        .into_iter()
        .filter(|found| found.quality == Some(best))
        .collect();
    match tied.as_slice() {
        [one] => Ok(one),
        _ => Err(Failure::new(
            FailureKind::InvalidRequest,
            format!(
                "{} places read {query:?}: {}; click one by x/y, or screenshot one window",
                tied.len(),
                listed(&tied)
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, confidence: f32, quality: Option<Match>) -> TextBox {
        TextBox {
            text: text.into(),
            confidence,
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 4.0,
            quality,
        }
    }

    #[test]
    fn words_are_bounded_by_ascii_letters_only() {
        assert_eq!(locate("save", "save"), Some((0, 4, Match::Exact)));
        assert_eq!(locate("save as…", "save"), Some((0, 4, Match::Word)));
        assert_eq!(locate("mac os", "ac"), Some((1, 3, Match::Part)));
        // The whole word wins over an earlier part of one.
        assert_eq!(locate("back ac", "ac"), Some((5, 7, Match::Word)));
        // No spaces in Chinese: a match next to a CJK character is a word.
        assert_eq!(locate("保存文件", "保存"), Some((0, 6, Match::Word)));
        assert_eq!(locate("x = 7", "7"), Some((4, 5, Match::Word)));
        assert_eq!(locate("17", "7"), Some((1, 2, Match::Part)));
        assert_eq!(locate("cancel", "ok"), None);
        assert_eq!(locate("anything", ""), None);
    }

    #[test]
    fn a_click_needs_one_best_word() {
        let ranked = rank(vec![
            line("Save As…", 0.9, Some(Match::Word)),
            line("Save", 0.5, Some(Match::Exact)),
            line("Unsaved", 1.0, Some(Match::Part)),
        ]);
        assert_eq!(ranked.first().map(|t| t.text.as_str()), Some("Save"));
        assert_eq!(pick(&ranked, "save").unwrap().text, "Save");

        // Only inside other words: refused, naming them.
        let partial = [line("Mac", 1.0, Some(Match::Part))];
        let refused = pick(&partial, "ac").unwrap_err();
        assert_eq!(refused.kind, FailureKind::NotFound);
        assert!(refused.message.contains("\"Mac\""), "{}", refused.message);

        // Two equally good matches: refused, for the agent to choose.
        let tied = [
            line("7", 1.0, Some(Match::Exact)),
            line("7", 0.9, Some(Match::Exact)),
        ];
        assert_eq!(
            pick(&tied, "7").unwrap_err().kind,
            FailureKind::InvalidRequest
        );
        // One exact beats any number of words.
        let mixed = [
            line("OK", 0.8, Some(Match::Exact)),
            line("OK now", 1.0, Some(Match::Word)),
        ];
        assert_eq!(pick(&mixed, "ok").unwrap().text, "OK");
        assert_eq!(line("x", 1.0, None).center(), (5.0, 2.0));
    }
}
