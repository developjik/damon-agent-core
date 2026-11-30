//! Hunk anchoring: deciding where in the *current* file each hunk
//! actually belongs.
//!
//! Three passes, strongest evidence first:
//!
//! 1. **Exact block match** — the hunk's pre-patch lines appear
//!    byte-for-byte, at the declared line or, failing that, once under
//!    the same search bounds. A byte-identical block outranks any
//!    similarity score, so a patch written against the right file
//!    version still lands on its numbered line even when a *similar*
//!    block sits nearer to where the numbers now point.
//! 2. **Line-number anchoring** — a pure insertion has no context to
//!    score, so its declared line *is* its anchor.
//! 3. **Fuzzy similarity** — a token-level alignment of the hunk's
//!    pre-patch lines against a window around the declared line.
//!
//! Fuzzy ranking puts a small **distance penalty** on equal scores: the
//! anchor nearest the declared line wins a tie, which makes the outcome
//! reproducible instead of dependent on scan order. It is a tie-break,
//! not a score adjustment — a distance cost subtracted from the score
//! could outrank a genuinely better target, so similarity always decides
//! first. And a single
//! threshold is not enough to prevent a wrong-but-plausible anchor, so
//! the best anchor must also beat the runner-up by `ambiguity_margin`.
//! When two anchors are too close to call, the patch fails as
//! [`PatchError::Ambiguous`] instead of guessing: a misplaced edit costs
//! far more than a rejected one.
//!
//! Anchors are computed for *every* hunk before anything is rendered, and
//! each one is constrained to start after the previous hunk ended. The
//! engine therefore never discovers a failure halfway through a file.

use std::collections::BTreeMap;

use super::ApplyOptions;
use super::PatchError;
use super::parse::Hunk;
use super::score::{self, LineTokens};

/// Cost of one skipped line in the alignment. Small enough that a
/// handful of inserted lines does not sink an otherwise perfect hunk;
/// large enough that skipping the whole hunk body does not score.
const GAP_PENALTY: f64 = 0.30;

/// Reward for a line that is too different to count as a match. Negative
/// so an alignment prefers skipping a changed line to pairing with it.
const MISMATCH_PENALTY: f64 = -0.50;

/// At or above this line similarity, an aligned pair counts as evidence.
const MATCH_FLOOR: f64 = 0.50;

/// Float slack for "these two scores are the same".
const TIE_EPSILON: f64 = 1e-9;

/// Where one hunk landed.
#[derive(Debug, Clone)]
pub(crate) struct Anchor {
    /// 0-based first pre-patch line the hunk covers.
    pub start: usize,
    /// 0-based one past the last pre-patch line the hunk covers.
    pub end: usize,
    /// `(hunk old index, file line index)` pairs the alignment found, in
    /// order. Context lines are written back from the file through these;
    /// removals are dropped through these.
    pub pairs: Vec<(usize, usize)>,
    /// The block matched byte-for-byte (or the hunk is a pure insertion
    /// at its declared line).
    pub exact: bool,
    /// Hunk-to-file similarity the anchor was chosen on.
    pub similarity: f64,
}

/// Anchor every hunk, in file order, or fail the whole patch.
pub(crate) fn anchor_all(
    original: &[&str],
    hunks: &[Hunk],
    opts: &ApplyOptions,
) -> Result<Vec<Anchor>, PatchError> {
    let tokens: Vec<LineTokens> = original.iter().map(|l| score::tokenize(l)).collect();
    let total = hunks.len();
    let mut anchors: Vec<Anchor> = Vec::with_capacity(total);
    // Every hunk must land after the previous one ended: a patch's hunks
    // in file order are a promise about the result, and honoring it is
    // what keeps two hunks from editing the same lines twice.
    let mut floor = 0usize;
    let mut previous_start = 0usize;

    for (index, hunk) in hunks.iter().enumerate() {
        let old: Vec<&str> = hunk.old_lines().collect();
        let nominal = if old.is_empty() {
            hunk.old_start.min(original.len())
        } else {
            hunk.old_start.saturating_sub(1)
        };
        if index > 0 && nominal < previous_start {
            return Err(PatchError::OutOfOrder {
                hunk: index + 1,
                total,
                line: nominal + 1,
                previous_hunk: index,
                previous: previous_start + 1,
            });
        }
        previous_start = nominal;
        let anchor = anchor_one(
            index, total, hunk, &old, original, &tokens, nominal, floor, opts,
        )?;
        floor = anchor.end.max(floor);
        anchors.push(anchor);
    }
    Ok(anchors)
}

