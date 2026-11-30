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
//! Two details make the difference between "the file still means what it
//! did" and "the file compiles but says something else":
//!
//! - **Indentation is rebased onto the matched line.** The score ignores
//!   indentation so a block that moved into a deeper block still anchors;
//!   the added lines must then follow it there, or a Python statement
//!   lands outside the `if` its context lives in. The shift is taken from
//!   the first indented line the hunk matched, and applied only when the
//!   patch's own prefix is a prefix of the replacement line (a patch that
//!   indents differently from its context is left alone).
//! - **The tail keeps its shape.** A file that ends without a newline
//!   keeps ending without one through a middle edit; a patch that rewrites
//!   the final line either carries `\ No newline at end of file` (no
//!   newline) or the marker sat on the removed line (the patch is adding
//!   the newline back).

use std::borrow::Cow;
use std::collections::BTreeMap;

use super::anchor::Anchor;
use super::parse::{Hunk, HunkLineKind};
use super::score;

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
    let (new_no_newline, old_no_newline) = hunks
        .last()
        .map(|h| (h.new_no_newline, h.old_no_newline))
        .unwrap_or((false, false));
    // An empty file has nothing to preserve a shape *from*: a patch that
    // adds its first line means `line\n`, not a file with no newline.
    let file_ends_with_newline =
        original.is_empty() || original.last().map(|(_, e)| !e.is_empty()).unwrap_or(false);

    let mut out: Vec<(Cow<'_, str>, &str)> = Vec::new();
    let mut last_is_added = false;
    let mut cursor = 0usize;

    for (hunk, anchor) in hunks.iter().zip(anchors) {
        let shift = indent_shift(hunk, anchor, original);
        let mut quote: Option<&'static str> = None;
        while cursor < anchor.start && cursor < original.len() {
            out.push((Cow::Borrowed(original[cursor].0), original[cursor].1));
            last_is_added = false;
            cursor += 1;
        }
        let mut mapped = BTreeMap::new();
        for &(old_index, file_index) in &anchor.pairs {
            mapped.insert(old_index, file_index);
        }
        let mut old_index = 0usize;
        for line in &hunk.lines {
            match line.kind {
                HunkLineKind::Context => {
                    if let Some(&file_index) = mapped.get(&old_index) {
                        while cursor < file_index {
                            out.push((Cow::Borrowed(original[cursor].0), original[cursor].1));
                            cursor += 1;
                        }
                        if cursor == file_index {
                            out.push((
                                Cow::Borrowed(original[file_index].0),
                                original[file_index].1,
                            ));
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
                            out.push((Cow::Borrowed(original[cursor].0), original[cursor].1));
                            cursor += 1;
                        }
                        cursor = file_index + 1;
                    }
                    old_index += 1;
                }
                HunkLineKind::Add => {
                    let text = if quote.is_some() {
                        Cow::Borrowed(line.text.as_str())
                    } else {
                        rebase(&line.text, shift.as_ref())
                    };
                    quote = multiline_quote(quote, &line.text);
                    out.push((text, newline));
                    last_is_added = true;
                }
            }
        }
    }
    while cursor < original.len() {
        out.push((Cow::Borrowed(original[cursor].0), original[cursor].1));
        last_is_added = false;
        cursor += 1;
    }

    // The final line's ending. A kept file line keeps its own ending
    // (including none). An added final line takes one unless the patch's
    // new side is marked, or it replaced a tail that had none and the patch
    // did not say it was adding one.
    let reaches_eof = anchors
        .last()
        .map(|a| a.end >= original.len())
        .unwrap_or(false);
    let keep_old_shape = last_is_added && reaches_eof && !file_ends_with_newline && !old_no_newline;
    let drop_final_newline = new_no_newline || keep_old_shape;

    let mut text = String::new();
    for (index, (content, ending)) in out.iter().enumerate() {
        text.push_str(content);
        if index + 1 == out.len() {
            if !last_is_added {
                text.push_str(ending);
            } else if !drop_final_newline {
                text.push_str(newline);
            }
        } else if ending.is_empty() {
            text.push_str(newline);
        } else {
            text.push_str(ending);
        }
    }
    text
}

