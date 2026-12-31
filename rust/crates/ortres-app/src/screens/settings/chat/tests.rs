use core::prelude::v1::test;

use super::*;
use std::cell::RefCell;

fn now() -> Now {
    Now {
        year: 2024,
        month: 1,
        day: 1,
        weekday: 1,
        minute_of_day: 10 * 60,
    }
}
fn recorded_settings() -> Settings {
    Settings::default()
}
fn ready(page: Page) -> ScreenState {
    ScreenState::ready(
        page,
        "env-fixture",
        Connection::Connected { can_manage: true },
        recorded_settings(),
        now(),
    )
}
fn text(rows: &[RenderedRow]) -> Vec<&str> {
    rows.iter().map(|r| r.title.as_str()).collect()
}
fn option_labels(control: &Control) -> Vec<&str> {
    if let Control::Select { options, .. } = control {
        options.iter().map(String::as_str).collect()
    } else {
        Vec::new()
    }
}

#[test]
fn every_string_is_verbatim_from_the_web_sources() {
    let snooze = include_str!(
        "../../../../../../../apps/web/src/components/settings/SnoozePresetsSettings.tsx"
    );
    let logic = include_str!(
        "../../../../../../../apps/web/src/components/settings/SnoozePresetsSettings.logic.ts"
    );
    let panels =
        include_str!("../../../../../../../apps/web/src/components/settings/SettingsPanels.tsx");
    let runtime =
        include_str!("../../../../../../../packages/client-runtime/src/state/threadSettled.ts");
    let vox = [
        s::RICH_TEXT_DESC,
        s::SEND_SHORTCUT_DESC,
        s::RICH_TEXT,
        s::SEND_SHORTCUT,
        s::SKILLS_SLASH_DESC,
        s::SKILLS_SLASH,
        s::FOLLOW_UP,
        s::SIDE_THREADS_OPEN,
        s::TOOL_CALLS,
        s::TOOL_CALLS_DESC,
        s::SR_ANNOUNCEMENTS,
        s::SR_ANNOUNCEMENTS_DESC,
        s::SR_TITLE,
        s::SR_TITLE_DESC,
        s::SECTION_COMPOSER,
        s::SECTION_FOLLOW_UPS,
        s::SECTION_SIDE_THREADS,
        s::SECTION_ACTIVITY,
        s::SECTION_SCREEN_READER,
        s::QUEUE,
        s::STEER,
        s::SIDE_PANEL,
        s::MAIN_VIEW,
        s::SHOW_ALL,
        s::HIDE_SUCCESSFUL,
        s::HIDE_ALL,
        s::ZEN,
        s::STATUS_ONLY,
        s::STATUS_AND_MESSAGES,
        s::EVERYTHING,
        s::MIXED,
        s::FALLBACK_LOCAL,
        s::FALLBACK_ANY,
        s::FALLBACK_NONE,
        s::STREAM_TURN,
        s::STREAM_PARAGRAPH,
    ];
    for value in vox {
        assert!(
            panels.contains(value),
            "missing from SettingsPanels.tsx: {value}"
        );
    }
    let thread = [
        s::SECTION_NEW_PROJECTS,
        s::SECTION_SNOOZE,
        s::SECTION_USAGE_LIMITS,
        s::SECTION_AUTO_SETTLE,
        s::SECTION_TEXT_GENERATION,
        s::ADD_PROJECT_DIR_DESC,
        s::ADD_PROJECT_DIR,
        s::GHQ_DESC,
        s::GHQ,
        s::USAGE_AUTO_RESUME_DESC,
        s::RESUME_AFTER_LIMITS,
        s::USAGE_SNOOZE_DESC,
        s::SNOOZE_UNTIL_LIMITS,
        s::AUTO_SETTLE_MERGE_DESC,
        s::AUTO_SETTLE_MERGED,
        s::AUTO_SETTLE_INACTIVE_DESC,
        s::AUTO_SETTLE_INACTIVE,
        s::AUTO_SETTLE_DAYS_DESC,
        s::KEEP_PR,
        s::KEEP_PR_DESC,
        s::TEXT_MODEL_AUTO_DESC,
        s::TEXT_MODEL_DESC,
        s::CONNECT_ENV_MODEL,
        s::NO_TEXT_PROVIDERS,
        s::FALLBACK,
        s::FALLBACK_DESC,
        s::MIXED_STREAMING,
        s::RESPONSE_STREAMING,
    ];
    for value in thread {
        assert!(
            panels.contains(value),
            "missing from SettingsPanels.tsx: {value}"
        );
    }
    let resets = [
        s::RESET_RICH_TEXT,
        s::RESET_SEND_SHORTCUT,
        s::RESET_SKILLS_SLASH,
        s::RESET_FOLLOW_UP,
        s::RESET_SIDE_THREADS,
        s::RESET_TOOL_CALLS,
        s::RESET_SR_ANNOUNCEMENTS,
        s::RESET_SR_TITLE,
        s::RESET_ADD_PROJECT_DIR,
        s::RESET_GHQ,
        s::RESET_AUTO_SETTLE_MERGE,
        s::RESET_AUTO_SETTLE,
        s::RESET_TEXT_MODEL,
        s::RESET_FALLBACK,
        s::RESET_STREAMING,
    ];
    for value in resets {
        assert!(panels.contains(value), "missing reset: {value}");
    }
    let sn = [
        s::SNOOZE_DESC,
        s::RESET_SNOOZE,
        s::PASSED_TODAY,
        s::DUPLICATE_OPTION,
        s::SAME_TIME,
        s::ADD_OPTION,
        s::MENUS_ONLY_CUSTOM,
        s::WHEN,
        s::TIME,
        s::DECREASE,
        s::AMOUNT,
        s::INCREASE,
        s::UNIT,
        s::TODAY,
        s::TOMORROW,
        s::THIS_MORNING,
        s::THIS_AFTERNOON,
        s::THIS_EVENING,
        s::NEXT_WEEK,
    ];
    for value in sn {
        assert!(
            snooze.contains(value) || runtime.contains(value),
            "missing from the snooze sources: {value}"
        );
    }
    for template in [
        "Snooze option {number}",
        "Remove snooze option {number}",
        "Menu now: {options}",
        "Up to",
        "options",
        "In {count}",
    ] {
        assert!(
            snooze.contains(template) || runtime.contains(template),
            "missing template: {template}"
        );
    }
    assert!(logic.contains("reconcileSnoozeDraft"));
    assert!(logic.contains("sortSnoozeRows"));
    assert!(runtime.contains("export function snoozePresetId"));
    assert!(runtime.contains("export function resolveSnoozePreset"));
    assert!(runtime.contains("export function resolveSnoozePresets"));
    for weekday in [
        s::MONDAY,
        s::TUESDAY,
        s::WEDNESDAY,
        s::THURSDAY,
        s::FRIDAY,
        s::SATURDAY,
        s::SUNDAY,
    ] {
        assert!(runtime.contains(weekday));
    }
    assert_eq!(
        s::modifier_enter_multiline("Ctrl"),
        "Ctrl + Enter for multiline prompts"
    );
    assert_eq!(s::modifier_enter_always("Ctrl"), "Ctrl + Enter always");
    assert_eq!(s::snooze_option(2), "Snooze option 2");
    assert_eq!(s::remove_snooze_option(3), "Remove snooze option 3");
    assert_eq!(s::menu_now("In 1 hour"), "Menu now: In 1 hour");
    assert_eq!(s::in_minutes(1), "In 1 minute");
    assert_eq!(s::in_minutes(30), "In 30 minutes");
    assert_eq!(s::in_hours(1), "In 1 hour");
    assert_eq!(s::in_days(2), "In 2 days");
    assert_eq!(s::min_units(DurationUnit::Hours), "hour");
    assert_eq!(s::max_units(DurationUnit::Days), "days");
}

