//! End-to-end tests for the fuzzy patch engine (`#31`): real files, real
//! writes, and the failure modes that matter — a hunk that cannot anchor
//! or a shadow file that does not parse must leave the file byte-identical.

use damon_core::patch::{ApplyOptions, PatchError, SyntaxCheck, apply_patch_file, render_patch};
use std::path::{Path, PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "damon-patch-engine-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn apply(path: &Path, patch: &str) -> Result<damon_core::patch::ApplyReport, PatchError> {
    apply_patch_file(path, patch, &ApplyOptions::default())
}

fn contents(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// No temp files may survive a patch, successful or not.
fn assert_no_temp_files(dir: &Path) {
    let leftovers: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("damon-patch"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

#[test]
fn a_patch_whose_line_numbers_drifted_still_lands() {
    // The model read an older file: three lines were added above the target.
    let dir = temp_dir("drift");
    let path = write(
        &dir,
        "main.rs",
        "// header one\n// header two\n// header three\nfn main() {\n    let a = 1;\n    println!(\"{}\", a);\n}\n",
    );
    let patch = "\
@@ -2,3 +2,3 @@
 fn main() {
-    let a = 1;
+    let a = 2;
     println!(\"{}\", a);
";
    let report = apply(&path, patch).unwrap();
    assert!(report.hunks[0].exact);
    assert_eq!(report.hunks[0].line, 4);
    assert!(contents(&path).contains("let a = 2;"));
    assert!(contents(&path).starts_with("// header one\n"));
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_paraphrased_comment_in_the_context_still_anchors() {
    // Context comments drift; the edit is about the code line.
    let dir = temp_dir("comment-para");
    let path = write(
        &dir,
        "main.rs",
        "fn main() {\n    // read the configuration\n    let a = load();\n}\n",
    );
    let patch = "\
@@ -1,3 +1,3 @@
 fn main() {
     // load the config
-    let a = load();
+    let a = reload();
 }
";
    let report = apply(&path, patch).unwrap();
    assert!(!report.hunks[0].exact);
    let text = contents(&path);
    assert!(text.contains("let a = reload();"));
    // The file's own comment wording survives: the patch never asked to change it.
    assert!(text.contains("// read the configuration"), "{text}");
    assert!(!text.contains("// load the config"), "{text}");
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_comment_line_dropped_from_the_file_is_neither_required_nor_resurrected() {
    // The hunk's context never saw this comment line; it must be kept once.
    let dir = temp_dir("comment-gone");
    let path = write(
        &dir,
        "main.rs",
        "fn main() {\n    // added by someone else after the model read the file\n    let a = 1;\n    println!(\"{}\", a);\n}\n",
    );
    let patch = "\
@@ -1,3 +1,3 @@
 fn main() {
-    let a = 1;
+    let a = 3;
     println!(\"{}\", a);
";
    apply(&path, patch).unwrap();
    let text = contents(&path);
    assert_eq!(text.matches("added by someone else").count(), 1, "{text}");
    assert!(text.contains("let a = 3;"), "{text}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_rewritten_code_line_is_not_mistaken_for_comment_drift() {
    // Same shape as the comment test, but the drift is in code: refuse.
    let dir = temp_dir("code-drift");
    let body = "fn main() {\n    let total = items.len();\n}\n";
    let path = write(&dir, "main.rs", body);
    let patch = "\
@@ -2,1 +2,1 @@
-    let count = compute(&users);
+    let count = compute(&users, 2);
";
    let err = apply(&path, patch).unwrap_err();
    assert!(
        matches!(
            err,
            PatchError::RemovalMissing { .. } | PatchError::NotAnchored { .. }
        ),
        "{err}"
    );
    assert_eq!(contents(&path), body);
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_removal_of_a_line_the_file_does_not_have_is_refused() {
    // The surrounding context still matches; only the deleted line was
    // replaced by someone else. Deleting the nearest line instead would
    // remove content the patch never saw.
    let dir = temp_dir("removal-missing");
    let body = "keep one\nkeep two\nkeep three\nnew-setting = 2\nkeep five\nkeep six\n";
    let path = write(&dir, "notes.txt", body);
    let patch = "@@ -1,6 +1,6 @@\n keep one\n keep two\n keep three\n-obsolete = 1\n+obsolete = 3\n keep five\n keep six\n";
    let err = apply(&path, patch).unwrap_err();
    assert!(matches!(err, PatchError::RemovalMissing { .. }), "{err}");
    assert_eq!(contents(&path), body);
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn one_unanchorable_hunk_leaves_the_file_byte_identical() {
    // Hunk 1 is fine, hunk 2 refers to text that is not there.
    let dir = temp_dir("all-or-nothing");
    let body = "alpha\nbeta\ngamma\ndelta\n";
    let path = write(&dir, "notes.txt", body);
    let patch = "\
@@ -1,1 +1,1 @@
-alpha
+ALPHA
@@ -3,2 +3,2 @@
-nope
+still nope
";
    let err = apply(&path, patch).unwrap_err();
    assert!(
        matches!(err, PatchError::NotAnchored { hunk: 2, .. }),
        "{err}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), body.as_bytes());
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_syntax_error_in_the_shadow_file_is_rejected_with_diagnostics() {
    let dir = temp_dir("syntax");
    let body = "fn main() {\n    let a = 1;\n}\n";
    let path = write(&dir, "main.rs", body);
    let patch = "\
@@ -2,1 +2,1 @@
-    let a = 1;
+    let = ;
";
    let err = apply(&path, patch).unwrap_err();
    assert!(matches!(err, PatchError::Syntax { .. }), "{err}");
    assert!(!err.diagnostics().is_empty());
    assert!(err.to_string().contains("nothing was written"), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), body.as_bytes());
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_type_without_a_grammar_applies_with_a_warning() {
    let dir = temp_dir("no-grammar");
    let path = write(&dir, "notes.txt", "one\ntwo\nthree\n");
    let report = apply(&path, "@@ -2,1 +2,1 @@\n-two\n+TWO\n").unwrap();
    assert!(
        matches!(report.syntax, SyntaxCheck::Skipped(_)),
        "{:?}",
        report.syntax
    );
    assert!(!report.warnings.is_empty());
    assert_eq!(contents(&path), "one\nTWO\nthree\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_crlf_file_stays_crlf() {
    let dir = temp_dir("crlf");
    let path = write(&dir, "main.rs", "fn main() {\r\n    let a = 1;\r\n}\r\n");
    // The patch is LF-only, as a model would emit it.
    apply(&path, "@@ -2,1 +2,1 @@\n-    let a = 1;\n+    let a = 5;\n").unwrap();
    assert_eq!(contents(&path), "fn main() {\r\n    let a = 5;\r\n}\r\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_without_a_trailing_newline_keeps_that_shape_on_a_middle_edit() {
    let dir = temp_dir("no-eof-newline");
    let path = write(&dir, "notes.txt", "a\nb\nc");
    apply(&path, "@@ -2,1 +2,1 @@\n-b\n+B\n").unwrap();
    assert_eq!(contents(&path), "a\nB\nc");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rewriting_the_final_line_honours_the_no_newline_marker() {
    let dir = temp_dir("no-eof-marker");
    let path = write(&dir, "notes.txt", "a\nb");
    let patch =
        "@@ -2,1 +2,1 @@\n-b\n\\ No newline at end of file\n+c\n\\ No newline at end of file\n";
    apply(&path, patch).unwrap();
    assert_eq!(contents(&path), "a\nc");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn rewriting_the_final_line_of_a_file_that_ends_with_a_newline_keeps_it() {
    let dir = temp_dir("eof-newline");
    let path = write(&dir, "notes.txt", "a\nb\n");
    apply(&path, "@@ -2,1 +2,1 @@\n-b\n+c\n").unwrap();
    assert_eq!(contents(&path), "a\nc\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_pure_insertion_is_placed_by_its_line_number() {
    let dir = temp_dir("insert");
    let path = write(&dir, "notes.txt", "a\nb\nc\n");
    apply(&path, "@@ -1,0 +2,1 @@\n+INSERTED\n").unwrap();
    assert_eq!(contents(&path), "a\nINSERTED\nb\nc\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn several_hunks_apply_in_file_order() {
    let dir = temp_dir("multi-hunk");
    let path = write(&dir, "notes.txt", "one\ntwo\nthree\nfour\nfive\n");
    let patch = "\
@@ -1,1 +1,1 @@
-one
+ONE
@@ -5,1 +5,1 @@
-five
+FIVE
";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.hunks.len(), 2);
    assert_eq!(contents(&path), "ONE\ntwo\nthree\nfour\nFIVE\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn out_of_order_hunks_are_refused() {
    let dir = temp_dir("out-of-order");
    let body = "a\nb\nc\nd\n";
    let path = write(&dir, "notes.txt", body);
    let err = apply(&path, "@@ -4,1 +4,1 @@\n-d\n+D\n@@ -2,1 +2,1 @@\n-b\n+B\n").unwrap_err();
    assert!(matches!(err, PatchError::OutOfOrder { .. }), "{err}");
    assert_eq!(contents(&path), body);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn two_plausible_anchors_are_refused_instead_of_guessed() {
    let dir = temp_dir("ambiguous");
    let body = "fn a() {\n    one();\n}\n\nfn a() {\n    one();\n}\n";
    let path = write(&dir, "main.rs", body);
    // Declared line 3 sits exactly between the two identical functions, and
    // no byte-exact block exists (the removal line differs slightly).
    let patch = "@@ -3,2 +3,2 @@\n fn a() {\n-    one(1);\n+    two();\n";
    let err = apply(&path, patch).unwrap_err();
    assert!(matches!(err, PatchError::Ambiguous { .. }), "{err}");
    assert_eq!(contents(&path), body);
    assert_no_temp_files(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn render_patch_writes_nothing() {
    let dir = temp_dir("render-only");
    let path = write(&dir, "notes.txt", "a\nb\nc\n");
    let rendered = render_patch(
        &path,
        &contents(&path),
        "@@ -2,1 +2,1 @@\n-b\n+B\n",
        &ApplyOptions::default(),
    )
    .unwrap();
    assert_eq!(rendered.text, "a\nB\nc\n");
    assert_eq!(contents(&path), "a\nb\nc\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn applying_the_same_patch_twice_does_not_double_apply() {
    let dir = temp_dir("twice");
    let path = write(&dir, "notes.txt", "a\nb\nc\n");
    let patch = "@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n";
    apply(&path, patch).unwrap();
    assert_eq!(contents(&path), "a\nB\nc\n");
    // The pre-patch line is gone, so the retry cannot anchor — it is refused,
    // and the applied file stays exactly as it is.
    let err = apply(&path, patch).unwrap_err();
    assert!(
        matches!(
            err,
            PatchError::RemovalMissing { .. } | PatchError::NotAnchored { .. }
        ),
        "{err}"
    );
    assert_eq!(contents(&path), "a\nB\nc\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_second_hunk_never_edits_the_lines_the_first_one_took() {
    // `alpha` exists once; both hunks want it.
    let dir = temp_dir("hunk-overlap");
    let body = "alpha\nbeta\ngamma\n";
    let path = write(&dir, "notes.txt", body);
    let patch = "@@ -1,1 +1,1 @@\n-alpha\n+A\n@@ -1,1 +1,1 @@\n-alpha\n+B\n";
    let err = apply(&path, patch).unwrap_err();
    assert!(
        matches!(err, PatchError::NotAnchored { hunk: 2, .. }),
        "{err}"
    );
    assert_eq!(contents(&path), body);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn patching_through_a_symlink_updates_the_target() {
    let dir = temp_dir("symlink");
    let target = write(&dir, "real.rs", "fn main() {\n    let a = 1;\n}\n");
    let link = dir.join("link.rs");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    apply(&link, "@@ -2,1 +2,1 @@\n-    let a = 1;\n+    let a = 9;\n").unwrap();
    assert!(
        std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(contents(&target).contains("let a = 9;"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_empty_file_gains_the_newline_the_patch_asks_for() {
    let dir = temp_dir("empty-file");
    let path = write(&dir, "notes.txt", "");
    apply(&path, "@@ -0,0 +1,1 @@\n+hello\n").unwrap();
    assert_eq!(contents(&path), "hello\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_patch_can_add_the_final_newline_the_file_was_missing() {
    // The marker on the removed line says the old side had no newline; the
    // new side does.
    let dir = temp_dir("restore-newline");
    let path = write(&dir, "notes.txt", "a\nb");
    let patch = "@@ -2,1 +2,1 @@\n-b\n\\ No newline at end of file\n+b\n";
    apply(&path, patch).unwrap();
    assert_eq!(contents(&path), "a\nb\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_python_statement_that_moved_into_a_block_keeps_the_blocks_indent() {
    // The file moved `store()` inside the `if` after the patch was written.
    // The replacement must follow it there, or it runs unconditionally.
    let dir = temp_dir("python-indent");
    let body = "def save(enabled):\n    if enabled:\n        log()\n        store()\n";
    let path = write(&dir, "tool.py", body);
    let patch = "@@ -1,2 +1,2 @@\n def save(enabled):\n-    store()\n+    persist()\n";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(
        contents(&path),
        "def save(enabled):\n    if enabled:\n        log()\n        persist()\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_moved_comment_does_not_rebase_the_code_beside_it() {
    // The comment moved into the `if`; the call did not. Rebasing the
    // replacement on the comment's indentation would make it conditional.
    let dir = temp_dir("python-comment-shift");
    let body = "def save(enabled):\n    if enabled:\n        # save the result\n    store()\n";
    let path = write(&dir, "tool.py", body);
    let patch = "@@ -1,2 +1,2 @@\n # save the result\n-    store()\n+    persist()\n";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(
        contents(&path),
        "def save(enabled):\n    if enabled:\n        # save the result\n    persist()\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_nested_block_that_moved_as_a_whole_still_rebases() {
    // The `if` moved one level deeper and its body moved with it: both
    // patch lines shift by the same four columns, at different depths.
    let dir = temp_dir("python-nested-shift");
    let body = "def save(enabled):\n    if enabled:\n        if other:\n            store()\n";
    let path = write(&dir, "tool.py", body);
    let patch = "\
@@ -1,3 +1,3 @@
 def save(enabled):
     if other:
-        store()
+        persist()
";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(
        contents(&path),
        "def save(enabled):\n    if enabled:\n        if other:\n            persist()\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn triple_quotes_in_a_comment_do_not_switch_off_rebasing() {
    let dir = temp_dir("python-quote-comment");
    let body =
        "def save(enabled):\n    if enabled:\n        # \"\"\"save the result\n        store()\n";
    let path = write(&dir, "tool.py", body);
    let patch = "\
@@ -1,3 +1,3 @@
 def save(enabled):
     # \"\"\"save the result
-    store()
+    persist()
";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(
        contents(&path),
        "def save(enabled):\n    if enabled:\n        # \"\"\"save the result\n        persist()\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_multiline_string_value_is_not_reindented() {
    // The call moves into the `if`; the string's own line breaks are data.
    let dir = temp_dir("python-multiline");
    let body = "def save(enabled):\n    if enabled:\n        store()\n";
    let path = write(&dir, "tool.py", body);
    let patch = "\
@@ -1,2 +1,2 @@
 def save(enabled):
-    store()
+    store(\"\"\"first
+    second\"\"\")
";
    let report = apply(&path, patch).unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(
        contents(&path),
        "def save(enabled):\n    if enabled:\n        store(\"\"\"first\n    second\"\"\")\n"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_plain_diff_u_multi_file_patch_is_refused() {
    let dir = temp_dir("multi-file-u");
    let body = "a\nb\n";
    let path = write(&dir, "notes.txt", body);
    let patch = "\
--- old/one.txt\t2026-11-30 10:00:00
+++ new/one.txt\t2026-11-30 10:00:00
@@ -1,1 +1,1 @@
-a
+A
--- old/two.txt\t2026-11-30 10:00:00
+++ new/two.txt\t2026-11-30 10:00:00
@@ -1,1 +1,1 @@
-b
+B
";
    let err = apply(&path, patch).unwrap_err();
    assert!(matches!(err, PatchError::Parse(_)), "{err}");
    assert_eq!(contents(&path), body);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_multi_file_patch_is_refused() {
    let dir = temp_dir("multi-file");
    let body = "a\nb\n";
    let path = write(&dir, "notes.txt", body);
    let patch = "\
@@ -1,1 +1,1 @@
-a
+A
diff --git a/other.txt b/other.txt
@@ -1,1 +1,1 @@
-x
+y
";
    let err = apply(&path, patch).unwrap_err();
    assert!(matches!(err, PatchError::Parse(_)), "{err}");
    assert_eq!(contents(&path), body);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_non_utf8_file_is_reported_not_mangled() {
    let dir = temp_dir("binary");
    let path = dir.join("data.txt");
    std::fs::write(&path, [0xff, 0xfe, 0x00, 0x01]).unwrap();
    let err = apply(&path, "@@ -1,1 +1,1 @@\n-a\n+b\n").unwrap_err();
    assert!(matches!(err, PatchError::NotText { .. }), "{err}");
    assert_eq!(std::fs::read(&path).unwrap(), vec![0xff, 0xfe, 0x00, 0x01]);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_python_patch_is_syntax_checked_too() {
    let dir = temp_dir("python");
    let path = write(&dir, "tool.py", "def f():\n    return 1\n");
    let report = apply(&path, "@@ -2,1 +2,1 @@\n-    return 1\n+    return 2\n").unwrap();
    assert_eq!(report.syntax, SyntaxCheck::Clean("python"));
    assert_eq!(contents(&path), "def f():\n    return 2\n");
    std::fs::remove_dir_all(&dir).unwrap();
}
