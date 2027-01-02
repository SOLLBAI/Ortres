//! Model picker search scoring and ranking, ported from
//! `packages/client-runtime/src/modelSearch.ts`.

use crate::search_ranking::{
    QueryMatchInput, is_js_whitespace, normalize_search_query, score_query_match,
};

const MODEL_PICKER_FAVORITE_SCORE_BOOST: i64 = 24;
const MODEL_PICKER_EXACT_NAME_SCORE: i64 = -1000;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelPickerSearchableModel {
    /// `driverKind`
    pub driver_kind: String,
    /// `providerDisplayName`
    pub provider_display_name: String,
    pub name: String,
    pub slug: Option<String>,
    /// `shortName`
    pub short_name: Option<String>,
    /// `subProvider`
    pub sub_provider: Option<String>,
    /// `isFavorite === true`
    pub is_favorite: bool,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.filter(|text| !text.is_empty())
}

fn normalize_model_name(name: &str) -> String {
    let normalized = normalize_search_query(name);
    let mut out = String::with_capacity(normalized.len());
    let mut pending_space = false;
    for character in normalized.chars() {
        if is_js_whitespace(character) {
            pending_space = !out.is_empty();
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            out.push(character);
        }
    }
    out
}

fn build_model_picker_search_text(model: &ModelPickerSearchableModel) -> String {
    let values = [
        model.name.as_str(),
        model.short_name.as_deref().unwrap_or(""),
        model.sub_provider.as_deref().unwrap_or(""),
        model.driver_kind.as_str(),
        model.provider_display_name.as_str(),
    ];
    let joined = values
        .iter()
        .filter(|value| !value.is_empty())
        .copied()
        .collect::<Vec<&str>>()
        .join(" ");
    normalize_search_query(&joined)
}

fn get_model_picker_search_fields(model: &ModelPickerSearchableModel) -> Vec<String> {
    let mut fields = Vec::with_capacity(7);
    fields.push(normalize_search_query(&model.name));
    if let Some(short_name) = non_empty(model.short_name.as_deref()) {
        fields.push(normalize_search_query(short_name));
    }
    if let Some(sub_provider) = non_empty(model.sub_provider.as_deref()) {
        fields.push(normalize_search_query(sub_provider));
    }
    fields.push(normalize_search_query(&model.driver_kind));
    fields.push(normalize_search_query(&model.provider_display_name));
    fields.push(build_model_picker_search_text(model));
    if let Some(slug) = non_empty(model.slug.as_deref()) {
        fields.push(normalize_search_query(slug));
    }
    fields
}

fn score_model_picker_search_token(field: &str, token: &str, base: i64) -> Option<i64> {
    score_query_match(&QueryMatchInput {
        value: field,
        query: token,
        exact_base: base,
        prefix_base: Some(base + 2),
        boundary_base: Some(base + 4),
        includes_base: Some(base + 6),
        fuzzy_base: (token.encode_utf16().count() >= 3).then_some(base + 100),
        boundary_markers: None,
        ignore_position: true,
    })
}

pub fn score_model_picker_search(model: &ModelPickerSearchableModel, query: &str) -> Option<i64> {
    let normalized = normalize_search_query(query);
    let tokens: Vec<&str> = normalized
        .split(is_js_whitespace)
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return Some(0);
    }
    let joined = tokens.join(" ");
    if joined == normalize_model_name(&model.name)
        || joined == normalize_model_name(model.short_name.as_deref().unwrap_or(""))
    {
        return Some(MODEL_PICKER_EXACT_NAME_SCORE);
    }
    let fields = get_model_picker_search_fields(model);
    let mut score: i64 = 0;
    for token in tokens {
        let mut best: Option<i64> = None;
        for (index, field) in fields.iter().enumerate() {
            let base = i64::try_from(index).unwrap_or(i64::MAX) * 10;
            if let Some(field_score) = score_model_picker_search_token(field, token, base) {
                best = Some(best.map_or(field_score, |current| current.min(field_score)));
            }
        }
        let token_score = best?;
        score += token_score;
    }
    if model.is_favorite {
        Some(score - MODEL_PICKER_FAVORITE_SCORE_BOOST)
    } else {
        Some(score)
    }
}