#[test]
fn recorded_fixture_has_defaults_and_no_real_paths_or_secrets() {
    let raw = include_str!("fixture.json");
    for forbidden in [
        "sk-", "ghp_", "Bearer ", "password", "secret", "C:\\\\", "/home/", "/Users/", "token=",
    ] {
        assert!(
            !raw.to_lowercase().contains(&forbidden.to_lowercase()),
            "fixture contains {forbidden}"
        );
    }
    assert!(raw.contains("\"sendShortcut\": \"enter\""));
    assert!(raw.contains("\"minutes\": 60"));
    assert!(raw.contains("\"day\": \"monday\""));
    assert_eq!(default_snooze_presets().len(), 5);
    assert_eq!(parse_snooze_time("09:00"), Some(540));
    assert_eq!(parse_snooze_time("24:00"), None);
    assert_eq!(parse_snooze_time("9:00"), None);
    assert_eq!(parse_snooze_time("09:60"), None);
    assert_eq!(format_snooze_time(18 * 60), "18:00");
    assert_eq!(
        snooze_preset_id(SnoozePresetSetting::After { minutes: 60 }),
        "after:60"
    );
    assert_eq!(
        snooze_preset_id(SnoozePresetSetting::At {
            day: SnoozePresetDay::Monday,
            time_minutes: 540
        }),
        "at:monday:09:00"
    );
}

