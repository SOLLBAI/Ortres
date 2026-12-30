//! Can the native Ortres app use GPUI? One chat screen in the colours of the web app, with the
//! 5,000 messages of the egui spike (#978) so that the two can be compared.
//!
//! `--empty` opens a window with one label; `--scroll-test` scrolls the whole list once.

// A console subsystem exe drags a conhost.exe along (about 7 MB).
#![windows_subsystem = "windows"]

extern crate gpui_kit as gpui;

use std::time::Duration;

use gpui_kit::assets::AllAssets;
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, Theme, ThemeMode, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    text::TextView,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

const MESSAGE_COUNT: usize = 5_000;

const SNIPPETS: [&str; 6] = [
    "## Kế hoạch tuần này\nChúng ta cần **hoàn thành** luồng đăng nhập và kiểm thử *tích hợp*.\n- Viết API xác thực\n- Thêm giới hạn tốc độ\n- Cập nhật tài liệu tiếng Việt: ắ ằ ẳ ẵ ặ, ố ồ ổ ỗ ộ, ứ ừ ử ữ ự",
    "Tôi sẽ bắt đầu với hợp đồng API. Đây là đoạn mã:\n\n```rust\nfn xac_thuc(token: &str) -> bool {\n    !token.is_empty()\n}\n```\nNgười dùng đã gõ: \"Nguyễn Văn Đức đang kiểm tra hệ thống\".",
    "### ログイン画面\nログインフォームを**再設計**しました。\n1. メールアドレス欄\n2. パスワード欄\n3. 「ログイン」ボタン\n\n日本語の長い文章も正しく折り返されるか確認してください。",
    "测试报告：所有**单元测试**均已通过。\n\n- 登录流程 ✓\n- 速率限制 ✓\n- 中文、日本語、Tiếng Việt 混合显示正常\n\n> 请检查长消息是否会正确换行，并且滚动保持流畅。",
    "Đề xuất: tách **dịch vụ phiên** khỏi lớp giao diện. Bảng so sánh:\n\n| Phương án | Bộ nhớ | Độ phức tạp |\n|---|---|---|\n| Tách riêng | Thấp | Trung bình |\n| Gộp chung | Cao | Thấp |",
    "Đã thử gõ Telex: `Tieesng Vieejt` → Tiếng Việt, `ddaay laf' tin nhawns` → đây là tin nhắn. Kết hợp 中文 và 日本語 trong cùng một dòng.",
];

const ASKS: [&str; 3] = [
    "Thêm đăng nhập bằng GitHub giúp mình, nhớ viết test luôn nhé",
    "Trang cài đặt đang bị lệch trên màn hình nhỏ, kiểm tra giúp mình",
    "Giải thích đoạn này rồi sửa cho gọn lại",
];

