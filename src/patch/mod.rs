//! Resilient patch application — the engine `#31` asks for.
//!
//! A coding agent edits by emitting a patch, and patches fail for
//! reasons that have nothing to do with the edit being wrong: the model
//! read a stale file so every line number drifted, or it retyped a
//! context comment and now the context does not match. `git apply` and
//! naive string replacement both call that a hard failure, the model
//! burns turns retrying, and when a patch *does* land but leaves broken
//! code on disk, everything downstream inherits it.
//!
//! This engine applies a patch in four stages, and no stage touches the
//! disk until all of them have passed:
//!
//! 1. **Parse** ([`parse`]) one file's unified diff into hunks.
//! 2. **Anchor every hunk** ([`anchor`]) against the file as it is now:
//!    byte-exact blocks first, then token-level similarity around the
//!    declared line, with a distance tie-break and an ambiguity margin
//!    that refuses near-ties instead of guessing.
//! 3. **Render** the result in a shadow buffer ([`render`]), writing
//!    context lines from the *file* so comment wording and indentation
//!    the patch never intended to change survive, and the file's line
//!    endings (CRLF, missing final newline) survive too.
//! 4. **Validate** the shadow file with Tree-sitter ([`syntax`]) when a
//!    grammar is known; syntax errors come back as diagnostics and
//!    nothing is written.
//!
//! Only then does [`atomic`] write: one temp file beside the target and
//! a rename over it. There is no rollback path because there is no
//! partial state to roll back — a failure at any stage leaves the file
//! byte-identical to what it was.
//!
//! ```no_run
//! use damon_core::patch::{apply_patch_file, ApplyOptions};
//! use std::path::Path;
//!
//! # fn demo() -> Result<(), damon_core::patch::PatchError> {
//! let report = apply_patch_file(
//!     Path::new("src/lib.rs"),
//!     "@@ -2,1 +2,1 @@\n-let a = 1;\n+let a = 2;\n",
//!     &ApplyOptions::default(),
//! )?;
//! # std::fs::remove_file("src/lib.rs").ok();
//! println!("{} hunk(s)", report.hunks.len());
//! # Ok(())
//! # }
//! ```
//!
//! The engine is deliberately a library seam, not an RPC method: the
//! daemon's backends own the file writes today, and giving a caller the
//! same function keeps one implementation of the rule instead of two.

mod anchor;
mod atomic;
mod parse;
mod render;
mod score;
mod syntax;

use std::path::{Path, PathBuf};

pub use parse::ParseError;
pub use syntax::Diagnostic;

/// Tuning for one patch.
#[derive(Debug, Clone)]
pub struct ApplyOptions {
    /// Lowest hunk-to-file similarity that may anchor. The default (0.60)
    /// still accepts a hunk whose context has one rewritten line in
    /// three, and rejects a hunk that mostly does not exist in the file.
    pub similarity_threshold: f64,
    /// How far the best anchor must beat the next *non-overlapping*
    /// anchor. Near-ties fail as ambiguous rather than guessing: a patch
    /// applied to the wrong place is far more expensive than one
    /// rejected.
    pub ambiguity_margin: f64,
    /// Lines of search on each side of the declared line. `None` scans
    /// the whole file.
    pub search_window: Option<usize>,
    /// Parse the shadow file with Tree-sitter before writing.
    pub validate_syntax: bool,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            similarity_threshold: 0.60,
            ambiguity_margin: 0.05,
            search_window: Some(250),
            validate_syntax: true,
        }
    }
}

/// What happened to the shadow file's Tree-sitter check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntaxCheck {
    /// Parsed cleanly with the named grammar.
    Clean(&'static str),
    /// No grammar for this file type, or the grammar failed to load; the
    /// patch was applied and the reason is recorded here and in the log.
    Skipped(String),
    /// `validate_syntax = false`.
    Disabled,
}

