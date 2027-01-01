use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

use crate::semver::compare_semver_versions;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProviderModel {
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    pub is_custom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_legacy: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_text_generation: Option<bool>,
    pub capabilities: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProviderUpdateRequiredModel {
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub badge: Option<String>,
    pub min_version: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_map: Option<BTreeMap<String, Option<String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_suffixes: Option<BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<BTreeMap<String, u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_context_window_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCodeCompatibility {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_version_exclusive: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeCatalogModel {
    pub model: ServerProviderModel,
    pub runtime: ClaudeCodeProfile,
    pub compatibility: ClaudeCodeCompatibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeModelCatalog {
    pub models: Vec<ClaudeCatalogModel>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeModelInfo {
    pub value: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub supports_effort: Option<bool>,
    #[serde(default)]
    pub supported_effort_levels: Option<Vec<String>>,
    #[serde(default)]
    pub resolved_model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeVersionChannel {
    pub latest_version: Option<String>,
    pub update_command: Option<String>,
}

pub const CLAUDE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

pub fn custom_model_slugs(custom_models: &Value) -> Vec<String> {
    let arr = match custom_models.as_array() {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in arr {
        let slug_opt = if let Some(s) = entry.as_str() {
            Some(s.to_owned())
        } else if let Some(obj) = entry.as_object() {
            obj.get("slug")
                .and_then(|v| v.as_str())
                .map(|s| s.to_owned())
        } else {
            None
        };
        if let Some(slug) = slug_opt {
            let trimmed = slug.trim().to_owned();
            if trimmed.is_empty() || seen.contains(&trimmed) {
                continue;
            }
            seen.insert(trimmed.clone());
            out.push(trimmed);
        }
    }
    out
}

pub fn strip_claude_context_window_suffix(value: &str) -> String {
    // JS: value.replace(/\[[^\]]*\]$/, "").trim()
    // But spec textual: ends with ], k = after previous ] or 0, if '[' in v[k..len-1] cut at first '['
    // For "x[1m] " : does NOT end with ] before trim, so no cut, then trim keeps "x[1m]"
    // Implementation: first check raw ends with ']'? No, TS does replace on raw then trim. So "x[1m] " -> replace matches "[1m]" at end before space? No, because space after ], so replace does not match. Then trim -> "x[1m]" kept.
    // So we need to check if value (not trimmed) ends with pattern \[[^\]]*\] ?
    // However spec says: if v ends with ], let k be index just after previous ] before final one (or 0), if '[' in v[k..len-1] cut at first '['. Then trim.
    // For "x[1m] " (with space), v does NOT end with ']', so should return "x[1m]" after trim? Let's check helper test expects "x[1m] " -> "x[1m]"
    // That means for "x[1m] ", we first trim? Or raw check fails, then we return trimmed raw "x[1m]"? The JS replace does: "x[1m] ".replace(/\[[^\]]*\]$/,"") -> no match because ends with space, then trim -> "x[1m]" . So returns "x[1m]".
    // So algorithm: if raw ends with ']'? For "x[1m] " raw ends with space, not ']', so no cut, then trim -> "x[1m]" . That's what we want.
    // For "a[b[c]" raw ends with ']', previous ]? There is none before? Actually "a[b[c]" has '[' at 1 and '[' at 3, ']' at 5. Previous ] before final is none, k=0, slice v[0..4] = "a[b[c" contains '[' at 1 (first), cut at 1 -> "a"
    // For "a]b[c]" raw "a]b[c]" ends with ']', previous ] is at 1 (first char after? Actually "a]b[c]" -> first ']' at 1, last at 5. k = after previous ] = 2. slice v[2..5] = "b[c" contains '[' at 3? Actually slice "b[c" -> '[' at index 1 of slice -> cut at k+bracket_idx = 2+1=3 -> "a]b"
    // So we need to work on original value? But JS replace only removes suffix [^]]*] at end. For "a]b[c]" -> suffix is "[c]" at end, replace removes it -> "a]b", same as spec.
    // For "a[b[c]" -> suffix "[c]" at end, replace -> "a[b" ? But expected "a" per spec? Let's see helper test expects "a[b[c]" -> "a". JS replace would give "a[b" not "a". So spec's textual k logic differs from pure suffix replace? Let's see: "a[b[c]" suffix "[c]" at end, replace -> "a[b". But spec expects "a". So spec textual overrides JS? Actually issue says strip is /\[[^\]]*\]$/ then trim. For "a[b[c]" that regex matches "[c]" at end, result "a[b". But helper test expects "a". So maybe helper test in issue combines two steps? Let's read helper tests: "a[b[c]" -> "a"; "x[1m] " -> "x[1m]" (it does not end with ] before trim); "a]b[c]" -> "a]b"; "plain" -> "plain".
    // For "a[b[c]" -> "a": if we apply replace repeatedly? No. If we apply k logic: v="a[b[c]", ends with ], previous ] none, k=0, slice v[0..5] = "a[b[c" (len 6, final ] excluded) contains '[' at 1, cut at first '[' -> "a". So helper expects that behavior, not just suffix replace.
    // So issue says strip is /\[[^\]]*\]$/ then trim, but helper expects "a[b[c]" -> "a", which would be iterative removal? Let's check JS: "a[b[c]".replace(/\[[^\]]*\]$/,"") -> "a[b". Then trim -> "a[b". Not "a". So helper "a[b[c]"->"a" suggests they did not mean simple suffix replace but the k logic which removes from first '[' after previous ].
    // So we implement k logic on trimmed? For "x[1m] " test expects "x[1m]" . If we implement k logic on raw, raw "x[1m] " does not end with ], so no cut, then trim -> "x[1m]" matches expected. Good.
    // So implement: if raw does NOT end with ']' after trimming trailing spaces? Wait raw "x[1m] " ends with space, not ']'. So we check if trimmed ends with ']'? For "x[1m] " trimmed ends with ']'? Actually trimmed "x[1m]" ends with ']', so would cut to "x" if we then apply k logic, but expected is "x[1m]". So we must NOT cut when original had trailing space? The JS behavior for "x[1m] " is to keep "[1m]". That is because replace checks raw ends with ] (it doesn't, because space), then trim keeps it. So to match both expectations, we need to check raw ends with ']'? Let's test each:
    // - "a[b[c]" raw ends with ']' -> cut -> "a" matches helper.
    // - "x[1m] " raw ends with ' ' not ']' -> no cut -> trimmed "x[1m]" matches helper.
    // - "a]b[c]" raw ends with ']' -> cut -> "a]b" matches helper.
    // So algorithm: if !raw.ends_with(']') -> return raw trimmed (no cut). Else apply k logic to raw (not trimmed), then trim result.
    let raw = value;
    if !raw.ends_with(']') {
        return raw
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_owned();
    }
    // raw ends with ]
    let v = raw;
    let last_close = v.rfind(']').unwrap_or(0);
    let before_last = &v[..last_close];
    let prev_close = before_last.rfind(']').map(|i| i + 1).unwrap_or(0);
    let k = prev_close;
    let slice = &v[k..v.len() - 1];
    if let Some(bracket_idx) = slice.find('[') {
        let cut_at = k + bracket_idx;
        let cut = &v[..cut_at];
        return cut
            .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
            .to_owned();
    }
    v.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .to_owned()
}

pub fn strip_claude_backend_decoration(wire_model: &str) -> String {
    let mut s = wire_model.to_owned();
    if s.starts_with("anthropic.") {
        s = s["anthropic.".len()..].to_owned();
    } else if let Some(first_dot) = s.find('.') {
        let prefix = &s[..first_dot];
        let rest = &s[first_dot + 1..];
        if !prefix.is_empty()
            && prefix.chars().all(|c| c.is_ascii_lowercase() || c == '-')
            && rest.starts_with("anthropic.")
        {
            s = rest["anthropic.".len()..].to_owned();
        }
    }
    if let Some(idx) = s.rfind("-v") {
        let after = &s[idx + 2..];
        let mut parts = after.split(':');
        let first = parts.next().unwrap_or("");
        let second = parts.next();
        let third = parts.next();
        if third.is_none()
            && !first.is_empty()
            && first.chars().all(|c| c.is_ascii_digit())
            && second.is_none_or(|sec| !sec.is_empty() && sec.chars().all(|c| c.is_ascii_digit()))
        {
            s.truncate(idx);
        }
    }
    if let Some(at_idx) = s.rfind('@') {
        s.truncate(at_idx);
    }
    s
}

pub fn resolve_claude_catalog_model<'a>(
    catalog: &'a ClaudeModelCatalog,
    slug_or_alias: Option<&str>,
) -> Option<&'a ClaudeCatalogModel> {
    let v = slug_or_alias?;
    let trimmed = v.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if trimmed.is_empty() {
        return None;
    }
    if let Some(m) = catalog.models.iter().find(|e| e.model.slug == trimmed) {
        return Some(m);
    }
    let lower = trimmed.to_lowercase();
    catalog.models.iter().find(|e| {
        e.model
            .aliases
            .as_ref()
            .is_some_and(|aliases| aliases.iter().any(|a| a.to_lowercase() == lower))
    })
}

pub fn resolve_claude_model_slug(catalog: &ClaudeModelCatalog, slug_or_alias: &str) -> String {
    resolve_claude_catalog_model(catalog, Some(slug_or_alias))
        .map(|m| m.model.slug.clone())
        .unwrap_or_else(|| slug_or_alias.to_owned())
}

pub fn resolve_claude_reported_model_slug(catalog: &ClaudeModelCatalog, reported: &str) -> String {
    if let Some(m) = resolve_claude_catalog_model(catalog, Some(reported)) {
        return m.model.slug.clone();
    }
    if reported.len() >= 9 {
        let bytes = reported.as_bytes();
        let dash_pos = reported.len() - 9;
        if bytes[dash_pos] == b'-' {
            let suffix = &reported[dash_pos + 1..];
            if suffix.len() == 8 && suffix.chars().all(|c| c.is_ascii_digit()) {
                let trimmed = &reported[..dash_pos];
                if let Some(m) = resolve_claude_catalog_model(catalog, Some(trimmed)) {
                    return m.model.slug.clone();
                }
            }
        }
    }
    reported.to_owned()
}

pub fn with_claude_code_model_routes(
    catalog: &ClaudeModelCatalog,
    reported: &[ClaudeModelInfo],
) -> ClaudeModelCatalog {
    let mut api_models: Vec<(String, String)> = Vec::new();
    let mut seen_slugs = HashSet::new();
    for info in reported {
        if info.value == "default" {
            continue;
        }
        let wire = strip_claude_context_window_suffix(
            info.resolved_model.as_deref().unwrap_or(&info.value),
        );
        let first_party = strip_claude_backend_decoration(&wire);
        if first_party == wire {
            continue;
        }
        if let Some(entry) = resolve_claude_catalog_model(catalog, Some(&first_party)) {
            let slug = entry.model.slug.clone();
            if seen_slugs.contains(&slug) {
                continue;
            }
            seen_slugs.insert(slug.clone());
            let api_val = strip_claude_context_window_suffix(&info.value);
            api_models.push((slug, api_val));
        }
    }
    if api_models.is_empty() {
        return catalog.clone();
    }
    let map: BTreeMap<String, String> = api_models.into_iter().collect();
    let mut new_models = Vec::new();
    for mut m in catalog.models.clone() {
        if let Some(api) = map.get(&m.model.slug) {
            m.api_model = Some(api.clone());
        }
        new_models.push(m);
    }
    ClaudeModelCatalog { models: new_models }
}

pub fn claude_reported_models(
    catalog: &ClaudeModelCatalog,
    custom_models: &Value,
    reported: Option<&[ClaudeModelInfo]>,
) -> Vec<ServerProviderModel> {
    let reported = match reported {
        Some(r) if !r.is_empty() => r,
        _ => return Vec::new(),
    };
    let custom_slugs = custom_model_slugs(custom_models);
    let mut known: HashSet<String> = HashSet::new();
    for entry in &catalog.models {
        known.insert(strip_claude_context_window_suffix(&entry.model.slug).to_lowercase());
        if let Some(aliases) = &entry.model.aliases {
            for a in aliases {
                known.insert(strip_claude_context_window_suffix(a).to_lowercase());
            }
        }
    }
    for cs in &custom_slugs {
        known.insert(strip_claude_context_window_suffix(cs).to_lowercase());
    }
    let mut out = Vec::new();
    for info in reported {
        let slug = info.value.trim().to_owned();
        if slug.is_empty() || slug == "default" {
            continue;
        }
        let alias_id = strip_claude_context_window_suffix(&slug).to_lowercase();
        let resolved_id = info
            .resolved_model
            .as_deref()
            .map(|id| strip_claude_context_window_suffix(id).to_lowercase())
            .filter(|id| !id.is_empty());
        let primary_id = resolved_id.as_ref().unwrap_or(&alias_id);
        if primary_id.is_empty() || known.contains(primary_id) {
            continue;
        }
        // The catalog sends a family alias to its own model, so this one goes by its resolved id.
        let slug = match info.resolved_model.as_deref() {
            Some(resolved) if known.contains(&alias_id) => resolved.trim().to_owned(),
            _ => slug,
        };
        known.insert(primary_id.clone());
        if !alias_id.is_empty() {
            known.insert(alias_id);
        }
        let name = {
            let dn = info.display_name.trim();
            if dn.is_empty() {
                slug.clone()
            } else {
                dn.to_owned()
            }
        };
        let capabilities = if info.supports_effort != Some(true)
            || info
                .supported_effort_levels
                .as_ref()
                .is_none_or(|v| v.is_empty())
        {
            serde_json::json!({"optionDescriptors":[]})
        } else {
            let levels = match info.supported_effort_levels.as_ref() {
                Some(l) => l,
                None => {
                    unreachable!("checked non-empty above");
                }
            };
            let mut options =
                vec![serde_json::json!({"id":"default","label":"Default","isDefault":true})];
            for lvl in levels {
                let label = match lvl.as_str() {
                    "low" => "Low",
                    "medium" => "Medium",
                    "high" => "High",
                    "xhigh" => "Extra High",
                    "max" => "Max",
                    _ => lvl.as_str(),
                };
                options.push(serde_json::json!({"id":lvl,"label":label}));
            }
            serde_json::json!({"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":options}]})
        };
        out.push(ServerProviderModel {
            slug,
            name,
            short_name: None,
            sub_provider: None,
            aliases: None,
            badge: None,
            is_custom: false,
            is_default: None,
            is_legacy: None,
            supports_text_generation: None,
            capabilities: Some(capabilities),
        });
    }
    out
}

fn is_version_supported(compat: &ClaudeCodeCompatibility, version: Option<&str>) -> bool {
    if compat.min_version.is_none() && compat.max_version_exclusive.is_none() {
        return true;
    }
    let ver = match version {
        Some(v)
            if !v
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .is_empty() =>
        {
            v
        }
        _ => return false,
    };
    if let Some(min) = &compat.min_version
        && compare_semver_versions(ver, min) == std::cmp::Ordering::Less
    {
        return false;
    }
    if let Some(max) = &compat.max_version_exclusive
        && compare_semver_versions(ver, max) != std::cmp::Ordering::Less
    {
        return false;
    }
    true
}

pub fn resolve_claude_models_for_version(
    catalog: &ClaudeModelCatalog,
    version: Option<&str>,
) -> Vec<ServerProviderModel> {
    let v = match version {
        Some(s)
            if s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .is_empty() =>
        {
            None
        }
        other => other,
    };
    catalog
        .models
        .iter()
        .filter(|m| is_version_supported(&m.compatibility, v))
        .map(|m| m.model.clone())
        .collect()
}

pub fn resolve_claude_update_required_models(
    catalog: &ClaudeModelCatalog,
    version: Option<&str>,
) -> Vec<ServerProviderUpdateRequiredModel> {
    let ver = match version {
        Some(s)
            if !s
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .is_empty() =>
        {
            s
        }
        _ => return Vec::new(),
    };
    let mut out = Vec::new();
    for entry in &catalog.models {
        if entry.model.is_legacy == Some(true) {
            continue;
        }
        if let Some(min) = &entry.compatibility.min_version
            && compare_semver_versions(ver, min) == std::cmp::Ordering::Less
        {
            out.push(ServerProviderUpdateRequiredModel {
                slug: entry.model.slug.clone(),
                name: entry.model.name.clone(),
                badge: entry.model.badge.clone(),
                min_version: min.clone(),
            });
        }
    }
    out
}

const HOMEBREW_STABLE_CASK_UPDATE_COMMAND: &str = "brew upgrade --cask claude-code";
const HOMEBREW_LATEST_CASK_SWITCH_COMMAND: &str =
    "brew uninstall --cask claude-code && brew install --cask claude-code@latest";

pub fn format_claude_version_upgrade_message(
    catalog: &ClaudeModelCatalog,
    version: Option<&str>,
    channel: Option<&ClaudeVersionChannel>,
) -> Option<String> {
    let v_opt = match version {
        Some(s)
            if !s
                .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                .is_empty() =>
        {
            Some(s)
        }
        Some(_) => None,
        None => None,
    };
    let mut candidates: Vec<&ClaudeCatalogModel> = catalog
        .models
        .iter()
        .filter(|e| {
            if let Some(min) = &e.compatibility.min_version {
                match v_opt {
                    None => true,
                    Some(v) => compare_semver_versions(v, min) == std::cmp::Ordering::Less,
                }
            } else {
                false
            }
        })
        .collect();
    candidates.sort_by(|a, b| {
        compare_semver_versions(
            a.compatibility.min_version.as_deref().unwrap_or(""),
            b.compatibility.min_version.as_deref().unwrap_or(""),
        )
    });
    let unavailable = candidates.first()?;
    let min_version = unavailable.compatibility.min_version.as_ref()?;
    let version_label = match v_opt {
        Some(v) => format!("v{v}"),
        None => "the installed version".to_owned(),
    };
    let latest = channel
        .as_ref()
        .and_then(|c| c.latest_version.as_ref())
        .and_then(|s| {
            let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
            if t.is_empty() {
                None
            } else {
                Some(t.to_owned())
            }
        });
    if let Some(latest_ver) = latest
        && compare_semver_versions(&latest_ver, min_version) == std::cmp::Ordering::Less
    {
        let too_old = format!(
            "Claude Code {version_label} is too old for {}, which needs v{min_version} or newer",
            unavailable.model.name
        );
        let is_brew = channel
            .as_ref()
            .and_then(|c| c.update_command.as_ref())
            .is_some_and(|cmd| cmd == HOMEBREW_STABLE_CASK_UPDATE_COMMAND);
        if is_brew {
            return Some(format!(
                "{too_old}, but the claude-code Homebrew cask only has v{latest_ver}. Switch to the claude-code@latest cask: {HOMEBREW_LATEST_CASK_SWITCH_COMMAND}"
            ));
        } else {
            return Some(format!(
                "{too_old}, but the newest version this install can update to is v{latest_ver}. Install Claude Code another way or wait for a newer release."
            ));
        }
    }
    Some(format!(
        "Claude Code {version_label} is too old for {}. Upgrade to v{min_version} or newer to access it.",
        unavailable.model.name
    ))
}

pub fn scope_claude_upgrade_message_to_channel(
    catalog: &ClaudeModelCatalog,
    message: Option<&str>,
    version: Option<&str>,
    version_advisory: Option<&ClaudeVersionChannel>,
) -> Option<String> {
    let msg = message?;
    let advisory = version_advisory?;
    let latest = advisory.latest_version.as_ref().and_then(|s| {
        let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if t.is_empty() { None } else { Some(t) }
    });
    if latest.is_none() {
        return Some(msg.to_owned());
    }
    let base = format_claude_version_upgrade_message(catalog, version, None);
    if base.as_deref() != Some(msg) {
        return Some(msg.to_owned());
    }
    let m = format_claude_version_upgrade_message(catalog, version, Some(advisory));
    if let Some(new_msg) = m {
        Some(new_msg)
    } else {
        Some(msg.to_owned())
    }
}

pub fn normalize_claude_catalog_effort(
    catalog: &ClaudeModelCatalog,
    effort: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    let e = effort?;
    if e.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
        .is_empty()
    {
        return None;
    }
    if let Some(m) = model
        && let Some(entry) = resolve_claude_catalog_model(catalog, Some(m))
        && let Some(map) = &entry.runtime.effort_map
        && map.contains_key(e)
    {
        return map.get(e).and_then(|v| v.clone());
    }
    Some(e.to_owned())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog() -> ClaudeModelCatalog {
        let s = r#"{"models":[{"model":{"slug":"claude-opus-5-5","name":"Claude Opus 5.5","aliases":["opus","opus-5.5","claude-opus-5.5"],"badge":"new","isCustom":false,"isDefault":true,"capabilities":{"optionDescriptors":[]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null},"fixedContextWindowTokens":1000000},"compatibility":{"minVersion":"2.1.280"}},{"model":{"slug":"claude-fable-5-2","name":"Claude Fable 5.2","aliases":["fable","fable-5.2","claude-fable-5.2"],"isCustom":false,"capabilities":{"optionDescriptors":[]}},"runtime":{"effortMap":{"ultracode":"xhigh","ultrathink":null}},"compatibility":{"minVersion":"2.1.321"}},{"model":{"slug":"claude-fable-5-1","name":"Claude Fable 5.1","aliases":["fable-5.1"],"isCustom":false,"isLegacy":true,"capabilities":{"optionDescriptors":[]}},"runtime":{},"compatibility":{"minVersion":"2.1.257","maxVersionExclusive":"2.2.0"}},{"model":{"slug":"claude-opus-4-6","name":"Claude Opus 4.6","aliases":["opus-4.6","claude-opus-4-6-20251117"],"isCustom":false,"isLegacy":true,"capabilities":{"optionDescriptors":[]}},"runtime":{"effortMap":{"ultrathink":null}},"compatibility":{}},{"model":{"slug":"claude-sonnet-4-6","name":"Claude Sonnet 4.6","isCustom":false,"isLegacy":true,"capabilities":null},"runtime":{"effortMap":{"max":"high"}},"compatibility":{}}]}"#;
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn resolve() {
        let c = catalog();
        let cases_some = vec![
            ("claude-opus-5-5", Some("claude-opus-5-5")),
            (" OPUS ", Some("claude-opus-5-5")),
            ("Opus-5.5", Some("claude-opus-5-5")),
            ("claude-opus-5-5 ", Some("claude-opus-5-5")),
            ("fable", Some("claude-fable-5-2")),
        ];
        for (input, expected) in cases_some {
            let r = resolve_claude_catalog_model(&c, Some(input));
            assert_eq!(
                r.map(|m| m.model.slug.as_str()),
                expected,
                "input {}",
                input
            );
        }
        let cases_none = vec!["CLAUDE-OPUS-5-5", "", "sonnet"];
        for input in cases_none {
            assert!(
                resolve_claude_catalog_model(&c, Some(input)).is_none(),
                "expected None for {}",
                input
            );
        }
        assert!(resolve_claude_catalog_model(&c, None).is_none());

        assert_eq!(resolve_claude_model_slug(&c, "opus"), "claude-opus-5-5");
        assert_eq!(resolve_claude_model_slug(&c, "nope"), "nope");
    }

    #[test]
    fn reported_slug() {
        let c = catalog();
        assert_eq!(
            resolve_claude_reported_model_slug(&c, "claude-opus-4-6-20251117"),
            "claude-opus-4-6"
        );
        assert_eq!(
            resolve_claude_reported_model_slug(&c, "claude-opus-5-5-20260101"),
            "claude-opus-5-5"
        );
        assert_eq!(
            resolve_claude_reported_model_slug(&c, "claude-fable-5-2-2026"),
            "claude-fable-5-2-2026"
        );
        assert_eq!(
            resolve_claude_reported_model_slug(&c, "x-12345678"),
            "x-12345678"
        );
    }

    #[test]
    fn routes() {
        let c = catalog();
        let reported = vec![
            ClaudeModelInfo {
                value: "default".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("us.anthropic.claude-sonnet-4-6-v1".to_owned()),
            },
            ClaudeModelInfo {
                value: "opus".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("us.anthropic.claude-opus-5-5-v1:0".to_owned()),
            },
            ClaudeModelInfo {
                value: "claude-fable-5-2[1m]".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "fable-alias".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("claude-fable-5-2@20260101[1m]".to_owned()),
            },
            ClaudeModelInfo {
                value: "second-opus".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("anthropic.claude-opus-5-5".to_owned()),
            },
            ClaudeModelInfo {
                value: "custom".to_owned(),
                display_name: "".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("global.anthropic.claude-opus-4-6-v2".to_owned()),
            },
        ];
        let routed = with_claude_code_model_routes(&c, &reported);
        let mut map = std::collections::HashMap::new();
        for m in &routed.models {
            if let Some(api) = &m.api_model {
                map.insert(m.model.slug.clone(), api.clone());
            }
        }
        assert_eq!(map.get("claude-opus-5-5"), Some(&"opus".to_owned()));
        assert_eq!(map.get("claude-fable-5-2"), Some(&"fable-alias".to_owned()));
        assert_eq!(map.get("claude-opus-4-6"), Some(&"custom".to_owned()));
        assert!(!map.contains_key("claude-fable-5-1"));
        assert!(!map.contains_key("claude-sonnet-4-6"));

        let solo = vec![ClaudeModelInfo {
            value: "opus".to_owned(),
            display_name: "".to_owned(),
            supports_effort: None,
            supported_effort_levels: None,
            resolved_model: Some("claude-opus-5-5".to_owned()),
        }];
        let routed2 = with_claude_code_model_routes(&c, &solo);
        assert_eq!(routed2.models.len(), c.models.len());
        assert!(routed2.models.iter().all(|m| m.api_model.is_none()));
    }

    #[test]
    fn reported_models() {
        let c = catalog();
        let custom = json!(["my-model", {"slug":" Other "}, {"name":"x"}, 5]);
        let reported = vec![
            ClaudeModelInfo {
                value: "default".to_owned(),
                display_name: "Default".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "opus".to_owned(),
                display_name: "Opus".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "claude-opus-5-5[1m]".to_owned(),
                display_name: "Opus 1M".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: " claude-new-6 ".to_owned(),
                display_name: "  ".to_owned(),
                supports_effort: Some(true),
                supported_effort_levels: Some(vec![
                    "low".to_owned(),
                    "high".to_owned(),
                    "ultra".to_owned(),
                ]),
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "claude-new-6".to_owned(),
                display_name: "Dup".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "x-alias".to_owned(),
                display_name: "X".to_owned(),
                supports_effort: Some(false),
                supported_effort_levels: Some(vec!["low".to_owned()]),
                resolved_model: Some("claude-new-7[1m]".to_owned()),
            },
            ClaudeModelInfo {
                value: "y".to_owned(),
                display_name: "Y".to_owned(),
                supports_effort: Some(false),
                supported_effort_levels: None,
                resolved_model: Some("CLAUDE-NEW-7".to_owned()),
            },
            ClaudeModelInfo {
                value: "MY-MODEL".to_owned(),
                display_name: "Mine".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "other".to_owned(),
                display_name: "Other".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "".to_owned(),
                display_name: "Empty".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: None,
            },
            ClaudeModelInfo {
                value: "z".to_owned(),
                display_name: "Z".to_owned(),
                supports_effort: Some(true),
                supported_effort_levels: Some(vec![]),
                resolved_model: None,
            },
        ];
        let result = claude_reported_models(&c, &custom, Some(&reported));
        assert_eq!(result.len(), 3);
        let ser0 = serde_json::to_string(&result[0]).unwrap();
        assert_eq!(
            ser0,
            r#"{"slug":"claude-new-6","name":"claude-new-6","isCustom":false,"capabilities":{"optionDescriptors":[{"id":"effort","label":"Reasoning","type":"select","options":[{"id":"default","label":"Default","isDefault":true},{"id":"low","label":"Low"},{"id":"high","label":"High"},{"id":"ultra","label":"ultra"}]}]}}"#
        );
        let ser1 = serde_json::to_string(&result[1]).unwrap();
        assert_eq!(
            ser1,
            r#"{"slug":"x-alias","name":"X","isCustom":false,"capabilities":{"optionDescriptors":[]}}"#
        );
        let ser2 = serde_json::to_string(&result[2]).unwrap();
        assert_eq!(
            ser2,
            r#"{"slug":"z","name":"Z","isCustom":false,"capabilities":{"optionDescriptors":[]}}"#
        );

        assert!(claude_reported_models(&c, &json!([]), None).is_empty());
        assert!(claude_reported_models(&c, &json!([]), Some(&[])).is_empty());
    }

    #[test]
    fn reported_models_prefer_resolved_id_over_alias() {
        let c = catalog();
        let reported = vec![
            ClaudeModelInfo {
                value: "opus".to_owned(),
                display_name: "Opus".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("claude-opus-9-9".to_owned()),
            },
            ClaudeModelInfo {
                value: "sonnet".to_owned(),
                display_name: "Sonnet".to_owned(),
                supports_effort: None,
                supported_effort_levels: None,
                resolved_model: Some("claude-opus-5-5".to_owned()),
            },
        ];
        let result = claude_reported_models(&c, &json!([]), Some(&reported));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].slug, "claude-opus-9-9");
        assert_eq!(result[0].name, "Opus");
        assert_eq!(
            resolve_claude_model_slug(&c, &result[0].slug),
            "claude-opus-9-9"
        );
    }

    #[test]
    fn versions() {
        let c = catalog();
        let cases: Vec<(Option<&str>, Vec<&str>, Vec<&str>)> = vec![
            (None, vec!["claude-opus-4-6", "claude-sonnet-4-6"], vec![]),
            (
                Some(""),
                vec!["claude-opus-4-6", "claude-sonnet-4-6"],
                vec![],
            ),
            (
                Some("2.1.280"),
                vec![
                    "claude-opus-5-5",
                    "claude-fable-5-1",
                    "claude-opus-4-6",
                    "claude-sonnet-4-6",
                ],
                vec!["claude-fable-5-2"],
            ),
            (
                Some("2.1.300"),
                vec![
                    "claude-opus-5-5",
                    "claude-fable-5-1",
                    "claude-opus-4-6",
                    "claude-sonnet-4-6",
                ],
                vec!["claude-fable-5-2"],
            ),
            (
                Some("2.2.0"),
                vec![
                    "claude-opus-5-5",
                    "claude-fable-5-2",
                    "claude-opus-4-6",
                    "claude-sonnet-4-6",
                ],
                vec![],
            ),
            (
                Some("3.0.0"),
                vec![
                    "claude-opus-5-5",
                    "claude-fable-5-2",
                    "claude-opus-4-6",
                    "claude-sonnet-4-6",
                ],
                vec![],
            ),
            (
                Some("garbage"),
                vec![
                    "claude-opus-5-5",
                    "claude-fable-5-2",
                    "claude-opus-4-6",
                    "claude-sonnet-4-6",
                ],
                vec![],
            ),
        ];
        for (ver, expected_models, expected_update) in cases {
            let models = resolve_claude_models_for_version(&c, ver);
            let slugs: Vec<String> = models.iter().map(|m| m.slug.clone()).collect();
            assert_eq!(slugs, expected_models, "version {:?}", ver);
            let upd = resolve_claude_update_required_models(&c, ver);
            let upd_slugs: Vec<String> = upd.iter().map(|m| m.slug.clone()).collect();
            assert_eq!(upd_slugs, expected_update, "update version {:?}", ver);
        }
        let models = resolve_claude_models_for_version(&c, Some("2.1.300"));
        let ser: Vec<String> = models
            .iter()
            .map(|m| serde_json::to_string(m).unwrap())
            .collect();
        assert_eq!(
            ser[0],
            r#"{"slug":"claude-opus-5-5","name":"Claude Opus 5.5","aliases":["opus","opus-5.5","claude-opus-5.5"],"badge":"new","isCustom":false,"isDefault":true,"capabilities":{"optionDescriptors":[]}}"#
        );
        assert_eq!(
            ser[1],
            r#"{"slug":"claude-fable-5-1","name":"Claude Fable 5.1","aliases":["fable-5.1"],"isCustom":false,"isLegacy":true,"capabilities":{"optionDescriptors":[]}}"#
        );
        assert_eq!(
            ser[2],
            r#"{"slug":"claude-opus-4-6","name":"Claude Opus 4.6","aliases":["opus-4.6","claude-opus-4-6-20251117"],"isCustom":false,"isLegacy":true,"capabilities":{"optionDescriptors":[]}}"#
        );
        assert_eq!(
            ser[3],
            r#"{"slug":"claude-sonnet-4-6","name":"Claude Sonnet 4.6","isCustom":false,"isLegacy":true,"capabilities":null}"#
        );
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn upgrade_message() {
        let c = catalog();
        let cases: Vec<(
            Option<&str>,
            Option<(Option<&str>, Option<&str>)>,
            Option<&str>,
        )> = vec![
            (
                None,
                None,
                Some(
                    "Claude Code the installed version is too old for Claude Fable 5.1. Upgrade to v2.1.257 or newer to access it.",
                ),
            ),
            (
                Some("2.1.250"),
                None,
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1. Upgrade to v2.1.257 or newer to access it.",
                ),
            ),
            (
                Some("2.1.250"),
                Some((Some("2.1.270"), Some("brew upgrade --cask claude-code"))),
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1. Upgrade to v2.1.257 or newer to access it.",
                ),
            ),
            (
                Some("2.1.250"),
                Some((Some("2.1.257"), Some("brew upgrade --cask claude-code"))),
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1. Upgrade to v2.1.257 or newer to access it.",
                ),
            ),
            (
                Some("2.1.250"),
                Some((None, None)),
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1. Upgrade to v2.1.257 or newer to access it.",
                ),
            ),
            (
                Some("2.1.300"),
                None,
                Some(
                    "Claude Code v2.1.300 is too old for Claude Fable 5.2. Upgrade to v2.1.321 or newer to access it.",
                ),
            ),
            (Some("2.1.400"), None, None),
            (
                Some("2.1.250"),
                Some((Some("2.1.255"), Some("brew upgrade --cask claude-code"))),
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1, which needs v2.1.257 or newer, but the claude-code Homebrew cask only has v2.1.255. Switch to the claude-code@latest cask: brew uninstall --cask claude-code && brew install --cask claude-code@latest",
                ),
            ),
            (
                Some("2.1.250"),
                Some((Some("2.1.255"), Some("npm i -g x"))),
                Some(
                    "Claude Code v2.1.250 is too old for Claude Fable 5.1, which needs v2.1.257 or newer, but the newest version this install can update to is v2.1.255. Install Claude Code another way or wait for a newer release.",
                ),
            ),
            (
                None,
                Some((Some("2.1.100"), None)),
                Some(
                    "Claude Code the installed version is too old for Claude Fable 5.1, which needs v2.1.257 or newer, but the newest version this install can update to is v2.1.100. Install Claude Code another way or wait for a newer release.",
                ),
            ),
        ];
        for (ver, ch, expected) in cases {
            let channel = ch.map(|(latest, cmd)| ClaudeVersionChannel {
                latest_version: latest.map(|s| s.to_owned()),
                update_command: cmd.map(|s| s.to_owned()),
            });
            let got = format_claude_version_upgrade_message(&c, ver, channel.as_ref());
            assert_eq!(got.as_deref(), expected, "ver {:?} channel {:?}", ver, ch);
        }
    }

    #[test]
    #[allow(clippy::type_complexity)]
    fn scope_to_channel() {
        let c = catalog();
        let base = format_claude_version_upgrade_message(&c, Some("2.1.250"), None).unwrap();
        let homebrew_msg = "Claude Code v2.1.250 is too old for Claude Fable 5.1, which needs v2.1.257 or newer, but the claude-code Homebrew cask only has v2.1.255. Switch to the claude-code@latest cask: brew uninstall --cask claude-code && brew install --cask claude-code@latest".to_owned();
        let cases: Vec<(
            Option<&str>,
            Option<(Option<&str>, Option<&str>)>,
            Option<&str>,
        )> = vec![
            (
                Some(base.as_str()),
                Some((Some("2.1.255"), Some("brew upgrade --cask claude-code"))),
                Some(homebrew_msg.as_str()),
            ),
            (Some("other"), Some((Some("2.1.270"), None)), Some("other")),
            (Some(base.as_str()), Some((None, None)), Some(base.as_str())),
            (
                Some(base.as_str()),
                Some((Some("2.1.400"), None)),
                Some(base.as_str()),
            ),
        ];
        for (msg, advisory, expected) in cases {
            let adv = advisory.map(|(latest_opt, cmd_opt)| ClaudeVersionChannel {
                latest_version: latest_opt.map(|s| s.to_owned()),
                update_command: cmd_opt.map(|s| s.to_owned()),
            });
            let got =
                scope_claude_upgrade_message_to_channel(&c, msg, Some("2.1.250"), adv.as_ref());
            assert_eq!(got.as_deref(), expected);
        }
    }

    #[test]
    fn effort_map() {
        let c = catalog();
        let cases = vec![
            (Some("ultracode"), Some("opus"), Some("xhigh")),
            (Some("ultrathink"), Some("opus"), None),
            (Some("high"), Some("opus"), Some("high")),
            (Some("max"), Some("claude-sonnet-4-6"), Some("high")),
            (Some("ultracode"), Some("unknown"), Some("ultracode")),
            (Some(""), Some("opus"), None),
            (None, Some("opus"), None),
            (Some("toString"), Some("opus"), Some("toString")),
        ];
        for (effort, model, expected) in cases {
            assert_eq!(
                normalize_claude_catalog_effort(&c, effort, model),
                expected.map(|s| s.to_owned()),
                "effort {:?} model {:?}",
                effort,
                model
            );
        }
    }

    #[test]
    fn helpers() {
        assert_eq!(strip_claude_context_window_suffix("a[b[c]"), "a");
        assert_eq!(strip_claude_context_window_suffix("x[1m] "), "x[1m]");
        assert_eq!(strip_claude_context_window_suffix("a]b[c]"), "a]b");
        assert_eq!(strip_claude_context_window_suffix("plain"), "plain");

        assert_eq!(
            strip_claude_backend_decoration("us.anthropic.claude-opus-4-6-v1:0"),
            "claude-opus-4-6"
        );
        assert_eq!(strip_claude_backend_decoration("claude-x@2026"), "claude-x");
        assert_eq!(
            strip_claude_backend_decoration("a.b.anthropic.claude"),
            "a.b.anthropic.claude"
        );
        assert_eq!(
            strip_claude_backend_decoration("anthropic.claude-v2-v3"),
            "claude-v2"
        );
    }
}
