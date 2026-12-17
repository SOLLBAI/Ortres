//! `ORTRES_`/`T3CODE_` environment aliases, ported from `packages/shared/src/ortresEnv.ts`.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::js_text::js_trim;

/// An environment as ordered pairs; `None` is a JavaScript `undefined` value.
pub type EnvList = Vec<(String, Option<String>)>;

const ORTRES_ENV_PREFIX: &str = "ORTRES_";
const T3CODE_ENV_PREFIX: &str = "T3CODE_";

static WARNED: AtomicBool = AtomicBool::new(false);

fn is_ortres_env_name(name: &str) -> bool {
    name.starts_with(ORTRES_ENV_PREFIX)
}

fn is_t3code_env_name(name: &str) -> bool {
    name.starts_with(T3CODE_ENV_PREFIX)
}

/// `T3CODE_PORT` -> `ORTRES_PORT`.
pub fn ortres_env_name(name: &str) -> String {
    format!(
        "{ORTRES_ENV_PREFIX}{}",
        name.get(T3CODE_ENV_PREFIX.len()..).unwrap_or("")
    )
}

/// `ORTRES_PORT` -> `T3CODE_PORT`.
pub fn legacy_env_name(name: &str) -> String {
    format!(
        "{T3CODE_ENV_PREFIX}{}",
        name.get(ORTRES_ENV_PREFIX.len()..).unwrap_or("")
    )
}

/// Test hook: forget that the one-time deprecation warning was emitted.
pub fn reset_ortres_env_warning() {
    WARNED.store(false, Ordering::SeqCst);
}

/// Reading `env[name]` as a defined string (`undefined` values read as `None`).
fn lookup<'a>(env: &'a EnvList, name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| key == name)
        .and_then(|(_, value)| value.as_deref())
}