/// The rows of the sidebar: a project, or a thread with its state and age.
enum Row {
    Project(&'static str),
    Thread(&'static str, State, &'static str),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Working,
    Waiting,
    Done,
}

const ROWS: [Row; 11] = [
    Row::Project("ortres"),
    Row::Thread("Add GitHub sign-in", State::Working, "now"),
    Row::Thread("Fix settings layout on small screens", State::Waiting, "4m"),
    Row::Thread("Review pull request comments", State::Done, "1h"),
    Row::Thread("Tối ưu bộ nhớ của server", State::Done, "3h"),
    Row::Project("ortres-web"),
    Row::Thread("Landing page copy", State::Done, "1d"),
    Row::Thread("Dark mode screenshots", State::Done, "2d"),
    Row::Project("notes"),
    Row::Thread("Weekly summary", State::Done, "5d"),
    Row::Thread("翻訳を確認する", State::Done, "6d"),
];

enum Message {
    User(SharedString),
    Tools(&'static str, &'static str),
    Agent(SharedString),
}

struct Chat {
    messages: Vec<Message>,
    list: ListState,
    composer: Entity<TextareaState>,
    selected: usize,
    _subscriptions: Vec<Subscription>,
    _scroll_test: Option<Task<()>>,
}

impl Chat {
    fn new(scroll_test: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let messages: Vec<Message> = (0..MESSAGE_COUNT)
            .map(|index| match index % 6 {
                0 => Message::User(ASKS[index / 6 % ASKS.len()].into()),
                1 => Message::Tools("Read 4 files, searched 2 times", "3s"),
                3 => Message::Tools("Edited src/auth/session.rs", "+42 −7"),
                _ => Message::Agent(SNIPPETS[index % SNIPPETS.len()].into()),
            })
            .collect();
        let list = ListState::new(messages.len(), ListAlignment::Bottom, px(400.));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 8)
                .submit_on_enter(true)
                .placeholder("Ask anything. @ files, $ skills, / commands")
        });
        composer.update(cx, |state, cx| state.focus(window, cx));
        let _subscriptions = vec![cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = event {
                    this.send(window, cx);
                }
            },
        )];
        let _scroll_test = scroll_test.then(|| {
            let list = list.clone();
            cx.spawn(async move |this, cx| {
                for step in (0..MESSAGE_COUNT).rev().step_by(4) {
                    cx.background_executor()
                        .timer(Duration::from_millis(8))
                        .await;
                    list.scroll_to(ListOffset {
                        item_ix: step,
                        offset_in_item: px(0.),
                    });
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                }
            })
        });
        Self {
            messages,
            list,
            composer,
            selected: 1,
            _subscriptions,
            _scroll_test,
        }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        self.composer
            .update(cx, |state, cx| state.set_value("", window, cx));
        let count = self.messages.len();
        self.messages.push(Message::User(text.into()));
        self.list.splice(count..count, 1);
        self.list.scroll_to_end();
        cx.notify();
    }

    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, hover, active) = (
            theme.muted_foreground,
            theme.sidebar_accent.opacity(0.6),
            theme.sidebar_accent,
        );
        let (blue, amber) = (theme.primary, theme.yellow);
        let rows = ROWS.iter().enumerate().map(|(index, row)| match row {
            Row::Project(name) => h_flex()
                .id(index)
                .h(px(28.))
                .mt_2()
                .px_2()
                .gap_2()
                .text_xs()
                .text_color(muted)
                .child(Icon::new(IconName::Folder).xsmall())
                .child(*name)
                .into_any_element(),
            Row::Thread(title, state, age) => h_flex()
                .id(index)
                .h(px(32.))
                .px_2()
                .gap_2()
                .rounded(px(6.))
                .text_sm()
                .cursor_pointer()
                .hover(|this| this.bg(hover))
                .when(self.selected == index, |this| this.bg(active))
                .child(
                    div()
                        .size(px(6.))
                        .flex_shrink_0()
                        .rounded_full()
                        .when(*state == State::Working, |this| this.bg(blue))
                        .when(*state == State::Waiting, |this| this.bg(amber)),
                )
                .child(div().flex_1().min_w_0().truncate().child(*title))
                .child(div().text_xs().text_color(muted).child(*age))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = index;
                    cx.notify();
                }))
                .into_any_element(),
        });
        let rows: Vec<AnyElement> = rows.collect();
        let theme = cx.theme();
        v_flex()
            .w(px(264.))
            .h_full()
            .flex_shrink_0()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.sidebar_border)
            .child(
                v_flex()
                    .p_2()
                    .gap_1()
                    .child(
                        Button::new("new-thread")
                            .ghost()
                            .small()
                            .icon(lucide("square-pen"))
                            .label("New thread"),
                    )
                    .child(
                        Button::new("search")
                            .ghost()
                            .small()
                            .icon(IconName::Search)
                            .label("Search"),
                    ),
            )
            .child(
                v_flex()
                    .id("threads")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .children(rows),
            )
            .child(
                h_flex()
                    .p_2()
                    .border_t_1()
                    .border_color(theme.sidebar_border)
                    .child(
                        Button::new("settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .label("Settings"),
                    ),
            )
    }

    fn message(&self, index: usize, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let body = match &self.messages[index] {
            Message::User(text) => h_flex()
                .w_full()
                .justify_end()
                .child(
                    div()
                        .max_w(px(520.))
                        .px_4()
                        .py_2()
                        .rounded(px(16.))
                        .bg(theme.secondary)
                        .border_1()
                        .border_color(theme.border)
                        .child(text.clone()),
                )
                .into_any_element(),
            Message::Tools(title, detail) => h_flex()
                .gap_2()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(Icon::new(IconName::SquareTerminal).xsmall())
                .child(*title)
                .child(div().text_xs().opacity(0.7).child(*detail))
                .into_any_element(),
            Message::Agent(text) => TextView::markdown(("message", index), text.clone())
                .selectable(true)
                .into_any_element(),
        };
        h_flex()
            .w_full()
            .justify_center()
            .px_6()
            .py(px(8.))
            .child(div().w_full().max_w(px(760.)).child(body))
            .into_any_element()
    }

    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex().w_full().justify_center().px_6().pb_4().child(
            v_flex()
                .w_full()
                .max_w(px(760.))
                .rounded(px(16.))
                .bg(theme.popover)
                .border_1()
                .border_color(theme.input)
                .p_2()
                .child(
                    Textarea::new(&self.composer)
                        .appearance(false)
                        .bordered(false),
                )
                .child(
                    h_flex()
                        .gap_1()
                        .child(
                            Button::new("attach")
                                .ghost()
                                .small()
                                .icon(lucide("paperclip")),
                        )
                        .child(
                            Button::new("model")
                                .ghost()
                                .small()
                                .icon(IconName::Bot)
                                .label("Claude Opus"),
                        )
                        .child(Button::new("access").ghost().small().label("Full access"))
                        .child(div().flex_1())
                        .child(
                            Button::new("send")
                                .primary()
                                .small()
                                .rounded(px(999.))
                                .icon(IconName::ArrowUp)
                                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                        ),
                ),
        )
    }
}

impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match &ROWS[self.selected] {
            Row::Thread(title, ..) | Row::Project(title) => *title,
        };
        let this = cx.entity();
        let theme = cx.theme();
        let (background, foreground, muted, border) = (
            theme.background,
            theme.foreground,
            theme.muted_foreground,
            theme.border,
        );
        v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .child(TitleBar::new().child(div().text_xs().text_color(muted).child("Ortres")))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.sidebar(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(
                                h_flex()
                                    .h(px(44.))
                                    .px_4()
                                    .gap_2()
                                    .border_b_1()
                                    .border_color(border)
                                    .text_sm()
                                    .child(div().text_color(muted).child("ortres /"))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                                    .child(div().flex_1())
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(lucide("git-branch").xsmall())
                                            .child("feat/github-sign-in"),
                                    ),
                            )
                            .child(
                                list(self.list.clone(), move |index, _, cx| {
                                    this.read(cx).message(index, cx)
                                })
                                .flex_1()
                                .w_full(),
                            )
                            .child(self.composer(cx)),
                    ),
            )
    }
}

/// An icon that the component library has no name for.
fn lucide(name: &str) -> Icon {
    Icon::empty().path(format!("icons/{name}.svg"))
}

struct Empty;

impl Render for Empty {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child("Ortres")
    }
}

/// The dark tokens of apps/web/src/index.css.
fn web_colours(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |theme| {
        let white = |alpha: f32| hsla(0., 0., 1., alpha);
        let card: Hsla = rgb(0x111111).into();
        let text: Hsla = rgb(0xf5f5f5).into();
        let muted: Hsla = rgb(0xa1a1a1).into();
        let primary: Hsla = rgb(0x4a6cf0).into();
        theme.background = rgb(0x000000).into();
        theme.foreground = text;
        theme.popover = card;
        theme.popover_foreground = text;
        theme.primary = primary;
        theme.primary_hover = primary.opacity(0.9);
        theme.button_primary = primary;
        theme.button_primary_hover = primary.opacity(0.9);
        theme.secondary = white(0.05);
        theme.muted = white(0.05);
        theme.muted_foreground = muted;
        theme.accent = white(0.06);
        theme.border = white(0.08);
        theme.input = white(0.11);
        theme.sidebar = card;
        theme.sidebar_border = white(0.08);
        theme.sidebar_accent = white(0.07);
        theme.title_bar = card;
        theme.title_bar_border = white(0.08);
        theme.radius = px(8.);
        if cfg!(windows) {
            theme.font_family = "Segoe UI".into();
            theme.mono_font_family = "Consolas".into();
        }
        theme.font_size = px(15.);
    });
}

fn main() {
    let has = |flag: &str| std::env::args().any(|argument| argument == flag);
    let (empty, scroll_test) = (has("--empty"), has("--scroll-test"));
    gpui_kit::application()
        .with_assets(AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            web_colours(cx);
            cx.activate(true);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(820.)), cx)),
                ..TitleBar::window_options()
            };
            if empty {
                gpui_kit::open_window(options, cx, |_, cx| cx.new(|_| Empty))
                    .detach_and_log_err(cx);
            } else {
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| Chat::new(scroll_test, window, cx))
                })
                .detach_and_log_err(cx);
            }
        });
}