#[test]
fn snooze_resolution_matches_the_recorded_day() {
    let n = now();
    let after = resolve_snooze_preset(SnoozePresetSetting::After { minutes: 60 }, n).unwrap();
    assert_eq!(after.label, "In 1 hour");
    assert_eq!(after.when_label, "11:00");
    assert_eq!(after.snoozed_until_key, "2024-01-01T11:00:00");
    let after_day =
        resolve_snooze_preset(SnoozePresetSetting::After { minutes: 24 * 60 }, n).unwrap();
    assert_eq!(after_day.label, "In 1 day");
    assert_eq!(after_day.when_label, "Tue 10:00");
    assert_eq!(after_day.snoozed_until_key, "2024-01-02T10:00:00");
    let evening = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 18 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(evening.label, "This evening");
    assert_eq!(evening.when_label, "18:00");
    let morning = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 9 * 60,
        },
        Now {
            minute_of_day: 8 * 60,
            ..n
        },
    )
    .unwrap();
    assert_eq!(morning.label, "This morning");
    assert!(
        resolve_snooze_preset(
            SnoozePresetSetting::At {
                day: SnoozePresetDay::Today,
                time_minutes: 10 * 60
            },
            n
        )
        .is_none(),
        "a passed Today option is left out"
    );
    let afternoon = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 15 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(afternoon.label, "This afternoon");
    let tomorrow = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tomorrow,
            time_minutes: 9 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(tomorrow.label, "Tomorrow");
    assert_eq!(tomorrow.when_label, "09:00", "the label names the day");
    let monday = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Monday,
            time_minutes: 9 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(monday.label, "Next week");
    assert_eq!(monday.when_label, "Mon 09:00");
    assert_eq!(monday.snoozed_until_key, "2024-01-08T09:00:00");
    let tuesday = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tuesday,
            time_minutes: 9 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(tuesday.label, "Tomorrow");
    let sunday = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Sunday,
            time_minutes: 9 * 60,
        },
        n,
    )
    .unwrap();
    assert_eq!(sunday.label, "Sunday");
    assert_eq!(sunday.when_label, "09:00");
    let next_tuesday = resolve_snooze_preset(
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tuesday,
            time_minutes: 9 * 60,
        },
        Now {
            year: 2024,
            month: 1,
            day: 2,
            weekday: 2,
            minute_of_day: 10 * 60,
        },
    )
    .unwrap();
    assert_eq!(next_tuesday.label, "Next Tuesday");
    assert_eq!(next_tuesday.snoozed_until_key, "2024-01-09T09:00:00");
}

