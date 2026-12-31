//! What the server says about provider updates: `ProviderUpdateLaunchNotification.logic.ts`
//! over the `providers` of the server's config.

use std::collections::HashSet;

use serde_json::Value;

use super::strings;

fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer)?.as_str()
}

fn driver(provider: &Value) -> &str {
    text(provider, "/driver").unwrap_or_default()
}

fn state(provider: &Value) -> Option<&str> {
    text(provider, "/updateState/status")
}

fn finished_at(provider: &Value) -> &str {
    text(provider, "/updateState/finishedAt").unwrap_or_default()
}

/// `PROVIDER_DISPLAY_NAMES`.
pub fn name(driver: &str) -> &str {
    match driver {
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claudeAgent" => "Claude",
        "cursor" => "Cursor",
        "grok" => "Grok",
        "fx" => "fx",
        "kiro" => "Kiro",
        "muse" => "Muse Code",
        "acpRegistry" => "ACP Registry",
        "pi" => "Pi",
        "omp" => "OMP",
        "opencode" => "OpenCode",
        other => other,
    }
}

fn names(providers: &[&Value]) -> String {
    let names: Vec<&str> = providers
        .iter()
        .map(|provider| name(driver(provider)))
        .collect();
    match names.as_slice() {
        [] => String::new(),
        [only] => (*only).to_owned(),
        [first, second] => strings::AND
            .replace("{first}", first)
            .replace("{second}", second),
        [rest @ .., last] => strings::AND_LAST
            .replace("{items}", &rest.join(", "))
            .replace("{last}", last),
    }
}

fn outdated(provider: &Value) -> bool {
    provider.get("enabled") == Some(&Value::Bool(true))
        && !matches!(
            text(provider, "/compatibilityAdvisory/latestVersionStatus"),
            Some("broken" | "unsupported")
        )
        && text(provider, "/versionAdvisory/status") == Some("behind_latest")
        && text(provider, "/versionAdvisory/latestVersion").is_some()
}

fn running(provider: &Value) -> bool {
    matches!(state(provider), Some("queued" | "running"))
}

fn updatable(provider: &Value) -> Option<&str> {
    (provider.pointer("/versionAdvisory/canUpdate") == Some(&Value::Bool(true)))
        .then(|| text(provider, "/versionAdvisory/updateCommand"))
        .flatten()
}

/// One entry for each driver: its default instance, else the last listed.
fn one_per_driver<'a>(providers: impl Iterator<Item = &'a Value>) -> Vec<&'a Value> {
    let mut chosen: Vec<&Value> = Vec::new();
    for provider in providers {
        match chosen
            .iter_mut()
            .find(|held| driver(held) == driver(provider))
        {
            Some(held) if text(held, "/instanceId") != Some(driver(provider)) => *held = provider,
            Some(_) => {}
            None => chosen.push(provider),
        }
    }
    chosen
}

/// A provider the user can update with one press.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub driver: String,
    pub instance_id: String,
}

