//! Steps from an empty GPUI window to the app's shell, each a run of its own, so that the memory
//! job can say what every step costs (#4240).
//!
//!     memory_stages <window|kit|fonts|icons|markdown|code|shell|set|rust|ts|dropped>

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_app::ui::markdown::{MarkdownOptions, install_defaults, markdown_view};
use syntect::parsing::{ParseState, SyntaxSet};
use syntect::util::LinesWithEndings;

/// The stages in order; each one has all that stand before it.
const STAGES: [&str; 7] = [
    "window", "kit", "fonts", "icons", "markdown", "code", "shell",
];

/// An empty window with the app's syntax set held, then with code of a language parsed by it,
/// then with the set dropped again after both.
const PARSED: [&str; 4] = ["set", "rust", "ts", "dropped"];

const RUST: &str = "fn main() {\n    println!(\"measured\");\n}\n";
const TS: &str = "const measured: number = 1;\n";

fn parse(syntaxes: &SyntaxSet, language: &str, code: &str) {
    let Some(syntax) = syntaxes.find_syntax_by_token(language) else {
        eprintln!("no syntax for {language}");
        std::process::exit(2);
    };
    let mut state = ParseState::new(syntax);
    for line in LinesWithEndings::from(code) {
        if let Err(problem) = state.parse_line(line, syntaxes) {
            eprintln!("{problem}");
            std::process::exit(2);
        }
    }
}

fn hold_syntaxes(stage: &str) {
    let started = std::time::Instant::now();
    let syntaxes = two_face::syntax::extra_newlines();
    if matches!(stage, "rust" | "dropped") {
        parse(&syntaxes, "rust", RUST);
    }
    if matches!(stage, "ts" | "dropped") {
        parse(&syntaxes, "ts", TS);
    }
    // What colouring costs again after the set was let go.
    eprintln!("{stage}: {} ms", started.elapsed().as_millis());
    if stage != "dropped" {
        Box::leak(Box::new(syntaxes));
    }
}

const PROSE: &str = "## A report\n\nText with **bold**, `code` and a [link](https://example.com).\n\n\
    | Name | Value |\n| --- | --- |\n| one | 1 |\n";
const CODE: &str = "```rust\nfn main() {\n    println!(\"measured\");\n}\n```\n\n\
    ```ts\nconst measured: number = 1;\n```\n";

struct Page(usize);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let has = |name: &str| STAGES.iter().position(|it| *it == name) <= Some(self.0);
        let icons = [
            IconName::Plus,
            IconName::Trash,
            IconName::Layers,
            IconName::Check,
            IconName::Server,
            IconName::Info,
            IconName::Undo2,
        ];
        div()
            .size_full()
            .bg(white())
            .text_color(black())
            .when(has("fonts"), |it| {
                it.font_family("Inter")
                    .child("Every step has its own cost.")
            })
            .when(has("icons"), |it| {
                it.child(
                    div()
                        .flex()
                        .children(icons.map(|icon| Icon::new(icon).size_4())),
                )
            })
            .when(has("markdown"), |it| {
                it.child(markdown_view("prose", PROSE, MarkdownOptions::default()))
            })
            .when(has("code"), |it| {
                it.child(markdown_view("code", CODE, MarkdownOptions::default()))
            })
    }
}

fn options() -> WindowOptions {
    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(1512.), px(811.)));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..Default::default()
    }
}

fn main() {
    let wanted = std::env::args().nth(1).unwrap_or_default();
    let stage = if PARSED.contains(&wanted.as_str()) {
        hold_syntaxes(&wanted);
        0
    } else if let Some(stage) = STAGES.iter().position(|it| *it == wanted) {
        stage
    } else {
        eprintln!("memory_stages <{}|{}>", STAGES.join("|"), PARSED.join("|"));
        std::process::exit(2);
    };
    let application = gpui_kit::application();
    let application = if stage >= 3 {
        application.with_assets(ortres_app::ui::Assets)
    } else {
        application
    };
    application.run(move |cx| {
        if stage >= 1 {
            gpui_kit::init(cx);
        }
        if stage >= 2 {
            ortres_app::theme::load_fonts(cx);
        }
        if stage >= 4 {
            install_defaults(cx);
        }
        if stage == STAGES.len() - 1 {
            ortres_app::open_app_window(cx).detach();
        } else if stage == 0 {
            cx.open_window(options(), move |_, cx| cx.new(|_| Page(stage)))
                .detach();
        } else {
            gpui_kit::open_window(options(), cx, move |_, cx| cx.new(|_| Page(stage))).detach();
        }
    });
}
