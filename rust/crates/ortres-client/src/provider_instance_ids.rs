//! Provider instance id derivation from a label, ported from
//! `packages/client-runtime/src/providerInstanceIds.ts`.

use std::collections::HashSet;

/// Limit the slug to 48 chars so the composed ProviderInstanceId fits its 64-char cap.
fn slugify_label(value: &str) -> String {
    let lowered = value.trim().to_lowercase();
    let mut slug = String::new();
    let mut in_gap = false;
    for ch in lowered.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            in_gap = false;
        } else if !in_gap {
            slug.push('_');
            in_gap = true;
        }
    }
    let slug = slug.trim_matches('_');
    slug.chars().take(48).collect()
}

/// `deriveInstanceId`.
pub fn derive_instance_id(driver: &str, label: &str) -> String {
    let slug = slugify_label(label);
    if slug.is_empty() {
        String::new()
    } else {
        format!("{driver}_{slug}")
    }
}

/// `deriveAvailableInstanceId`.
pub fn derive_available_instance_id(
    derive: impl Fn(&str) -> String,
    label: &str,
    existing: &HashSet<String>,
) -> String {
    let base = derive(label);
    if base.is_empty() || !existing.contains(&base) {
        return base;
    }
    let mut number: u64 = 2;
    loop {
        let suffix = format!("_{number}");
        let keep = 64usize.saturating_sub(suffix.len());
        // `base` is ASCII in practice; take chars so a non-ASCII driver cannot panic.
        let mut candidate: String = base.chars().take(keep).collect();
        candidate.push_str(&suffix);
        if !existing.contains(&candidate) {
            return candidate;
        }
        number += 1;
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use std::collections::HashSet;

    use super::{derive_available_instance_id, derive_instance_id};

    fn set(items: &[&str]) -> HashSet<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn derives_instance_ids_from_labels() {
        assert_eq!(
            derive_instance_id("codex", "My Work Account"),
            "codex_my_work_account"
        );
        assert_eq!(derive_instance_id("codex", "  --  "), "");
        assert_eq!(
            derive_instance_id("claudeAgent", "Ünïcode Lab!"),
            "claudeAgent_n_code_lab"
        );
        let sixty = "a".repeat(60);
        assert_eq!(
            derive_instance_id("acp", &sixty),
            format!("acp_{}", "a".repeat(48))
        );
        assert_eq!(derive_instance_id("x", "__a__b__"), "x_a_b");
        assert_eq!(derive_instance_id("x", ""), "");
        assert_eq!(derive_instance_id("x", "ABC 123"), "x_abc_123");
        let cut = format!("{} b", "a".repeat(47));
        assert_eq!(
            derive_instance_id("x", &cut),
            format!("x_{}_", "a".repeat(47))
        );
    }

    #[test]
    fn appends_the_first_free_suffix() {
        let existing = set(&["acpRegistry_gemini", "acpRegistry_gemini_2"]);
        assert_eq!(
            derive_available_instance_id(
                |label| format!("acpRegistry_{label}"),
                "gemini",
                &existing,
            ),
            "acpRegistry_gemini_3"
        );
    }

    #[test]
    fn keeps_collisions_under_the_length_cap() {
        let long = format!("acpRegistry_{}", "a".repeat(48));
        let existing = set(&[long.as_str()]);
        let derived = derive_available_instance_id(|_| long.clone(), "ignored", &existing);
        assert_eq!(derived, format!("{long}_2"));
        assert_eq!(derived.chars().count(), 62);

        let long2 = format!("acpRegistry_{}", "b".repeat(52));
        assert_eq!(long2.chars().count(), 64);
        let trimmed = format!("{}_2", &long2[..62]);
        let existing = set(&[long2.as_str(), trimmed.as_str()]);
        let derived = derive_available_instance_id(|_| long2.clone(), "ignored", &existing);
        assert_eq!(derived, format!("{}_3", &long2[..62]));
        assert_eq!(derived.chars().count(), 64);
    }

    #[test]
    fn handles_empty_bases_and_collisions() {
        assert_eq!(
            derive_available_instance_id(|_| String::new(), "x", &set(&[""])),
            ""
        );
        assert_eq!(
            derive_available_instance_id(
                |label| format!("acpRegistry_{label}"),
                "gemini",
                &HashSet::new(),
            ),
            "acpRegistry_gemini"
        );
        assert_eq!(
            derive_available_instance_id(
                |label| derive_instance_id("codex", label),
                "Work",
                &set(&["codex_work"]),
            ),
            "codex_work_2"
        );
    }
}