#[test]
fn menu_order_dedupes_and_disambiguates_repeated_labels() {
    let n = now();
    let defaults = resolve_snooze_presets(n, &default_snooze_presets());
    let labels: Vec<&str> = defaults.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "In 1 hour",
            "In 3 hours",
            "This evening",
            "Tomorrow",
            "Next week"
        ]
    );
    let wakes: Vec<i64> = defaults.iter().map(|p| p.wake_minute).collect();
    assert!(wakes.windows(2).all(|w| w[0] < w[1]), "soonest first");
    let dup_wake = [
        SnoozePresetSetting::After { minutes: 30 },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 10 * 60 + 30,
        },
    ];
    let dedup = resolve_snooze_presets(n, &dup_wake);
    assert_eq!(dedup.len(), 1);
    let preview = previews_for(n, &dup_wake);
    assert!(matches!(&preview[0].1, Preview::Menu { .. }));
    assert_eq!(preview[1].1, Preview::Muted(s::SAME_TIME));
    let dup_id = [
        SnoozePresetSetting::After { minutes: 60 },
        SnoozePresetSetting::After { minutes: 60 },
    ];
    assert_eq!(
        previews_for(n, &dup_id)[1].1,
        Preview::Muted(s::DUPLICATE_OPTION)
    );
    let passed = [SnoozePresetSetting::At {
        day: SnoozePresetDay::Today,
        time_minutes: 9 * 60,
    }];
    assert_eq!(
        previews_for(n, &passed)[0].1,
        Preview::Muted(s::PASSED_TODAY)
    );
    let repeated = [
        SnoozePresetSetting::After { minutes: 60 },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 11 * 60,
        },
    ];
    let (order, _) = menu_order(n, &repeated);
    assert_eq!(order.len(), 1, "same wake minute collapses");
    let repeated_day = [
        SnoozePresetSetting::After { minutes: 60 },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 12 * 60,
        },
    ];
    let (_, line) = menu_order(n, &repeated_day);
    assert_eq!(line, "Menu now: In 1 hour · This afternoon");
    assert_eq!(menu_order(n, &[]).1, s::MENUS_ONLY_CUSTOM);
    let same_label = [
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 18 * 60,
        },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 19 * 60,
        },
    ];
    let (order, line) = menu_order(n, &same_label);
    assert_eq!(order, vec!["This evening 18:00", "This evening 19:00"]);
    assert_eq!(line, "Menu now: This evening 18:00 · This evening 19:00");
}

