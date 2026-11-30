//! Line normalization and similarity for fuzzy anchoring.
//!
//! A hunk anchors on *content*, not on line arithmetic, so the
//! comparison has to survive the two drifts that break `git apply`:
//! whitespace/indentation churn and comment rewording. Both are
//! normalized away before the code tokens are compared:
//!
//! - indentation and runs of whitespace never become tokens, so re-indented
//!   or re-wrapped lines compare equal;
//! - a line's comment tail is not part of its code tokens, so a
//!   paraphrased or deleted comment costs nothing on a code line (this
//!   includes `#` comments — Python, shell, Ruby, TOML);
//! - two comment-only lines compare at [`COMMENT_DRIFT_SIM`] — high enough
//!   to keep their place in a hunk, low enough that code evidence still
//!   dominates the hunk score;
//! - a comment-only line never matches a code line, so a comment cannot
//!   stand in for the statement it describes.
//!
//! The cost of that tolerance: a *code* token change does move the score,
//! which is what keeps a patch from anchoring onto the wrong function.
//!
//! Token *order* still counts: the similarity blends a bag-of-tokens Dice
//! score with the same measure over adjacent token pairs, so
//! `end - start` and `start - end` are similar (same operands, same
//! operator) but not identical. Without the pair term a reordered line
//! scores 1.0, and a patch could land on the line that computes the
//! opposite value.
//!
//! Comment detection is deliberately lexical and language-agnostic
//! (`//`, `/* */`, and `#` at the start of the line or after whitespace),
//! which also catches C preprocessor lines as "comments". They are treated
//! as prose-like, which is acceptable: preprocessor lines never carry the
//! edit an agent is trying to place.

use std::hash::{Hash, Hasher};

/// Similarity two comment-only lines score against each other. High
/// enough that a hunk still anchors across comment rewording; below 1.0
/// so an exact code match still outranks it.
pub(crate) const COMMENT_DRIFT_SIM: f64 = 0.9;

/// A line reduced to comparable tokens.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LineTokens {
    /// Byte index where the line's comment starts, when it has one. String
    /// aware: a `#` or `//` inside a literal is data.
    pub(crate) comment_at: Option<usize>,
    /// Sorted token hashes of everything outside comments. Sorted so a
    /// multiset intersection is a linear merge, and hashed so a token
    /// comparison is an integer compare.
    code: Vec<u64>,
    /// Sorted hashes of each adjacent token pair, so the comparison sees
    /// token order and not just the bag of tokens.
    pairs: Vec<u64>,
    /// The line carries a comment (and therefore some prose).
    has_comment: bool,
    /// The line is empty or whitespace only.
    blank: bool,
}

impl LineTokens {
    /// Nothing but a comment on this line.
    pub(crate) fn comment_only(&self) -> bool {
        self.has_comment && self.code.is_empty() && !self.blank
    }
}

/// Between 0 and 1: how much of a line's similarity the pair term carries.
/// High enough that a reordered line cannot pass as identical, low enough
/// that one changed token in a long line still scores as a match.
const PAIR_WEIGHT: f64 = 0.4;

/// Reduce one line to its comparable tokens.
pub(crate) fn tokenize(line: &str) -> LineTokens {
    let mut code: Vec<u64> = Vec::new();
    let mut has_comment = false;
    let mut comment_at: Option<usize> = None;
    let mut i = 0usize;
    let bytes = line.as_bytes();

    while i < line.len() {
        let rest = &line[i..];
        let ch = rest.chars().next().expect("i is inside the line");
        match ch {
            c if c.is_whitespace() => i += c.len_utf8(),
            '/' if bytes.get(i + 1) == Some(&b'/') => {
                has_comment = true;
                comment_at = Some(i);
                break;
            }
            '/' if bytes.get(i + 1) == Some(&b'*') => {
                has_comment = true;
                comment_at = Some(i);
                match line[i + 2..].find("*/") {
                    Some(end) => i = i + 2 + end + 2,
                    None => break,
                }
            }
            // `#` starts a comment at the start of the line or after
            // whitespace, unless it is a Rust attribute (`#[…]`) or inner
            // attribute/ shebang (`#![…]`). `foo#bar` stays a token.
            '#' if !matches!(bytes.get(i + 1), Some(b'[') | Some(b'!'))
                && bytes[..i].last().is_none_or(|b| *b == b' ' || *b == b'\t') =>
            {
                has_comment = true;
                comment_at = Some(i);
                break;
            }
            quote @ ('"' | '\'' | '`') => {
                let end = skip_quoted(bytes, i, quote);
                code.push(hash(&rest[..end - i]));
                i = end;
            }
            c if c.is_alphanumeric() || c == '_' => {
                let start = i;
                while i < line.len() {
                    let c = line[i..].chars().next().expect("i is inside the line");
                    if c.is_alphanumeric() || c == '_' {
                        i += c.len_utf8();
                    } else {
                        break;
                    }
                }
                code.push(hash(&line[start..i]));
            }
            other => {
                code.push(hash(&rest[..other.len_utf8()]));
                i += other.len_utf8();
            }
        }
    }

    let mut pairs: Vec<u64> = code
        .windows(2)
        .map(|pair| pair_hash(pair[0], pair[1]))
        .collect();
    code.sort_unstable();
    pairs.sort_unstable();
    LineTokens {
        comment_at,
        code,
        pairs,
        has_comment,
        blank: line.trim().is_empty(),
    }
}

