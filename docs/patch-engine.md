# Fuzzy patch engine (`#31`)

**English** | [한국어](patch-engine.ko.md)

`src/patch/` applies an agent-emitted unified diff to one file, tolerating
the two drifts that make `git apply` useless in an agent loop — moved
code and trivia-only context changes — while never leaving a half-applied
or syntactically broken file behind.

The issue that asked for it: [#31](https://github.com/developjik/damon-agent-core/issues/31).

## The four stages

| stage | module | what it decides |
|---|---|---|
| parse | `src/patch/parse.rs` | one file's hunks (multi-file patches are refused) |
| anchor | `src/patch/anchor.rs` | where each hunk belongs in the file as it is now |
| render | `src/patch/render.rs` | the shadow file, byte-preserving outside the edit |
| validate | `src/patch/syntax.rs` | Tree-sitter parse of the shadow file, if a grammar is known |
| write | `src/patch/atomic.rs` | one temp file + `rename`, only after all of the above |

No stage touches the disk until every hunk has anchored and the shadow
file has parsed, so a failure at any point leaves the file
byte-identical to what it was.

## Anchoring

Three passes, strongest evidence first:

1. **Byte-exact block.** If the hunk's pre-patch lines appear
   byte-for-byte — at the declared line, or once within the search window
   — that is the anchor. Exact beats fuzzy, so a patch written against the
   right file version still lands on its numbered line even when a
   *similar* block sits nearer to where the numbers now point.
2. **Line-number anchoring.** A pure insertion has no context to score;
   its declared line is its anchor.
3. **Fuzzy similarity.** A token-level alignment of the hunk's pre-patch
   lines against a window around the declared line (default ±250 lines,
   `search_window: None` for the whole file).

The fuzzy score is the aligned average of per-line similarities, each
compared on *tokens* after normalization (`src/patch/score.rs`):
indentation and whitespace runs vanish, a line's comment tail (including
a Python `#` comment) is not part of its code tokens, and two comment-only
lines compare at 0.9. A changed *code* token does move the score — that is
what keeps a patch from anchoring onto the wrong function — and a comment
line never stands in for a code line. Token *order* also counts: the
similarity blends a bag-of-tokens Dice score with the same measure over
adjacent token pairs, so `end - start` and `start - end` are similar but
not identical.

A hunk's `-` lines are treated differently from its context: the context
may drift, but the line being **removed must still carry that code in the
file**. Comments and indentation may differ; the tokens may not. A
removal whose pair has different code, or no pair at all, fails as
`PatchError::RemovalMissing` instead of deleting the nearest line — that
silent corruption is the one outcome worse than a rejected patch (and it
makes re-applying an applied patch fail instead of removing its
replacement).

Two rules turn scores into a decision:

- **Distance penalty** — an equal-similarity tie resolves to the anchor
  nearest the declared line, so the outcome is reproducible instead of
  depending on scan order. It is a tie-break, not a score adjustment: a
  distance cost subtracted from the score could outrank a genuinely
  better target, so similarity always decides first.
- **Ambiguity margin** — the best anchor must beat the next
  non-overlapping one by `ambiguity_margin`. A near-tie fails as
  `PatchError::Ambiguous` rather than guessing: a misplaced edit costs far
  more than a rejected one. The comparison is `best - runner_up < margin`,
  so a gap exactly equal to the margin is still distinguishable and
  `margin: 0.0` switches the rule off.

## Rendering

The shadow file is built from three kinds of line:

- **kept** file lines, byte-for-byte with their own ending — including
  lines the patch never mentioned and lines that drifted inside a hunk's
  span (an extra comment, a re-formatted block). Nothing the patch did not
  address is rewritten;
- **removed** file lines, dropped through the anchor's alignment;
- **added** patch lines, written with the file's own line ending.

Consequences worth knowing:

- Context lines are written from the **file**, not from the patch. A
  paraphrased comment stays as the file has it; a comment line someone
  else deleted is not resurrected.
- A CRLF file stays CRLF even when the patch arrived LF-only.
- A file that ends without a newline keeps ending without one through a
  middle edit, and through a rewrite of its final line. The standard
  `\ No newline at end of file` marker is honored on both sides: on the
  result side it means "no newline", on the removed side it means the
  patch is *adding* the missing newline back.
- An added line follows its block when the block moved deeper: the
  indentation shift is taken from the matched *code* lines only (a comment
  that moved says nothing about the block), must be the same for every one
  of them, and is applied only when the patch's own prefix is a prefix of
  the replacement line. Lines inside an open triple-quoted string are left
  alone — that whitespace is data, not indentation.
- An empty file gets the newline a normal patch implies (`+hello` means
  `hello\n`), rather than inheriting a "no trailing newline" shape it
  never had.