#[test]
fn editor_helpers_copy_the_logic_rules() {
    assert_eq!(
        reconcile_snooze_draft(&[1, 2, 3], &2),
        Reconcile::Pending(vec![3])
    );
    assert_eq!(reconcile_snooze_draft(&[1, 2], &9), Reconcile::Adopt);
    assert_eq!(reconcile_snooze_draft::<i32>(&[], &9), Reconcile::Adopt);
    let defaults = default_snooze_presets();
    assert_eq!(
        next_candidate(&defaults),
        SnoozePresetSetting::After { minutes: 30 }
    );
    assert_eq!(
        next_candidate(&[
            SnoozePresetSetting::After { minutes: 60 },
            SnoozePresetSetting::After { minutes: 180 }
        ]),
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 18 * 60
        }
    );
    let full = add_candidates()[..8].to_vec();
    assert_eq!(
        next_candidate(&full),
        SnoozePresetSetting::After { minutes: 60 }
    );
    assert!(same_snooze_presets(
        &[
            SnoozePresetSetting::After { minutes: 60 },
            SnoozePresetSetting::After { minutes: 180 }
        ],
        &[
            SnoozePresetSetting::After { minutes: 180 },
            SnoozePresetSetting::After { minutes: 60 }
        ]
    ));
    assert!(!same_snooze_presets(&defaults, &defaults[..4]));
    assert_eq!(split_minutes(1440), (1, DurationUnit::Days));
    assert_eq!(split_minutes(120), (2, DurationUnit::Hours));
    assert_eq!(split_minutes(90), (90, DurationUnit::Minutes));
    assert_eq!(unit_for(59, DurationUnit::Hours), DurationUnit::Minutes);
    assert_eq!(unit_for(60, DurationUnit::Hours), DurationUnit::Hours);
    assert_eq!(clamp_amount(0, DurationUnit::Hours), 1);
    assert_eq!(clamp_amount(999, DurationUnit::Hours), 720);
    assert_eq!(
        clamp_amount(i64::MAX, DurationUnit::Minutes),
        MAX_SNOOZE_PRESET_MINUTES
    );
    assert_eq!(
        minutes_from_amount(720, DurationUnit::Hours),
        MAX_SNOOZE_PRESET_MINUTES
    );
    assert_eq!(DurationUnit::Hours.label(1), "1 hour");
    assert_eq!(DurationUnit::Days.label(2), "2 days");
    let n = now();
    let (presets, keys) = sort_snooze_rows(&defaults, &[0, 1, 2, 3, 4], n);
    assert_eq!(
        keys,
        vec![0, 1, 2, 3, 4],
        "defaults already sorted at 10:00"
    );
    assert_eq!(presets[0], SnoozePresetSetting::After { minutes: 60 });
    let passed = vec![
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time_minutes: 9 * 60,
        },
        SnoozePresetSetting::After { minutes: 60 },
    ];
    let (_, keys) = sort_snooze_rows(&passed, &[10, 20], n);
    assert_eq!(
        keys,
        vec![20, 10],
        "no wake sorts last and ties stay stable"
    );
    let mem = KindMemory {
        minutes: 45,
        time_minutes: 12 * 60,
    };
    assert_eq!(
        with_when(SnoozePresetSetting::After { minutes: 30 }, None, mem),
        SnoozePresetSetting::After { minutes: 30 }
    );
    assert_eq!(
        with_when(
            SnoozePresetSetting::At {
                day: SnoozePresetDay::Today,
                time_minutes: 600
            },
            None,
            mem
        ),
        SnoozePresetSetting::After { minutes: 45 }
    );
    assert_eq!(
        with_when(
            SnoozePresetSetting::After { minutes: 30 },
            Some(SnoozePresetDay::Friday),
            mem
        ),
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Friday,
            time_minutes: 12 * 60
        }
    );
    assert_eq!(
        with_when(
            SnoozePresetSetting::At {
                day: SnoozePresetDay::Today,
                time_minutes: 600
            },
            Some(SnoozePresetDay::Friday),
            mem
        ),
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Friday,
            time_minutes: 600
        }
    );
}

#[test]
fn snooze_editor_keeps_keys_drafts_and_writes() {
    let n = now();
    let mut editor = SnoozeEditor::new(default_snooze_presets(), n, false);
    assert!(!editor.reset_visible());
    assert!(editor.add(), "five defaults leave room for one more");
    assert_eq!(editor.presets.len(), 6);
    assert_eq!(
        editor.presets[5],
        SnoozePresetSetting::After { minutes: 30 }
    );
    assert!(editor.replace_at(0, SnoozePresetSetting::After { minutes: 120 }));
    assert_eq!(editor.written.len(), 2);
    // Echo of the first write is acknowledged; the second stays pending.
    editor.saved = editor.written[0].clone();
    editor.reconcile(n);
    assert_eq!(editor.written.len(), 1);
    // Unrelated server value replaces the draft with fresh keys.
    editor.saved = default_snooze_presets();
    let old_key_top = editor.keys[0];
    editor.reconcile(n);
    assert!(editor.written.is_empty());
    assert!(!editor.keys.contains(&old_key_top) || old_key_top >= 5);
    let before_failed = editor.saved_source.clone();
    editor.on_failed();
    assert!(editor.written.is_empty());
    assert!(before_failed.is_some());
    assert!(editor.replace_at(0, SnoozePresetSetting::After { minutes: 120 }));
    assert!(editor.reset_visible());
    assert!(editor.reset(n));
    assert!(!editor.reset_visible());
    editor.settle(n);
    // A second identical edit is a no-op unless scopes disagree.
    assert!(!editor.save(editor.presets.clone(), editor.keys.clone()));
    editor.mixed = true;
    assert!(editor.save(editor.presets.clone(), editor.keys.clone()));
    let mut full = SnoozeEditor::new(add_candidates()[..8].to_vec(), n, false);
    assert!(!full.add());
    assert!(full.remove(0));
    assert_eq!(full.presets.len(), 7);
}

