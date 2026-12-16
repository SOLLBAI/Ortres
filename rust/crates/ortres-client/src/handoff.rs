//! Context handoff endpoints and model switch changes, ported from
//! `packages/client-runtime/src/handoff.ts` with the model option helpers it reads.

const REASONING_EFFORT_OPTION_IDS: [&str; 7] = [
    "reasoningEffort",
    "effort",
    "reasoning",
    "variant",
    "reasoning_effort",
    "thinking_level",
    "thought_level",
];
const DEFAULT_VARIANT_CHOICE_ID: &str = "t3:default";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderOptionValue {
    Text(String),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOptionSelection {
    pub id: String,
    pub value: ProviderOptionValue,
}

/// TS `ModelSelection`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
    pub options: Option<Vec<ProviderOptionSelection>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOptionChoice {
    pub id: String,
    pub label: String,
    pub is_default: Option<bool>,
}

/// The `"select"` and other descriptor kinds; only `"select"` matters here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOptionDescriptor {
    pub id: String,
    /// `type`: `"select"`, `"boolean"`, …
    pub kind: String,
    pub role: Option<String>,
    /// `currentValue` of a select (a string); `None` when absent or not a string.
    pub current_value: Option<String>,
    pub options: Vec<ProviderOptionChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerProviderModel {
    pub slug: String,
    /// `capabilities?.optionDescriptors`; `None` when either is absent.
    pub option_descriptors: Option<Vec<ProviderOptionDescriptor>>,
}

/// The fields of `ServerProvider` read here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffProvider {
    pub instance_id: String,
    pub driver: Option<String>,
    pub continuation_group_key: Option<String>,
    pub models: Option<Vec<ServerProviderModel>>,
}

/// TS `HandoffTimelineRun` plus the run fields `resolve_pending_handoff` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffRun {
    pub id: String,
    pub ordinal: i64,
    pub provider_instance_id: String,
    pub model_selection: ModelSelection,
    pub status: String,
    pub started_at: Option<String>,
    pub context_handoff_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffEndpoint {
    pub instance_id: String,
    pub model: Option<String>,
}

/// TS `HandoffEndpoints`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffEndpoints {
    pub from: Vec<HandoffEndpoint>,
    pub to: HandoffEndpoint,
}

/// The fields of the `handoff` turn item read here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffItem {
    pub run_id: Option<String>,
    pub from_model_selections: Option<Vec<HandoffEndpoint>>,
    pub from_provider_instance_ids: Vec<String>,
    pub to_model: Option<String>,
    pub to_provider_instance_id: String,
}

/// `projection` is `None` when not loaded; `visible_turn_item_count` is `visibleTurnItems.length`.
pub fn resolve_pending_handoff(
    projection: Option<(&[HandoffRun], usize)>,
    selection: Option<&ModelSelection>,
    providers: &[HandoffProvider],
) -> Option<HandoffEndpoints> {
    // A thread with an empty timeline has nothing to hand off. Any loaded row counts: paging
    // can leave a window of only tool rows.
    let (runs, visible_turn_item_count) = projection?;
    if visible_turn_item_count == 0 {
        return None;
    }
    // The handoff row is committed before the provider starts. Use its destination during
    // startup so the footer does not duplicate the committed handoff.
    let from = runs
        .iter()
        .rev()
        .find(|run| {
            run.status != "rolled_back"
                && (run.started_at.is_some()
                    || (run.status == "starting" && run.context_handoff_id.is_some()))
        })?
        .model_selection
        .clone();
    let selection = selection?;
    let source = providers
        .iter()
        .find(|provider| provider.instance_id == from.instance_id);
    let target = providers
        .iter()
        .find(|provider| provider.instance_id == selection.instance_id);
    let needs_handoff = from.instance_id != selection.instance_id
        && (source
            .and_then(|provider| provider.continuation_group_key.as_deref())
            .is_none()
            || source.and_then(|provider| provider.driver.as_deref())
                != target.and_then(|provider| provider.driver.as_deref())
            || source.and_then(|provider| provider.continuation_group_key.as_deref())
                != target.and_then(|provider| provider.continuation_group_key.as_deref()));
    if needs_handoff {
        Some(HandoffEndpoints {
            from: vec![HandoffEndpoint {
                instance_id: from.instance_id,
                model: Some(from.model),
            }],
            to: HandoffEndpoint {
                instance_id: selection.instance_id.clone(),
                model: Some(selection.model.clone()),
            },
        })
    } else {
        None
    }
}

