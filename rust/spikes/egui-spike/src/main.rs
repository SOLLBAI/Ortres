//! S1 spike (#978): can the native Ortres app use egui?
//!
//! A virtualized list of 5,000 markdown messages in Vietnamese, Japanese and Chinese, and a
//! multi-line composer. CJK glyphs come from the system font provider, which memory-maps a
//! system font the first time a character needs it.

// A console subsystem exe drags a conhost.exe along (about 7 MB).
#![windows_subsystem = "windows"]

use eframe::egui::{self, Rect, UiBuilder, pos2, vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};

const MESSAGE_COUNT: usize = 5_000;
const ESTIMATED_HEIGHT: f32 = 96.0;
const GAP: f32 = 8.0;

struct Message {
    author: &'static str,
    text: String,
}

struct SpikeApp {
    messages: Vec<Message>,
    /// Measured height of each message, or the estimate until it has been on screen.
    heights: Vec<f32>,
    /// Top of each message within the list; rebuilt when a height changes.
    offsets: Vec<f32>,
    offsets_dirty: bool,
    markdown: CommonMarkCache,
    draft: String,
    scroll_to_bottom: bool,
    /// `--empty`: show one label only, to measure eframe's own floor.
    empty: bool,
    /// `--scroll-test`: scroll from the bottom to the top once, a page a frame, then stop.
    scroll_test: Option<f32>,
}

const SNIPPETS: [(&str, &str); 6] = [
    (
        "Quản lý",
        "## Kế hoạch tuần này\nChúng ta cần **hoàn thành** luồng đăng nhập và kiểm thử *tích hợp*.\n- Viết API xác thực\n- Thêm giới hạn tốc độ\n- Cập nhật tài liệu tiếng Việt: ắ ằ ẳ ẵ ặ, ố ồ ổ ỗ ộ, ứ ừ ử ữ ự",
    ),
    (
        "Backend",
        "Tôi sẽ bắt đầu với hợp đồng API. Đây là đoạn mã:\n\n```rust\nfn xac_thuc(token: &str) -> bool {\n    !token.is_empty()\n}\n```\nNgười dùng đã gõ: \"Nguyễn Văn Đức đang kiểm tra hệ thống\".",
    ),
    (
        "フロントエンド",
        "### ログイン画面\nログインフォームを**再設計**しました。\n1. メールアドレス欄\n2. パスワード欄\n3. 「ログイン」ボタン\n\n日本語の長い文章も正しく折り返されるか確認してください。",
    ),
    (
        "测试",
        "测试报告：所有**单元测试**均已通过。\n\n- 登录流程 ✓\n- 速率限制 ✓\n- 中文、日本語、Tiếng Việt 混合显示正常\n\n> 请检查长消息是否会正确换行，并且滚动保持流畅。",
    ),
    (
        "Kiến trúc",
        "Đề xuất: tách **dịch vụ phiên** khỏi lớp giao diện. Bảng so sánh:\n\n| Phương án | Bộ nhớ | Độ phức tạp |\n|---|---|---|\n| Tách riêng | Thấp | Trung bình |\n| Gộp chung | Cao | Thấp |",
    ),
    (
        "QA",
        "Đã thử gõ Telex: `Tieesng Vieejt` → Tiếng Việt, `ddaay laf' tin nhawns` → đây là tin nhắn. Kết hợp 中文 và 日本語 trong cùng một dòng.",
    ),
];

impl SpikeApp {
    fn new(empty: bool, scroll_test: bool) -> Self {
        let messages: Vec<Message> = (0..MESSAGE_COUNT)
            .map(|index| {
                let (author, body) = SNIPPETS[index % SNIPPETS.len()];
                Message {
                    author,
                    text: format!("**#{}** {body}", index + 1),
                }
            })
            .collect();
        let heights = vec![ESTIMATED_HEIGHT; messages.len()];
        Self {
            messages,
            heights,
            offsets: Vec::new(),
            offsets_dirty: true,
            markdown: CommonMarkCache::default(),
            draft: String::new(),
            scroll_to_bottom: true,
            empty,
            scroll_test: scroll_test.then_some(f32::MAX),
        }
    }

