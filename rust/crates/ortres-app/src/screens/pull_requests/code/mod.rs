//! The Code tab of a pull request (`PullRequestCodeTab.tsx`). The diff itself is drawn by the
//! viewer of the thread's right panel; this reads the pages, the ticks and the comments.

mod model;
mod strings;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::button::Button as KitButton;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::RpcError;
use ortres_shared::changed_file_kind::is_test_changed_file;
use serde_json::{Value, json};

use super::detail::PullRequestScreen;
use super::detail::model::{Detail, counted, host_label, short_sha};
use super::detail::parts::{hinted, icon};
use crate::data::{Data, DataError};
use crate::live;
use crate::screens::thread::panel::diff::comment::Comment;
use crate::screens::thread::panel::diff::files::ChangedFiles;
use crate::screens::thread::panel::diff::patch::{Document, File, Section};
use crate::screens::thread::panel::diff::view::{DiffOptions, DiffView};
use crate::screens::thread::panel::shared::{
    failure, loading, menu_button, message, preference, tool_button,
};
use crate::ui::{Button, ButtonSize, ButtonVariant, Empty, EmptySize, IconButton, ToastType};
use model::{PendingComment, Viewed, is_rate_limit, pending_comment};
use strings as copy;

pub const SCREEN_ID: &str = "P2";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    super::detail::render(shell, window, cx)
}

const METHOD: &str = "pullRequests.diff";
/// The host is asked for up to 300 files at once.
const TIMEOUT: Duration = Duration::from_secs(60);
const TREE_WIDTH: f32 = 240.;

struct Viewer {
    diff: Entity<DiffView>,
    files: Entity<ChangedFiles>,
    _scroll: Subscription,
}

#[derive(Default)]
pub(super) struct Code {
    viewer: Option<Viewer>,
    /// The patches read so far, in the host's order.
    pages: Vec<String>,
    next: Option<String>,
    truncated: bool,
    loading: bool,
    error: Option<String>,
    turn: u64,
    /// One commit; `None` is the whole change.
    commit: Option<String>,
    show_files: bool,
    hide_tests: bool,
    /// Every file folded or unfolded from the toolbar, over the preference.
    folded: Option<bool>,
    show_conversations: bool,
    show_error: bool,
    viewed: Viewed,
    /// Files folded once because they were ticked.
    folded_as_viewed: HashSet<String>,
    pub pending: Vec<PendingComment>,
    comment_count: u64,
}

struct Page {
    patches: Vec<String>,
    next: Option<String>,
    truncated: bool,
    document: Document,
}

fn document(patches: &[String]) -> Document {
    let sections = patches.iter().map(|patch| Section {
        folder: String::new(),
        patch: patch.clone(),
    });
    Document::read(sections.collect())
}

/// Reads one page of the diff and lays it out behind the pages before it.
async fn read_page(
    data: Arc<Data>,
    payload: Value,
    mut patches: Vec<String>,
) -> Result<Page, DataError> {
    let failed = |message: String| DataError::Rpc {
        method: METHOD.to_owned(),
        error: RpcError::Fail(json!({ "message": message })),
    };
    let session = data.environment(None)?.session();
    let session = session.ok_or(DataError::NotConnected)?;
    let answer = session
        .http()
        .post(&["api", "pull-requests", "diff"], &payload, TIMEOUT)
        .await
        .map_err(|error| failed(error.to_string()))?;
    patches.push(answer["patch"].as_str().unwrap_or_default().to_owned());
    Ok(Page {
        next: answer["nextCursor"].as_str().map(str::to_owned),
        truncated: answer["truncated"].as_bool() == Some(true),
        document: document(&patches),
        patches,
    })
}

impl PullRequestScreen {
    fn can_comment_on_lines(&self, detail: &Detail) -> bool {
        detail.capabilities.review.inline_comment
            && detail.viewer_permissions.comment
            && self.code.commit.is_none()
    }

    fn diff_options(&self, cx: &App) -> DiffOptions {
        let split = live::Live::get(cx)
            .and_then(|live| live.preferences().values().get("diffLayout")?.as_str())
            == Some("split");
        DiffOptions {
            split,
            wrap: preference("wordWrap", true, cx),
            hide_tests: self.code.hide_tests,
            collapsed: self
                .code
                .folded
                .unwrap_or_else(|| preference("diffFilesCollapsed", true, cx)),
        }
    }

