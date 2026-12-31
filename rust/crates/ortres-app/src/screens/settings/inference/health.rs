//! What a server's row says about it, from `inferencePresentation.ts`.

use serde_json::Value;

use super::copy;

use crate::live::commands::from_local;
use crate::screens::settings::access::minute;

/// How long a failed request stays on its server's row.
const RECENT_FAILURE_MS: i64 = 60 * 60 * 1000;
const GIB: f64 = 1024. * 1024. * 1024.;

fn tokens(count: u64) -> String {
    let count = count as f64;
    if count >= 1_000_000. {
        let millions = (count / 100_000.).round() / 10.;
        format!("{millions}M")
    } else if count >= 1_000. {
        format!("{}k", (count / 1_000.).round())
    } else {
        count.to_string()
    }
}

/// `describeInferenceModelContext`: the trained window only when another one is served.
pub fn model_context(model: &Value) -> Option<String> {
    let trained = model["trainedContextWindow"].as_u64();
    let Some(served) = model["servedContextWindow"].as_u64() else {
        return trained.map(|trained| format!("trained for {}", tokens(trained)));
    };
    let base = format!("{} context", tokens(served));
    Some(match trained.filter(|trained| *trained != served) {
        Some(trained) => format!("{base} (trained {})", tokens(trained)),
        None => base,
    })
}

/// `describeInferenceServerLoad`
/// Whether the model reads images, once the server says or a check has found out.
pub fn image_words(model: &Value) -> Option<&'static str> {
    let supported = model["capabilities"]["image"]["supported"].as_bool()?;
    Some(if supported {
        copy::READS_IMAGES
    } else {
        copy::TEXT_ONLY
    })
}

/// The words of the button that checks a model, when a check is worth offering. A server can
/// swap the weights behind a model id, so a day-old check is offered again.
pub fn image_check(model: &Value, now: i64) -> Option<&'static str> {
    let image = &model["capabilities"]["image"];
    if image.is_null() {
        return Some(copy::CHECK_IMAGES);
    }
    let checked = image["checkedAt"].as_str()?;
    let checked = ortres_shared::date_parse::date_parse(checked)?;
    (now - checked > 24 * 60 * 60_000).then_some(copy::CHECK_IMAGES_AGAIN)
}

pub fn load(snapshot: &Value) -> Option<String> {
    let mut parts = Vec::new();
    let load = &snapshot["load"];
    if let (Some(running), Some(waiting)) = (load["running"].as_u64(), load["waiting"].as_u64()) {
        parts.push(format!("{running} running"));
        parts.push(format!("{waiting} waiting"));
    }
    if let Some(limit) = snapshot["maxConcurrentRequests"].as_u64() {
        parts.push(format!("up to {limit} at once"));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// `describeInferencePromptCache`: the summary and, under it, the warning or the advice.
pub fn prompt_cache(snapshot: &Value) -> Vec<String> {
    let cache = &snapshot["promptCache"];
    if cache.is_null() {
        return Vec::new();
    }
    let tensor_fold = snapshot["engine"] == "TensorFold";
    if cache["status"] == "none" {
        let advice = if tensor_fold {
            "Start TensorFold with --prompt-cache-gib to keep threads warm, if memory allows."
        } else {
            "Turn on the server's prompt cache to keep threads warm, if memory allows."
        };
        let summary = "No prompt cache: every request reads its whole prompt";
        return vec![summary.to_owned(), advice.to_owned()];
    }
    let gib = |bytes: &Value| format!("{:.1}", bytes.as_f64().unwrap_or_default() / GIB);
    let budget = gib(&cache["budgetBytes"]);
    let size = if cache["retainedBytes"].is_number() {
        format!("{} / {budget}", gib(&cache["retainedBytes"]))
    } else {
        budget
    };
    let mut parts = vec![format!("Prompt cache {size} GiB")];
    if let Some(states) = cache["states"].as_u64() {
        let word = if states == 1 { "prompt" } else { "prompts" };
        parts.push(format!("{states} saved {word}"));
    }
    if let Some(share) = cache["recentCachedShare"].as_f64() {
        let percent = (share * 100.).round();
        parts.push(format!("{percent}% of prompt tokens cached recently"));
    }
    let mut lines = vec![parts.join(" · ")];
    if cache["status"] == "saturated-falling" {
        let advice = if tensor_fold {
            "Restart TensorFold with a larger --prompt-cache-gib, if memory allows."
        } else {
            "Give the server a larger prompt cache, if memory allows."
        };
        lines.push(format!(
            "The prompt cache is full and less of each prompt is cached than before, so threads \
             are being pushed out. {advice}"
        ));
    }
    lines
}

fn rows<'a>(usage: &'a Value, server_id: &'a str) -> impl Iterator<Item = &'a Value> {
    let rows = usage["rows"].as_array().into_iter().flatten();
    rows.filter(move |row| row["serverId"] == server_id)
}

/// `inferenceServerRequestHealth` of a `server.getInferenceUsage` answer.
pub fn request_health(usage: &Value, server_id: &str) -> Vec<String> {
    let cached = rows(usage, server_id)
        .any(|row| row["promptTokensWithCacheData"].as_u64().unwrap_or(0) > 0);
    let reports = if cached { "yes" } else { "unknown" };
    let mut lines = vec![format!("Reports cached tokens: {reports}")];
    let Some(cutoff) = usage["generatedAt"]
        .as_str()
        .and_then(from_local)
        .map(|at| at - RECENT_FAILURE_MS)
    else {
        return lines;
    };
    let failure = rows(usage, server_id)
        .filter_map(|row| {
            let failure = &row["lastFailure"];
            let at = failure["at"].as_str()?;
            Some((
                from_local(at)?,
                at,
                failure["status"].to_string().replace('"', ""),
            ))
        })
        .filter(|(instant, ..)| *instant >= cutoff)
        .max_by_key(|(instant, ..)| *instant);
    if let Some((_, at, status)) = failure {
        let wall = minute(at);
        let time = wall.split_once(' ').map_or(wall.as_str(), |(_, time)| time);
        lines.push(format!("Last request {status} at {time}"));
    }
    lines
}
