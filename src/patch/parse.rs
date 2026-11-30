//! Unified-diff parsing for the fuzzy patch engine.
//!
//! Scope is one file's patch, as `git diff` or a model emits it. File
//! headers (`diff --git`, `index`, `--- a/x`, `+++ b/x`, mode lines,
//! binary notices) are skipped; everything from the first `@@` on is
//! hunk body. A second file header after hunks began is an error rather
//! than a silent stop: applying only the first file of a multi-file
//! patch and reporting success is the half-done edit this engine exists
//! to prevent.
//!
//! The line counts in the `@@` header are advisory. Agent-emitted
//! patches routinely miscount them (that miscount is part of why they
//! fail under `git apply`), so the hunk **body** is what gets anchored,
//! and a disagreement is surfaced as a warning by the caller instead of
//! a parse failure.
//!
//! Line endings: a `\r` before the newline is stripped while parsing.
//! Hunks therefore compare against the file's content lines regardless
//! of which side of the newline convention the patch was produced on;
//! [`crate::patch::render`] puts the file's own endings back.

use std::fmt;

/// The role of one hunk body line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HunkLineKind {
    /// Present on both sides (leading space).
    Context,
    /// Present only before the patch (leading `-`).
    Remove,
    /// Present only after the patch (leading `+`).
    Add,
}

/// One line of a hunk body, without its leading marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HunkLine {
    pub kind: HunkLineKind,
    pub text: String,
}

/// One `@@` block: where it nominally starts on the pre-patch side and
/// the body lines that carry the edit.
#[derive(Debug, Clone)]
pub(crate) struct Hunk {
    /// 1-based first line of the hunk on the pre-patch side. `0` for a
    /// hunk that only inserts before the first line (`@@ -0,0 +1,2 @@`).
    pub old_start: usize,
    /// Old-side line count claimed by the header — advisory only.
    pub declared_old: usize,
    /// New-side line count claimed by the header — advisory only.
    pub declared_new: usize,
    pub lines: Vec<HunkLine>,
    /// The hunk ended with `\ No newline at end of file`.
    pub eof_no_newline: bool,
}

impl Hunk {
    /// Content of the pre-patch side, in patch order (context + removals).
    pub fn old_lines(&self) -> impl Iterator<Item = &str> {
        self.lines
            .iter()
            .filter(|l| l.kind != HunkLineKind::Add)
            .map(|l| l.text.as_str())
    }

    /// How many pre-patch lines the body actually carries.
    pub fn old_count(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.kind != HunkLineKind::Add)
            .count()
    }

    /// How many post-patch lines the body actually carries.
    pub fn new_count(&self) -> usize {
        self.lines
            .iter()
            .filter(|l| l.kind != HunkLineKind::Remove)
            .count()
    }
}

/// Why a patch could not be read as one file's hunks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    /// The text carries no `@@` hunk at all.
    NoHunks,
    /// A `@@` line whose ranges could not be read.
    BadHeader { line: usize, text: String },
    /// Text inside a hunk body that starts with none of ` `, `+`, `-`, `\`.
    Garbage { line: usize, text: String },
    /// A second file's header after hunks began.
    MultiFile { line: usize },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::NoHunks => write!(f, "no @@ hunk found in the patch"),
            ParseError::BadHeader { line, text } => {
                write!(f, "line {line}: cannot read hunk header `{text}`")
            }
            ParseError::Garbage { line, text } => write!(
                f,
                "line {line}: unexpected line inside a hunk body (must start with ' ', '+', '-' or '\\'): `{text}`"
            ),
            ParseError::MultiFile { line } => write!(
                f,
                "line {line}: a second file's header — this engine applies one file per patch"
            ),
        }
    }
}

impl std::error::Error for ParseError {}

/// Parse one file's unified diff into hunks.
pub(crate) fn parse(text: &str) -> Result<Vec<Hunk>, ParseError> {
    let raw: Vec<&str> = text.split('\n').collect();
    let mut hunks: Vec<Hunk> = Vec::new();
    let mut current: Option<Hunk> = None;

    for (index, raw_line) in raw.iter().enumerate() {
        let line_no = index + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if line.starts_with("@@") {
            if let Some(done) = current.take() {
                hunks.push(done);
            }
            let header = parse_header(line).ok_or_else(|| ParseError::BadHeader {
                line: line_no,
                text: line.to_string(),
            })?;
            current = Some(Hunk {
                old_start: header.old_start,
                declared_old: header.old_len,
                declared_new: header.new_len,
                lines: Vec::new(),
                eof_no_newline: false,
            });
            continue;
        }

        let Some(hunk) = current.as_mut() else {
            // Preamble before the first hunk: `diff --git`, `index`,
            // `---`/`+++`, mode and rename lines, binary notices. None
            // of it says where the edit goes; the hunks do.
            continue;
        };

        if line.starts_with("diff --git ") || line.starts_with("diff --cc ") {
            return Err(ParseError::MultiFile { line: line_no });
        }

        if line.is_empty() && index + 1 == raw.len() {
            // The artifact of the patch text's own final newline, not a
            // body line.
            continue;
        }
        // A body line replaces any `\ No newline` marker that preceded it.
        hunk.eof_no_newline = false;
        match line.chars().next() {
            None => {
                // A bare empty line: git writes " " for an empty context
                // line, but hand-written patches drop the space.
                hunk.lines.push(HunkLine {
                    kind: HunkLineKind::Context,
                    text: String::new(),
                });
            }
            Some(' ') => hunk.lines.push(HunkLine {
                kind: HunkLineKind::Context,
                text: line[1..].to_string(),
            }),
            Some('+') => hunk.lines.push(HunkLine {
                kind: HunkLineKind::Add,
                text: line[1..].to_string(),
            }),
            Some('-') => hunk.lines.push(HunkLine {
                kind: HunkLineKind::Remove,
                text: line[1..].to_string(),
            }),
            Some('\\') => {
                // "\ No newline at end of file" describes the line above.
                // It only means something when it closes the hunk; a
                // later body line clears it again.
                hunk.eof_no_newline = true;
            }
            Some(_) => {
                return Err(ParseError::Garbage {
                    line: line_no,
                    text: line.to_string(),
                });
            }
        }
    }

    if let Some(done) = current.take() {
        hunks.push(done);
    }
    if hunks.is_empty() {
        return Err(ParseError::NoHunks);
    }
    Ok(hunks)
}