    /// Hands the preferences and the toolbar's choices to the viewer.
    pub(super) fn sync_code_options(&self, cx: &mut Context<Self>) {
        let options = self.diff_options(cx);
        if let Some(viewer) = &self.code.viewer {
            viewer
                .diff
                .update(cx, |diff, cx| diff.set_options(options, cx));
        }
    }

    pub(super) fn open_code(&mut self, cx: &mut Context<Self>) {
        if self.code.viewer.is_none() {
            self.build_viewer(cx);
            self.load_code(cx);
        }
    }

    fn build_viewer(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.value.clone() else {
            return;
        };
        let screen = cx.weak_entity();
        let options = self.diff_options(cx);
        let can_comment = self.can_comment_on_lines(&detail);
        let can_tick = detail.capabilities.viewed_files.is_some();
        let diff = cx.new(|cx| {
            let mut view = DiffView::new(options, cx);
            if can_comment {
                let screen = screen.clone();
                view = view.comment_label(copy::ADD_TO_REVIEW).on_comment(Rc::new(
                    move |comment, _, cx| {
                        let _ = screen.update(cx, |this, cx| this.add_to_review(&comment, cx));
                    },
                ));
            }
            if can_tick {
                view = view.file_extra(Rc::new(move |file, cx| tick(&screen, file, cx)));
            }
            view
        });
        let shown = diff.clone();
        let files = cx.new(|cx| {
            ChangedFiles::new(
                Rc::new(move |path, _, cx| shown.update(cx, |diff, cx| diff.reveal(path, cx))),
                cx,
            )
        });
        let scroll = cx.observe(&diff, |this, _, cx| this.read_on(cx));
        self.code.viewer = Some(Viewer {
            diff,
            files,
            _scroll: scroll,
        });
    }

    /// Reads the diff from its first page. What is on screen stays until the answer.
    pub(super) fn load_code(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = &self.code.viewer else {
            return;
        };
        // Another diff would throw the comment away.
        if viewer.diff.read(cx).is_writing() {
            return;
        }
        self.request_page(None, cx);
        self.load_viewed(cx);
    }

    /// The next page, once the reader comes near the end of what is there.
    fn read_on(&mut self, cx: &mut Context<Self>) {
        let wanted = self.code.viewer.as_ref().is_some_and(|viewer| {
            let diff = viewer.diff.read(cx);
            diff.is_near_end() && !diff.is_writing()
        });
        if wanted && !self.code.loading && self.code.error.is_none() && self.code.next.is_some() {
            self.request_page(self.code.next.clone(), cx);
        }
    }

