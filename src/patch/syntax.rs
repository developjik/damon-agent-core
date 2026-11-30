//! Tree-sitter shadow validation: parse the patched text before it is
//! written, so a syntactically broken result never reaches the disk.
//!
//! A bad patch used to be discovered by the build — or worse, by the
//! next model turn reading a poisoned file. Here the whole post-patch
//! file is parsed in memory and `ERROR`/`MISSING` nodes become
//! diagnostics the caller can hand straight back to the model.
//!
//! Grammars are compiled in but loaded **lazily**, on the first patch of
//! a given file type: a daemon that only ever patches Rust pays nothing
//! for the TypeScript grammar. A file type with no grammar — or, in a
//! future dynamic loader, a grammar that fails to load — is a warning
//! and an apply, never a block: refusing to patch the languages this
//! build happens not to ship a parser for would make the engine useless
//! exactly where it is needed (`#31`'s acceptance criteria).
//!
//! The check is whole-file on purpose. Parsing a few thousand lines is
//! milliseconds, and an incremental parse against a stale tree would
//! miss the errors that matter: the ones the edit introduced.

use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

/// A file type the engine can parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Language {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
}

impl Language {
    /// Resolve a file type from its extension.
    pub(crate) fn for_path(path: &Path) -> Option<Language> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        Some(match extension.as_str() {
            "rs" => Language::Rust,
            "py" | "pyi" => Language::Python,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "ts" | "mts" | "cts" => Language::TypeScript,
            "tsx" => Language::Tsx,
            _ => return None,
        })
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Language::Rust => "rust",
            Language::Python => "python",
            Language::JavaScript => "javascript",
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
        }
    }

    /// The grammar, loaded on first use. Today every grammar is compiled
    /// in, so this cannot fail; the seam exists because a load failure
    /// must be a warning and an apply, and a dynamically loaded grammar
    /// will fail here.
    fn grammar(self) -> Result<tree_sitter::Language, String> {
        static RUST: OnceLock<Result<tree_sitter::Language, String>> = OnceLock::new();
        static PYTHON: OnceLock<Result<tree_sitter::Language, String>> = OnceLock::new();
        static JAVASCRIPT: OnceLock<Result<tree_sitter::Language, String>> = OnceLock::new();
        static TYPESCRIPT: OnceLock<Result<tree_sitter::Language, String>> = OnceLock::new();
        static TSX: OnceLock<Result<tree_sitter::Language, String>> = OnceLock::new();

        let slot = match self {
            Language::Rust => &RUST,
            Language::Python => &PYTHON,
            Language::JavaScript => &JAVASCRIPT,
            Language::TypeScript => &TYPESCRIPT,
            Language::Tsx => &TSX,
        };
        slot.get_or_init(|| match self {
            Language::Rust => Ok(tree_sitter_rust::LANGUAGE.into()),
            Language::Python => Ok(tree_sitter_python::LANGUAGE.into()),
            Language::JavaScript => Ok(tree_sitter_javascript::LANGUAGE.into()),
            Language::TypeScript => Ok(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Language::Tsx => Ok(tree_sitter_typescript::LANGUAGE_TSX.into()),
        })
        .clone()
    }
}

/// One parse problem, positioned for a caller (a model, a human) to act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// 1-based line in the shadow file.
    pub line: usize,
    /// 1-based column.
    pub column: usize,
    /// What Tree-sitter expected (`MISSING`) or the node kind it failed on.
    pub kind: String,
    /// Set for `MISSING` nodes — the parse wanted a token that is absent.
    pub missing: bool,
    /// Nearby text, single-line and truncated.
    pub snippet: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.missing {
            write!(f, "{}:{}: missing `{}`", self.line, self.column, self.kind)
        } else {
            write!(
                f,
                "{}:{}: unexpected `{}`",
                self.line, self.column, self.snippet
            )
        }
    }
}

/// Why a shadow file was not validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Validation {
    /// Parsed; no `ERROR`/`MISSING` node.
    Clean,
    /// No grammar for this file type (or the grammar could not be loaded).
    Unavailable(String),
    /// The parse found syntax errors.
    Syntax(Vec<Diagnostic>),
}

/// Longest snippet kept per diagnostic.
const SNIPPET_CHARS: usize = 60;

/// Most diagnostics reported in one failure — the first few carry the
/// information; a cascade of hundreds only makes the message unreadable.
const MAX_DIAGNOSTICS: usize = 16;