fn pair_hash(first: u64, second: u64) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    first.hash(&mut hasher);
    second.hash(&mut hasher);
    hasher.finish()
}

/// Do two lines carry the same code? Comments and whitespace are already
/// excluded from the token multiset, so this is the bar a *removal* has to
/// clear: the line the patch deletes must still be that line, even if its
/// comment was reworded or its indentation changed.
pub(crate) fn code_equal(a: &LineTokens, b: &LineTokens) -> bool {
    a.code == b.code
}

/// Token-level Dice coefficient between two lines, 0.0–1.0.
pub(crate) fn similarity(a: &LineTokens, b: &LineTokens) -> f64 {
    if a.blank || b.blank {
        return if a.blank && b.blank { 1.0 } else { 0.0 };
    }
    let a_comment = a.comment_only();
    let b_comment = b.comment_only();
    if a_comment || b_comment {
        return if a_comment && b_comment {
            COMMENT_DRIFT_SIM
        } else {
            0.0
        };
    }
    if a.code.is_empty() || b.code.is_empty() {
        // Two lines with no comparable token (e.g. pure punctuation that
        // tokenized away) are only as similar as their text.
        return if a.code.is_empty() && b.code.is_empty() {
            1.0
        } else {
            0.0
        };
    }
    let bag = dice(&a.code, &b.code);
    if a.pairs.is_empty() || b.pairs.is_empty() {
        return bag;
    }
    (1.0 - PAIR_WEIGHT) * bag + PAIR_WEIGHT * dice(&a.pairs, &b.pairs)
}

/// Multiset Dice coefficient over two sorted hash lists.
fn dice(a: &[u64], b: &[u64]) -> f64 {
    let (mut i, mut j, mut common) = (0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                common += 1;
                i += 1;
                j += 1;
            }
        }
    }
    (2.0 * common as f64) / ((a.len() + b.len()) as f64)
}

fn hash(token: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish()
}

/// End byte index of the quoted run starting at `start` (inclusive of
/// the closing quote when there is one, or the line end when the literal
/// is unterminated — a half-typed string still compares as one token).
fn skip_quoted(bytes: &[u8], start: usize, quote: char) -> usize {
    let mut i = start + quote.len_utf8();
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b if b == quote as u8 => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sim(a: &str, b: &str) -> f64 {
        similarity(&tokenize(a), &tokenize(b))
    }

    #[test]
    fn identical_lines_are_a_perfect_match() {
        assert_eq!(sim("let x = 1;", "let x = 1;"), 1.0);
    }

    #[test]
    fn indentation_and_whitespace_runs_do_not_count() {
        assert_eq!(sim("    let x = 1;", "  let   x=1;"), 1.0);
    }

    #[test]
    fn a_changed_identifier_lowers_the_score() {
        let s = sim("let total = items.len();", "let count = items.len();");
        assert!(s > 0.5 && s < 1.0, "{s}");
    }

    #[test]
    fn a_paraphrased_comment_stays_high() {
        let s = sim("// load the config", "// read the configuration file");
        assert!(s >= COMMENT_DRIFT_SIM, "{s}");
    }

    #[test]
    fn a_comment_tail_does_not_move_a_code_line() {
        assert_eq!(sim("let x = 1; // set the value", "let x = 1;"), 1.0);
    }

    #[test]
    fn a_comment_never_stands_in_for_code() {
        assert_eq!(sim("// let x = 1;", "let x = 1;"), 0.0);
    }

    #[test]
    fn blank_lines_match_only_blank_lines() {
        assert_eq!(sim("   ", ""), 1.0);
        assert_eq!(sim("", "let x = 1;"), 0.0);
    }

    #[test]
    fn rust_attributes_are_not_comments() {
        let tokens = tokenize("#[derive(Debug)]");
        assert!(!tokens.comment_only());
        assert!(sim("#[derive(Debug)]", "#[derive(Clone)]") < 1.0);
    }

    #[test]
    fn string_literals_are_one_token() {
        // A changed literal is one changed token, not a dozen.
        let s = sim(
            r#"println!("hello {}", name);"#,
            r#"println!("bye {}", name);"#,
        );
        assert!(s > 0.7 && s < 1.0, "{s}");
    }

    #[test]
    fn token_order_counts() {
        let s = sim("let elapsed = end - start;", "let elapsed = start - end;");
        assert!(s > 0.5 && s < 0.9, "{s}");
    }

    #[test]
    fn a_python_trailing_comment_is_not_code() {
        assert_eq!(
            sim(
                "return result  # read from disk",
                "return result  # use cache"
            ),
            1.0
        );
        // A decorator or a dict is not a comment.
        assert!(sim("x = {'a': 1}", "x = {'a': 2}") < 1.0);
    }

    #[test]
    fn a_hash_inside_a_string_is_not_a_comment() {
        let line = "value = \"\"\"a#b\"\"\" + tail";
        let tokens = tokenize(line);
        assert_eq!(tokens.comment_at, None);
        assert!(!tokens.comment_only());
    }

    #[test]
    fn korean_text_in_a_comment_is_ignored() {
        assert_eq!(sim("let x = 1; // 값 설정", "let x = 1;"), 1.0);
    }

    #[test]
    fn block_comments_are_comment_only() {
        assert!(tokenize("/* note */").comment_only());
        assert_eq!(sim("/* one */", "/* two */"), COMMENT_DRIFT_SIM);
    }
}
