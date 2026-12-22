use std::time::{Duration, Instant};

use eframe::egui::{
    Context, Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2,
};

use super::widgets::control_id;
use super::*;
use crate::app::App;
use crate::i18n::I18n;
use crate::server::ServerTarget;
use crate::window_shell::{Theme, tokens};

fn input(events: Vec<Event>) -> RawInput {
    RawInput {
        events,
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 2400.0))),
        ..Default::default()
    }
}

/// The view alone, with a config standing in for a server's.
struct Screenful {
    ctx: Context,
    view: Settings,
    preferences: ClientSettings,
    i18n: I18n,
    config: Option<Arc<Value>>,
}

impl Screenful {
    fn new(config: Option<Value>) -> Self {
        Self {
            ctx: Context::default(),
            view: Settings::default(),
            preferences: ClientSettings::default(),
            i18n: I18n::default(),
            config: config.map(Arc::new),
        }
    }

    /// One frame: what it asked for and the text it drew.
    fn frame(&mut self, events: Vec<Event>) -> (Asked, Vec<(String, Pos2)>) {
        let tokens = tokens(Theme::Light);
        let mut asked = Asked::default();
        let cx = ViewContext {
            server: None,
            i18n: &self.i18n,
            tokens: &tokens,
            screen: &Screen::Home,
            preferences: &self.preferences,
        };
        let mut output = self.ctx.run_ui(input(events), |ui| {
            asked = self.view.draw(ui, &cx, self.config.as_ref());
        });
        output.textures_delta.clear();
        let texts = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Text(shape) => Some((
                    shape.galley.text().to_owned(),
                    shape.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect();
        (asked, texts)
    }

    fn click(&mut self, pos: Pos2) -> Asked {
        let mut asked = Asked::default();
        for pressed in [true, false] {
            let button = Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let (next, _) = self.frame(vec![Event::PointerMoved(pos), button]);
            asked.action = asked.action.or(next.action);
            asked.write = asked.write.or(next.write);
        }
        asked
    }

    fn at(&mut self, text: &str) -> Pos2 {
        let (_, texts) = self.frame(Vec::new());
        let found = texts.iter().find(|(shown, _)| shown == text);
        found.map(|(_, pos)| *pos).expect(text)
    }

    fn control(&mut self, key: &str) -> Pos2 {
        self.frame(Vec::new());
        center(&self.ctx, control_id(key))
    }
}

fn center(ctx: &Context, id: Id) -> Pos2 {
    ctx.read_response(id).expect("the control").rect.center()
}

fn config(keep_awake: bool) -> Value {
    json!({
        "settings": {
            "responseStreamingMode": "paragraph",
            "keepAwakeWhileAgentsWork": keep_awake,
            "providerInstances": {},
        },
        "providers": [{"instanceId": "codex", "driver": "codex"}],
    })
}

#[test]
fn clicks_change_device_preferences_and_ask_for_server_writes() {
    let mut screen = Screenful::new(Some(config(true)));
    let pos = screen.control("confirmThreadArchive");
    assert_eq!(
        screen.click(pos).action,
        Some(set("confirmThreadArchive", json!(true)))
    );
    let pos = screen.control("keepAwakeWhileAgentsWork");
    assert_eq!(
        screen.click(pos).write,
        Some((Target::KeepAwake, json!(false)))
    );
    let pos = screen.control("codex");
    assert_eq!(
        screen.click(pos).write,
        Some((Target::Provider("codex".into()), json!(true)))
    );
    // Open the list, then pick from it.
    let pos = screen.at("Show finished paragraphs");
    screen.click(pos);
    let pos = screen.at("Wait for the full response");
    assert_eq!(
        screen.click(pos).write,
        Some((Target::ResponseStreaming, json!("turn")))
    );
}

#[test]
fn other_sections_open_in_the_web_app() {
    let mut screen = Screenful::new(None);
    let pos = screen.at("Keybindings");
    assert_eq!(
        screen.click(pos).action,
        Some(Action::Open(Screen::Settings(SettingsSection::Keybindings)))
    );
    screen.at("Not connected to a server");
}

#[test]
fn a_change_from_another_client_shows_and_is_parsed_once() {
    let mut screen = Screenful::new(Some(config(true)));
    screen.frame(Vec::new());
    screen.frame(Vec::new());
    assert!(screen.view.cache.as_ref().unwrap().1.keep_awake);
    screen.config = Some(Arc::new(config(false)));
    let pos = screen.control("keepAwakeWhileAgentsWork");
    assert_eq!(
        screen.click(pos).write,
        Some((Target::KeepAwake, json!(true)))
    );
}

#[test]
fn a_write_shows_until_the_config_agrees_and_a_refusal_is_reported() {
    let mut view = Settings::default();
    let before = Arc::new(config(true));
    let send = |view: &mut Settings| {
        let (done, result) = channel();
        let pending = Pending {
            value: json!(false),
            before: Some(json!(true)),
            result,
            accepted: false,
        };
        view.pending.insert(Target::KeepAwake, pending);
        done
    };
    let done = send(&mut view);
    done.send(Ok(())).unwrap();
    drop(done);
    view.sync(Some(&before));
    assert_eq!(view.pending.len(), 1);
    view.sync(Some(&before));
    assert_eq!(view.pending.len(), 1);
    view.sync(Some(&Arc::new(config(false))));
    assert!(view.pending.is_empty());

    send(&mut view).send(Err("no permission".into())).unwrap();
    view.sync(Some(&before));
    assert!(view.pending.is_empty());
    assert_eq!(view.error.as_deref(), Some("no permission"));
}

#[test]
fn preferences_are_saved_atomically_and_keep_unknown_keys() {
    let folder = std::env::temp_dir().join(format!("ortres-preferences-{}", std::process::id()));
    let path = folder.join("nested").join("client-settings.json");
    let _ = std::fs::remove_dir_all(&folder);
    let (mut settings, error) = ClientSettings::load(path.clone());
    assert!(error.is_none());
    assert_eq!(settings.choice(LANGUAGE), "en");
    assert!(settings.flag(CONFIRM_THREAD_DELETE));
    settings.set(LANGUAGE.key, json!("de")).unwrap();
    std::fs::write(&path, r#"{"language":"de","later":1}"#).unwrap();
    let (mut settings, _) = ClientSettings::load(path.clone());
    settings.set(THEME.key, json!("dark")).unwrap();
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"language": "de", "later": 1, "theme": "dark"})
    );

