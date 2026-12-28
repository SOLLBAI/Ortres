#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use pretty_assertions::assert_eq;

use super::*;

#[test]
fn tells_a_branchs_own_upstream_from_its_base() {
    for (branch, upstream_branch, upstream_ref, is_own) in [
        ("topic", "topic", "origin/topic", true),
        ("me/topic", "topic", "origin/me/topic", true),
        ("topic", "main", "origin/main", false),
        ("me/main", "main", "origin/main", false),
    ] {
        let alias = is_alias_of_upstream_head(branch, upstream_branch, upstream_ref);
        assert_eq!(alias, is_own, "{branch} {upstream_ref}");
    }
}

#[test]
fn drops_only_the_destination_remotes_prefix() {
    assert_eq!(publish_branch_name("alice/fix", "origin"), "alice/fix");
    assert_eq!(publish_branch_name("alice/fix", "alice"), "fix");
    assert_eq!(publish_branch_name("alice/", "alice"), "alice/");
}

#[test]
fn splits_an_upstream_at_the_longest_remote_name() {
    let remotes = ["a/b".to_owned(), "a".to_owned()];
    let split = |upstream: &str, remotes: &[String]| {
        split_upstream(upstream, remotes).map(|found| (found.remote_name, found.branch_name))
    };
    let pair = |remote: &str, branch: &str| Some((remote.to_owned(), branch.to_owned()));
    assert_eq!(split("a/b/topic", &remotes), pair("a/b", "topic"));
    assert_eq!(split("a/topic", &remotes), pair("a", "topic"));
    assert_eq!(split("gone/x/topic", &remotes), pair("gone", "x/topic"));
    assert_eq!(split("topic", &remotes), None);
}
