use crate::locale_compare::locale_compare;

/// `SourceControlAppRepository`.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceControlAppRepository {
    /// TS `nameWithOwner`.
    pub name_with_owner: String,
    pub account: String,
    pub url: String,
    /// TS `sshUrl`.
    pub ssh_url: String,
    /// TS `private`.
    pub private_repository: bool,
}

/// `SourceControlAppRepositoryAccountGroup`.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceControlAppRepositoryAccountGroup {
    pub account: String,
    pub repositories: Vec<SourceControlAppRepository>,
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

pub fn normalize_source_control_repository(repository: &str) -> String {
    let lowered = js_trim(repository).to_lowercase();
    let without_git = match lowered.strip_suffix(".git/") {
        Some(stripped) => stripped,
        None => match lowered.strip_suffix(".git") {
            Some(stripped) => stripped,
            None => lowered.as_str(),
        },
    };
    let segments: Vec<&str> = without_git
        .split(['/', ':'])
        .filter(|segment| !segment.is_empty())
        .collect();
    let start = segments.len().saturating_sub(2);
    segments.get(start..).unwrap_or_default().join("/")
}

pub fn is_source_control_repository_authorized(authorized: &[String], repository: &str) -> bool {
    let target = normalize_source_control_repository(repository);
    authorized
        .iter()
        .any(|entry| normalize_source_control_repository(entry) == target)
}

pub fn set_source_control_repository_authorized(
    authorized: &[String],
    repository: &str,
    allowed: bool,
) -> Vec<String> {
    let target = normalize_source_control_repository(repository);
    let mut remaining: Vec<String> = authorized
        .iter()
        .filter(|entry| normalize_source_control_repository(entry) != target)
        .cloned()
        .collect();
    if allowed {
        remaining.push(target);
    }
    remaining
}

/// The app's reachable repositories per account, so a picker can name each account once.
pub fn group_source_control_app_repositories(
    repositories: &[SourceControlAppRepository],
) -> Vec<SourceControlAppRepositoryAccountGroup> {
    let mut groups: Vec<SourceControlAppRepositoryAccountGroup> = Vec::new();
    for repository in repositories {
        match groups
            .iter_mut()
            .find(|group| group.account == repository.account)
        {
            Some(group) => group.repositories.push(repository.clone()),
            None => groups.push(SourceControlAppRepositoryAccountGroup {
                account: repository.account.clone(),
                repositories: vec![repository.clone()],
            }),
        }
    }
    groups.sort_by(|left, right| locale_compare(&left.account, &right.account));
    for group in &mut groups {
        group
            .repositories
            .sort_by(|left, right| locale_compare(&left.name_with_owner, &right.name_with_owner));
    }
    groups
}

