use pretty_assertions::assert_eq;

use super::*;

#[test]
fn knows_which_git_reads_pathspecs_from_a_file() {
    for (version, supported) in [
        ("git version 2.25.0", true),
        ("git version 2.47.1.windows.2", true),
        ("git version 3.0", true),
        ("git version 2.24.9", false),
        ("git version 1.99", false),
        ("nonsense", false),
    ] {
        assert_eq!(supports_pathspec_from_file(version), supported, "{version}");
    }
}

#[test]
fn reads_the_lines_of_conflict_markers() {
    for (report, line) in [
        ("a:b.txt:3: leftover conflict marker", Some(2)),
        ("a:b.txt:3: trailing whitespace.", None),
        ("a:b.txt:x: leftover conflict marker", None),
        ("c.txt:3: leftover conflict marker", None),
        ("+a:b.txt:3: leftover conflict marker", None),
    ] {
        assert_eq!(marker_line(report, "a:b.txt"), line, "{report}");
    }
    let diff =
        "--- /dev/null\n+++ b/a\n@@ -0,0 +1,5 @@\n+<<<<<<< a\n+x\n+=======\n+y\n+>>>>>>> b\n";
    assert!(is_conflicted(diff, &HashSet::from([0, 2, 4])));
    assert!(!is_conflicted(diff, &HashSet::from([2])));
    assert!(!is_conflicted(diff, &HashSet::from([0, 2])));
}

#[test]
fn patch_for_a_model_uses_minimal_then_falls_back_to_the_fast_algorithm() {
    let minimal = context_patch_args("--minimal", &[]);
    assert!(minimal.iter().any(|arg| arg == "--minimal"));
    assert!(minimal.iter().any(|arg| arg == "--cached"));
    assert!(!minimal.iter().any(|arg| arg == "--diff-algorithm=myers"));
    let fallback = context_patch_args("--diff-algorithm=myers", &[]);
    assert!(fallback.iter().any(|arg| arg == "--diff-algorithm=myers"));
    assert!(!fallback.iter().any(|arg| arg == "--minimal"));
    let range = context_patch_args("--minimal", &["--end-of-options", "a..b"]);
    assert!(range.ends_with(&[
        "--minimal".to_owned(),
        "--end-of-options".to_owned(),
        "a..b".to_owned()
    ]));
}

#[test]
fn keeps_the_objects_of_the_repository_readable() {
    let counted = "count: 0\nalternate: /plain\nalternate: \"/quo\\\"ted\"\n";
    let env = private_objects(Path::new("/private"), "/re\"po:x", counted);
    let separator = if cfg!(windows) { ";" } else { ":" };
    let expected = ["\"/re\\\"po:x\"", "\"/plain\"", "\"/quo\\\"ted\""].join(separator);
    assert_eq!(
        env,
        [
            ("GIT_OBJECT_DIRECTORY".to_owned(), "/private".to_owned()),
            ("GIT_ALTERNATE_OBJECT_DIRECTORIES".to_owned(), expected),
        ]
    );
}