    fn rebuild_offsets(&mut self) {
        if !self.offsets_dirty {
            return;
        }
        self.offsets.clear();
        let mut top = 0.0;
        for height in &self.heights {
            self.offsets.push(top);
            top += height + GAP;
        }
        self.offsets.push(top);
        self.offsets_dirty = false;
    }

    fn total_height(&self) -> f32 {
        self.offsets.last().copied().unwrap_or(0.0)
    }

    fn send(&mut self) {
        let text = self.draft.trim();
        if text.is_empty() {
            return;
        }
        self.messages.push(Message {
            author: "Bạn",
            text: text.to_owned(),
        });
        self.heights.push(ESTIMATED_HEIGHT);
        self.offsets_dirty = true;
        self.draft.clear();
        self.scroll_to_bottom = true;
    }

    fn message_list(&mut self, ui: &mut egui::Ui) {
        self.rebuild_offsets();
        let mut scroll = egui::ScrollArea::vertical()
            .auto_shrink(false)
            .stick_to_bottom(true);
        if let Some(offset) = self.scroll_test {
            scroll = scroll.vertical_scroll_offset(offset);
        } else if self.scroll_to_bottom {
            scroll = scroll.vertical_scroll_offset(f32::MAX);
            self.scroll_to_bottom = false;
        }
        let output = scroll.show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            let width = ui.available_width();
            ui.set_min_height(self.total_height());

            // First message whose bottom is below the top of the viewport.
            let first = self
                .offsets
                .partition_point(|top| *top < viewport.min.y)
                .saturating_sub(1);
            let mut changed = false;
            let mut index = first;
            while index < self.messages.len() && self.offsets[index] < viewport.max.y {
                let top = origin.y + self.offsets[index];
                let slot = Rect::from_min_size(pos2(origin.x, top), vec2(width, f32::INFINITY));
                let message = &self.messages[index];
                let markdown = &mut self.markdown;
                let rendered = ui.scope_builder(UiBuilder::new().max_rect(slot), |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_width(width - 16.0);
                        ui.strong(message.author);
                        CommonMarkViewer::new().show(ui, markdown, &message.text);
                    });
                });
                let height = rendered.response.rect.height();
                if (height - self.heights[index]).abs() > 0.5 {
                    self.heights[index] = height;
                    changed = true;
                }
                index += 1;
            }
            if changed {
                // Settles within a frame or two; no repaint loop once heights are measured.
                self.offsets_dirty = true;
                ui.ctx().request_repaint();
            }
        });
        if self.scroll_test.is_some() {
            let current = output.state.clamped_offset().y;
            self.scroll_test =
                (current > 0.0).then(|| (current - output.inner_rect.height()).max(0.0));
            ui.ctx().request_repaint();
        }
    }
}

impl eframe::App for SpikeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.empty {
            egui::CentralPanel::default().show(ui, |ui| ui.label("empty"));
            return;
        }
        egui::Panel::bottom("composer").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let send_clicked = ui.button("Gửi").clicked();
                let input = ui.add(
                    egui::TextEdit::multiline(&mut self.draft)
                        .hint_text("Nhập tin nhắn… (Ctrl+Enter để gửi)")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                let ctrl_enter = input.has_focus()
                    && ui.input(|input| {
                        input.modifiers.command && input.key_pressed(egui::Key::Enter)
                    });
                if send_clicked || ctrl_enter {
                    self.send();
                }
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ui, |ui| self.message_list(ui));
    }
}

fn main() -> eframe::Result {
    let empty = std::env::args().any(|arg| arg == "--empty");
    let scroll_test = std::env::args().any(|arg| arg == "--scroll-test");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ortres egui spike")
            .with_inner_size([960.0, 720.0]),
        #[cfg(feature = "wgpu")]
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "ortres-egui-spike",
        options,
        Box::new(|_creation| Ok(Box::new(SpikeApp::new(empty, scroll_test)))),
    )
}
