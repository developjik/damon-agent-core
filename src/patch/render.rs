//! Rendering the patched file in memory.
//!
//! The output is built from three kinds of line:
//!
//! - **kept** file lines, written back byte-for-byte with their own line
//!   ending — including lines the patch never mentioned and lines that
//!   drifted inside a hunk's span (an extra comment, a re-formatted
//!   block). Nothing the patch did not address gets rewritten;
//! - **removed** file lines, dropped through the anchor's alignment;
//! - **added** patch lines, written with the file's own line ending, so a
//!   CRLF file stays CRLF even when the patch text arrived LF-only.
//!
//! The tail is handled separately: a file that ends without a newline
//! keeps ending without one through a middle edit, and a patch that
//! rewrites the final line either carries the standard
//! `\ No newline at end of file` marker or, if the file already ended
//! without one, keeps that ending.

use super::anchor::Anchor;
use super::parse::{Hunk, HunkLineKind};

/// One line of the original file: content without the ending, and the
/// ending exactly as it was (`"\n"`, `"\r\n"`, or `""` for a final line
/// with no newline).
pub(crate) type FileLine<'a> = (&'a str, &'a str);

/// Split text into lines, keeping each line's own ending.
pub(crate) fn split(text: &str) -> Vec<FileLine<'_>> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if ch != '\n' {
            continue;
        }
        let raw = &text[start..index];
        let (content, ending) = match raw.strip_suffix('\r') {
            Some(content) => (content, "\r\n"),
            None => (raw, "\n"),
        };
        lines.push((content, ending));
        start = index + 1;
    }
    if start < text.len() {
        lines.push((&text[start..], ""));
    }
    lines
}

/// Render the post-patch text.
pub(crate) fn render(original: &[FileLine<'_>], hunks: &[Hunk], anchors: &[Anchor]) -> String {
    let newline = if original.iter().any(|(_, ending)| *ending == "\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let eof_marker = hunks.last().map(|h| h.eof_no_newline).unwrap_or(false);
    let file_ends_with_newline = original.last().map(|(_, e)| !e.is_empty()).unwrap_or(false);

    let mut out: Vec<(&str, &str)> = Vec::new();
    let mut last_is_added = false;
    let mut cursor = 0usize;

    for (hunk, anchor) in hunks.iter().zip(anchors) {
        while cursor < anchor.start && cursor < original.len() {
            out.push(original[cursor]);
            last_is_added = false;
            cursor += 1;
        }
        let mut mapped = std::collections::BTreeMap::new();
        for &(old_index, file_index) in &anchor.pairs {
            mapped.insert(old_index, file_index);
        }
        let mut old_index = 0usize;
        for line in &hunk.lines {
            match line.kind {
                HunkLineKind::Context => {
                    if let Some(&file_index) = mapped.get(&old_index) {
                        while cursor < file_index {
                            out.push(original[cursor]);
                            cursor += 1;
                        }
                        if cursor == file_index {
                            out.push(original[file_index]);
                            last_is_added = false;
                            cursor = file_index + 1;
                        }
                    }
                    // Unmapped: the file no longer carries this line. Keeping
                    // it absent is the point of fuzzy anchoring.
                    old_index += 1;
                }
                HunkLineKind::Remove => {
                    if let Some(&file_index) = mapped.get(&old_index)
                        && file_index >= cursor
                    {
                        while cursor < file_index {
                            out.push(original[cursor]);
                            cursor += 1;
                        }
                        cursor = file_index + 1;
                    }
                    old_index += 1;
                }
                HunkLineKind::Add => {
                    out.push((line.text.as_str(), newline));
                    last_is_added = true;
                }
            }
        }
    }
    while cursor < original.len() {
        out.push(original[cursor]);
        last_is_added = false;
        cursor += 1;
    }

    // The final line's ending. A kept file line keeps its own ending
    // (including none); an added final line takes one unless the patch
    // marked it or the file it replaced had no trailing newline.
    let reaches_eof = anchors
        .last()
        .map(|a| a.end >= original.len())
        .unwrap_or(false);
    let drop_final_newline =
        eof_marker || (last_is_added && reaches_eof && !file_ends_with_newline);

    let mut text = String::new();
    for (index, (content, ending)) in out.iter().enumerate() {
        text.push_str(content);
        if index + 1 == out.len() {
            if last_is_added {
                if !drop_final_newline {
                    text.push_str(newline);
                }
            } else {
                text.push_str(ending);
            }
        } else if ending.is_empty() {
            text.push_str(newline);
        } else {
            text.push_str(ending);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<(&str, &str)> {
        split(text)
    }

    #[test]
    fn split_keeps_each_line_ending() {
        assert_eq!(
            lines("a\r\nb\nc"),
            vec![("a", "\r\n"), ("b", "\n"), ("c", "")]
        );
    }

    #[test]
    fn split_of_an_empty_file_is_empty() {
        assert!(split("").is_empty());
    }

    #[test]
    fn split_of_a_single_newline_is_one_empty_line() {
        assert_eq!(split("\n"), vec![("", "\n")]);
    }
}