#[allow(clippy::too_many_arguments)]
fn anchor_one(
    index: usize,
    total: usize,
    hunk: &Hunk,
    old: &[&str],
    original: &[&str],
    tokens: &[LineTokens],
    nominal: usize,
    floor: usize,
    opts: &ApplyOptions,
) -> Result<Anchor, PatchError> {
    // A pure insertion has nothing to recognize: its declared line is the
    // anchor, clamped into the file.
    if old.is_empty() {
        let at = nominal.min(original.len()).max(floor);
        return Ok(Anchor {
            start: at,
            end: at,
            pairs: Vec::new(),
            exact: true,
            similarity: 1.0,
        });
    }

    let Some((lo, hi)) = search_bounds(
        nominal,
        old.len(),
        original.len(),
        floor,
        opts.search_window,
    ) else {
        // No legal start: every line the declared position allows has
        // already been consumed by an earlier hunk, or the file is shorter
        // than the block. Never search backward into a previous hunk.
        return Err(PatchError::NotAnchored {
            hunk: index + 1,
            total,
            best: 0.0,
            line: nominal.min(original.len()) + 1,
            distance: 0,
            nominal: nominal + 1,
            threshold: opts.similarity_threshold,
        });
    };

    // Pass 1: byte-exact block.
    let mut exact_matches: Vec<usize> = Vec::new();
    for start in lo..=hi {
        if start + old.len() <= original.len()
            && original[start..start + old.len()]
                .iter()
                .zip(old)
                .all(|(a, b)| a == b)
        {
            exact_matches.push(start);
        }
    }
    if !exact_matches.is_empty() {
        let chosen = choose_exact(&exact_matches, nominal, index, total, opts)?;
        let anchor = Anchor {
            start: chosen,
            end: chosen + old.len(),
            pairs: (0..old.len()).map(|i| (i, chosen + i)).collect(),
            exact: true,
            similarity: 1.0,
        };
        verify_removals(index, total, hunk, old, original, &anchor)?;
        return Ok(anchor);
    }

    // Pass 2: fuzzy alignment over a window around the declared line.
    let old_tokens: Vec<LineTokens> = old.iter().map(|l| score::tokenize(l)).collect();
    let slack = (old.len() / 4).clamp(4, 32);
    let mut by_start: BTreeMap<usize, Candidate> = BTreeMap::new();
    for start in lo..=hi {
        let end = (start + old.len() + slack).min(original.len());
        if end <= start {
            continue;
        }
        let Some((similarity, mut pairs)) = align(&old_tokens, &tokens[start..end]) else {
            continue;
        };
        if pairs.is_empty() {
            continue;
        }
        // `align` reports window-relative indices; the rest of the engine
        // speaks file lines.
        for pair in &mut pairs {
            pair.1 += start;
        }
        let first = pairs.first().map(|p| p.1).unwrap_or(start);
        let last = pairs.last().map(|p| p.1 + 1).unwrap_or(start);
        let candidate = Candidate {
            start: first,
            end: last,
            similarity,
            pairs,
        };
        match by_start.get(&first) {
            Some(existing) if existing.similarity >= similarity => {}
            _ => {
                by_start.insert(first, candidate);
            }
        }
    }
    let mut candidates: Vec<Candidate> = by_start.into_values().collect();
    rank(&mut candidates, nominal);

    let Some(best) = candidates.first() else {
        return Err(PatchError::NotAnchored {
            hunk: index + 1,
            total,
            best: 0.0,
            line: nominal.min(original.len()) + 1,
            distance: 0,
            nominal: nominal + 1,
            threshold: opts.similarity_threshold,
        });
    };
    if best.similarity < opts.similarity_threshold {
        return Err(PatchError::NotAnchored {
            hunk: index + 1,
            total,
            best: best.similarity,
            line: best.start + 1,
            distance: best.start.abs_diff(nominal),
            nominal: nominal + 1,
            threshold: opts.similarity_threshold,
        });
    }

    // The runner-up only counts if it is a *different* edit: two alignments
    // that overlap describe the same lines and are not a choice.
    if let Some(runner) = candidates
        .iter()
        .skip(1)
        .find(|c| c.end <= best.start || c.start >= best.end)
    {
        let gap = (best.similarity - runner.similarity).abs();
        let same_score = gap <= TIE_EPSILON;
        let distance_decides =
            same_score && best.start.abs_diff(nominal) < runner.start.abs_diff(nominal);
        if !distance_decides && within_margin(gap, opts.ambiguity_margin) {
            return Err(PatchError::Ambiguous {
                hunk: index + 1,
                total,
                best: best.similarity,
                best_line: best.start + 1,
                runner_up: runner.similarity,
                runner_line: runner.start + 1,
                margin: opts.ambiguity_margin,
            });
        }
    }

    let anchor = Anchor {
        start: best.start,
        end: best.end,
        pairs: best.pairs.clone(),
        exact: false,
        similarity: best.similarity,
    };
    verify_removals(index, total, hunk, old, original, &anchor)?;
    Ok(anchor)
}

