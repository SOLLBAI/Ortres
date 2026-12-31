//! Search and order of the model list, as `speechModelBrowser.ts` with all languages shown.

use super::{SpeechModel, copy, language_label};

/// The orders as `(value, label)`.
pub fn sorts() -> [(&'static str, String); 4] {
    let accurate = copy::MOST_ACCURATE_IN.replace("{language}", &language_label("en"));
    [
        ("recommended", copy::SORT_RECOMMENDED.to_owned()),
        ("size", copy::SORT_SMALLEST.to_owned()),
        ("accuracy", accurate),
        ("speed", copy::SORT_FASTEST.to_owned()),
    ]
}

/// The one in use first, then the downloaded ones, then those on their way.
fn standing(model: &SpeechModel) -> u8 {
    match model.state.as_str() {
        "selected" => 0,
        "downloaded" => 1,
        "downloading" | "verifying" => 2,
        _ => 3,
    }
}

pub fn browse<'a>(models: &'a [SpeechModel], search: &str, sort: &str) -> Vec<&'a SpeechModel> {
    let query = search.trim().to_lowercase();
    let score = |model: &SpeechModel| match sort {
        "size" => model.size as f64,
        "accuracy" => model.error_percent.unwrap_or(f64::INFINITY),
        "speed" => model.seconds_per_30s.unwrap_or(f64::INFINITY),
        _ => f64::from(standing(model)),
    };
    let mut found: Vec<&SpeechModel> = models
        .iter()
        .filter(|model| {
            let text = format!("{} {}", model.name, model.description).to_lowercase();
            text.contains(&query)
        })
        .collect();
    found.sort_by(|left, right| {
        let by_score = score(left).total_cmp(&score(right));
        by_score.then_with(|| standing(left).cmp(&standing(right)))
    });
    found
}
