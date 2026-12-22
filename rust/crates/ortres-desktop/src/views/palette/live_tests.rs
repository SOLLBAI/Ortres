//! Against a running server: `ORTRES_TEST_SERVER`, `ORTRES_TEST_TOKEN_FILE` and
//! `ORTRES_TEST_QUERY` (a word some message holds), then `cargo test -- --ignored live_`.

use std::time::{Duration, Instant};

use eframe::egui::{Modifiers, RawInput};

use super::search::server_query;
use super::*;
use crate::i18n::I18n;
use crate::server::ServerTarget;
use crate::shortcuts::WindowState;
use crate::unported::Screen;
use crate::views::settings::ClientSettings;
use crate::views::sidebar::Sidebar;
use crate::window_shell::{Theme, tokens};

fn env(name: &str) -> String {
    std::env::var(name).expect(name)
}

fn key(key: Key, shift: bool) -> Event {
    let mac = cfg!(target_os = "macos");
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers {
            command: true,
            ctrl: !mac,
            mac_cmd: mac,
            shift,
            alt: false,
        },
    }
}

#[test]
#[ignore = "needs a running server"]
fn live_keybindings_and_message_search() {
    let ctx = egui::Context::default();
    let target = ServerTarget {
        address: env("ORTRES_TEST_SERVER"),
        token_file: env("ORTRES_TEST_TOKEN_FILE").into(),
    };
    let server = Server::open(&target, &ctx).expect("server");
    let started = Instant::now();
    while server.connection.session().is_none() || server.store.shell().snapshot.is_none() {
        assert!(started.elapsed() < Duration::from_secs(30), "no connection");
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut sidebar = Sidebar::default();
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        let cx = ViewContext {
            server: Some(&server),
            i18n: &I18n::default(),
            tokens: &tokens(Theme::Light),
            screen: &Screen::Home,
            preferences: &ClientSettings::default(),
        };
        sidebar.show(ui, &cx);
    });
    output.textures_delta.clear();

    let mut shortcuts = Shortcuts::default();
    let run = |shortcuts: &mut Shortcuts, event: Event, screen: &Screen| {
        let state = WindowState {
            server: Some(&server),
            screen,
            sidebar: &sidebar,
            palette_open: false,
            right_panel_open: false,
        };
        let input = RawInput {
            events: vec![event],
            ..Default::default()
        };
        let mut actions = Vec::new();
        let mut output = ctx.run_ui(input, |ui| actions = shortcuts.handle(ui.ctx(), &state));
        output.textures_delta.clear();
        actions
    };
    let palette_key = run(&mut shortcuts, key(Key::K, false), &Screen::Home);
    println!("bindings from the server: {}", shortcuts.bindings().len());
    assert_eq!(palette_key, [Action::TogglePalette]);
    let next = run(&mut shortcuts, key(Key::CloseBracket, true), &Screen::Home);
    println!("thread.next from home: {next:?}");
    assert!(matches!(next[..], [Action::Open(Screen::Thread { .. })]));

    let query = env("ORTRES_TEST_QUERY");
    let mut palette = Palette::default();
    palette.open(&ctx);
    let i18n = I18n::default();
    let tokens = tokens(Theme::Light);
    let started = Instant::now();
    let mut time = 0.0;
    let mut events = vec![Event::Text(query.clone())];
    loop {
        time += 0.2;
        let input = RawInput {
            events: std::mem::take(&mut events),
            time: Some(time),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            let cx = ViewContext {
                server: Some(&server),
                i18n: &i18n,
                tokens: &tokens,
                screen: &Screen::Home,
                preferences: &ClientSettings::default(),
            };
            palette.show(ui, &cx, &shortcuts);
        });
        output.textures_delta.clear();
        let state = &palette.session;
        assert_eq!(state.search.failure(&query), None);
        if state.search.visible(&query).is_some() && !state.search.is_pending(&query) {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no answer");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (answered, hits) = palette.session.search.visible(&query).expect("matches");
    assert_eq!(answered, server_query(&query));
    println!("message matches: {}", hits.len());
    assert!(!hits.is_empty());
    for group in &palette.session.rows {
        println!("group {}: {} rows", group.label, group.items.len());
    }
}