## Shadow validation

The whole post-patch file is parsed with Tree-sitter before writing
(`rust`, `python`, `javascript`, `typescript`, `tsx` today). `ERROR` and
`MISSING` nodes become `Diagnostic`s — line, column, kind, snippet — and
the patch fails with `PatchError::Syntax`, so a caller can hand the
diagnostics straight back to the model that wrote the patch.

Grammars are compiled in but **loaded lazily**, on the first patch of a
given file type. A file type with no grammar — or, in a future dynamic
loader, a grammar that fails to load — is a warning and an apply, recorded
in `ApplyReport::syntax` as `SyntaxCheck::Skipped`: the engine must never
stop patching a language it happens to lack a parser for.

A grammar is a C library; adding one is a `Cargo.toml` line plus a match
arm in `syntax.rs::Language::for_path` / `grammar`.

## Writing

`atomic::replace` writes a sibling temp file, copies the target's
permission bits, `fsync`s it, and `rename`s it over the target (plus a
best-effort directory sync on Unix). A rename is atomic within a
filesystem, so a reader sees the old bytes or the new ones, never a
mixture. `apply_patch_file` canonicalizes first, so patching through a
symlink updates the target instead of replacing the link.

The temp path carries a random UUID and is opened with `create_new`
(`O_EXCL`): a predictable name in a directory another local user can write
to is an attack — plant a symlink there and the write lands wherever it
points, with the patching process's privileges.

If the rendered text equals the original (a no-op patch), nothing is
written at all.

## API

```rust
use damon_core::patch::{apply_patch_file, render_patch, ApplyOptions};

// Apply to a file — atomic write, shadow validated.
let report = apply_patch_file(Path::new("src/lib.rs"), patch_text, &ApplyOptions::default())?;

// Or render in memory only (no IO); the path is used just for the grammar.
let rendered = render_patch(Path::new("src/lib.rs"), &original, patch_text, &ApplyOptions::default())?;
```

`ApplyOptions`:

| field | default | meaning |
|---|---|---|
| `similarity_threshold` | `0.60` | lowest hunk-to-file similarity that may anchor |
| `ambiguity_margin` | `0.05` | minimum gap to the runner-up anchor |
| `search_window` | `Some(250)` | lines searched each side of the declared line; `None` = whole file |
| `validate_syntax` | `true` | parse the shadow file with Tree-sitter |

`ApplyReport` carries one `HunkReport` per hunk (line, exact, similarity),
the `syntax` outcome, and `warnings` (miscounted hunk header, a fuzzy
anchor that moved, a missing grammar).

## Error surface

All variants of `PatchError` mean the file on disk is unchanged.

| variant | when |
|---|---|
| `Parse` | not one file's unified diff (no hunk, broken header, garbage body line, second file — `diff --git` or a `---`/`+++` pair followed by `@@`) |
| `NotAnchored` | no candidate reached the threshold (reports best score, line, distance) |
| `RemovalMissing` | a `-` line's code is not in the file — the patch would delete content it never saw |
| `Ambiguous` | the best two anchors are within the margin |
| `OutOfOrder` | hunks are not in file order |
| `Syntax` | the shadow file did not parse (`diagnostics()` returns them) |
| `NotText` | the file is not UTF-8 |
| `Io` | read or write failed |

## Tests

- `src/patch/*` unit tests: tokenizer and similarity (comment paraphrase,
  comment tail, attribute vs comment, strings, Korean text), parser edge
  cases (CRLF, bare empty context line, EOF marker, multi-file), anchoring
  (exact, moved block, insertion, nearest-of-two, equidistant ambiguity,
  margin boundary, out-of-order), the final-line ending rules, atomic
  write (no temp left, permissions kept).
- `tests/patch_engine.rs` (end to end, real files): drifted line numbers,
  paraphrased comment, deleted comment line, rewritten code line refused,
  one-bad-hunk atomicity, syntax rejection, CRLF, missing trailing
  newline, marker, insertion, multi-hunk, out-of-order, ambiguity,
  `render_patch` writes nothing, double-apply refused, symlink,
  multi-file patch, non-UTF-8 file, Python checked too.

Run them with:

```bash
cargo test --lib patch
cargo test --test patch_engine
```

## Deliberately left out

- **No RPC method.** The engine is a library seam; the daemon's backends
  own file writes today, and one implementation of the rule beat a second
  copy on the wire. An RPC surface is a separate decision with its own
  protocol and client work.
- **No rollback.** There is nothing to roll back: every failure happens
  before the write, and the write is a rename.
- **No partial-hunk application.** A hunk is applied whole or not at all;
  fuzz is about *where*, not *what*.
- **No C/Go/Java grammars yet.** Unsupported types still patch, with a
  logged warning.