    fn request_page(&mut self, cursor: Option<String>, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let mut payload = reference.payload();
        if let Some(commit) = &self.code.commit {
            payload["commit"] = json!(commit);
        }
        let patches = match &cursor {
            Some(cursor) => {
                payload["cursor"] = json!(cursor);
                self.code.pages.clone()
            }
            None => Vec::new(),
        };
        self.code.turn += 1;
        self.code.loading = true;
        let turn = self.code.turn;
        live::run(
            cx,
            move |data| read_page(data, payload, patches),
            move |this, result, cx| {
                if this.code.turn != turn {
                    return;
                }
                this.code.loading = false;
                match result {
                    Ok(page) => this.show_page(page, cx),
                    Err(error) => this.code.error = Some(failure(&error)),
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn show_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.code.error = None;
        self.code.pages = page.patches;
        self.code.next = page.next;
        self.code.truncated = page.truncated;
        let document = Arc::new(page.document);
        let hide_tests = self.code.hide_tests;
        if let Some(viewer) = &self.code.viewer {
            viewer.files.update(cx, |files, cx| {
                files.set_document(document.clone(), hide_tests, cx);
            });
            viewer
                .diff
                .update(cx, |diff, cx| diff.refresh_document(document, cx));
        }
        self.fold_viewed(cx);
    }

    fn load_viewed(&mut self, cx: &mut Context<Self>) {
        let ticks = self
            .detail
            .value
            .as_ref()
            .is_some_and(|detail| detail.capabilities.viewed_files.is_some());
        let Some(reference) = self.reference.as_ref().filter(|_| ticks) else {
            return;
        };
        let payload = reference.payload();
        live::call(
            cx,
            "pullRequests.filesViewed",
            payload,
            |this, result, cx| {
                match result {
                    Ok(answer) => this.code.viewed.read(&answer),
                    Err(error) => this.code.viewed.error = Some(failure(&error)),
                }
                this.fold_viewed(cx);
                this.redraw_diff(cx);
            },
        );
    }

    /// A ticked file starts folded, unless the reader opened it again.
    fn fold_viewed(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = &self.code.viewer else {
            return;
        };
        let document = viewer.diff.read(cx).document().clone();
        let mut folds = Vec::new();
        for file in &document.files {
            if self.code.viewed.is_viewed(&file.path)
                && self.code.folded_as_viewed.insert(file.path.clone())
            {
                folds.push((file.key.clone(), true));
            }
        }
        viewer.diff.update(cx, |diff, cx| diff.fold(folds, cx));
    }

    fn redraw_diff(&self, cx: &mut Context<Self>) {
        if let Some(viewer) = &self.code.viewer {
            viewer.diff.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    fn set_viewed(&mut self, path: String, key: String, viewed: bool, cx: &mut Context<Self>) {
        let Some(reference) = &self.reference else {
            return;
        };
        let payload = reference.with(json!({ "files": [{ "path": path, "viewed": viewed }] }));
        self.code.viewed.press(&path, viewed);
        self.code.folded_as_viewed.insert(path.clone());
        if let Some(viewer) = &self.code.viewer {
            viewer
                .diff
                .update(cx, |diff, cx| diff.fold(vec![(key, viewed)], cx));
        }
        live::call(
            cx,
            "pullRequests.setFilesViewed",
            payload,
            move |this, result, cx| {
                this.code.viewed.settle(&path, viewed, result.is_ok());
                if result.is_err() {
                    this.toast(ToastType::Error, copy::TICKS_NOT_SAVED, None, cx);
                }
                this.redraw_diff(cx);
            },
        );
        self.redraw_diff(cx);
    }

    fn add_to_review(&mut self, comment: &Comment, cx: &mut Context<Self>) {
        let ranges = self
            .detail
            .value
            .as_ref()
            .is_some_and(|detail| detail.capabilities.review.range_comment);
        let Some(viewer) = &self.code.viewer else {
            return;
        };
        let document = viewer.diff.read(cx).document().clone();
        self.code.comment_count += 1;
        let id = self.code.comment_count;
        self.code
            .pending
            .extend(pending_comment(id, &document, comment, ranges));
        cx.notify();
    }

    pub(super) fn select_commit(&mut self, commit: Option<String>, cx: &mut Context<Self>) {
        if self.code.commit == commit {
            return;
        }
        self.code.commit = commit;
        self.code.pages.clear();
        self.code.next = None;
        self.code.error = None;
        self.code.folded = None;
        self.code.folded_as_viewed.clear();
        // Whether lines take comments is settled when the viewer is made.
        self.build_viewer(cx);
        self.load_code(cx);
    }

    /// Shows the recorded patch, for pictures and tests.
    pub fn show_recorded_code(&mut self, cx: &mut Context<Self>) {
        self.build_viewer(cx);
        self.code.folded = Some(false);
        self.code.show_files = true;
        self.sync_code_options(cx);
        self.code
            .viewed
            .read(&json!({ "truncated": false, "files": [] }));
        let patches = vec![include_str!("fixture.patch").to_owned()];
        let page = Page {
            document: document(&patches),
            patches,
            next: None,
            truncated: false,
        };
        self.show_page(page, cx);
    }

    pub(super) fn code_tab(&mut self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let Some(viewer) = &self.code.viewer else {
            return div().into_any_element();
        };
        let document = viewer.diff.read(cx).document().clone();
        let (diff, files) = (viewer.diff.clone(), viewer.files.clone());
        let border = self.theme.colors.border.opacity(0.6);
        let has_files = !document.files.is_empty();
        let page = div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.code_toolbar(detail, &document, cx));
        if !has_files {
            return page
                .child(div().flex_1().min_h_0().child(self.no_diff(detail, cx)))
                .into_any_element();
        }
        page.children(self.review_conversations(detail, cx))
            .children(self.pending_comments(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w_0().h_full().child(diff))
                    .when(self.code.show_files, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .w(px(TREE_WIDTH))
                                .h_full()
                                .border_l_1()
                                .border_color(border)
                                .child(files),
                        )
                    }),
            )
            .children(self.code_footer(cx))
            .into_any_element()
    }

    /// What stands where the diff would: waiting, failed, or nothing changed.
    fn no_diff(&self, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let term = detail.term().lower();
        if let Some(error) = &self.code.error {
            return self.diff_failed(error, detail, cx);
        }
        if self.code.loading {
            return loading(
                "pull-request-code-loading",
                copy::LOADING.replace("{term}", term),
            );
        }
        if !self.connected && self.code.pages.is_empty() {
            return message(
                "pull-request-code-offline",
                super::detail::strings::NOT_CONNECTED,
                &self.theme,
            );
        }
        let text = match self.code.commit {
            Some(_) => copy::NO_CHANGES_IN_COMMIT.to_owned(),
            None => copy::NO_CHANGES.replace("{term}", term),
        };
        div()
            .px_4()
            .py_5()
            .text_sm()
            .text_color(self.theme.colors.muted_foreground)
            .child(text)
            .into_any_element()
    }

    fn diff_failed(&self, error: &str, detail: &Detail, cx: &mut Context<Self>) -> AnyElement {
        let colors = &self.theme.colors;
        let host = host_label(&detail.provider).unwrap_or(&detail.provider);
        let (title, description) = if is_rate_limit(error) {
            (
                copy::RATE_LIMIT_TITLE.replace("{host}", host),
                copy::RATE_LIMIT.replace("{host}", host),
            )
        } else {
            (
                copy::FAILED_TITLE.to_owned(),
                copy::FAILED
                    .replace("{term}", detail.term().lower())
                    .replace("{host}", host),
            )
        };
        let url = detail.url.clone();
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .child(
                Empty::new("pull-request-code-failed")
                    .size(EmptySize::Compact)
                    .title(title)
                    .description(description),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_2()
                    .child(
                        Button::new("pull-request-code-retry")
                            .label(copy::TRY_AGAIN)
                            .icon(AssetIcon::RefreshCw)
                            .size(ButtonSize::Sm)
                            .loading(self.code.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.load_code(cx))),
                    )
                    .child(
                        Button::new("pull-request-code-host")
                            .label(copy::OPEN_ON.replace("{host}", host))
                            .icon(AssetIcon::ExternalLink)
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::Outline)
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    ),
            )
            .child(
                Button::new("pull-request-code-error")
                    .label(copy::TECHNICAL_DETAILS)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::GhostMuted)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.code.show_error = !this.code.show_error;
                        cx.notify();
                    })),
            )
            .when(self.code.show_error, |page| {
                page.child(
                    div()
                        .id("pull-request-code-error-text")
                        .max_w(px(512.))
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .p_3()
                        .rounded(self.theme.sizes.radius_lg)
                        .border_1()
                        .border_color(colors.border)
                        .bg(colors.muted.opacity(0.4))
                        .font_family(self.theme.typography.code_font_family.clone())
                        .text_xs()
                        .text_color(colors.muted_foreground)
                        .child(error.to_owned()),
                )
            })
            .into_any_element()
    }

    fn code_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.code.next.as_ref()?;
        let row = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .p_2()
            .text_xs()
            .text_color(self.theme.colors.muted_foreground);
        if self.code.loading {
            return Some(row.child(copy::LOADING_MORE).into_any_element());
        }
        self.code.error.as_ref()?;
        Some(
            row.child(copy::REST_FAILED)
                .child(
                    Button::new("pull-request-code-more")
                        .label(copy::RETRY)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Outline)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.request_page(this.code.next.clone(), cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn commit_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let activity = self.activity.value.as_ref()?;
        if activity.commits.is_empty() {
            return None;
        }
        let mut commits = activity.commits.clone();
        // GitLab keeps UTC offsets, so the instants are compared.
        commits.sort_by_key(|commit| {
            std::cmp::Reverse(ortres_shared::date_parse::date_parse(
                &commit.committed_date,
            ))
        });
        let chosen = self.code.commit.clone();
        let label = commits
            .iter()
            .find(|commit| Some(&commit.oid) == chosen.as_ref())
            .map_or(copy::ALL_COMMITS.to_owned(), |commit| {
                commit.message_headline.clone()
            });
        let screen = cx.entity();
        let button: KitButton = menu_button("pull-request-code-scope");
        Some(
            button
                .accessibility_label(copy::DIFF_SCOPE.replace("{scope}", &label))
                .label(label)
                .dropdown_caret(true)
                .max_w(px(256.))
                .dropdown_menu(move |menu, _, _| {
                    let item = |label: String, commit: Option<String>| {
                        let screen = screen.clone();
                        PopupMenuItem::new(label)
                            .checked(chosen == commit)
                            .on_click(move |_, _, cx| {
                                screen
                                    .update(cx, |this, cx| this.select_commit(commit.clone(), cx));
                            })
                    };
                    let menu = menu
                        .scrollable(true)
                        .max_h(px(320.))
                        .max_w(px(448.))
                        .item(item(copy::ALL_COMMITS.to_owned(), None));
                    commits.iter().fold(menu, |menu, commit| {
                        let sha = short_sha(&commit.oid);
                        menu.item(item(
                            format!("{}  {sha}", commit.message_headline),
                            Some(commit.oid.clone()),
                        ))
                    })
                })
                .into_any_element(),
        )
    }

    fn code_toolbar(
        &self,
        detail: &Detail,
        document: &Document,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = &self.theme.colors;
        let muted = colors.muted_foreground;
        let warning = |id: &'static str, hint: String| {
            hinted(
                id,
                hint,
                icon(AssetIcon::TriangleAlert, 14., colors.warning_foreground),
            )
        };
        let has_files = !document.files.is_empty();
        let is_test = |file: &&File| is_test_changed_file(&file.path);
        let tests = document.files.iter().filter(is_test).count();
        let hidden = if self.code.hide_tests { tests } else { 0 };
        let shown = document.files.len() - hidden;
        let more = if self.code.next.is_some() { "+" } else { "" };
        let mut facts = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap_3()
            .overflow_hidden()
            .children(self.commit_menu(cx))
            .when(has_files, |facts| {
                facts.child(
                    div()
                        .flex_none()
                        .child(format!("{}{more}", counted(shown as u64, "file", "files"))),
                )
            });
        if hidden > 0 {
            let label = match hidden {
                1 => copy::TEST_FILE_HIDDEN.to_owned(),
                count => copy::TEST_FILES_HIDDEN.replace("{count}", &count.to_string()),
            };
            facts = facts.child(
                Button::new("pull-request-code-hidden-tests")
                    .label(label)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::Link)
                    .on_click(cx.listener(|this, _, _, cx| this.set_hide_tests(false, cx))),
            );
        }
        if let Some(store) = detail
            .capabilities
            .viewed_files
            .as_deref()
            .filter(|_| shown > 0)
        {
            let here = store == "environment";
            let ticked = document
                .files
                .iter()
                .filter(|file| !(self.code.hide_tests && is_test(file)))
                .filter(|file| self.code.viewed.is_viewed(&file.path))
                .count();
            facts = facts.child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .child(div().flex_none().child(format!("{ticked} / {shown}")))
                    .child(div().truncate().child(if here {
                        copy::VIEWED_HERE
                    } else {
                        copy::VIEWED_ON_HOST
                    }))
                    .when(here, |row| {
                        row.child(hinted(
                            "pull-request-code-ticks-here",
                            copy::TICKS_KEPT_HERE,
                            icon(AssetIcon::Info, 14., muted),
                        ))
                    })
                    .children(self.code.viewed.error.as_ref().map(|error| {
                        warning(
                            "pull-request-code-ticks-unread",
                            copy::TICKS_UNREAD.replace("{error}", error),
                        )
                    }))
                    .when(self.code.viewed.truncated, |row| {
                        row.child(warning(
                            "pull-request-code-ticks-partial",
                            copy::TICKS_PARTIAL.to_owned(),
                        ))
                    }),
            );
        }
        let withheld = self.code.truncated || document.raw;
        facts = facts.when(withheld, |facts| {
            facts.child(warning(
                "pull-request-code-withheld",
                copy::WITHHELD.to_owned(),
            ))
        });
        let can_elsewhere =
            detail.capabilities.review.inline_comment && detail.viewer_permissions.comment;
        if self.code.commit.is_some() && can_elsewhere {
            facts = facts.child(hinted(
                "pull-request-code-no-comments",
                copy::COMMENT_ON_WHOLE,
                icon(AssetIcon::MessageSquareOff, 14., muted),
            ));
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(40.))
            .px_4()
            .border_b_1()
            .border_color(colors.border.opacity(0.6))
            .text_xs()
            .text_color(muted)
            .child(facts)
            .child(self.code_tools(has_files, tests > 0, cx))
            .into_any_element()
    }

    fn set_hide_tests(&mut self, hide: bool, cx: &mut Context<Self>) {
        self.code.hide_tests = hide;
        self.sync_code_options(cx);
        if let Some(viewer) = &self.code.viewer {
            let document = viewer.diff.read(cx).document().clone();
            viewer
                .files
                .update(cx, |files, cx| files.set_document(document, hide, cx));
        }
        cx.notify();
    }

    fn code_tools(&self, has_files: bool, has_tests: bool, cx: &mut Context<Self>) -> Div {
        let options = self.diff_options(cx);
        let layout = |id: &'static str, icon: AssetIcon, label: &'static str, split: bool| {
            let on = options.split == split;
            tool_button(id, Icon::new(icon), label, on).on_click(move |_, _, cx| {
                // The choice applies at once; only the next start would miss it.
                let value = if split { "split" } else { "stacked" };
                let _ = live::save_preferences(cx, &[("diffLayout", json!(value))]);
            })
        };
        let wrap = options.wrap;
        let folded = options.collapsed;
        let (hide_tests, tree) = (self.code.hide_tests, self.code.show_files);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(layout(
                "pull-request-code-stacked",
                AssetIcon::Rows3,
                copy::STACKED,
                false,
            ))
            .child(layout(
                "pull-request-code-split",
                AssetIcon::Columns2,
                copy::SPLIT,
                true,
            ))
            .child(
                tool_button(
                    "pull-request-code-wrap",
                    Icon::new(AssetIcon::TextWrap),
                    if wrap { copy::NO_WRAP } else { copy::WRAP },
                    wrap,
                )
                .on_click(move |_, _, cx| {
                    let _ = live::save_preferences(cx, &[("wordWrap", json!(!wrap))]);
                }),
            )
            .when(has_files, |tools| {
                tools.child(
                    tool_button(
                        "pull-request-code-fold",
                        Icon::new(if folded {
                            AssetIcon::ChevronsUpDown
                        } else {
                            AssetIcon::ChevronsDownUp
                        }),
                        if folded {
                            copy::EXPAND_ALL
                        } else {
                            copy::COLLAPSE_ALL
                        },
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.code.folded = Some(!folded);
                        this.sync_code_options(cx);
                        cx.notify();
                    })),
                )
            })
            .when(has_tests, |tools| {
                tools.child(
                    tool_button(
                        "pull-request-code-tests",
                        Icon::new(AssetIcon::FlaskConicalOff),
                        if hide_tests {
                            copy::SHOW_TESTS
                        } else {
                            copy::HIDE_TESTS
                        },
                        hide_tests,
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.set_hide_tests(!hide_tests, cx)),
                    ),
                )
            })
            .when(has_files, |tools| {
                tools.child(
                    tool_button(
                        "pull-request-code-tree",
                        Icon::new(AssetIcon::FolderTree),
                        if tree {
                            copy::HIDE_TREE
                        } else {
                            copy::SHOW_TREE
                        },
                        tree,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.code.show_files = !tree;
                        cx.notify();
                    })),
                )
            })
    }

    /// The review's conversations. The viewer has no room between its lines, so all are here.
    fn review_conversations(&self, detail: &Detail, cx: &mut Context<Self>) -> Option<AnyElement> {
        let threads: Vec<_> = self
            .conversations
            .iter()
            .filter(|item| item.thread.is_some())
            .collect();
        if threads.is_empty() {
            return None;
        }
        let open = self.code.show_conversations;
        let title = if self.code.next.is_some() {
            copy::NOT_ON_LOADED_DIFF
        } else {
            copy::NOT_ON_DIFF
        };
        let cards = open.then(|| {
            div()
                .id("pull-request-code-conversation-list")
                .max_h(px(256.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .pb_2()
                .children(
                    threads
                        .iter()
                        .map(|item| self.conversation(item, detail, cx)),
                )
        });
        Some(
            div()
                .flex_none()
                .border_b_1()
                .border_color(self.theme.colors.border.opacity(0.6))
                .child(
                    div().px_2().py_1().child(
                        Button::new("pull-request-code-conversations")
                            .label(format!("{title} {}", threads.len()))
                            .icon(if open {
                                AssetIcon::ChevronDown
                            } else {
                                AssetIcon::ChevronRight
                            })
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::GhostMuted)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.code.show_conversations = !open;
                                cx.notify();
                            })),
                    ),
                )
                .children(cards)
                .into_any_element(),
        )
    }

    fn pending_comments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.code.pending.is_empty() {
            return None;
        }
        let colors = &self.theme.colors;
        let muted = colors.muted_foreground;
        let cards = self.code.pending.iter().map(|comment| {
            let id = comment.id;
            div()
                .flex_none()
                .p_3()
                .rounded(self.theme.sizes.radius_xl)
                .border_1()
                .border_dashed()
                .border_color(colors.border.opacity(0.7))
                .bg(colors.background)
                .text_sm()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_xs()
                        .text_color(muted)
                        .child(icon(AssetIcon::MessageSquare, 14., muted))
                        .child(copy::PENDING)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(comment.place.clone()),
                        )
                        .child(
                            IconButton::new(
                                format!("pull-request-code-discard-{id}"),
                                Icon::new(AssetIcon::Trash),
                            )
                            .label(copy::DISCARD)
                            .size(ButtonSize::IconXs)
                            .variant(ButtonVariant::Ghost)
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.code.pending.retain(|comment| comment.id != id);
                                    cx.notify();
                                },
                            )),
                        ),
                )
                .child(div().mt_2().child(comment.body.clone()))
        });
        Some(
            div()
                .id("pull-request-code-pending")
                .flex_none()
                .max_h(px(256.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(colors.border.opacity(0.6))
                .children(cards)
                .into_any_element(),
        )
    }
}