    std::fs::write(&path, "not json").unwrap();
    let (mut settings, error) = ClientSettings::load(path.clone());
    assert!(matches!(error, Some(PreferencesError::Invalid)));
    settings.set(THEME.key, json!("light")).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json");
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn the_config_folder_is_the_platforms_own() {
    let path = default_path(|name| match name {
        "APPDATA" => Some("C:/Roaming".to_owned()),
        "HOME" => Some("/home/u".to_owned()),
        _ => None,
    })
    .unwrap();
    let path = path.to_string_lossy().replace('\\', "/");
    assert!(
        path.ends_with("ortres-native/client-settings.json"),
        "{path}"
    );
    assert!(!path.contains("userdata"));
    assert_eq!(default_path(|_| None), None);
}

/// Against a running server: flips "Keep awake" and a provider through the window, waits for the
/// server's config to agree, then restores both values. A provider that had no stored instance
/// keeps one afterwards, with the value it had.
///
/// `ORTRES_TEST_SERVER=http://… ORTRES_TEST_TOKEN_FILE=… cargo test -p ortres-desktop -- --ignored`
#[test]
#[ignore = "needs a running server"]
fn changes_server_settings_and_restores_them() {
    let target = ServerTarget {
        address: std::env::var("ORTRES_TEST_SERVER").expect("ORTRES_TEST_SERVER"),
        token_file: std::env::var_os("ORTRES_TEST_TOKEN_FILE")
            .expect("ORTRES_TEST_TOKEN_FILE")
            .into(),
    };
    let ctx = Context::default();
    let mut app = App::new(&ctx);
    app.connect(target, &ctx);
    let frame = |app: &mut App, events| {
        let mut output = ctx.run_ui(input(events), |ui| app.show(ui));
        output.textures_delta.clear();
    };
    let click = |app: &mut App, pos| {
        for pressed in [true, false] {
            let button = Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(app, vec![Event::PointerMoved(pos), button]);
        }
    };
    let wait = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
        let started = Instant::now();
        while !done(app) {
            assert!(started.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(20));
            frame(app, Vec::new());
        }
    };
    app.open_settings();
    wait(&mut app, "no config", &|app| app.settings_rows().is_some());

    let rows = app.settings_rows().unwrap();
    let provider = rows
        .providers
        .first()
        .expect("a provider")
        .instance_id
        .clone();
    for (key, target) in [
        ("keepAwakeWhileAgentsWork", Target::KeepAwake),
        (provider.as_str(), Target::Provider(provider.clone())),
    ] {
        let before = app.settings_rows().unwrap().value(&target).unwrap();
        let flipped = json!(!before.as_bool().unwrap());
        for wanted in [flipped, before.clone()] {
            frame(&mut app, Vec::new());
            let pos = center(&ctx, control_id(key));
            click(&mut app, pos);
            wait(&mut app, key, &|app| {
                app.settings_rows().and_then(|rows| rows.value(&target)) == Some(wanted.clone())
                    && app.settings_idle()
            });
            println!("{key}: the server now says {wanted}");
        }
    }
}