/// The outdated providers that one command each brings up to date.
pub fn candidates(providers: &[Value]) -> Vec<Candidate> {
    one_per_driver(providers.iter().filter(|provider| outdated(provider)))
        .into_iter()
        .filter(|candidate| !running(candidate) && updatable(candidate).is_some())
        .filter(|candidate| {
            let commands: HashSet<Option<&str>> = providers
                .iter()
                .filter(|other| driver(other) == driver(candidate) && outdated(other))
                .map(updatable)
                .collect();
            commands.len() == 1 && !commands.contains(&None)
        })
        .map(|candidate| Candidate {
            driver: driver(candidate).to_owned(),
            instance_id: text(candidate, "/instanceId")
                .unwrap_or_default()
                .to_owned(),
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Loading,
    Warning,
    Error,
    Success,
}

/// The sidebar's notice about the latest update.
#[derive(Clone, Debug, PartialEq)]
pub struct Pill {
    pub tone: Tone,
    pub title: String,
    pub description: String,
    /// What dismissing it remembers; empty while an update runs.
    pub dismiss: Vec<String>,
}

fn result_key(provider: &Value) -> String {
    format!(
        "{}:{}:{}:{}",
        state(provider).unwrap_or_default(),
        driver(provider),
        finished_at(provider),
        text(provider, "/updateState/message").unwrap_or_default()
    )
}

fn restart_notice(provider: &Value) -> Option<&str> {
    let installed = text(provider, "/installedVersion")?;
    let serving = text(provider, "/version")?;
    (state(provider) == Some("succeeded") && installed != serving)
        .then(|| text(provider, "/updateState/message"))
        .flatten()
}

fn versioned(version: &str) -> String {
    if version.starts_with('v') {
        version.to_owned()
    } else {
        format!("v{version}")
    }
}

fn filled(one: &str, many: &str, held: &[&Value]) -> String {
    match held {
        [only] => one.replace("{provider}", name(driver(only))),
        _ => many.replace("{count}", &held.len().to_string()),
    }
}

fn finished_pill(tone: Tone, held: &[&Value]) -> Pill {
    let (title, description) = match tone {
        Tone::Error => {
            let version = held
                .first()
                .and_then(|only| text(only, "/versionAdvisory/latestVersion"));
            let title = match (held, version) {
                ([only], Some(version)) => strings::UPDATE_FAILED_VERSION
                    .replace("{provider}", name(driver(only)))
                    .replace("{version}", &versioned(version)),
                _ => filled(strings::UPDATE_FAILED, strings::UPDATES_FAILED_COUNT, held),
            };
            let message = match held {
                [only] => text(only, "/updateState/message"),
                _ => None,
            };
            let description = message.map_or_else(
                || strings::FAILED_DESCRIPTION.replace("{providers}", &names(held)),
                str::to_owned,
            );
            (title, description)
        }
        Tone::Warning => {
            let outdated = if held.len() == 1 {
                strings::STILL_OUTDATED
            } else {
                strings::STILL_OUTDATED_MANY
            };
            (
                filled(strings::STILL_NEEDS, strings::STILL_NEED_MANY, held),
                outdated.replace("{providers}", &names(held)),
            )
        }
        Tone::Success | Tone::Loading => {
            let version = held.first().and_then(|only| {
                text(only, "/installedVersion").or_else(|| text(only, "/version"))
            });
            let title = match (held, version) {
                ([only], Some(version)) => strings::UPDATED_VERSION
                    .replace("{provider}", name(driver(only)))
                    .replace("{version}", &versioned(version)),
                _ => filled(strings::UPDATED, strings::UPDATED_MANY, held),
            };
            let mut notices: Vec<&str> = held
                .iter()
                .filter_map(|held| restart_notice(held))
                .collect();
            notices.dedup();
            let description = if notices.is_empty() {
                uses_updated(held.len()).to_owned()
            } else {
                notices.join("\n")
            };
            (title, description)
        }
    };
    let mut dismiss: Vec<String> = held.iter().map(|held| result_key(held)).collect();
    dismiss.sort();
    Pill {
        tone,
        title,
        description,
        dismiss,
    }
}

fn uses_updated(count: usize) -> &'static str {
    if count == 1 {
        strings::USES_UPDATED
    } else {
        strings::USES_UPDATED_MANY
    }
}

/// `getProviderUpdateSidebarPillView`: what runs now, else the newest result that finished
/// after `since` and was not dismissed.
pub fn pill(providers: &[Value], since: &str, dismissed: &HashSet<String>) -> Option<Pill> {
    let active = one_per_driver(providers.iter().filter(|provider| running(provider)));
    if !active.is_empty() {
        let progress = if active.len() == 1 {
            strings::IN_PROGRESS
        } else {
            strings::IN_PROGRESS_MANY
        };
        return Some(Pill {
            tone: Tone::Loading,
            title: filled(strings::UPDATING, strings::UPDATING_MANY, &active),
            description: progress.replace("{providers}", &names(&active)),
            dismiss: Vec::new(),
        });
    }
    let mut latest: Vec<&Value> = Vec::new();
    for provider in providers.iter().filter(|provider| {
        matches!(state(provider), Some("failed" | "unchanged" | "succeeded"))
            && !finished_at(provider).is_empty()
            && finished_at(provider) >= since
    }) {
        match latest
            .iter_mut()
            .find(|held| driver(held) == driver(provider))
        {
            Some(held) if finished_at(provider) >= finished_at(held) => *held = provider,
            Some(_) => {}
            None => latest.push(provider),
        }
    }
    latest.retain(|provider| !dismissed.contains(&result_key(provider)));
    [
        ("failed", Tone::Error),
        ("unchanged", Tone::Warning),
        ("succeeded", Tone::Success),
    ]
    .into_iter()
    .filter_map(|(status, tone)| {
        let held: Vec<&Value> = latest
            .iter()
            .copied()
            .filter(|provider| state(provider) == Some(status))
            .collect();
        let newest = held.iter().map(|held| finished_at(held)).max()?;
        Some((newest, finished_pill(tone, &held)))
    })
    // The newest result wins; on a tie the worse one, which is listed first.
    .reduce(|best, next| if next.0 > best.0 { next } else { best })
    .map(|(_, pill)| pill)
}

/// How one `server.updateProvider` ended: `Ok` with a note to add, or the reason it failed.
pub fn outcome(
    candidate: &Candidate,
    answer: Result<&Value, String>,
) -> Result<Option<String>, String> {
    let label = name(&candidate.driver);
    let value = match answer {
        Ok(value) => value,
        Err(reason) if reason.is_empty() => {
            return Err(format!("{label}: {}", strings::RUN_FAILED_LINE));
        }
        Err(reason) => return Err(format!("{label}: {reason}")),
    };
    let provider = value
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|provider| text(provider, "/instanceId") == Some(&candidate.instance_id));
    match provider {
        Some(provider) if state(provider) == Some("succeeded") => {
            Ok(restart_notice(provider).map(|notice| format!("{label}: {notice}")))
        }
        _ => {
            let message = provider.and_then(|provider| text(provider, "/updateState/message"));
            Err(format!(
                "{label}: {}",
                message.unwrap_or(strings::RUN_UNFINISHED)
            ))
        }
    }
}

