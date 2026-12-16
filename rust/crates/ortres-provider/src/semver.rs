use std::cmp::Ordering;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSemver {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Vec<String>,
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub fn normalize_semver_version(version: &str) -> String {
    let trimmed = js_trim(version);
    let before_plus = trimmed.split('+').next().unwrap_or("").to_owned();
    let parts: Vec<&str> = before_plus.split('-').collect();
    let main = parts.first().copied().unwrap_or("");
    let prerelease = if parts.len() > 1 {
        parts[1..].join("-")
    } else {
        String::new()
    };
    let mut segments: Vec<String> = Vec::new();
    for seg in main.split('.') {
        let t = seg.trim();
        if !t.is_empty() {
            segments.push(t.to_owned());
        }
    }
    while !segments.is_empty() && segments.len() < 3 {
        segments.push("0".to_owned());
    }
    let joined = segments.join(".");
    if prerelease.is_empty() {
        joined
    } else {
        format!("{joined}-{prerelease}")
    }
}

pub fn parse_semver(value: &str) -> Option<ParsedSemver> {
    let normalized = normalize_semver_version(value);
    let without_v = normalized
        .strip_prefix('v')
        .map(|s| s.to_owned())
        .unwrap_or(normalized);
    let parts: Vec<&str> = without_v.split('-').collect();
    let main = parts.first().copied().unwrap_or("");
    let prerelease_str = if parts.len() > 1 {
        parts[1..].join("-")
    } else {
        String::new()
    };
    let segs: Vec<&str> = main.split('.').collect();
    if segs.len() != 3 {
        return None;
    }
    for seg in &segs {
        if seg.is_empty() || !seg.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
    }
    let major = segs[0].parse::<u64>().ok()?;
    let minor = segs[1].parse::<u64>().ok()?;
    let patch = segs[2].parse::<u64>().ok()?;
    let mut prerelease = Vec::new();
    for p in prerelease_str.split('.') {
        let t = p.trim();
        if !t.is_empty() {
            prerelease.push(t.to_owned());
        }
    }
    Some(ParsedSemver {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn compare_bigint_str(a: &str, b: &str) -> Ordering {
    let a_trim = a.trim_start_matches('0');
    let b_trim = b.trim_start_matches('0');
    let a_eff = if a_trim.is_empty() { "0" } else { a_trim };
    let b_eff = if b_trim.is_empty() { "0" } else { b_trim };
    if a_eff.len() != b_eff.len() {
        return a_eff.len().cmp(&b_eff.len());
    }
    a_eff.cmp(b_eff)
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

pub fn compare_semver_versions(left: &str, right: &str) -> Ordering {
    let parsed_left = parse_semver(left);
    let parsed_right = parse_semver(right);
    let (Some(pl), Some(pr)) = (parsed_left, parsed_right) else {
        return left.cmp(right);
    };
    if pl.major != pr.major {
        return pl.major.cmp(&pr.major);
    }
    if pl.minor != pr.minor {
        return pl.minor.cmp(&pr.minor);
    }
    if pl.patch != pr.patch {
        return pl.patch.cmp(&pr.patch);
    }
    if pl.prerelease.is_empty() && pr.prerelease.is_empty() {
        return Ordering::Equal;
    }
    if pl.prerelease.is_empty() {
        return Ordering::Greater;
    }
    if pr.prerelease.is_empty() {
        return Ordering::Less;
    }
    let len = pl.prerelease.len().max(pr.prerelease.len());
    for i in 0..len {
        let l = pl.prerelease.get(i);
        let r = pr.prerelease.get(i);
        match (l, r) {
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(lid), Some(rid)) => {
                let l_num = is_all_digits(lid);
                let r_num = is_all_digits(rid);
                let ord = if l_num && r_num {
                    compare_bigint_str(lid, rid)
                } else if l_num {
                    Ordering::Less
                } else if r_num {
                    Ordering::Greater
                } else {
                    lid.cmp(rid)
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (None, None) => return Ordering::Equal,
        }
    }
    Ordering::Equal
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn compare_cases() {
        let cases = vec![
            ("1.2.3", "1.2.3", Ordering::Equal),
            ("1.2", "1.2.0", Ordering::Equal),
            ("v1.10.0", "1.9.9", Ordering::Greater),
            ("1.0.0-alpha", "1.0.0", Ordering::Less),
            ("1.0.0-alpha.1", "1.0.0-alpha.beta", Ordering::Less),
            ("1.0.0-2", "1.0.0-10", Ordering::Less),
            ("1.0.0-alpha", "1.0.0-alpha.1", Ordering::Less),
            (" 2.1.280+build ", "2.1.280", Ordering::Equal),
            ("2.1.280", "2.1.284", Ordering::Less),
            ("1.0.0-rc.1", "1.0.0-rc.1", Ordering::Equal),
        ];
        for (l, r, exp) in cases {
            assert_eq!(compare_semver_versions(l, r), exp, "compare {l} vs {r}");
        }
        assert_eq!(
            compare_semver_versions("garbage", "2.1.280"),
            "garbage".cmp("2.1.280"),
            "garbage fallback should be lexicographic"
        );
        assert_eq!(
            compare_semver_versions("garbage", "2.1.280"),
            Ordering::Greater
        );
    }

    #[test]
    fn parse_cases() {
        assert_eq!(
            parse_semver("1.2"),
            Some(ParsedSemver {
                major: 1,
                minor: 2,
                patch: 0,
                prerelease: vec![]
            })
        );
        assert_eq!(
            parse_semver("v1.2.3"),
            Some(ParsedSemver {
                major: 1,
                minor: 2,
                patch: 3,
                prerelease: vec![]
            })
        );
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(
            parse_semver("1..2"),
            Some(ParsedSemver {
                major: 1,
                minor: 2,
                patch: 0,
                prerelease: vec![]
            })
        );
        assert_eq!(parse_semver("a.b.c"), None);
        assert_eq!(
            parse_semver("1.2.3-beta..x"),
            Some(ParsedSemver {
                major: 1,
                minor: 2,
                patch: 3,
                prerelease: vec!["beta".to_owned(), "x".to_owned()]
            })
        );
        assert_eq!(
            parse_semver(" 3 "),
            Some(ParsedSemver {
                major: 3,
                minor: 0,
                patch: 0,
                prerelease: vec![]
            })
        );
    }

    #[test]
    fn normalize_cases() {
        assert_eq!(normalize_semver_version("1.2"), "1.2.0");
        assert_eq!(normalize_semver_version(" 1.2.3+meta"), "1.2.3");
        assert_eq!(normalize_semver_version("1.2-rc.1"), "1.2.0-rc.1");
        assert_eq!(normalize_semver_version("1..2-x-y"), "1.2.0-x-y");
        assert_eq!(normalize_semver_version(""), "");
    }
}
