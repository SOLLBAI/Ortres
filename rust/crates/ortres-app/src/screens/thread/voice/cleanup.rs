//! Transcript cleanup on the draft's environment (`POST /api/voice/post-process`). It gets words,
//! never sound.

use serde_json::{Value, json};

/// The preference that holds the consent to send transcripts to a model.
pub const GRANT: &str = "voiceCleanupGranted";
const AROUND: usize = 1_024;

/// `SpeechPostProcessingOptions`, from this device's preferences and the recording's words.
pub fn options(preferences: &Value, words: &Value) -> Value {
    let prompt = match &preferences["speechPostProcessingPrompt"] {
        Value::Object(prompt) => Value::Object(prompt.clone()),
        _ => json!({ "mode": "default", "customInstructions": "" }),
    };
    let mut options = json!({
        "speechCustomWords": words,
        "speechPostProcessingPrompt": prompt,
    });
    let cue = preferences["speechCorrectionWord"].as_str().unwrap_or("");
    if !cue.trim().is_empty() {
        options["speechCorrectionWord"] = json!(cue);
    }
    options
}

/// `cleanupContext`: what is around the selection, in the server's UTF-16 offsets.
pub fn context(before: &str, selected: &str, after: &str) -> Value {
    let skipped = before.chars().count().saturating_sub(AROUND);
    let before: String = before.chars().skip(skipped).collect();
    let selected: String = selected.chars().take(AROUND).collect();
    let after: String = after.chars().take(AROUND).collect();
    let start = before.encode_utf16().count();
    let end = start + selected.encode_utf16().count();
    json!({
        "text": format!("{before}{selected}{after}"),
        "selection": { "start": start, "end": end },
    })
}