/// The box that marks a file as read.
fn tick(screen: &WeakEntity<PullRequestScreen>, file: &File, cx: &mut App) -> AnyElement {
    let Some(held) = screen.upgrade() else {
        return div().into_any_element();
    };
    let this = held.read(cx);
    let stale = this.code.viewed.is_stale(&file.path);
    let viewed = this.code.viewed.is_viewed(&file.path);
    let can_write = this.reference.is_some();
    let warning = this.theme.colors.warning_foreground;
    let label = if stale { copy::CHANGED } else { copy::VIEWED };
    let (path, key) = (file.path.clone(), file.key.clone());
    let screen = screen.clone();
    let tick = Checkbox::new(SharedString::from(format!("viewed-{}", file.key)))
        .label(label)
        .checked(viewed)
        .xsmall()
        .disabled(!can_write)
        .on_click(move |viewed, _, cx| {
            let (path, key, viewed) = (path.clone(), key.clone(), *viewed);
            let _ = screen.update(cx, |this, cx| this.set_viewed(path, key, viewed, cx));
        });
    if stale {
        hinted(
            format!("viewed-stale-{}", file.key),
            copy::CHANGED_HINT,
            div().text_color(warning).child(tick),
        )
        .into_any_element()
    } else {
        div().flex_none().child(tick).into_any_element()
    }
}