pub fn all_source_control_app_repository_names(
    repositories: &[SourceControlAppRepository],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for repository in repositories {
        let name = normalize_source_control_repository(&repository.name_with_owner);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.sort_by(|left, right| left.encode_utf16().cmp(right.encode_utf16()));
    names
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn repository(
        name_with_owner: &str,
        account: &str,
        private_repository: bool,
    ) -> SourceControlAppRepository {
        SourceControlAppRepository {
            name_with_owner: name_with_owner.to_owned(),
            account: account.to_owned(),
            url: format!("https://github.com/{name_with_owner}"),
            ssh_url: format!("git@github.com:{name_with_owner}.git"),
            private_repository,
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn normalizes_repositories() {
        assert_eq!(
            normalize_source_control_repository("https://github.com/Acme/One.git"),
            "acme/one"
        );
        assert_eq!(
            normalize_source_control_repository("git@github.com:Acme/One.git"),
            "acme/one"
        );
        assert_eq!(
            normalize_source_control_repository(" Acme/One "),
            "acme/one"
        );
        assert_eq!(
            normalize_source_control_repository("ssh://git@host:22/Org/Sub/Repo.GIT/"),
            "sub/repo"
        );
        assert_eq!(normalize_source_control_repository("single"), "single");
        assert_eq!(normalize_source_control_repository(""), "");
        assert_eq!(normalize_source_control_repository("  "), "");
        assert_eq!(
            normalize_source_control_repository("owner/repo/"),
            "owner/repo"
        );
        assert_eq!(normalize_source_control_repository("a.git.git"), "a.git");
        assert_eq!(
            normalize_source_control_repository("x/y.github"),
            "x/y.github"
        );
        assert_eq!(
            normalize_source_control_repository("git@h:o/r.git\n"),
            "o/r"
        );
    }

    #[test]
    fn checks_and_sets_authorization() {
        assert!(is_source_control_repository_authorized(
            &strings(&["Acme/One"]),
            "https://github.com/acme/one.git"
        ));
        assert!(!is_source_control_repository_authorized(
            &strings(&["acme/two"]),
            "acme/one"
        ));
        assert_eq!(
            set_source_control_repository_authorized(&strings(&["acme/two"]), "Acme/One", true),
            strings(&["acme/two", "acme/one"])
        );
        assert_eq!(
            set_source_control_repository_authorized(
                &strings(&["acme/one", "acme/two"]),
                "acme/one",
                false
            ),
            strings(&["acme/two"])
        );
        assert_eq!(
            set_source_control_repository_authorized(&strings(&["acme/one"]), "ACME/ONE", false),
            Vec::<String>::new()
        );
        assert_eq!(
            set_source_control_repository_authorized(
                &strings(&["https://github.com/Acme/One.git", "acme/two"]),
                "acme/one",
                true
            ),
            strings(&["acme/two", "acme/one"])
        );
    }

    #[test]
    fn groups_repositories_by_account() {
        let grouped = group_source_control_app_repositories(&[
            repository("zeta/two", "zeta", false),
            repository("acme/two", "acme", true),
            repository("acme/one", "acme", false),
            repository("zeta/one", "zeta", false),
        ]);
        assert_eq!(
            grouped,
            vec![
                SourceControlAppRepositoryAccountGroup {
                    account: "acme".to_owned(),
                    repositories: vec![
                        repository("acme/one", "acme", false),
                        repository("acme/two", "acme", true),
                    ],
                },
                SourceControlAppRepositoryAccountGroup {
                    account: "zeta".to_owned(),
                    repositories: vec![
                        repository("zeta/one", "zeta", false),
                        repository("zeta/two", "zeta", false),
                    ],
                },
            ]
        );

        let grouped = group_source_control_app_repositories(&[
            repository("b/x", "b", false),
            repository("Ab/y", "Ab", false),
            repository("ab/z", "ab", false),
            repository("é/q", "é", false),
            repository("e/q", "e", false),
            repository("ab/Z2", "ab", false),
            repository("ab/a", "ab", false),
        ]);
        let summary: Vec<(String, Vec<String>)> = grouped
            .into_iter()
            .map(|group| {
                (
                    group.account,
                    group
                        .repositories
                        .into_iter()
                        .map(|repository| repository.name_with_owner)
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("ab".to_owned(), strings(&["ab/a", "ab/z", "ab/Z2"])),
                ("Ab".to_owned(), strings(&["Ab/y"])),
                ("b".to_owned(), strings(&["b/x"])),
                ("e".to_owned(), strings(&["e/q"])),
                ("é".to_owned(), strings(&["é/q"])),
            ]
        );
    }

    #[test]
    fn lists_unique_normalized_names_in_utf16_order() {
        assert_eq!(
            all_source_control_app_repository_names(&[
                repository("acme/one", "acme", false),
                repository("Acme/One", "acme", false),
                repository("zeta/two", "zeta", false),
            ]),
            strings(&["acme/one", "zeta/two"])
        );
        assert_eq!(
            all_source_control_app_repository_names(&[
                repository("Zeta/A", "Zeta", false),
                repository("b/a", "b", false),
                repository("_x/y", "_x", false),
                repository("é/a", "é", false),
                repository("B/A", "B", false),
            ]),
            strings(&["_x/y", "b/a", "zeta/a", "é/a"])
        );
    }
}