/// Where one hunk landed.
#[derive(Debug, Clone, PartialEq)]
pub struct HunkReport {
    /// 1-based hunk number within the patch.
    pub index: usize,
    /// 1-based file line the hunk anchored on.
    pub line: usize,
    /// The block matched byte-for-byte, or the hunk is a pure insertion
    /// at its declared line.
    pub exact: bool,
    /// Hunk-to-file similarity the anchor was chosen on (`1.0` for an
    /// exact match).
    pub similarity: f64,
}

/// The result of an applied (or rendered) patch.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyReport {
    pub hunks: Vec<HunkReport>,
    pub syntax: SyntaxCheck,
    /// Things the caller should know but that did not stop the patch:
    /// a miscounted hunk header, a fuzzy anchor that moved a long way, a
    /// missing grammar.
    pub warnings: Vec<String>,
}

/// A patched file rendered in memory, not yet written.
#[derive(Debug, Clone, PartialEq)]
pub struct Rendered {
    pub text: String,
    pub report: ApplyReport,
}

/// Why a patch was not applied. In every case the file on disk is
/// unchanged.
#[derive(Debug, thiserror::Error)]
pub enum PatchError {
    /// The patch text is not one file's unified diff.
    #[error("{0}")]
    Parse(#[from] ParseError),
    /// No candidate anchor reached the similarity threshold.
    #[error(
        "hunk {hunk}/{total}: no anchor reached similarity {threshold:.2} (best {best:.2} at line {line}, {distance} line(s) from the declared line {nominal})"
    )]
    NotAnchored {
        hunk: usize,
        total: usize,
        best: f64,
        line: usize,
        distance: usize,
        nominal: usize,
        threshold: f64,
    },
    /// Two non-overlapping anchors scored within the margin.
    #[error(
        "hunk {hunk}/{total}: ambiguous — {best:.2} at line {best_line} vs {runner_up:.2} at line {runner_line} (margin {margin:.2}); narrow it with more context instead of guessing"
    )]
    Ambiguous {
        hunk: usize,
        total: usize,
        best: f64,
        best_line: usize,
        runner_up: f64,
        runner_line: usize,
        margin: f64,
    },
    /// A hunk deletes a line that is not in the file. The context may
    /// drift; the line being removed may not — deleting the nearest line
    /// instead is exactly the silent corruption this engine exists to
    /// prevent.
    #[error(
        "hunk {hunk}/{total}: the line to remove differs from the file (closest {similarity:.2} at line {line}): `{expected}` — only comments and whitespace may differ on a deleted line"
    )]
    RemovalMissing {
        hunk: usize,
        total: usize,
        expected: String,
        similarity: f64,
        line: usize,
    },
    /// A hunk's declared position is earlier than the hunk before it.
    #[error(
        "hunk {hunk}/{total} targets line {line}, before hunk {previous_hunk} at line {previous}; hunks must be in file order"
    )]
    OutOfOrder {
        hunk: usize,
        total: usize,
        line: usize,
        previous_hunk: usize,
        previous: usize,
    },
    /// The file is not UTF-8 text.
    #[error("{path}: not UTF-8 text — this engine patches text files only")]
    NotText { path: PathBuf },
    /// The shadow file did not parse; the diagnostics are the model's next input.
    #[error(
        "shadow file failed {language} parse: {first} ({count} diagnostic(s)); nothing was written"
    )]
    Syntax {
        language: &'static str,
        count: usize,
        first: String,
        diagnostics: Vec<Diagnostic>,
    },
    /// Reading or writing the file failed.
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl PatchError {
    /// Parse diagnostics, when this failure carried any — the text a
    /// caller can feed straight back to the model that wrote the patch.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        match self {
            PatchError::Syntax { diagnostics, .. } => diagnostics,
            _ => &[],
        }
    }
}

