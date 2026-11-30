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
                    quote = track_quote(quote, &line.text);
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
                    quote = track_quote(quote, &line.text);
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

/// How far (in characters of one whitespace character) added lines have to
/// move to stay inside their context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Shift {
    pad: char,
    delta: isize,
    /// Deepest indentation, in the patch, that belongs to the moved block.
    /// Added lines shallower than this are outside it and stay put.
    min_indent: usize,
}

/// The indentation move for the hunk's added lines, or `None`.
///
/// Only *code* lines may decide the shift. A comment that someone moved
/// into an `if` says nothing about where the code block lives, and blank
/// lines say even less. If two code lines imply different shifts, the
/// answer is "no uniform shift", so nothing is rewritten.
fn indent_shift(hunk: &Hunk, anchor: &Anchor, original: &[FileLine<'_>]) -> Option<Shift> {
    let old: Vec<&str> = hunk.old_lines().collect();
    let mut decided: Option<(char, isize)> = None;
    let mut min_indent = usize::MAX;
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
        // Nested lines sit at different depths but move by the same number
        // of characters; compare the move, not the absolute prefixes. The
        // prefixes only have to grow or shrink by a run of one whitespace
        // character, so a tab-indented block that gained four spaces still
        // counts.
        let (short, long) = if file_prefix.starts_with(patch_prefix) {
            (patch_prefix, file_prefix)
        } else if patch_prefix.starts_with(file_prefix) {
            (file_prefix, patch_prefix)
        } else {
            return None;
        };
        let added = long.get(short.len()..)?;
        let pad = added.chars().next()?;
        if !matches!(pad, ' ' | '\t') || !added.chars().all(|c| c == pad) {
            return None;
        }
        let delta = file_prefix.len() as isize - patch_prefix.len() as isize;
        min_indent = min_indent.min(patch_prefix.len());
        match decided {
            Some(existing) if existing != (pad, delta) => return None,
            Some(_) => {}
            None => decided = Some((pad, delta)),
        }
    }
    decided.map(|(pad, delta)| Shift {
        pad,
        delta,
        min_indent,
    })
}

/// Track an open triple-quoted Python string across the lines the renderer
/// walks (kept context, removed, added): the leading whitespace inside a
/// literal is data, not code indentation, and must not be rebased. Rough by design — it only has to be conservative
/// (skip rebasing) around multi-line strings.
fn multiline_quote(state: Option<&'static str>, line: &str) -> Option<&'static str> {
    // Multi-line delimiters: Python's two triple quotes, and the backtick
    // that spans lines in JavaScript/TypeScript templates.
    const DELIMITERS: [&str; 3] = ["\"\"\"", "'''", "`"];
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

fn rebase<'a>(line: &'a str, shift: Option<&Shift>) -> Cow<'a, str> {
    let Some(shift) = shift else {
        return Cow::Borrowed(line);
    };
    let indent = leading_whitespace(line);
    if indent.len() < shift.min_indent {
        // Outside the block that moved: a statement the patch adds above or
        // below it stays where the patch put it.
        return Cow::Borrowed(line);
    }
    if shift.delta >= 0 {
        // Extend the line's own prefix, so mixed tab/space styles keep their
        // shape ("\t    " gains four spaces rather than becoming "    \t    ").
        let extra: String = std::iter::repeat_n(shift.pad, shift.delta as usize).collect();
        Cow::Owned(format!("{indent}{extra}{}", &line[indent.len()..]))
    } else {
        let trailing = indent.len() - indent.trim_end_matches(shift.pad).len();
        let strip = ((-shift.delta) as usize).min(trailing);
        let keep = indent.len() - strip;
        Cow::Owned(format!("{}{}", &line[..keep], &line[indent.len()..]))
    }
}

/// Update the multi-line-string state.
///
/// Inside a literal, `#` is data, so the delimiter is always looked for.
/// Outside one, a delimiter that only appears after the line's `#` is prose
/// in a comment, not a string.
fn track_quote(state: Option<&'static str>, line: &str) -> Option<&'static str> {
    match state {
        Some(_) => multiline_quote(state, line),
        None => {
            // The tokenizer knows where the comment starts without being
            // fooled by a `#` inside a string literal.
            let code = match score::tokenize(line).comment_at {
                Some(at) => &line[..at],
                None => line,
            };
            multiline_quote(None, code)
        }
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
    fn rebase_moves_by_the_delta_not_to_a_fixed_prefix() {
        let deeper = Some(Shift {
            pad: ' ',
            delta: 4,
            min_indent: 4,
        });
        assert_eq!(rebase("    save();", deeper.as_ref()), "        save();");
        // Nested lines move by the same delta, not to the same depth.
        assert_eq!(
            rebase("        body();", deeper.as_ref()),
            "            body();"
        );
        // A line added outside the moved block stays where the patch put it.
        assert_eq!(rebase("save();", deeper.as_ref()), "save();");
        // A mixed tab/space prefix keeps its shape and gains the pad.
        assert_eq!(
            rebase("\t    save();", deeper.as_ref()),
            "\t        save();"
        );
        assert_eq!(rebase("    save();", None), "    save();");

        let shallower = Some(Shift {
            pad: ' ',
            delta: -4,
            min_indent: 8,
        });
        assert_eq!(rebase("        save();", shallower.as_ref()), "    save();");
    }
}