pub fn resolve_handoff_endpoints(item: &HandoffItem, runs: &[HandoffRun]) -> HandoffEndpoints {
    let handoff_run = item
        .run_id
        .as_deref()
        .and_then(|run_id| runs.iter().find(|run| run.id == run_id));
    let to_model = match &item.to_model {
        Some(model) => Some(model.clone()),
        None => handoff_run.and_then(|run| {
            (run.provider_instance_id == item.to_provider_instance_id)
                .then(|| run.model_selection.model.clone())
        }),
    };
    let from = match &item.from_model_selections {
        Some(selections) if !selections.is_empty() => selections.clone(),
        _ => item
            .from_provider_instance_ids
            .iter()
            .map(|instance_id| HandoffEndpoint {
                instance_id: instance_id.clone(),
                model: latest_run_model_before(
                    runs,
                    instance_id,
                    handoff_run.map(|run| run.ordinal),
                ),
            })
            .collect(),
    };
    HandoffEndpoints {
        from,
        to: HandoffEndpoint {
            instance_id: item.to_provider_instance_id.clone(),
            model: to_model,
        },
    }
}

fn latest_run_model_before(
    runs: &[HandoffRun],
    instance_id: &str,
    before_ordinal: Option<i64>,
) -> Option<String> {
    let mut latest: Option<&HandoffRun> = None;
    for run in runs {
        if run.provider_instance_id != instance_id {
            continue;
        }
        if before_ordinal.is_some_and(|bound| run.ordinal >= bound) {
            continue;
        }
        if latest.is_none_or(|current| run.ordinal > current.ordinal) {
            latest = Some(run);
        }
    }
    latest.map(|run| run.model_selection.model.clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffortChange {
    pub from: String,
    pub to: String,
}

/// TS `ModelSwitchChange`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSwitchChange {
    pub model_changed: bool,
    pub effort: Option<EffortChange>,
}

pub fn resolve_model_switch_change(
    from: &ModelSelection,
    to: &ModelSelection,
    providers: &[HandoffProvider],
) -> Option<ModelSwitchChange> {
    let models_of = |selection: &ModelSelection| -> Option<&[ServerProviderModel]> {
        providers
            .iter()
            .find(|provider| provider.instance_id == selection.instance_id)
            .and_then(|provider| provider.models.as_deref())
    };
    let from_effort = resolve_effort(from, models_of(from));
    let to_effort = resolve_effort(to, models_of(to));
    let model_changed = from.model != to.model;
    let effort = match (from_effort, to_effort) {
        (Some((from_value, from_label)), Some((to_value, to_label))) if from_value != to_value => {
            Some(EffortChange {
                from: from_label,
                to: to_label,
            })
        }
        _ => None,
    };
    if model_changed || effort.is_some() {
        Some(ModelSwitchChange {
            model_changed,
            effort,
        })
    } else {
        None
    }
}

/// The composer's reasoning control for the model; stated values only when the catalog lacks it.
fn resolve_effort(
    selection: &ModelSelection,
    models: Option<&[ServerProviderModel]>,
) -> Option<(String, String)> {
    let model = models.and_then(|models| models.iter().find(|model| model.slug == selection.model));
    let Some(model) = model else {
        // Pi states its effort as `thinking`; the catalog would otherwise mark it a reasoning control.
        for id in REASONING_EFFORT_OPTION_IDS
            .iter()
            .copied()
            .chain(std::iter::once("thinking"))
        {
            if let Some(value) = string_option_value(selection, id) {
                return Some((value.clone(), value));
            }
        }
        return None;
    };
    let descriptor = model
        .option_descriptors
        .as_deref()?
        .iter()
        .find(|descriptor| is_reasoning_select(descriptor))?;
    let value = string_option_value(selection, &descriptor.id)
        .or_else(|| descriptor_current_value(descriptor, selection))?;
    let label = descriptor
        .options
        .iter()
        .find(|option| option.id == value)
        .map(|option| option.label.clone())
        .unwrap_or_else(|| value.clone());
    Some((value, label))
}

fn string_option_value(selection: &ModelSelection, id: &str) -> Option<String> {
    let options = selection.options.as_deref()?;
    let option = options.iter().find(|option| option.id == id)?;
    match &option.value {
        ProviderOptionValue::Text(value) => Some(value.clone()),
        ProviderOptionValue::Bool(_) => None,
    }
}

fn is_reasoning_select(descriptor: &ProviderOptionDescriptor) -> bool {
    descriptor.kind == "select"
        && (descriptor.role.as_deref() == Some("reasoning")
            || REASONING_EFFORT_OPTION_IDS.contains(&descriptor.id.as_str())
            || descriptor.id == "thinking")
}

/// `getProviderOptionCurrentValue(descriptor, selection)` for a select descriptor, without a
/// reported selection.
fn descriptor_current_value(
    descriptor: &ProviderOptionDescriptor,
    selection: &ModelSelection,
) -> Option<String> {
    let has_explicit = selection
        .options
        .as_deref()
        .is_some_and(|options| options.iter().any(|option| option.id == descriptor.id));
    if descriptor.id == "variant" && !has_explicit {
        return if descriptor
            .options
            .iter()
            .any(|option| option.id == DEFAULT_VARIANT_CHOICE_ID)
        {
            Some(DEFAULT_VARIANT_CHOICE_ID.to_string())
        } else {
            None
        };
    }
    if let Some(current_value) = &descriptor.current_value
        && !current_value.is_empty()
    {
        return Some(current_value.clone());
    }
    descriptor
        .options
        .iter()
        .find(|option| option.is_default == Some(true))
        .map(|option| option.id.clone())
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{
        EffortChange, HandoffEndpoint, HandoffEndpoints, HandoffItem, HandoffProvider, HandoffRun,
        ModelSelection, ModelSwitchChange, ProviderOptionChoice, ProviderOptionDescriptor,
        ProviderOptionSelection, ProviderOptionValue, ServerProviderModel,
        resolve_handoff_endpoints, resolve_model_switch_change, resolve_pending_handoff,
    };

    const FROM: &str = "codex_personal";
    const TO: &str = "claudeAgent";

    fn text(value: &str) -> ProviderOptionValue {
        ProviderOptionValue::Text(value.to_string())
    }

    fn flag(value: bool) -> ProviderOptionValue {
        ProviderOptionValue::Bool(value)
    }

    fn selection(
        instance_id: &str,
        model: &str,
        options: &[(&str, ProviderOptionValue)],
    ) -> ModelSelection {
        ModelSelection {
            instance_id: instance_id.to_string(),
            model: model.to_string(),
            options: if options.is_empty() {
                None
            } else {
                Some(
                    options
                        .iter()
                        .map(|(id, value)| ProviderOptionSelection {
                            id: (*id).to_string(),
                            value: value.clone(),
                        })
                        .collect(),
                )
            },
        }
    }

    fn sel(instance_id: &str, model: &str) -> ModelSelection {
        selection(instance_id, model, &[])
    }

    fn endpoint(instance_id: &str, model: Option<&str>) -> HandoffEndpoint {
        HandoffEndpoint {
            instance_id: instance_id.to_string(),
            model: model.map(str::to_string),
        }
    }

    fn endpoints(from: Vec<HandoffEndpoint>, to: HandoffEndpoint) -> HandoffEndpoints {
        HandoffEndpoints { from, to }
    }

    fn run(id: &str, ordinal: i64, instance_id: &str, model: &str) -> HandoffRun {
        HandoffRun {
            id: id.to_string(),
            ordinal,
            provider_instance_id: instance_id.to_string(),
            model_selection: sel(instance_id, model),
            status: "completed".to_string(),
            started_at: None,
            context_handoff_id: None,
        }
    }

    fn item() -> HandoffItem {
        HandoffItem {
            run_id: Some("target".to_string()),
            from_model_selections: None,
            from_provider_instance_ids: vec![FROM.to_string()],
            to_model: None,
            to_provider_instance_id: TO.to_string(),
        }
    }

    fn provider(
        instance_id: &str,
        driver: Option<&str>,
        continuation_group_key: Option<&str>,
        models: Option<Vec<ServerProviderModel>>,
    ) -> HandoffProvider {
        HandoffProvider {
            instance_id: instance_id.to_string(),
            driver: driver.map(str::to_string),
            continuation_group_key: continuation_group_key.map(str::to_string),
            models,
        }
    }

    fn source_run() -> HandoffRun {
        HandoffRun {
            started_at: Some("2026-10-11T00:00:00Z".to_string()),
            ..run("source", 1, FROM, "source")
        }
    }

    #[test]
    fn preserves_stamped_models_including_several_from_one_provider() {
        let stamped = vec![
            endpoint(FROM, Some("source-a")),
            endpoint(FROM, Some("source-b")),
        ];
        let item = HandoffItem {
            from_model_selections: Some(stamped.clone()),
            to_model: Some("destination".to_string()),
            ..item()
        };
        assert_eq!(
            resolve_handoff_endpoints(&item, &[run("target", 2, TO, "later-model")]),
            endpoints(stamped, endpoint(TO, Some("destination")))
        );
    }

    #[test]
    fn recovers_legacy_models_from_the_handoff_run_and_latest_earlier_source_run() {
        let runs = [
            run("later", 4, FROM, "wrong-later-model"),
            run("old", 1, FROM, "old-model"),
            run("target", 3, TO, "destination"),
            run("source", 2, FROM, "source-model"),
        ];
        assert_eq!(
            resolve_handoff_endpoints(&item(), &runs),
            endpoints(
                vec![endpoint(FROM, Some("source-model"))],
                endpoint(TO, Some("destination"))
            )
        );
    }

    #[test]
    fn retains_provider_identities_when_runs_are_not_loaded() {
        assert_eq!(
            resolve_handoff_endpoints(&item(), &[]),
            endpoints(vec![endpoint(FROM, None)], endpoint(TO, None))
        );
    }

    #[test]
    fn does_not_borrow_a_target_model_from_another_provider() {
        assert_eq!(
            resolve_handoff_endpoints(&item(), &[run("target", 2, FROM, "wrong-model")]).to,
            endpoint(TO, None)
        );
    }

    #[test]
    fn empty_stamped_models_fall_back_to_provider_ids() {
        let item = HandoffItem {
            run_id: None,
            from_model_selections: Some(Vec::new()),
            from_provider_instance_ids: vec!["a".to_string(), "b".to_string()],
            to_model: None,
            to_provider_instance_id: "c".to_string(),
        };
        let runs = [run("r1", 1, "a", "ma"), run("r2", 5, "a", "ma5")];
        assert_eq!(
            resolve_handoff_endpoints(&item, &runs),
            endpoints(
                vec![endpoint("a", Some("ma5")), endpoint("b", None)],
                endpoint("c", None)
            )
        );
    }

    #[test]
    fn pending_handoff_is_removed_while_the_handoff_starts() {
        let source_runs = [source_run()];
        let selection_to = sel(TO, "destination");
        let providers = [provider(FROM, None, None, None)];
        assert_eq!(
            resolve_pending_handoff(Some((&source_runs, 1)), Some(&selection_to), &providers),
            Some(endpoints(
                vec![endpoint(FROM, Some("source"))],
                endpoint(TO, Some("destination"))
            ))
        );

        let mut starting = run("target", 2, TO, "destination");
        starting.status = "starting".to_string();
        starting.context_handoff_id = Some("handoff".to_string());
        let starting_runs = [source_run(), starting];
        assert_eq!(
            resolve_pending_handoff(Some((&starting_runs, 1)), Some(&selection_to), &providers),
            None
        );
        let selection_from = sel(FROM, "source");
        assert_eq!(
            resolve_pending_handoff(Some((&starting_runs, 1)), Some(&selection_from), &providers),
            Some(endpoints(
                vec![endpoint(TO, Some("destination"))],
                endpoint(FROM, Some("source"))
            ))
        );
    }

    #[test]
    fn keeps_the_preview_when_an_unstarted_handoff_run_has_another_status() {
        for status in ["preparing", "queued", "failed", "cancelled", "rolled_back"] {
            let mut added = run("target", 2, TO, "destination");
            added.status = status.to_string();
            added.context_handoff_id = Some("handoff".to_string());
            let runs = [source_run(), added];
            assert_eq!(
                resolve_pending_handoff(Some((&runs, 1)), Some(&sel(TO, "destination")), &[]),
                Some(endpoints(
                    vec![endpoint(FROM, Some("source"))],
                    endpoint(TO, Some("destination"))
                )),
                "status {status}"
            );
        }
    }

    #[test]
    fn pending_handoff_appears_updates_destination_and_disappears_on_return() {
        let runs = [source_run()];
        let projection = Some((runs.as_slice(), 1));
        assert_eq!(
            resolve_pending_handoff(projection, Some(&sel(TO, "first")), &[]),
            Some(endpoints(
                vec![endpoint(FROM, Some("source"))],
                endpoint(TO, Some("first"))
            ))
        );
        assert_eq!(
            resolve_pending_handoff(projection, Some(&sel(TO, "second")), &[])
                .and_then(|result| result.to.model),
            Some("second".to_string())
        );
        assert_eq!(
            resolve_pending_handoff(projection, Some(&sel(FROM, "source")), &[]),
            None
        );
        assert_eq!(
            resolve_pending_handoff(projection, Some(&sel(FROM, "other")), &[]),
            None
        );
    }

    #[test]
    fn pending_handoff_stays_hidden_while_the_timeline_is_empty() {
        let runs = [source_run()];
        let selection_to = sel(TO, "first");
        assert_eq!(
            resolve_pending_handoff(Some((&runs, 0)), Some(&selection_to), &[]),
            None
        );
        assert_eq!(
            resolve_pending_handoff(Some((&runs, 1)), Some(&selection_to), &[])
                .and_then(|result| result.to.model),
            Some("first".to_string())
        );
    }

    #[test]
    fn resumes_compatible_account_overlays_without_a_handoff() {
        let providers = [
            provider(FROM, Some("codex"), Some("shared"), None),
            provider(TO, Some("codex"), Some("shared"), None),
        ];
        assert_eq!(
            resolve_pending_handoff(
                Some((&[source_run()], 1)),
                Some(&sel(TO, "target")),
                &providers
            ),
            None
        );
    }

    #[test]
    fn pending_handoff_skips_rolled_back_and_unstarted_runs() {
        let mut rolled_back = run("b", 2, "y", "m2");
        rolled_back.status = "rolled_back".to_string();
        rolled_back.started_at = Some("t".to_string());
        let mut first = run("a", 1, "x", "m1");
        first.started_at = Some("t".to_string());
        let runs = [first.clone(), rolled_back];
        assert_eq!(
            resolve_pending_handoff(Some((&runs, 1)), Some(&sel("z", "q")), &[]),
            Some(endpoints(
                vec![endpoint("x", Some("m1"))],
                endpoint("z", Some("q"))
            ))
        );

        let unstarted = [run("a", 1, "x", "m1")];
        assert_eq!(
            resolve_pending_handoff(Some((&unstarted, 1)), Some(&sel("z", "q")), &[]),
            None
        );
        let runs = [first];
        assert_eq!(resolve_pending_handoff(Some((&runs, 1)), None, &[]), None);
        assert_eq!(
            resolve_pending_handoff(None, Some(&sel("z", "q")), &[]),
            None
        );
    }

    #[test]
    fn pending_handoff_needs_different_drivers_or_continuation_groups() {
        let mut source = run("a", 1, "x", "m1");
        source.started_at = Some("t".to_string());
        let runs = [source];
        let selection = sel("y", "q");
        let different_driver = [
            provider("x", Some("codex"), Some("g"), None),
            provider("y", Some("claude"), Some("g"), None),
        ];
        assert!(
            resolve_pending_handoff(Some((&runs, 1)), Some(&selection), &different_driver)
                .is_some()
        );
        let no_target_group = [
            provider("x", Some("codex"), Some("g"), None),
            provider("y", Some("codex"), None, None),
        ];
        assert!(
            resolve_pending_handoff(Some((&runs, 1)), Some(&selection), &no_target_group).is_some()
        );
    }

    fn choice(id: &str, label: &str, is_default: Option<bool>) -> ProviderOptionChoice {
        ProviderOptionChoice {
            id: id.to_string(),
            label: label.to_string(),
            is_default,
        }
    }

    fn descriptor(
        id: &str,
        kind: &str,
        role: Option<&str>,
        current_value: Option<&str>,
        options: Vec<ProviderOptionChoice>,
    ) -> ProviderOptionDescriptor {
        ProviderOptionDescriptor {
            id: id.to_string(),
            kind: kind.to_string(),
            role: role.map(str::to_string),
            current_value: current_value.map(str::to_string),
            options,
        }
    }

    fn model(
        slug: &str,
        option_descriptors: Option<Vec<ProviderOptionDescriptor>>,
    ) -> ServerProviderModel {
        ServerProviderModel {
            slug: slug.to_string(),
            option_descriptors,
        }
    }

    fn switch_providers() -> Vec<HandoffProvider> {
        let descriptors = || {
            vec![
                descriptor(
                    "serviceTier",
                    "select",
                    None,
                    None,
                    vec![choice("fast", "Fast", None)],
                ),
                descriptor(
                    "thought_level",
                    "select",
                    Some("reasoning"),
                    None,
                    vec![
                        choice("medium", "Medium", Some(true)),
                        choice("high", "High", None),
                    ],
                ),
            ]
        };
        vec![provider(
            FROM,
            None,
            None,
            Some(vec![
                model("gpt", Some(descriptors())),
                model("mini", Some(descriptors())),
            ]),
        )]
    }

    fn switch_sel(model: &str, options: &[(&str, ProviderOptionValue)]) -> ModelSelection {
        selection(FROM, model, options)
    }

    #[test]
    fn switch_shows_only_what_changed_reading_unset_effort_as_default() {
        let providers = switch_providers();
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[]),
                &switch_sel("gpt", &[("thought_level", text("high"))]),
                &providers
            ),
            Some(ModelSwitchChange {
                model_changed: false,
                effort: Some(EffortChange {
                    from: "Medium".to_string(),
                    to: "High".to_string(),
                }),
            })
        );
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[]),
                &switch_sel("mini", &[]),
                &providers
            ),
            Some(ModelSwitchChange {
                model_changed: true,
                effort: None,
            })
        );
    }

    #[test]
    fn switch_ignores_changes_the_user_cannot_see() {
        let providers = switch_providers();
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[]),
                &switch_sel("gpt", &[("thought_level", text("medium"))]),
                &providers
            ),
            None
        );
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[]),
                &switch_sel("gpt", &[("serviceTier", text("fast"))]),
                &providers
            ),
            None
        );
        // A cataloged model without an effort control ignores stale effort options.
        let plain = [provider(FROM, None, None, Some(vec![model("plain", None)]))];
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("plain", &[("reasoningEffort", text("low"))]),
                &switch_sel("plain", &[("reasoningEffort", text("high"))]),
                &plain
            ),
            None
        );
    }

    #[test]
    fn switch_falls_back_to_stated_efforts_without_a_catalog() {
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[("reasoningEffort", text("low"))]),
                &switch_sel("gpt", &[("reasoningEffort", text("high"))]),
                &[]
            ),
            Some(ModelSwitchChange {
                model_changed: false,
                effort: Some(EffortChange {
                    from: "low".to_string(),
                    to: "high".to_string(),
                }),
            })
        );
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("pi", &[("thinking", text("low"))]),
                &switch_sel("pi", &[("thinking", text("high"))]),
                &[]
            ),
            Some(ModelSwitchChange {
                model_changed: false,
                effort: Some(EffortChange {
                    from: "low".to_string(),
                    to: "high".to_string(),
                }),
            })
        );
        assert_eq!(
            resolve_model_switch_change(
                &switch_sel("gpt", &[]),
                &switch_sel("gpt", &[("reasoningEffort", text("high"))]),
                &[]
            ),
            None
        );
    }

    fn single_model_provider(
        instance_id: &str,
        slug: &str,
        descriptor: ProviderOptionDescriptor,
    ) -> Vec<HandoffProvider> {
        vec![provider(
            instance_id,
            None,
            None,
            Some(vec![model(slug, Some(vec![descriptor]))]),
        )]
    }

    fn change(
        from: ModelSelection,
        to: ModelSelection,
        providers: &[HandoffProvider],
    ) -> Option<ModelSwitchChange> {
        resolve_model_switch_change(&from, &to, providers)
    }

    fn effort_change(from: &str, to: &str) -> Option<ModelSwitchChange> {
        Some(ModelSwitchChange {
            model_changed: false,
            effort: Some(EffortChange {
                from: from.to_string(),
                to: to.to_string(),
            }),
        })
    }

    #[test]
    fn variant_with_default_choice_reads_as_default() {
        let providers = single_model_provider(
            "p",
            "m",
            descriptor(
                "variant",
                "select",
                None,
                None,
                vec![
                    choice("t3:default", "Default", None),
                    choice("max", "Max", None),
                ],
            ),
        );
        assert_eq!(
            change(
                sel("p", "m"),
                selection("p", "m", &[("variant", text("max"))]),
                &providers
            ),
            effort_change("Default", "Max")
        );
    }

    #[test]
    fn variant_without_default_choice_ignores_implicit_effort() {
        let providers = single_model_provider(
            "p",
            "m",
            descriptor(
                "variant",
                "select",
                None,
                None,
                vec![choice("low", "Low", Some(true)), choice("max", "Max", None)],
            ),
        );
        assert_eq!(
            change(
                sel("p", "m"),
                selection("p", "m", &[("variant", text("max"))]),
                &providers
            ),
            None
        );
    }

    #[test]
    fn effort_reads_current_value_then_explicit_choice() {
        let providers = single_model_provider(
            "p",
            "m",
            descriptor(
                "effort",
                "select",
                None,
                Some("high"),
                vec![
                    choice("low", "Low", Some(true)),
                    choice("high", "High", None),
                ],
            ),
        );
        assert_eq!(
            change(
                sel("p", "m"),
                selection("p", "m", &[("effort", text("low"))]),
                &providers
            ),
            effort_change("High", "Low")
        );
        assert_eq!(
            change(sel("p", "m"), sel("p", "x"), &providers),
            Some(ModelSwitchChange {
                model_changed: true,
                effort: None,
            })
        );
    }

    #[test]
    fn effort_without_default_is_unset_until_chosen() {
        let providers = single_model_provider(
            "p",
            "m",
            descriptor(
                "effort",
                "select",
                None,
                None,
                vec![choice("low", "Low", None)],
            ),
        );
        assert_eq!(
            change(
                selection("p", "m", &[("effort", text("low"))]),
                selection("p", "m", &[("effort", text("zzz"))]),
                &providers
            ),
            effort_change("Low", "zzz")
        );
        assert_eq!(
            change(
                sel("p", "m"),
                selection("p", "m", &[("effort", text("low"))]),
                &providers
            ),
            None
        );
    }

    #[test]
    fn stated_effort_skips_boolean_options() {
        assert_eq!(
            change(
                selection(
                    "q",
                    "a",
                    &[("effort", flag(true)), ("reasoning", text("hi"))]
                ),
                selection("q", "a", &[("effort", text("lo"))]),
                &[]
            ),
            effort_change("hi", "lo")
        );
    }
}