/// Apply `patch` to the file at `path`, or leave it untouched.
///
/// One file per call: a patch spanning several files is a parse error,
/// because a caller that only reads "ok" would otherwise never learn that
/// half its intent was dropped.
pub fn apply_patch_file(
    path: &Path,
    patch: &str,
    opts: &ApplyOptions,
) -> Result<ApplyReport, PatchError> {
    // Write through symlinks instead of replacing them with a regular file.
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let bytes = std::fs::read(&target).map_err(|source| PatchError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let original = String::from_utf8(bytes).map_err(|_| PatchError::NotText {
        path: path.to_path_buf(),
    })?;
    let rendered = render_patch(&target, &original, patch, opts)?;
    if rendered.text != original {
        atomic::replace(&target, rendered.text.as_bytes()).map_err(|source| PatchError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    Ok(rendered.report)
}

/// Render the patched text in memory: anchor, apply, validate — no IO.
///
/// `path` is used only to resolve the Tree-sitter grammar for the file
/// type; nothing is read from or written to it.
pub fn render_patch(
    path: &Path,
    original: &str,
    patch: &str,
    opts: &ApplyOptions,
) -> Result<Rendered, PatchError> {
    let hunks = parse::parse(patch)?;
    let lines = render::split(original);
    let contents: Vec<&str> = lines.iter().map(|(content, _)| *content).collect();
    let anchors = anchor::anchor_all(&contents, &hunks, opts)?;
    let text = render::render(&lines, &hunks, &anchors);

    let total = hunks.len();
    let mut warnings = Vec::new();
    let mut reports = Vec::with_capacity(total);
    for (index, (hunk, anchor)) in hunks.iter().zip(&anchors).enumerate() {
        if hunk.old_count() != hunk.declared_old || hunk.new_count() != hunk.declared_new {
            warnings.push(format!(
                "hunk {}/{}: header declares {} old / {} new line(s) but the body carries {} / {}; anchored on the body",
                index + 1,
                total,
                hunk.declared_old,
                hunk.declared_new,
                hunk.old_count(),
                hunk.new_count()
            ));
        }
        let insertion = hunk.old_count() == 0;
        let declared = if insertion {
            hunk.old_start
        } else {
            hunk.old_start.saturating_sub(1)
        };
        if anchor.exact && anchor.start != declared {
            warnings.push(format!(
                "hunk {}/{}: exact context matched at line {}, not the declared line {}",
                index + 1,
                total,
                anchor.start + 1,
                declared + 1
            ));
        } else if !anchor.exact {
            warnings.push(format!(
                "hunk {}/{}: anchored by similarity {:.2} at line {}, {} line(s) from the declared line",
                index + 1,
                total,
                anchor.similarity,
                anchor.start + 1,
                anchor.start.abs_diff(declared)
            ));
        }
        reports.push(HunkReport {
            index: index + 1,
            line: anchor.start + 1,
            exact: anchor.exact,
            similarity: anchor.similarity,
        });
    }

    let syntax = check_syntax(path, &text, opts, &mut warnings)?;

    Ok(Rendered {
        text,
        report: ApplyReport {
            hunks: reports,
            syntax,
            warnings,
        },
    })
}

fn check_syntax(
    path: &Path,
    text: &str,
    opts: &ApplyOptions,
    warnings: &mut Vec<String>,
) -> Result<SyntaxCheck, PatchError> {
    if !opts.validate_syntax {
        return Ok(SyntaxCheck::Disabled);
    }
    let Some(language) = syntax::Language::for_path(path) else {
        let reason = format!(
            "no tree-sitter grammar for `{}` — patched without a syntax check",
            path.display()
        );
        tracing::warn!(path = %path.display(), "patch: {reason}");
        warnings.push(reason.clone());
        return Ok(SyntaxCheck::Skipped(reason));
    };
    match syntax::validate(text, language) {
        syntax::Validation::Clean => Ok(SyntaxCheck::Clean(language.name())),
        syntax::Validation::Unavailable(reason) => {
            tracing::warn!(path = %path.display(), language = language.name(), "patch: {reason}");
            let reason = format!(
                "{} grammar unavailable ({reason}) — patched without a syntax check",
                language.name()
            );
            warnings.push(reason.clone());
            Ok(SyntaxCheck::Skipped(reason))
        }
        syntax::Validation::Syntax(diagnostics) => {
            let count = diagnostics.len();
            let first = diagnostics
                .first()
                .map(|d| d.to_string())
                .unwrap_or_else(|| "unlocated parse error".to_string());
            Err(PatchError::Syntax {
                language: language.name(),
                count,
                first,
                diagnostics,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(original: &str, patch: &str) -> Result<Rendered, PatchError> {
        render_patch(
            Path::new("src/demo.rs"),
            original,
            patch,
            &ApplyOptions::default(),
        )
    }

    #[test]
    fn default_options_are_the_documented_ones() {
        let opts = ApplyOptions::default();
        assert_eq!(opts.similarity_threshold, 0.60);
        assert_eq!(opts.ambiguity_margin, 0.05);
        assert_eq!(opts.search_window, Some(250));
        assert!(opts.validate_syntax);
    }

    #[test]
    fn a_direct_patch_renders_and_reports() {
        let out = render(
            "fn main() {\n    let a = 1;\n}\n",
            "@@ -2,1 +2,1 @@\n-    let a = 1;\n+    let a = 2;\n",
        )
        .unwrap();
        assert_eq!(out.text, "fn main() {\n    let a = 2;\n}\n");
        assert_eq!(out.report.hunks.len(), 1);
        assert!(out.report.hunks[0].exact);
        assert_eq!(out.report.syntax, SyntaxCheck::Clean("rust"));
        assert!(out.report.warnings.is_empty(), "{:?}", out.report.warnings);
    }

    #[test]
    fn a_miscounted_header_warns_but_applies() {
        // A `.txt` path: the body is not Rust, so no grammar gets in the way
        // of what this test is about.
        let out = render_patch(
            Path::new("notes.txt"),
            "a\nb\nc\n",
            "@@ -2,9 +2,9 @@\n-b\n+B\n",
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(out.text, "a\nB\nc\n");
        assert!(
            out.report.warnings.iter().any(|w| w.contains("declares")),
            "{:?}",
            out.report.warnings
        );
    }

    #[test]
    fn a_fuzzy_anchor_is_reported_and_warned() {
        // Declared at line 9, actually at line 3; the deleted line is really
        // there, only a comment above it is new.
        let original = "fn main() {\n    // added later\n    let a = 1;\n}\n";
        let patch = "@@ -9,2 +9,2 @@\n fn main() {\n-    let a = 1;\n+    let a = 3;\n";
        let out = render(original, patch).unwrap();
        assert!(!out.report.hunks[0].exact);
        assert!(
            out.report.warnings.iter().any(|w| w.contains("similarity")),
            "{:?}",
            out.report.warnings
        );
        assert!(out.text.contains("let a = 3;"));
    }

    #[test]
    fn syntax_errors_are_returned_as_diagnostics() {
        let err = render(
            "fn main() {\n    let a = 1;\n}\n",
            "@@ -2,1 +2,1 @@\n-    let a = 1;\n+    let = ;\n",
        )
        .unwrap_err();
        assert!(matches!(err, PatchError::Syntax { .. }), "{err}");
        assert!(!err.diagnostics().is_empty());
    }

    #[test]
    fn validation_can_be_turned_off() {
        let opts = ApplyOptions {
            validate_syntax: false,
            ..ApplyOptions::default()
        };
        let out = render_patch(
            Path::new("src/demo.rs"),
            "fn main() {\n    let a = 1;\n}\n",
            "@@ -2,1 +2,1 @@\n-    let a = 1;\n+    let = ;\n",
            &opts,
        )
        .unwrap();
        assert_eq!(out.report.syntax, SyntaxCheck::Disabled);
    }

    #[test]
    fn an_unknown_file_type_applies_with_a_warning() {
        let out = render_patch(
            Path::new("notes.txt"),
            "one\ntwo\nthree\n",
            "@@ -2,1 +2,1 @@\n-two\n+TWO\n",
            &ApplyOptions::default(),
        )
        .unwrap();
        assert_eq!(out.text, "one\nTWO\nthree\n");
        assert!(matches!(out.report.syntax, SyntaxCheck::Skipped(_)));
        assert!(!out.report.warnings.is_empty());
    }
}