pub(crate) fn validate(source: &str, language: Language) -> Validation {
    let grammar = match language.grammar() {
        Ok(grammar) => grammar,
        Err(error) => return Validation::Unavailable(error),
    };
    let mut parser = tree_sitter::Parser::new();
    if let Err(error) = parser.set_language(&grammar) {
        return Validation::Unavailable(format!("{} grammar rejected: {error}", language.name()));
    }
    let Some(tree) = parser.parse(source, None) else {
        return Validation::Unavailable("tree-sitter cancelled the parse".to_string());
    };
    let root = tree.root_node();
    if !root.has_error() {
        return Validation::Clean;
    }
    let mut diagnostics = Vec::new();
    collect(root, source, &mut diagnostics);
    if diagnostics.is_empty() {
        // `has_error` was true but no node carried the flag in the walk we
        // understand — still a broken parse; say so rather than pass it.
        diagnostics.push(Diagnostic {
            line: root.start_position().row + 1,
            column: root.start_position().column + 1,
            kind: root.kind().to_string(),
            missing: false,
            snippet: "<unlocated parse error>".to_string(),
        });
    }
    Validation::Syntax(diagnostics)
}

fn collect(node: tree_sitter::Node<'_>, source: &str, out: &mut Vec<Diagnostic>) {
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        if out.len() >= MAX_DIAGNOSTICS {
            return;
        }
        if node.is_error() || node.is_missing() {
            out.push(diagnostic(node, source));
            continue;
        }
        if node.has_error() {
            // Push in reverse so the walk visits children in source order.
            for index in (0..node.child_count()).rev() {
                if let Some(child) = node.child(index) {
                    stack.push(child);
                }
            }
        }
    }
}

fn diagnostic(node: tree_sitter::Node<'_>, source: &str) -> Diagnostic {
    let position = node.start_position();
    let snippet = match source.get(node.byte_range()) {
        Some(text) if !text.is_empty() => summarize(text),
        _ => source
            .lines()
            .nth(position.row)
            .map(summarize)
            .unwrap_or_default(),
    };
    Diagnostic {
        line: position.row + 1,
        column: position.column + 1,
        kind: node.kind().to_string(),
        missing: node.is_missing(),
        snippet,
    }
}

fn summarize(text: &str) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut snippet: String = collapsed.chars().take(SNIPPET_CHARS).collect();
    if collapsed.chars().count() > SNIPPET_CHARS {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_languages_from_extensions() {
        assert_eq!(
            Language::for_path(Path::new("a/b.rs")),
            Some(Language::Rust)
        );
        assert_eq!(
            Language::for_path(Path::new("x.py")),
            Some(Language::Python)
        );
        assert_eq!(
            Language::for_path(Path::new("x.mjs")),
            Some(Language::JavaScript)
        );
        assert_eq!(Language::for_path(Path::new("x.tsx")), Some(Language::Tsx));
        assert_eq!(
            Language::for_path(Path::new("x.TS")),
            Some(Language::TypeScript)
        );
        assert_eq!(Language::for_path(Path::new("notes.txt")), None);
        assert_eq!(Language::for_path(Path::new("Makefile")), None);
    }

    #[test]
    fn valid_rust_parses_clean() {
        assert_eq!(
            validate("fn main() { let x = 1; }\n", Language::Rust),
            Validation::Clean
        );
    }

    #[test]
    fn broken_rust_reports_positioned_diagnostics() {
        let Validation::Syntax(diagnostics) =
            validate("fn main() {\n    let x = ;\n}\n", Language::Rust)
        else {
            panic!("expected syntax diagnostics");
        };
        assert!(!diagnostics.is_empty());
        assert_eq!(diagnostics[0].line, 2);
        assert!(diagnostics[0].column > 1);
    }

    #[test]
    fn a_missing_token_is_reported_as_missing() {
        let Validation::Syntax(diagnostics) = validate("fn f( {}\n", Language::Rust) else {
            panic!("expected syntax diagnostics");
        };
        assert!(diagnostics.iter().any(|d| d.missing), "{diagnostics:?}");
    }

    #[test]
    fn valid_python_parses_clean() {
        assert_eq!(
            validate("def f():\n    return 1\n", Language::Python),
            Validation::Clean
        );
    }

    #[test]
    fn broken_python_is_rejected() {
        assert!(matches!(
            validate("def f(:\n    pass\n", Language::Python),
            Validation::Syntax(_)
        ));
    }

    #[test]
    fn valid_typescript_parses_clean() {
        assert_eq!(
            validate("const x: number = 1;\n", Language::TypeScript),
            Validation::Clean
        );
        assert_eq!(
            validate("const C = () => <div />;\n", Language::Tsx),
            Validation::Clean
        );
    }

    #[test]
    fn diagnostics_are_capped() {
        let source = "fn f() {\n".to_string() + &"    let = ;\n".repeat(400) + "}\n";
        let Validation::Syntax(diagnostics) = validate(&source, Language::Rust) else {
            panic!("expected syntax diagnostics");
        };
        assert!(diagnostics.len() <= MAX_DIAGNOSTICS);
    }

    #[test]
    fn diagnostic_display_names_the_position() {
        let d = Diagnostic {
            line: 3,
            column: 7,
            kind: ")".to_string(),
            missing: true,
            snippet: String::new(),
        };
        assert_eq!(d.to_string(), "3:7: missing `)`");
    }
}
