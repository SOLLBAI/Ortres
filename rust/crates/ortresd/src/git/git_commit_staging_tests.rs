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
fn reads_conflict_marker_sizes_as_git_does() {
    for (attribute, size) in [
        ("10", 10),
        ("12abc", 12),
        ("+8", 8),
        ("-3", 7),
        ("0", 7),
        ("2147483648", 7),
        ("4294967306", 10),
        ("99999999999999999999", 7),
        ("unspecified", 7),
        ("", 7),
    ] {
        assert_eq!(conflict_marker_size(attribute), size, "{attribute}");
    }
}

#[test]
fn refuses_only_both_ends_of_a_conflict() {
    let diff = concat!(
        "@@ -0,0 +1,5 @@\n",
        "~<<<<<<< a\n",
        "~x\n",
        "~=======\n",
        "~y\n",
        "~>>>>>>> b\n",
    );
    assert!(is_conflicted(diff, 7));
    assert!(!is_conflicted(diff, 10));
    assert!(!is_conflicted("@@ -0,0 +1 @@\n~=======\n", 7));
    assert!(!is_conflicted("@@ -0,0 +1 @@\n~<<<<<<< a\n", 7));
    assert!(!is_conflicted("@@ -0,0 +1 @@\n~>>>>>>> b\n", 7));
    assert!(!is_conflicted(
        "@@ -0,0 +1 @@\n~~<<<<<<< a\n~~>>>>>>> b\n",
        7
    ));
    // A bare CR ends the marker run as Git takes it.
    assert!(is_conflicted(
        "@@ -1 +1,5 @@\n~<<<<<<< Updated upstream\n~=======\n~>>>>>>>\rStashed changes\n",
        7,
    ));
    // Ten-character markers from conflict-marker-size=10.
    assert!(is_conflicted(
        "@@ -1 +1,5 @@\n~<<<<<<<<<< a\n~==========\n~>>>>>>>>>> b\n",
        10,
    ));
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