/// Items whose score is `Some`, best first.
pub fn rank_model_picker_search<'a, T, F>(
    items: &'a [T],
    query: &str,
    to_searchable: F,
) -> Vec<&'a T>
where
    F: Fn(&T) -> ModelPickerSearchableModel,
{
    let mut ranked: Vec<(usize, &'a T, i64, bool)> = Vec::new();
    for (order, item) in items.iter().enumerate() {
        let searchable = to_searchable(item);
        if let Some(score) = score_model_picker_search(&searchable, query) {
            ranked.push((order, item, score, searchable.is_favorite));
        }
    }
    ranked.sort_by(|left, right| {
        left.2
            .cmp(&right.2)
            .then_with(|| right.3.cmp(&left.3))
            .then_with(|| left.0.cmp(&right.0))
    });
    ranked.into_iter().map(|(_, item, _, _)| item).collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn m(driver: &str, display: &str, name: &str) -> ModelPickerSearchableModel {
        ModelPickerSearchableModel {
            driver_kind: driver.to_string(),
            provider_display_name: display.to_string(),
            name: name.to_string(),
            ..ModelPickerSearchableModel::default()
        }
    }

    fn with_sub(
        driver: &str,
        display: &str,
        name: &str,
        sub_provider: &str,
    ) -> ModelPickerSearchableModel {
        ModelPickerSearchableModel {
            sub_provider: Some(sub_provider.to_string()),
            ..m(driver, display, name)
        }
    }

    #[test]
    fn scores_tokens_like_the_model_picker() {
        let opus = with_sub("opencode", "opencode", "Claude Opus 4.7", "GitHub Copilot");
        assert_eq!(score_model_picker_search(&opus, "copilot opus"), Some(18));
        assert_eq!(score_model_picker_search(&opus, "coplt op"), Some(122));
        assert_eq!(score_model_picker_search(&opus, "   "), Some(0));
        assert_eq!(score_model_picker_search(&opus, "zzz"), None);

        let favorite = ModelPickerSearchableModel {
            is_favorite: true,
            ..m("claudeAgent", "Claude", "Claude Opus 4.7")
        };
        assert_eq!(score_model_picker_search(&favorite, "opus 4.7"), Some(-16));
        assert_eq!(
            score_model_picker_search(&m("cursor", "Cursor", "Opus 4.7"), "opus 4.7"),
            Some(-1000)
        );

        assert_eq!(
            score_model_picker_search(&m("codex", "Codex", "GPT-6  Sol"), "gpt-6 sol"),
            Some(-1000)
        );
        let short = ModelPickerSearchableModel {
            short_name: Some("g5".to_string()),
            ..m("codex", "Codex", "GPT-5")
        };
        assert_eq!(score_model_picker_search(&short, "G5"), Some(-1000));

        let slugged = ModelPickerSearchableModel {
            slug: Some("openai/gpt-5-codex".to_string()),
            ..m("codex", "Codex", "GPT-5")
        };
        assert_eq!(score_model_picker_search(&slugged, "codex"), Some(10));
        assert_eq!(score_model_picker_search(&slugged, "oai"), Some(152));
        let favorite_gpt = ModelPickerSearchableModel {
            is_favorite: true,
            ..m("codex", "Codex", "GPT-5")
        };
        assert_eq!(score_model_picker_search(&favorite_gpt, "gpt"), Some(-22));
    }

    fn catalog() -> Vec<ModelPickerSearchableModel> {
        let mut models = Vec::new();
        for name in [
            "Claude Opus 5.5",
            "Claude Sonnet 5.5",
            "Claude Fable 5.1",
            "Claude Fable 5",
            "Claude Opus 5",
            "Claude Opus 4.8",
            "Claude Opus 4.7",
            "Claude Opus 4.6",
            "Claude Opus 4.5",
            "Claude Sonnet 5",
            "Claude Sonnet 4.6",
            "Claude Haiku 5.5",
            "Claude Haiku 4.5",
        ] {
            models.push(m("claudeAgent", "Claude", name));
        }
        for name in [
            "GPT-6.1 Sol",
            "GPT-6 Astra",
            "GPT-6 Luna",
            "GPT-6 Sol",
            "GPT-5.6 Sol",
            "GPT-5.6 Terra",
            "GPT-5.6 Luna",
            "GPT-5.5",
        ] {
            models.push(m("codex", "Codex", name));
        }
        for name in ["Grok 4.7", "Grok 4.6", "Grok 4.5"] {
            models.push(m("grok", "Grok", name));
        }
        for name in [
            "Gemini 3.8 Flash (High)",
            "Gemini 3.8 Flash (Medium)",
            "Gemini 3.8 Flash (Low)",
            "Gemini 3.7 Flash (High)",
            "Gemini 3.7 Flash (Medium)",
            "Gemini 3.7 Flash (Low)",
            "Gemini 3.6 Flash (High)",
            "Gemini 3.6 Flash (Medium)",
            "Gemini 3.6 Flash (Low)",
            "Gemini 3.1 Pro (High)",
            "Gemini 3.1 Pro (Low)",
        ] {
            models.push(m("antigravity", "Antigravity", name));
        }
        for name in ["Kimi K3", "Kimi K2.5", "Kimi K2"] {
            models.push(with_sub("opencode", "OpenCode", name, "Moonshot"));
        }
        models.push(ModelPickerSearchableModel {
            slug: Some("opencode-go/deepseek-v4.1-flash".to_string()),
            sub_provider: Some("OpenCode Go".to_string()),
            ..m("opencode", "OpenCode", "DeepSeek V4.1 Flash 1017")
        });
        models
    }

    fn names<'a>(models: &[&'a ModelPickerSearchableModel]) -> Vec<&'a str> {
        models.iter().map(|model| model.name.as_str()).collect()
    }

    fn search<'a>(models: &'a [ModelPickerSearchableModel], query: &str) -> Vec<&'a str> {
        names(&rank_model_picker_search(models, query, |model| {
            model.clone()
        }))
    }

    #[test]
    fn finds_accented_names_from_plain_queries() {
        let accented = m("opencode", "Café", "Modèle Édition");
        assert_eq!(
            score_model_picker_search(&accented, "modele edition"),
            Some(-1000)
        );
        assert_eq!(score_model_picker_search(&accented, "cafe"), Some(20));
    }

    #[test]
    fn ranks_the_model_catalog_like_the_picker() {
        let models = catalog();
        assert_eq!(models.len(), 39);
        assert_eq!(
            search(&models, "opus 4"),
            vec![
                "Claude Opus 4.8",
                "Claude Opus 4.7",
                "Claude Opus 4.6",
                "Claude Opus 4.5",
            ]
        );
        assert_eq!(
            search(&models, "opus 5"),
            vec!["Claude Opus 5.5", "Claude Opus 5", "Claude Opus 4.5"]
        );
        assert_eq!(search(&models, "opus 5."), vec!["Claude Opus 5.5"]);
        assert_eq!(
            search(&models, "gpt-6 sol"),
            vec!["GPT-6 Sol", "GPT-6.1 Sol", "GPT-5.6 Sol"]
        );
        assert_eq!(
            search(&models, "claude opus 5"),
            vec!["Claude Opus 5", "Claude Opus 5.5", "Claude Opus 4.5"]
        );
        assert_eq!(search(&models, "Grok 4.6"), vec!["Grok 4.6"]);
        assert_eq!(
            search(&models, "moonshot"),
            vec!["Kimi K3", "Kimi K2.5", "Kimi K2"]
        );
        for query in ["opencode-go/deepseek-v4.1-flash", "deepseek-v4.1-flash"] {
            assert_eq!(search(&models, query), vec!["DeepSeek V4.1 Flash 1017"]);
        }
        assert_eq!(
            search(&models, "flash low"),
            vec![
                "Gemini 3.8 Flash (Low)",
                "Gemini 3.7 Flash (Low)",
                "Gemini 3.6 Flash (Low)",
            ]
        );
        assert_eq!(
            search(&models, "sol"),
            vec![
                "GPT-6.1 Sol",
                "GPT-6 Sol",
                "GPT-5.6 Sol",
                "Claude Sonnet 5",
                "Claude Sonnet 5.5",
                "Claude Sonnet 4.6",
            ]
        );
        let all: Vec<&str> = models.iter().map(|model| model.name.as_str()).collect();
        assert_eq!(search(&models, ""), all);
    }

    #[test]
    fn ranks_a_favorite_above_newer_models() {
        let models: Vec<ModelPickerSearchableModel> = catalog()
            .into_iter()
            .map(|model| {
                if model.name == "Claude Opus 4.5" {
                    ModelPickerSearchableModel {
                        is_favorite: true,
                        ..model
                    }
                } else {
                    model
                }
            })
            .collect();
        let mut ranked = search(&models, "opus");
        ranked.truncate(3);
        assert_eq!(
            ranked,
            vec!["Claude Opus 4.5", "Claude Opus 5.5", "Claude Opus 5"]
        );
    }
}