/// A hunk's `-` lines are content the patch is *deleting*. The renderer
/// drops them through the alignment, so a removal that only weakly
/// resembles its pair would delete a line the patch never saw — the worst
/// outcome this engine can produce. Context may drift; removal content may
/// not. A removal with no pair, or a pair below [`MATCH_FLOOR`], fails the
/// hunk (and the patch), which also makes a second application of an
/// already-applied patch fail instead of deleting its replacement.
fn verify_removals(
    index: usize,
    total: usize,
    hunk: &Hunk,
    old: &[&str],
    original: &[&str],
    anchor: &Anchor,
) -> Result<(), PatchError> {
    let by_old: BTreeMap<usize, usize> = anchor.pairs.iter().copied().collect();
    let old_tokens: Vec<LineTokens> = old.iter().map(|l| score::tokenize(l)).collect();
    let mut old_index = 0usize;
    for line in &hunk.lines {
        if line.kind == super::parse::HunkLineKind::Add {
            continue;
        }
        if line.kind == super::parse::HunkLineKind::Remove {
            let (line_number, similarity) = match by_old.get(&old_index) {
                Some(&file_index) => (
                    file_index + 1,
                    score::similarity(
                        &old_tokens[old_index],
                        &score::tokenize(original[file_index]),
                    ),
                ),
                None => (anchor.start + 1, 0.0),
            };
            if similarity < MATCH_FLOOR {
                return Err(PatchError::RemovalMissing {
                    hunk: index + 1,
                    total,
                    expected: line.text.trim().to_string(),
                    similarity,
                    line: line_number,
                });
            }
        }
        old_index += 1;
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct Candidate {
    start: usize,
    end: usize,
    similarity: f64,
    pairs: Vec<(usize, usize)>,
}

/// Order candidates best-first: similarity, then the distance tie-break
/// (nearer the declared line wins an equal-similarity tie), then file
/// order so the result never depends on map iteration order.
///
/// The distance term is a tie-break, not a score adjustment: subtracting
/// it from the score would let a 0.04-worse candidate 100 lines away
/// outrank the true target, and the ambiguity check would then see its
/// own inverted ranking as a near-tie.
fn rank(candidates: &mut [Candidate], nominal: usize) {
    candidates.sort_by(|a, b| {
        b.similarity
            .total_cmp(&a.similarity)
            .then(a.start.abs_diff(nominal).cmp(&b.start.abs_diff(nominal)))
            .then(a.start.cmp(&b.start))
    });
}

/// The margin rule: a runner-up within `margin` of the best anchor makes
/// the patch ambiguous. Exactly the configured gap is still distinguishable;
/// a configured `0.0` switches the rule off, which is how a caller opts
/// into "take the best score even when it is a coin flip" — for fuzzy
/// anchors only, since two byte-exact blocks at the same distance are still
/// two edits and are still refused. Kept as its own function so the
/// boundary can be pinned by a unit test instead of only showing up as a
/// hand-built file that happens to score a certain way.
fn within_margin(gap: f64, margin: f64) -> bool {
    gap < margin
}

/// The inclusive range of candidate start lines to test. `None` when the
/// window, the file and the previous hunk's end do not intersect: there is
/// no legal start, and searching backward into the previous hunk would let
/// two hunks edit the same lines.
fn search_bounds(
    nominal: usize,
    len: usize,
    file_len: usize,
    floor: usize,
    window: Option<usize>,
) -> Option<(usize, usize)> {
    if file_len < len {
        // The block cannot fit: its removal lines are content that must be
        // *in* the file, so a file shorter than the hunk has no anchor.
        return None;
    }
    let last_start = file_len - len;
    let hi = match window {
        Some(w) => nominal.saturating_add(w).min(last_start),
        None => last_start,
    };
    let lo = match window {
        Some(w) => nominal.saturating_sub(w),
        None => 0,
    }
    .max(floor);
    (lo <= hi).then_some((lo, hi))
}

/// Pick between several byte-exact matches: the declared line if it is
/// one of them, else the single nearest, else refuse.
fn choose_exact(
    matches: &[usize],
    nominal: usize,
    index: usize,
    total: usize,
    opts: &ApplyOptions,
) -> Result<usize, PatchError> {
    if matches.contains(&nominal) {
        return Ok(nominal);
    }
    let nearest = matches
        .iter()
        .map(|m| m.abs_diff(nominal))
        .min()
        .unwrap_or(0);
    let mut tied = matches.iter().filter(|m| m.abs_diff(nominal) == nearest);
    let first = *tied.next().expect("matches is not empty");
    if let Some(second) = tied.next() {
        return Err(PatchError::Ambiguous {
            hunk: index + 1,
            total,
            best: 1.0,
            best_line: first + 1,
            runner_up: 1.0,
            runner_line: second + 1,
            margin: opts.ambiguity_margin,
        });
    }
    Ok(first)
}

/// Align the *whole* hunk against a window: every pre-patch line is
/// paired or skipped (at [`GAP_PENALTY`]), and leading window lines count
/// as skips, so a window that opens before the block is not free.
///
/// Aligning the whole hunk rather than the best local fragment is what
/// makes alternates visible: a window near one candidate block scores
/// that block best, so a second, similar block elsewhere turns into a
/// separate candidate instead of being reported as the same answer. That
/// distinction is what the ambiguity margin is checking.
///
/// Returns the similarity and the matched `(old line index, window line
/// index)` pairs; the caller offsets the window indices into file lines.
fn align(old: &[LineTokens], window: &[LineTokens]) -> Option<(f64, Vec<(usize, usize)>)> {
    let n = old.len();
    let m = window.len();
    if n == 0 || m == 0 {
        return None;
    }
    let width = m + 1;
    let mut table = vec![0f64; (n + 1) * width];
    // 0 = nothing, 1 = pair, 2 = skip an old line, 3 = skip a file line.
    let mut from = vec![0u8; (n + 1) * width];

    for (j, cell) in table.iter_mut().enumerate().take(m + 1) {
        *cell = -(j as f64) * GAP_PENALTY;
    }
    for i in 1..=n {
        table[i * width] = -(i as f64) * GAP_PENALTY;
        for j in 1..=m {
            let sim = score::similarity(&old[i - 1], &window[j - 1]);
            let pair = table[(i - 1) * width + (j - 1)]
                + if sim >= MATCH_FLOOR {
                    sim
                } else {
                    MISMATCH_PENALTY
                };
            let skip_old = table[(i - 1) * width + j] - GAP_PENALTY;
            let skip_file = table[i * width + (j - 1)] - GAP_PENALTY;
            let (value, dir) = if pair >= skip_old && pair >= skip_file {
                (pair, 1u8)
            } else if skip_old >= skip_file {
                (skip_old, 2u8)
            } else {
                (skip_file, 3u8)
            };
            table[i * width + j] = value;
            from[i * width + j] = dir;
        }
    }

    // The hunk may end anywhere in the window: trailing window lines are
    // not part of it.
    let mut best = f64::NEG_INFINITY;
    let mut end_column = 0usize;
    for j in 0..=m {
        let value = table[n * width + j];
        if value > best {
            best = value;
            end_column = j;
        }
    }

    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let (mut i, mut j) = (n, end_column);
    while i > 0 || j > 0 {
        let dir = if i == 0 {
            3
        } else if j == 0 {
            2
        } else {
            from[i * width + j]
        };
        match dir {
            1 => {
                pairs.push((i - 1, j - 1));
                i -= 1;
                j -= 1;
            }
            2 => i -= 1,
            3 => j -= 1,
            _ => break,
        }
    }
    pairs.reverse();
    if pairs.is_empty() {
        return None;
    }
    Some((best / n as f64, pairs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::patch::parse::parse;

    fn anchor(original: &str, patch: &str) -> Result<Vec<Anchor>, PatchError> {
        let lines: Vec<&str> = original.split('\n').collect();
        let hunks = parse(patch).unwrap();
        anchor_all(&lines, &hunks, &ApplyOptions::default())
    }

    #[test]
    fn exact_block_at_the_declared_line_is_used_as_is() {
        let original = "one\ntwo\nthree\n";
        let patch = "@@ -2,1 +2,1 @@\n-two\n+TWO\n";
        let anchors = anchor(original, patch).unwrap();
        assert_eq!((anchors[0].start, anchors[0].end), (1, 2));
        assert!(anchors[0].exact);
    }

    #[test]
    fn a_moved_block_is_found_by_exact_match() {
        let original = "new top\nnew top 2\nfn moved() {\n    body();\n}\n";
        let patch = "@@ -9,2 +9,2 @@\n fn moved() {\n-    body();\n+    other();\n";
        let anchors = anchor(original, patch).unwrap();
        assert!(anchors[0].exact);
        assert_eq!(anchors[0].start, 2);
    }

    #[test]
    fn a_pure_insertion_anchors_on_its_declared_line() {
        let original = "a\nb\nc\n";
        let patch = "@@ -2,0 +3,1 @@\n+inserted\n";
        let anchors = anchor(original, patch).unwrap();
        assert_eq!(anchors[0].start, 2);
    }

    #[test]
    fn equal_similarity_resolves_to_the_nearer_block() {
        // The same block twice. The hunk's removal line differs slightly, so
        // neither copy is byte-exact and the two alignments score the same;
        // the copy beside the declared line must win, every run.
        let original = "fn b() {\n    one();\n}\n\nfn a() {\n    one();\n}\n";
        let patch = "@@ -5,2 +5,2 @@\n fn a() {\n-    one(1);\n+    two();\n";
        let anchors = anchor(original, patch).unwrap();
        assert!(!anchors[0].exact);
        assert_eq!(anchors[0].start, 4);
    }

    #[test]
    fn two_equidistant_blocks_with_equal_scores_are_ambiguous() {
        // Blocks at 0-1 and 4-5, declared line exactly between them.
        let original = "fn a() {\n    one();\n\n\nfn a() {\n    one();\n}\n";
        let patch = "@@ -3,2 +3,2 @@\n fn a() {\n-    one(1);\n+    two();\n";
        let err = anchor(original, patch).unwrap_err();
        assert!(matches!(err, PatchError::Ambiguous { .. }), "{err}");
    }

    #[test]
    fn out_of_order_hunks_are_rejected() {
        let original = "a\nb\nc\nd\n";
        let patch = "@@ -4,1 +4,1 @@\n-d\n+D\n@@ -2,1 +2,1 @@\n-b\n+B\n";
        let err = anchor(original, patch).unwrap_err();
        assert!(matches!(err, PatchError::OutOfOrder { .. }), "{err}");
    }

    #[test]
    fn the_ambiguity_margin_boundary() {
        // A gap exactly equal to the configured margin is enough.
        assert!(!within_margin(0.05, 0.05));
        // A hair less is not (0.90 - 0.850_001 = 0.049_999).
        assert!(within_margin(0.90 - 0.850_001, 0.05));
        // Identical scores are always inside the margin.
        assert!(within_margin(0.0, 0.05));
        // Margin 0.0 switches the rule off (callers can opt into best-score-wins).
        assert!(!within_margin(0.05, 0.0));
    }

    #[test]
    fn a_zero_margin_turns_the_ambiguity_refusal_off() {
        // Same equidistant pair as above: margin 0 means "always take the best".
        let original = "fn a() {\n    one();\n\n\nfn a() {\n    one();\n}\n";
        let patch = "@@ -3,2 +3,2 @@\n fn a() {\n-    one(1);\n+    two();\n";
        let lines: Vec<&str> = original.split('\n').collect();
        let hunks = parse(patch).unwrap();
        let opts = ApplyOptions {
            ambiguity_margin: 0.0,
            ..ApplyOptions::default()
        };
        assert!(anchor_all(&lines, &hunks, &opts).is_ok());
    }

    #[test]
    fn a_wider_margin_makes_a_close_call_ambiguous() {
        // Two near-identical blocks whose scores differ by ~0.10. The default
        // margin (0.05) can tell them apart; a wider one refuses to choose.
        let original = "fn b() {\n    one();\n}\n\nfn a() {\n    one();\n}\n";
        let patch = "@@ -5,2 +5,2 @@\n fn a() {\n-    one(1);\n+    two();\n";
        let lines: Vec<&str> = original.split('\n').collect();
        let hunks = parse(patch).unwrap();
        let anchors = anchor_all(&lines, &hunks, &ApplyOptions::default()).unwrap();
        assert_eq!(anchors[0].start, 4);

        let wide = ApplyOptions {
            ambiguity_margin: 0.2,
            ..ApplyOptions::default()
        };
        let err = anchor_all(&lines, &hunks, &wide).unwrap_err();
        assert!(matches!(err, PatchError::Ambiguous { .. }), "{err}");
    }

    #[test]
    fn search_bounds_stay_inside_the_file() {
        assert_eq!(search_bounds(0, 3, 10, 0, Some(5)), Some((0, 5)));
        assert_eq!(search_bounds(9, 3, 10, 0, Some(5)), Some((4, 7)));
        assert_eq!(search_bounds(2, 3, 10, 5, Some(5)), Some((5, 7)));
        assert_eq!(search_bounds(2, 3, 10, 0, None), Some((0, 7)));
    }

    #[test]
    fn search_bounds_refuse_to_search_backward_into_the_previous_hunk() {
        // The previous hunk ended at line 7; this hunk's whole window is
        // above that, so there is no legal start at all.
        assert_eq!(search_bounds(2, 2, 10, 7, Some(3)), None);
        // A file shorter than the block has no start either.
        assert_eq!(search_bounds(0, 5, 3, 0, None), None);
    }

    #[test]
    fn a_second_hunk_never_reuses_the_lines_the_first_one_took() {
        // `alpha` exists once; two hunks both want it.
        let original = "alpha\nbeta\ngamma\n";
        let patch = "@@ -1,1 +1,1 @@\n-alpha\n+A\n@@ -1,1 +1,1 @@\n-alpha\n+B\n";
        let err = anchor(original, patch).unwrap_err();
        assert!(matches!(err, PatchError::NotAnchored { .. }), "{err}");
    }

    #[test]
    fn a_removal_that_is_not_in_the_file_is_refused() {
        // Enough surrounding context to pass the threshold; only the line the
        // patch deletes was replaced. Dropping the nearest line would delete
        // content the patch never saw.
        let original =
            "keep one\nkeep two\nkeep three\nnew-setting = 2\nkeep five\nkeep six\nkeep seven\n";
        let patch = "@@ -1,7 +1,7 @@\n keep one\n keep two\n keep three\n-obsolete = 1\n+obsolete = 3\n keep five\n keep six\n keep seven\n";
        let err = anchor(original, patch).unwrap_err();
        assert!(matches!(err, PatchError::RemovalMissing { .. }), "{err}");
    }
}