struct Header {
    old_start: usize,
    old_len: usize,
    new_len: usize,
}

/// `@@ -15,7 +15,8 @@ optional section heading`
fn parse_header(line: &str) -> Option<Header> {
    let rest = line.strip_prefix("@@")?.trim_start();
    let end = rest.find("@@")?;
    let mut parts = rest[..end].split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let (old_start, old_len) = parse_range(old)?;
    let (_, new_len) = parse_range(new)?;
    Some(Header {
        old_start,
        old_len,
        new_len,
    })
}

/// `15,7` → (15, 7); `15` → (15, 1); `0,0` → (0, 0).
fn parse_range(text: &str) -> Option<(usize, usize)> {
    let (start, len) = match text.split_once(',') {
        Some((start, len)) => (start, len),
        None => (text, "1"),
    };
    Some((start.parse().ok()?, len.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_git_style_patch_with_preamble() {
        let patch = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -10,3 +10,3 @@ fn main() {
 let a = 1;
-let b = 2;
+let b = 3;
 ctx
";
        let hunks = parse(patch).unwrap();
        assert_eq!(hunks.len(), 1);
        let hunk = &hunks[0];
        assert_eq!(hunk.old_start, 10);
        assert_eq!(hunk.declared_old, 3);
        assert_eq!(hunk.old_count(), 3);
        assert_eq!(hunk.new_count(), 3);
        let kinds: Vec<_> = hunk.lines.iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            vec![
                HunkLineKind::Context,
                HunkLineKind::Remove,
                HunkLineKind::Add,
                HunkLineKind::Context
            ]
        );
    }

    #[test]
    fn parses_multiple_hunks_and_bare_empty_context_lines() {
        let patch = "@@ -1,2 +1,2 @@\n a\n\n@@ -9,1 +9,1 @@\n-b\n+c\n";
        let hunks = parse(patch).unwrap();
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].lines.len(), 2);
        assert_eq!(hunks[0].lines[1].text, "");
        assert_eq!(hunks[1].old_start, 9);
    }

    #[test]
    fn parses_insertion_only_hunk() {
        let hunks = parse("@@ -3,0 +4,2 @@\n+one\n+two\n").unwrap();
        assert_eq!(hunks[0].old_count(), 0);
        assert_eq!(hunks[0].new_count(), 2);
        assert_eq!(hunks[0].old_start, 3);
    }

    #[test]
    fn range_without_a_count_is_one_line() {
        assert_eq!(parse_range("7"), Some((7, 1)));
        assert_eq!(parse_range("7,0"), Some((7, 0)));
        assert_eq!(parse_range("x"), None);
    }

    #[test]
    fn strips_crlf_from_body_lines() {
        let hunks = parse("@@ -1,2 +1,2 @@\r\n a\r\n-b\r\n+c\r\n").unwrap();
        assert_eq!(hunks[0].lines[0].text, " a".trim_start());
        assert_eq!(hunks[0].lines[2].text, "c");
    }

    #[test]
    fn eof_no_newline_marker_is_captured() {
        let hunks = parse("@@ -1,1 +1,1 @@\n-a\n+b\n\\ No newline at end of file\n").unwrap();
        assert!(hunks[0].eof_no_newline);
    }

    #[test]
    fn a_marker_followed_by_another_line_is_not_the_eof_marker() {
        let hunks = parse("@@ -1,2 +1,2 @@\n-a\n\\ No newline at end of file\n+b\n c\n").unwrap();
        assert!(!hunks[0].eof_no_newline);
    }

    #[test]
    fn rejects_text_without_hunks() {
        assert_eq!(parse("just a sentence\n").unwrap_err(), ParseError::NoHunks);
    }

    #[test]
    fn rejects_a_second_file_header() {
        let err = parse("@@ -1,1 +1,1 @@\n-a\n+b\ndiff --git a/x b/x\n").unwrap_err();
        assert!(matches!(err, ParseError::MultiFile { .. }), "{err}");
    }

    #[test]
    fn rejects_garbage_inside_a_hunk() {
        let err = parse("@@ -1,1 +1,1 @@\n???\n").unwrap_err();
        assert!(matches!(err, ParseError::Garbage { .. }), "{err}");
    }

    #[test]
    fn rejects_a_broken_header() {
        let err = parse("@@ nonsense @@\n-a\n").unwrap_err();
        assert!(matches!(err, ParseError::BadHeader { .. }), "{err}");
    }

    #[test]
    fn a_minus_line_that_looks_like_a_file_header_is_body() {
        let hunks = parse("@@ -1,1 +1,1 @@\n--- not a header\n").unwrap();
        assert_eq!(hunks[0].lines[0].text, "-- not a header");
    }
}