/// `(patch prefix, file prefix)` when the hunk's added lines have to move
/// to a different indentation level to stay inside their context.
///
/// Only *code* lines may decide the shift. A comment that someone moved
/// into an `if` says nothing about where the code block lives, and blank
/// lines say even less. If two code lines imply different shifts, the
/// answer is "no uniform shift", so nothing is rewritten.
fn indent_shift(
    hunk: &Hunk,
    anchor: &Anchor,
    original: &[FileLine<'_>],
) -> Option<(String, String)> {
    let old: Vec<&str> = hunk.old_lines().collect();
    let mut decided: Option<(String, String)> = None;
    for &(old_index, file_index) in &anchor.pairs {
        let patch_line = old[old_index];
        let tokens = score::tokenize(patch_line);
        if tokens.comment_only() || patch_line.trim().is_empty() {
            continue;
        }
        let patch_prefix = leading_whitespace(patch_line);
        if patch_prefix.is_empty() {
            // A top-level line: it neither moved nor proves anything.
            continue;
        }
        let file_prefix = leading_whitespace(original[file_index].0);
        if patch_prefix == file_prefix {
            // This code line is exactly where it was, so the block did not
            // move and there is nothing to rebase.
            return None;
        }
        let shift = (patch_prefix.to_string(), file_prefix.to_string());
        match &decided {
            Some(existing) if existing != &shift => return None,
            Some(_) => {}
            None => decided = Some(shift),
        }
    }
    decided
}

/// Track an open triple-quoted Python string while writing added lines: the
/// leading whitespace inside a literal is data, not code indentation, and
/// must not be rebased. Rough by design — it only has to be conservative
/// (skip rebasing) around multi-line strings.
fn multiline_quote(state: Option<&'static str>, line: &str) -> Option<&'static str> {
    const DELIMITERS: [&str; 2] = ["\"\"\"", "'''"];
    match state {
        Some(delimiter) => {
            if line.matches(delimiter).count() % 2 == 1 {
                None
            } else {
                Some(delimiter)
            }
        }
        None => {
            let mut first: Option<(usize, &'static str)> = None;
            for delimiter in DELIMITERS {
                if let Some(at) = line.find(delimiter)
                    && first.is_none_or(|(earliest, _)| at < earliest)
                {
                    first = Some((at, delimiter));
                }
            }
            let (_, delimiter) = first?;
            if line.matches(delimiter).count() % 2 == 1 {
                Some(delimiter)
            } else {
                None
            }
        }
    }
}

fn leading_whitespace(line: &str) -> &str {
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

fn rebase<'a>(line: &'a str, shift: Option<&(String, String)>) -> Cow<'a, str> {
    let Some((from, to)) = shift else {
        return Cow::Borrowed(line);
    };
    match line.strip_prefix(from.as_str()) {
        Some(rest) => Cow::Owned(format!("{to}{rest}")),
        None => Cow::Borrowed(line),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_each_line_ending() {
        assert_eq!(
            split("a\r\nb\nc"),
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

    #[test]
    fn leading_whitespace_reads_indentation() {
        assert_eq!(leading_whitespace("    x"), "    ");
        assert_eq!(leading_whitespace("\t\tx"), "\t\t");
        assert_eq!(leading_whitespace("x"), "");
        assert_eq!(leading_whitespace("   "), "   ");
    }

    #[test]
    fn rebase_rewrites_only_a_matching_prefix() {
        let shift = Some(("    ".to_string(), "        ".to_string()));
        assert_eq!(rebase("    save();", shift.as_ref()), "        save();");
        assert_eq!(rebase("save();", shift.as_ref()), "save();");
        assert_eq!(rebase("    save();", None), "    save();");
    }
}