#[test]
fn pages_have_the_web_section_rows_order_and_controls() {
    let chat = ready(Page::Chat);
    let sections = super::sections(&chat);
    assert_eq!(
        sections.iter().map(|s| s.title).collect::<Vec<_>>(),
        vec![
            s::SECTION_COMPOSER,
            s::SECTION_FOLLOW_UPS,
            s::SECTION_SIDE_THREADS,
            s::SECTION_ACTIVITY,
            s::SECTION_SCREEN_READER
        ]
    );
    assert_eq!(
        sections[0]
            .rows
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "composer-rich-text",
            "send-shortcut",
            "skills-in-slash-menu"
        ]
    );
    assert_eq!(
        option_labels(&sections[0].rows[1].control),
        vec![
            "enter=Enter",
            "mod-enter-multiline=Ctrl + Enter for multiline prompts",
            "mod-enter=Ctrl + Enter always"
        ]
    );
    assert_eq!(
        option_labels(&sections[1].rows[0].control),
        vec!["queue=Queue", "steer=Steer"]
    );
    assert!(sections[1].rows[0].description.contains("Ctrl + Enter"));
    assert_eq!(
        option_labels(&sections[2].rows[0].control),
        vec!["panel=Side panel", "main=Main view"]
    );
    assert!(
        sections[2].rows[0]
            .description
            .contains("opens it in the main view")
    );
    assert_eq!(
        option_labels(&sections[3].rows[0].control),
        vec![
            "showAll=Show all",
            "hideSuccessful=Hide successful",
            "hideAll=Hide all",
            "zen=Zen"
        ]
    );
    assert_eq!(
        option_labels(&sections[4].rows[0].control),
        vec![
            "status=Status only",
            "messages=Status and messages",
            "everything=Everything"
        ]
    );
    let threads = ready(Page::Threads);
    let sections = super::sections(&threads);
    assert_eq!(
        sections.iter().map(|s| s.title).collect::<Vec<_>>(),
        vec![
            s::SECTION_NEW_PROJECTS,
            s::SECTION_SNOOZE,
            s::SECTION_USAGE_LIMITS,
            s::SECTION_AUTO_SETTLE,
            s::SECTION_TEXT_GENERATION
        ]
    );
    assert_eq!(
        sections.iter().map(|s| s.rows.len()).collect::<Vec<_>>(),
        vec![2, 1, 2, 4, 3]
    );
    assert!(
        matches!(&sections[0].rows[0].control, Control::Input { value, placeholder: Some(placeholder), .. } if value.is_empty() && placeholder == "~/")
    );
    assert!(matches!(&sections[1].rows[0].control, Control::Presets));
    assert_eq!(
        option_labels(&sections[4].rows[1].control),
        vec![
            "local=Local models only",
            "any=Any provider",
            "none=Don't fall back"
        ]
    );
    assert_eq!(
        option_labels(&sections[4].rows[2].control),
        vec![
            "turn=Wait for the full response",
            "paragraph=Show finished paragraphs"
        ]
    );
    let mut mixed = ready(Page::Threads);
    mixed.mixed_add_project_directory = true;
    mixed.mixed_response_streaming = true;
    mixed.model_state = ModelState::Mixed;
    let mixed_sections = super::sections(&mixed);
    assert!(
        matches!(&mixed_sections[0].rows[0].control, Control::Input { value, placeholder: Some(p), .. } if value.is_empty() && p == s::MIXED)
    );
    assert!(
        matches!(&mixed_sections[4].rows[0].control, Control::ModelPicker { value: None, state } if state == s::MIXED)
    );
    assert!(
        matches!(&mixed_sections[4].rows[2].control, Control::Select { value, .. } if value.is_empty())
    );
    assert_eq!(mixed_sections[4].rows[2].description, s::MIXED_STREAMING);
    assert_eq!(mixed_sections[4].rows[1].title, s::FALLBACK);
    mixed.mixed_add_project_directory = false;
    mixed.mixed_response_streaming = false;
    mixed.model_state = ModelState::NoProviders;
    assert!(
        matches!(&super::sections(&mixed)[4].rows[0].control, Control::ModelPicker { state, .. } if state == s::NO_TEXT_PROVIDERS)
    );
}

