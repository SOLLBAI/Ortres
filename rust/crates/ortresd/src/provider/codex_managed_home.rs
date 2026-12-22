#![allow(dead_code)]
//! Port of `apps/server/src/provider/CodexManagedHome.ts`.
//!
//! `home` is the user's home directory, which the TS `resolveCodexHomeLayout` reads itself.

use std::path::Path;

use crate::provider::drivers::codex_home_layout::{
    CodexHomeLayout, CodexSettings, resolve_codex_home_layout,
};

/// `resolveManagedCodexHomeLayout`. A blank `shadowHomePath` falls back to
/// `<stateDir>/providers/codex/<instanceId>/shadow`, except for the built-in `codex` instance,
/// which has no shadow home.
pub fn resolve_managed_codex_home_layout(
    state_dir: &str,
    instance_id: &str,
    config: &CodexSettings,
    home: &str,
) -> CodexHomeLayout {
    let trimmed_shadow = config.shadow_home_path.trim();
    let shadow_home_path = if !trimmed_shadow.is_empty() {
        trimmed_shadow.to_string()
    } else if instance_id == "codex" {
        String::new()
    } else {
        Path::new(state_dir)
            .join("providers")
            .join("codex")
            .join(instance_id)
            .join("shadow")
            .to_string_lossy()
            .into_owned()
    };
    let settings = CodexSettings {
        home_path: config.home_path.clone(),
        shadow_home_path,
    };
    resolve_codex_home_layout(&settings, home)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_built_in_codex_instance_has_no_shadow_home_by_default() {
        let config = CodexSettings {
            home_path: String::new(),
            shadow_home_path: "   ".to_string(),
        };
        let layout = resolve_managed_codex_home_layout("/state", "codex", &config, "/home/user");
        let direct = resolve_codex_home_layout(
            &CodexSettings {
                home_path: String::new(),
                shadow_home_path: String::new(),
            },
            "/home/user",
        );
        assert_eq!(layout, direct);
    }

    #[test]
    fn an_explicit_shadow_home_is_trimmed_and_used() {
        let config = CodexSettings {
            home_path: String::new(),
            shadow_home_path: "  /custom/shadow  ".to_string(),
        };
        let layout = resolve_managed_codex_home_layout("/state", "codex", &config, "/home/user");
        let expected = resolve_codex_home_layout(
            &CodexSettings {
                home_path: String::new(),
                shadow_home_path: "/custom/shadow".to_string(),
            },
            "/home/user",
        );
        assert_eq!(layout, expected);
    }
}