/// `env[name] = value`: an existing key keeps its position, a new key is appended.
fn set(env: &mut EnvList, name: &str, value: Option<String>) {
    if let Some(pair) = env.iter_mut().find(|(key, _)| key == name) {
        pair.1 = value;
    } else {
        env.push((name.to_string(), value));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrtresEnvAliasResult {
    /// Legacy names whose new name was already set; the new value won.
    pub overridden: Vec<String>,
    /// Legacy names used with no new name; they were copied onto the new name.
    pub legacy_only: Vec<String>,
}

/// `applyOrtresEnvAliases`.
pub fn apply_ortres_env_aliases(
    env: &mut EnvList,
    warn: &mut dyn FnMut(&str),
) -> OrtresEnvAliasResult {
    let mut overridden: Vec<String> = Vec::new();
    let mut legacy_only: Vec<String> = Vec::new();

    // `Object.keys` snapshots: names appended during a loop are not visited by it.
    let names: Vec<String> = env.iter().map(|(name, _)| name.clone()).collect();
    for name in &names {
        if !is_ortres_env_name(name) {
            continue;
        }
        let Some(value) = lookup(env, name).map(str::to_string) else {
            continue;
        };
        let legacy = legacy_env_name(name);
        if let Some(existing) = lookup(env, &legacy)
            && existing != value
        {
            overridden.push(legacy.clone());
        }
        set(env, &legacy, Some(value));
    }

    let names: Vec<String> = env.iter().map(|(name, _)| name.clone()).collect();
    for name in &names {
        if !is_t3code_env_name(name) {
            continue;
        }
        let Some(value) = lookup(env, name).map(str::to_string) else {
            continue;
        };
        let alias = ortres_env_name(name);
        if lookup(env, &alias).is_some() {
            continue;
        }
        set(env, &alias, Some(value));
        legacy_only.push(name.clone());
    }

    if !legacy_only.is_empty() && !WARNED.swap(true, Ordering::SeqCst) {
        let examples: Vec<String> = legacy_only
            .iter()
            .take(3)
            .map(|name| format!("{name} -> {}", ortres_env_name(name)))
            .collect();
        warn(&format!(
            "T3CODE_* environment variables are deprecated and will be removed in a future release. Rename them to ORTRES_* (for example {}). The old names keep working for now.",
            examples.join(", ")
        ));
    }

    OrtresEnvAliasResult {
        overridden,
        legacy_only,
    }
}

/// `readConfiguredHome`: `ORTRES_HOME` if set, else `T3CODE_HOME`, trimmed; empty is `None`.
pub fn read_configured_home(env: &EnvList) -> Option<String> {
    let value = lookup(env, "ORTRES_HOME").or_else(|| lookup(env, "T3CODE_HOME"))?;
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::{
        EnvList, OrtresEnvAliasResult, apply_ortres_env_aliases, legacy_env_name, ortres_env_name,
        read_configured_home, reset_ortres_env_warning,
    };

    fn env(pairs: &[(&str, Option<&str>)]) -> EnvList {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.map(str::to_string)))
            .collect()
    }

    #[test]
    fn aliases_legacy_names_and_warns_once() {
        reset_ortres_env_warning();
        let mut warnings: Vec<String> = Vec::new();
        let mut current = env(&[
            ("PATH", Some("/bin")),
            ("ORTRES_PORT", Some("1")),
            ("T3CODE_PORT", Some("2")),
            ("T3CODE_A", Some("a")),
            ("T3CODE_B", Some("b")),
            ("T3CODE_C", Some("c")),
            ("T3CODE_D", Some("d")),
            ("ORTRES_X", Some("x")),
            ("T3CODE_X", Some("x")),
            ("ORTRES_U", None),
            ("T3CODE_U", Some("u")),
        ]);
        let result = apply_ortres_env_aliases(&mut current, &mut |message| {
            warnings.push(message.to_string())
        });
        assert_eq!(
            result,
            OrtresEnvAliasResult {
                overridden: vec!["T3CODE_PORT".to_string()],
                legacy_only: vec![
                    "T3CODE_A".to_string(),
                    "T3CODE_B".to_string(),
                    "T3CODE_C".to_string(),
                    "T3CODE_D".to_string(),
                    "T3CODE_U".to_string(),
                ],
            }
        );
        assert_eq!(
            current,
            env(&[
                ("PATH", Some("/bin")),
                ("ORTRES_PORT", Some("1")),
                ("T3CODE_PORT", Some("1")),
                ("T3CODE_A", Some("a")),
                ("T3CODE_B", Some("b")),
                ("T3CODE_C", Some("c")),
                ("T3CODE_D", Some("d")),
                ("ORTRES_X", Some("x")),
                ("T3CODE_X", Some("x")),
                ("ORTRES_U", Some("u")),
                ("T3CODE_U", Some("u")),
                ("ORTRES_A", Some("a")),
                ("ORTRES_B", Some("b")),
                ("ORTRES_C", Some("c")),
                ("ORTRES_D", Some("d")),
            ])
        );
        assert_eq!(
            warnings,
            [
                "T3CODE_* environment variables are deprecated and will be removed in a future release. Rename them to ORTRES_* (for example T3CODE_A -> ORTRES_A, T3CODE_B -> ORTRES_B, T3CODE_C -> ORTRES_C). The old names keep working for now."
            ]
        );

        let mut second = env(&[("T3CODE_Z", Some("z"))]);
        let result = apply_ortres_env_aliases(&mut second, &mut |message| {
            warnings.push(message.to_string())
        });
        assert_eq!(
            result,
            OrtresEnvAliasResult {
                overridden: Vec::new(),
                legacy_only: vec!["T3CODE_Z".to_string()],
            }
        );
        assert_eq!(
            second,
            env(&[("T3CODE_Z", Some("z")), ("ORTRES_Z", Some("z"))])
        );
        assert_eq!(warnings.len(), 1);

        reset_ortres_env_warning();
        let mut third = env(&[("T3CODE_Z", Some("z"))]);
        apply_ortres_env_aliases(&mut third, &mut |message| {
            warnings.push(message.to_string())
        });
        assert_eq!(warnings.len(), 2);
        assert_eq!(
            warnings[1],
            "T3CODE_* environment variables are deprecated and will be removed in a future release. Rename them to ORTRES_* (for example T3CODE_Z -> ORTRES_Z). The old names keep working for now."
        );

        let mut home = env(&[("ORTRES_HOME", Some("/h"))]);
        let result =
            apply_ortres_env_aliases(&mut home, &mut |message| warnings.push(message.to_string()));
        assert_eq!(
            result,
            OrtresEnvAliasResult {
                overridden: Vec::new(),
                legacy_only: Vec::new(),
            }
        );
        assert_eq!(
            home,
            env(&[("ORTRES_HOME", Some("/h")), ("T3CODE_HOME", Some("/h"))])
        );
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn env_name_aliases() {
        assert_eq!(ortres_env_name("T3CODE_PORT"), "ORTRES_PORT");
        assert_eq!(legacy_env_name("ORTRES_PORT"), "T3CODE_PORT");
    }

    #[test]
    fn configured_home_cases() {
        assert_eq!(
            read_configured_home(&env(&[
                ("ORTRES_HOME", Some(" /a ")),
                ("T3CODE_HOME", Some("/b")),
            ])),
            Some("/a".to_string())
        );
        assert_eq!(
            read_configured_home(&env(&[("T3CODE_HOME", Some("/b"))])),
            Some("/b".to_string())
        );
        assert_eq!(
            read_configured_home(&env(&[
                ("ORTRES_HOME", Some("  ")),
                ("T3CODE_HOME", Some("/b")),
            ])),
            None
        );
        assert_eq!(read_configured_home(&env(&[])), None);
        assert_eq!(
            read_configured_home(&env(&[
                ("ORTRES_HOME", None),
                ("T3CODE_HOME", Some(" /c\n")),
            ])),
            Some("/c".to_string())
        );
    }
}