#[test]
fn loading_failed_denied_disconnected_empty_and_no_permission_states() {
    let loading = ScreenState::loading(Page::Chat, now());
    let loading_view = super::view(&loading, &Theme::dark(), 700.0, 0);
    assert!(
        loading_view.loading
            && !loading_view.denied
            && !loading_view.empty
            && loading_view.rows.is_empty()
    );
    let mut failed = ready(Page::Chat);
    failed.load = LoadState::Failed("settings unreadable".into());
    assert_eq!(
        super::view(&failed, &Theme::dark(), 700.0, 0)
            .failed
            .as_deref(),
        Some("settings unreadable")
    );
    assert!(super::sections(&failed).is_empty());
    assert_eq!(catch_scan_error(""), "The settings failed to load.");
    let mut denied = ready(Page::Threads);
    denied.connection = Connection::Denied;
    let denied_view = super::view(&denied, &Theme::dark(), 700.0, 0);
    assert!(denied_view.denied && denied_view.no_permission);
    assert!(!denied.can_manage());
    for section in super::sections(&denied) {
        for row in section.rows {
            let disabled = match row.control {
                Control::Toggle { disabled, .. }
                | Control::Select { disabled, .. }
                | Control::Input { disabled, .. }
                | Control::Number { disabled, .. } => disabled,
                Control::Presets | Control::ModelPicker { .. } => true,
            };
            assert!(
                disabled || row.reset.as_ref().is_some_and(|b| b.disabled),
                "denied row {} must be disabled",
                row.id
            );
        }
    }
    let mut disconnected = ready(Page::Chat);
    disconnected.connection = Connection::Disconnected("Connection lost".into());
    let view_d = super::view(&disconnected, &Theme::dark(), 700.0, 0);
    assert_eq!(view_d.disconnected.as_deref(), Some("Connection lost"));
    assert!(!disconnected.can_manage());
    let mut no_env = ScreenState::loading(Page::Threads, now());
    no_env.environment_id = None;
    no_env.load = LoadState::Ready(Settings::default());
    no_env.connection = Connection::Denied;
    let empty_view = super::view(&no_env, &Theme::dark(), 700.0, 0);
    assert!(empty_view.empty);
    assert!(!empty_view.no_permission);
    assert!(
        super::sections(&no_env)
            .iter()
            .all(|section| section.rows.iter().all(|row| matches!(
                &row.control,
                Control::Presets | Control::ModelPicker { .. }
            ) || matches!(
                &row.control,
                Control::Toggle { disabled: true, .. }
                    | Control::Select { disabled: true, .. }
                    | Control::Input { disabled: true, .. }
                    | Control::Number { disabled: true, .. }
            )))
    );
}

#[test]
fn mutations_are_permission_gated_and_centralised() {
    struct Recorder {
        calls: RefCell<Vec<String>>,
    }
    impl SettingsMutations for Recorder {
        fn update_settings(&mut self, mutation: &Mutation) {
            self.calls
                .borrow_mut()
                .push(format!("setting:{mutation:?}"));
        }
        fn set_snooze_presets(&mut self, presets: &[SnoozePresetSetting]) {
            self.calls
                .borrow_mut()
                .push(format!("snooze:{}", presets.len()));
        }
    }
    let mut state = ready(Page::Threads);
    let mut recorder = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    assert!(dispatch_row_edit(
        &mut state,
        Mutation::SetSendShortcut(SendShortcut::ModEnter),
        &mut recorder
    ));
    assert_eq!(
        state.settings().unwrap().send_shortcut,
        SendShortcut::ModEnter
    );
    assert_eq!(super::sections(&state)[4].rows[1].title, s::FALLBACK);
    assert!(dispatch_row_edit(
        &mut state,
        Mutation::SetSnoozeLimitedThreads(false),
        &mut recorder
    ));
    assert!(!state.settings().unwrap().snooze_limited_threads);
    assert!(save_snooze_editor(
        &mut state,
        |editor| editor.add(),
        &mut recorder
    ));
    assert_eq!(state.snooze.presets.len(), 6);
    assert_eq!(state.settings().unwrap().snooze_presets.len(), 6);
    assert_eq!(recorder.calls.borrow().len(), 3);
    assert_eq!(recorder.calls.borrow()[2], "snooze:6");
    state.snooze.presets = add_candidates()[..8].to_vec();
    assert!(
        !save_snooze_editor(&mut state, |editor| editor.add(), &mut recorder),
        "a full list is a no-op"
    );
    let mut denied = ready(Page::Chat);
    denied.connection = Connection::Denied;
    let before = recorder.calls.borrow().len();
    assert!(!dispatch_row_edit(
        &mut denied,
        Mutation::SetComposerRichText(false),
        &mut recorder
    ));
    assert!(!save_snooze_editor(
        &mut denied,
        |editor| editor.add(),
        &mut recorder
    ));
    assert_eq!(
        recorder.calls.borrow().len(),
        before,
        "denied writes never reach the server"
    );
    assert!(apply_mutation(&denied, Mutation::ResetToDefault("snooze".into())).is_none());
}

