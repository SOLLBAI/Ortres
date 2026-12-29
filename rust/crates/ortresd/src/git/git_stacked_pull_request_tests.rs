#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pretty_assertions::assert_eq;

use super::*;

fn pr(repository: Option<&str>, owner: Option<&str>, is_cross: Option<bool>) -> ChangeRequest {
    let named = |value: Option<&str>| value.map(|value| Some(value.to_owned()));
    ChangeRequest {
        head_ref_name: "topic".to_owned(),
        head_repository_name_with_owner: named(repository),
        head_repository_owner_login: named(owner),
        is_cross_repository: is_cross,
        ..ChangeRequest::default()
    }
}

fn head(repository: Option<&str>, is_cross_repository: bool) -> HeadContext {
    HeadContext {
        head_branch: "topic".to_owned(),
        repository: repository.map(str::to_owned),
        owner: owner_of(repository),
        is_cross_repository,
        ..HeadContext::default()
    }
}

/// The cases of `matchesBranchHeadContext`.
#[test]
fn matches_a_pull_request_to_its_head() {
    let ours = head(Some("Acme/App"), false);
    assert!(is_from(&pr(None, None, None), &ours));
    assert!(is_from(&pr(Some("acme/app"), None, Some(false)), &ours));
    assert!(!is_from(&pr(Some("other/app"), None, None), &ours));
    assert!(!is_from(&pr(None, Some("other"), None), &ours));
    assert!(is_from(&pr(None, Some("ACME"), Some(true)), &ours));
    // A fork's branch of the same name, with nothing to tell whose it is.
    assert!(!is_from(&pr(None, None, Some(true)), &ours));
    assert!(!is_from(
        &pr(Some("a/b"), None, Some(true)),
        &head(None, false)
    ));

    let fork = head(Some("me/app"), true);
    assert!(is_from(&pr(Some("me/app"), None, Some(true)), &fork));
    assert!(!is_from(&pr(Some("me/app"), None, Some(false)), &fork));
    assert!(!is_from(&pr(None, None, None), &fork));
    assert!(is_from(&pr(None, None, None), &head(None, true)));

    let mut other = pr(None, None, None);
    other.head_ref_name = "main".to_owned();
    assert!(!is_from(&other, &ours));
}

/// The cases of `extractBranchNameFromRemoteRef`.
#[test]
fn reads_the_branch_of_a_remote_ref() {
    assert_eq!(branch_of_remote_ref("origin/a/b", Some("origin")), "a/b");
    assert_eq!(branch_of_remote_ref("my/fork/a", Some("my/fork")), "a");
    assert_eq!(branch_of_remote_ref("refs/remotes/origin/a", None), "a");
    assert_eq!(branch_of_remote_ref("topic", None), "topic");
    assert_eq!(branch_of_remote_ref("", Some("origin")), "");
}

#[test]
fn removes_the_body_once_it_was_sent() {
    let file = write_body("What it does.").unwrap();
    let path = file.to_path_buf();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "What it does.");
    drop(file);
    assert!(!path.exists());
}