/// `getProviderUpdateRunToastView`: whether all went well, the title and the lines below it.
pub fn summary(runs: &[Result<Option<String>, String>]) -> (bool, String, String) {
    let failed: Vec<&str> = runs
        .iter()
        .filter_map(|run| run.as_ref().err().map(String::as_str))
        .collect();
    let mut notes: Vec<&str> = runs
        .iter()
        .filter_map(|run| run.as_ref().ok()?.as_deref())
        .collect();
    notes.dedup();
    let total = runs.len();
    if failed.is_empty() {
        let title = if total == 1 {
            strings::PROVIDER_UPDATED.to_owned()
        } else {
            strings::UPDATED_MANY.replace("{count}", &total.to_string())
        };
        let description = if notes.is_empty() {
            uses_updated(total).to_owned()
        } else {
            notes.join("\n")
        };
        return (true, title, description);
    }
    let title = if failed.len() < total {
        strings::RUN_FAILED_SOME
            .replace("{failed}", &failed.len().to_string())
            .replace("{total}", &total.to_string())
    } else if total == 1 {
        strings::RUN_FAILED_ONE.to_owned()
    } else {
        strings::RUN_FAILED_ALL.to_owned()
    };
    let lines: Vec<&str> = failed.into_iter().chain(notes).collect();
    (false, title, lines.join("\n"))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