#[test]
fn keyboard_alone_navigates_rows_and_actions() {
    let mut state = ready(Page::Chat);
    assert_eq!(handle_key(&state, "ArrowDown"), Some(Intent::Focus(1)));
    state.focus = 1;
    assert_eq!(handle_key(&state, "ArrowDown"), Some(Intent::Focus(2)));
    assert_eq!(handle_key(&state, "ArrowUp"), Some(Intent::Focus(0)));
    assert_eq!(handle_key(&state, "Enter"), Some(Intent::Activate(1)));
    assert_eq!(handle_key(&state, " "), Some(Intent::Activate(1)));
    assert_eq!(handle_key(&state, "Escape"), Some(Intent::Back));
    state.focus = 999;
    assert_eq!(handle_key(&state, "Enter"), None);
    assert_eq!(move_focus(0, 9, -1), 0);
    assert_eq!(move_focus(8, 9, 1), 8);
    assert_eq!(move_focus(0, 0, 1), 0);
}

#[test]
fn long_pages_draw_only_the_visible_window_at_ninety_pixels_width() {
    let chat = ready(Page::Chat);
    let threads = ready(Page::Threads);
    let theme = Theme::dark();
    let chat_view = super::view(&chat, &theme, 900.0, 0);
    assert_eq!(chat_view.layout.width, 900.0);
    assert!(chat_view.layout.content_width <= 760.0);
    assert_eq!(chat_view.total_rows, 8);
    assert_eq!(chat_view.rows.len(), 8);
    assert_eq!(text(&chat_view.rows)[0], s::RICH_TEXT);
    let threads_view = super::view(&threads, &theme, 900.0, 0);
    assert_eq!(threads_view.total_rows, 12);
    assert_eq!(threads_view.rows.len(), 12);
    let short = super::view(&threads, &theme, 96.0, 0);
    assert_eq!(short.total_rows, 12);
    assert!(
        short.rows.len() <= 4,
        "only the visible rows are drawn, got {}",
        short.rows.len()
    );
    let scrolled = super::view(&threads, &theme, 96.0, 9);
    assert_eq!(scrolled.rows[0].row_index, 9);
    assert_eq!(visible_range(0, 0, 600.0, 48.0), 0..0);
    assert_eq!(visible_range(500, 10, 600.0, 48.0), 10..10);
    assert_eq!(
        super::view(&chat, &theme, 900.0, 0),
        super::view(&chat, &theme, 900.0, 0),
        "pure projection, no timer-driven repaint"
    );
    assert_eq!(
        chat_view.rows.iter().map(|r| r.top).collect::<Vec<_>>(),
        vec![0.0, 48.0, 96.0, 144.0, 192.0, 240.0, 288.0, 336.0]
    );
    // Light and dark both project the same content.
    assert_eq!(
        super::view(&chat, &Theme::light(), 900.0, 0).rows,
        chat_view.rows
    );
}
