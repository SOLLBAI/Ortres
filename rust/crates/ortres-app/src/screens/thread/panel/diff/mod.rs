//! The diff tab: what to compare, the diff itself and the list of changed files
//! (`apps/web/src/components/DiffPanel.tsx`). [`view::DiffView`] and [`files::ChangedFiles`]
//! know nothing about threads, so the review of a pull request can use them too.

pub mod comment;
#[cfg(test)]
mod draft_tests;
pub mod expand;
pub mod files;
mod links;
#[cfg(test)]
mod listed_tests;
mod load;
pub mod patch;
mod repositories;
mod rows;
pub mod strings;
mod tool_call;
mod turns;
pub mod view;

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::store::Rows;
use ortres_shared::changed_file_kind::is_test_changed_file;
use serde_json::{Value, json};

use self::expand::Wanted;
use self::files::ChangedFiles;
use self::links::commit_url;
use self::load::{Commit, Loaded, Selection, Target, read_commits, read_patch, read_refs};
use self::repositories::{Reached, Repository};
use self::turns::{Turn, turns};
use self::view::{DiffOptions, DiffView, Post, ScrollPlace, stat};
use super::linked;
use super::shared::{
    READ_FILES, code_font, failed, failure, folder, is_connected, may, menu_button, message,
    notice, preference, tool_button, toolbar,
};
use crate::live::commands::{notify, now_ms};
use crate::live::{self, Live};
use crate::screens::pull_requests::code::{FromChat, POST_TO_PULL_REQUEST};
use crate::screens::pull_requests::detail::model::relative_time;
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent, ToolDiff};
use crate::theme::Theme;
use crate::ui::{Skeleton, SkeletonShape};

pub const SCREEN_ID: &str = "D1";
pub const IMPLEMENTED: bool = true;

const MOST_REFS: u64 = 100;

/// The diff is a tab of the thread page, so its address shows that page.
pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// The diff tab of the right panel.
pub fn part(context: &Entity<ThreadContext>, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let context = context.clone();
    Some(cx.new(|cx| DiffPanel::new(context, window, cx)).into())
}

enum State {
    /// Nothing was asked for: there is no turn, folder or connection yet.
    Idle,
    Loading,
    Ready,
    Failed(String),
}

/// The repository each thread's diff tab was last set to, for as long as the app runs.
#[derive(Default)]
struct Chosen(HashMap<String, String>);

impl Global for Chosen {}

pub struct DiffPanel {
    context: Entity<ThreadContext>,
    selection: Selection,
    base: Option<String>,
    turns: Vec<Turn>,
    /// The checkpoints and their scopes that `turns` were read from.
    read: (Rows, Rows),
    commits: Option<(Vec<Commit>, bool)>,
    refs: Vec<String>,
    /// The folder that `commits` and `refs` were read in.
    listed: Option<(String, Option<String>)>,
    /// The repository the Git comparisons read, by its path; the thread's folder without one.
    repository: Option<String>,
    /// Which of a turn's folders is shown.
    part: Option<String>,
    /// What the server told about the folders, and the worktree or project it was asked for.
    reached: Reached,
    asked_folders: Option<(Option<String>, String)>,
    /// The thread's folder has no history of its own.
    plain_folder: bool,
    target: Option<Target>,
    /// The comparison whose files are on screen.
    shown: Option<Target>,
    /// Counts requests, so a late answer cannot replace a newer one.
    request: u64,
    /// The last step diff of the thread page that was taken up.
    asked: u64,
    state: State,
    loaded: Loaded,
    diff: Entity<DiffView>,
    files: Entity<ChangedFiles>,
    show_files: bool,
    hide_tests: bool,
    /// The pull request that a comment can be posted to.
    pull_request: Entity<FromChat>,
    /// A comment was being written when this was last looked at.
    was_writing: bool,
    /// Where each selection was scrolled to, so returning to it keeps its place.
    scroll: HashMap<String, ScrollPlace>,
    /// The diff on screen has to be read again once there is a connection.
    stale: bool,
    _subscriptions: [Subscription; 3],
}

fn options(hide_tests: bool, cx: &App) -> DiffOptions {
    let layout = Live::get(cx).and_then(|live| {
        let layout = live.preferences().values().get("diffLayout")?;
        Some(layout.as_str()? == "split")
    });
    DiffOptions {
        split: layout.unwrap_or(false),
        wrap: preference("wordWrap", true, cx),
        collapsed: preference("diffFilesCollapsed", true, cx),
        hide_tests,
    }
}

/// A menu of folders; `None` stands for the entry that is not one of them.
fn folder_menu(
    id: &'static str,
    label: String,
    items: Vec<(Option<String>, String, String)>,
    chosen: Option<String>,
    panel: Entity<DiffPanel>,
    choose: fn(&mut DiffPanel, Option<String>, &mut Context<DiffPanel>),
) -> AnyElement {
    menu_button(id)
        .accessibility_label(strings::REPOSITORY.replace("{name}", &label))
        .label(label)
        .dropdown_caret(true)
        .max_w(px(192.))
        .dropdown_menu(move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(320.));
            items.iter().fold(menu, |menu, (key, name, note)| {
                let panel = panel.clone();
                let (checked, key) = (*key == chosen, key.clone());
                let (name, note) = (name.clone(), note.clone());
                menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        let muted = Theme::installed(cx).colors.muted_foreground;
                        let note = note.clone();
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .min_w_0()
                            .child(div().min_w_0().truncate().child(name.clone()))
                            .when(!note.is_empty(), |row| {
                                row.child(
                                    div()
                                        .ml_auto()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(note),
                                )
                            })
                    })
                    .checked(checked)
                    .on_click(move |_, _, cx| {
                        panel.update(cx, |this, cx| choose(this, key.clone(), cx));
                    }),
                )
            })
        })
        .into_any_element()
}

impl DiffPanel {
    pub fn new(context: Entity<ThreadContext>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let panel = cx.weak_entity();
        let reads = panel.clone();
        let files_of = panel.clone();
        let opens = context.clone();
        let patches = cx.weak_entity();
        let diff = cx.new(|cx| {
            DiffView::new(options(false, cx), cx)
                .on_comment(Rc::new(move |comment, _, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        let text = comment::to_message(
                            &comment,
                            &this.section_id(),
                            &this.section_title(),
                        );
                        this.context
                            .update(cx, |_, cx| cx.emit(ThreadEvent::InsertText(text)));
                    });
                }))
                .on_patch(Rc::new(move |key, path, _, cx| {
                    let _ = patches.update(cx, |this, cx| this.read_patch(key, &path, cx));
                }))
                .on_expand(Rc::new(move |wanted, window, cx| {
                    let handle = window.window_handle();
                    let _ = reads.update(cx, |this, cx| this.read_file(wanted, handle, cx));
                }))
                .on_open_file(Rc::new(move |path, _, cx| {
                    let inside = files_of
                        .upgrade()
                        .and_then(|this| this.read(cx).repository_file(path, cx));
                    let tab = PanelTab::File {
                        path: inside.unwrap_or_else(|| path.to_owned()),
                        line: None,
                    };
                    opens.update(cx, |_, cx| cx.emit(ThreadEvent::OpenPanel(tab)));
                }))
        });
        let shown = diff.clone();
        let files = cx.new(|cx| {
            ChangedFiles::new(
                Rc::new(move |path, _, cx| shown.update(cx, |diff, cx| diff.reveal(path, cx))),
                cx,
            )
        });
        let pull_request = cx.new(|_| FromChat::new());
        let subscriptions = [
            cx.observe(&context, |this: &mut Self, _, cx| this.follow(cx)),
            // The button that posts says what the pull request says.
            cx.observe(&pull_request, |this: &mut Self, _, cx| {
                this.diff.update(cx, |_, cx| cx.notify());
            }),
            cx.observe(&diff, |this: &mut Self, diff, cx| {
                let writing = diff.read(cx).is_writing();
                if writing && !std::mem::replace(&mut this.was_writing, writing) {
                    this.pull_request.update(cx, |it, cx| it.read(cx));
                }
                this.was_writing = writing;
            }),
        ];
        let repository = context.read(cx).thread_id().and_then(|thread| {
            let chosen = cx.try_global::<Chosen>()?;
            chosen.0.get(thread).cloned()
        });
        let mut this = Self {
            context,
            selection: Selection::default(),
            base: None,
            turns: Vec::new(),
            read: <(Rows, Rows)>::default(),
            commits: None,
            refs: Vec::new(),
            listed: None,
            repository,
            part: None,
            reached: Reached::default(),
            asked_folders: None,
            plain_folder: false,
            target: None,
            shown: None,
            request: 0,
            asked: 0,
            state: State::Idle,
            loaded: Loaded::default(),
            diff,
            files,
            show_files: false,
            hide_tests: false,
            pull_request,
            was_writing: false,
            scroll: HashMap::new(),
            stale: false,
            _subscriptions: subscriptions,
        };
        this.follow(cx);
        this
    }

    /// Shows a recorded patch, for pictures.
    pub(super) fn show_recorded(
        &mut self,
        patch: &str,
        options: DiffOptions,
        cx: &mut Context<Self>,
    ) {
        let section = patch::Section {
            folder: String::new(),
            patch: patch.to_owned(),
        };
        self.state = State::Ready;
        self.show_files = options.split;
        self.diff
            .update(cx, |diff, cx| diff.set_options(options, cx));
        let loaded = Loaded {
            document: patch::Document::read(vec![section]),
            base: Some("main".to_owned()),
            ..Loaded::default()
        };
        self.show(loaded, cx);
    }

    pub fn view(&self) -> &Entity<DiffView> {
        &self.diff
    }

    /// Reads the thread again and asks for the diff when it would be another one.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let rows = self
            .context
            .read(cx)
            .timeline()
            .and_then(|timeline| {
                let state = timeline.state();
                let projection = state.projection.as_ref()?;
                let scopes = projection.checkpoint_scopes.clone();
                Some((projection.checkpoints.clone(), scopes))
            })
            .unwrap_or_default();
        // This runs on every change of the thread, and few of them end a turn.
        let turn_ended = !Arc::ptr_eq(&rows.0, &self.read.0);
        if turn_ended || !Arc::ptr_eq(&rows.1, &self.read.1) {
            self.turns = turns(&rows.0, &rows.1);
            self.read = rows;
            cx.notify();
        }
        let asked = self.context.read(cx).asked_diff();
        if let Some((count, diff)) = asked.filter(|(count, _)| *count != self.asked) {
            self.remember_scroll(cx);
            self.asked = *count;
            self.selection = Selection::Tool(diff.clone());
            cx.notify();
        } else if let Selection::Tool(diff) = &self.selection {
            // A step that still runs changes its patch.
            let revision = revision(self.context.read(cx), diff);
            if let Some(revision) = revision
                && let Selection::Tool(diff) = &mut self.selection
            {
                diff.revision = revision;
            }
        }
        let options = options(self.hide_tests, cx);
        self.diff
            .update(cx, |diff, cx| diff.set_options(options, cx));
        self.offer_post(cx);
        self.ask_folders(cx);
        let target = self.wanted(cx);
        // The files of a branch may be others after a turn; a turn or a commit stays what it is.
        let is_old = turn_ended
            && matches!(self.selection, Selection::Branch | Selection::Uncommitted)
            && !self.diff.read(cx).is_writing();
        // A lost connection leaves the diff on screen; it is read again once the server is back.
        if target.is_none() && self.target.is_some() && !is_connected(cx) {
            self.stale = true;
        } else if target != self.target || ((is_old || self.stale) && target.is_some()) {
            self.target = target;
            self.stale = false;
            self.load(cx);
        }
        self.list(cx);
    }

    /// Lets a comment go to the pull request while the thread has an open one.
    fn offer_post(&mut self, cx: &mut Context<Self>) {
        let link = linked::open_pull_request(self.context.read(cx), cx);
        let can_post = (self.pull_request).update(cx, |it, cx| it.follow(link.as_ref(), cx));
        if can_post == self.diff.read(cx).offers_post() {
            return;
        }
        let (send, refuses) = (self.pull_request.clone(), self.pull_request.clone());
        let post = can_post.then(|| Post {
            label: POST_TO_PULL_REQUEST,
            send: Rc::new(move |comment, window, cx| {
                let window = window.window_handle();
                send.update(cx, |it, cx| it.post(&comment, window, cx));
            }),
            refuses: Rc::new(move |comment, cx| refuses.read(cx).refusal(comment)),
            first: false,
        });
        self.diff.update(cx, |diff, cx| diff.set_post(post, cx));
    }

    fn wanted(&self, cx: &App) -> Option<Target> {
        if let Selection::Tool(diff) = &self.selection {
            let root = folder(self.context.read(cx), cx).map(|folder| folder.cwd);
            return is_connected(cx).then(|| Target::Tool {
                diff: diff.clone(),
                root,
            });
        }
        if !is_connected(cx) || !may(READ_FILES, cx) {
            return None;
        }
        let ignore_whitespace = preference("diffIgnoreWhitespace", true, cx);
        if let Selection::Turn(run) = &self.selection {
            let mut target = Target::turn(run, &self.turns, ignore_whitespace);
            if let Some(Target::Turn { repository, .. }) = &mut target {
                repository.clone_from(&self.part);
            }
            return target;
        }
        let cwd = self.git_cwd(cx)?;
        Some(Target::Git {
            selection: self.selection.clone(),
            cwd,
            base: self.base.clone(),
            ignore_whitespace,
        })
    }

    /// The repositories to choose from, the thread's folder not counted.
    fn repositories(&self, cx: &App) -> Vec<Repository> {
        let Some(folder) = folder(self.context.read(cx), cx) else {
            return Vec::new();
        };
        repositories::listed(&self.read.0, &self.read.1, &self.reached, &folder.cwd)
    }

    /// The whole path of a file named inside the repository the diff shows.
    fn repository_file(&self, path: &str, cx: &App) -> Option<String> {
        if matches!(self.selection, Selection::Turn(_) | Selection::Tool(_)) {
            return None;
        }
        let repository = self.chosen(&self.repositories(cx))?;
        Some(format!("{}/{path}", repository.cwd.trim_end_matches('/')))
    }

    /// The chosen repository; a plain folder, which has none of its own, gives the first.
    fn chosen(&self, listed: &[Repository]) -> Option<Repository> {
        let held = self.repository.as_ref();
        let chosen = held.and_then(|held| listed.iter().find(|it| it.path == *held));
        chosen
            .or_else(|| listed.first().filter(|_| self.plain_folder))
            .cloned()
    }

    fn git_cwd(&self, cx: &App) -> Option<String> {
        match self.chosen(&self.repositories(cx)) {
            Some(repository) => Some(repository.cwd),
            None => folder(self.context.read(cx), cx).map(|folder| folder.cwd),
        }
    }

    /// Asks which repositories a project that tracks folders reaches, once per place.
    fn ask_folders(&mut self, cx: &mut Context<Self>) {
        if !is_connected(cx) || !may(READ_FILES, cx) {
            return;
        }
        let Some(place) = self.place(cx) else {
            return;
        };
        if self.asked_folders.as_ref() == Some(&place) {
            return;
        }
        self.asked_folders = Some(place.clone());
        self.reached = Reached::default();
        let (method, payload) = match &place.0 {
            Some(worktree) => ("filesystem.taskFolder", json!({ "worktreePath": worktree })),
            None => ("workspace.listFolders", json!({ "projectId": place.1 })),
        };
        live::call(cx, method, payload, move |this: &mut Self, answer, cx| {
            let Ok(mut answer) = answer else {
                return;
            };
            if this.asked_folders.as_ref() != Some(&place) {
                return;
            }
            this.reached = Reached {
                task_folder: answer["taskFolder"].take(),
                folders: answer["folders"].take(),
            };
            this.follow(cx);
            cx.notify();
        });
    }

    /// The thread's worktree and project, when the project tracks folders.
    fn place(&self, cx: &App) -> Option<(Option<String>, String)> {
        let shell = Live::get(cx)?.shell()?;
        let snapshot = shell.snapshot.as_ref()?;
        let thread_id = self.context.read(cx).thread_id()?;
        let thread = snapshot.threads.iter().find(|row| row.id() == thread_id)?;
        let project_id = thread.str("projectId")?;
        let project = snapshot
            .projects
            .iter()
            .find(|row| row.id() == project_id)?;
        let folders = project.get("trackedFolders")?.as_array()?;
        let worktree = thread.str("worktreePath").map(str::to_owned);
        (!folders.is_empty()).then(|| (worktree, project_id.to_owned()))
    }

    fn choose_repository(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if let Some(thread) = self.context.read(cx).thread_id().map(str::to_owned) {
            let chosen = &mut cx.default_global::<Chosen>().0;
            match &path {
                Some(path) => chosen.insert(thread, path.clone()),
                None => chosen.remove(&thread),
            };
        }
        self.repository = path;
        // A commit or a base of the repository being left means nothing in the next one.
        self.base = None;
        if matches!(self.selection, Selection::Commit(_)) {
            self.remember_scroll(cx);
            self.selection = Selection::Branch;
        }
        self.commits = None;
        self.refs.clear();
        self.follow(cx);
        cx.notify();
    }

    /// Which repository the Git comparisons read.
    fn repository_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if matches!(self.selection, Selection::Turn(_) | Selection::Tool(_)) {
            return None;
        }
        let listed = self.repositories(cx);
        if listed.is_empty() {
            return None;
        }
        let project = folder(self.context.read(cx), cx).map(|folder| folder.project);
        let project = project.filter(|title| !title.is_empty());
        let project = project.unwrap_or_else(|| strings::PROJECT_FOLDER.to_owned());
        let chosen = self.chosen(&listed);
        let label = chosen
            .as_ref()
            .map_or_else(|| project.clone(), |it| it.name.clone());
        let own = (!self.plain_folder).then_some(project);
        let items = own
            .into_iter()
            .map(|name| (None, name, String::new()))
            .chain(
                listed
                    .into_iter()
                    .map(|it| (Some(it.path), it.name, String::new())),
            )
            .collect();
        let chosen = chosen.map(|it| it.path);
        Some(folder_menu(
            "diff-repository",
            label,
            items,
            chosen,
            cx.entity(),
            Self::choose_repository,
        ))
    }

    /// Which of the folders a turn changed is shown.
    fn part_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let parts = &self.loaded.repositories;
        if !matches!(self.selection, Selection::Turn(_)) || parts.is_empty() {
            return None;
        }
        let project = folder(self.context.read(cx), cx).map(|folder| folder.project);
        let project = project.unwrap_or_else(|| strings::PROJECT_FOLDER.to_owned());
        let name = |part: &load::Part| {
            if part.key.is_empty() {
                project.clone()
            } else {
                part.name.clone()
            }
        };
        let chosen = self
            .part
            .clone()
            .filter(|key| parts.iter().any(|part| part.key == *key));
        let label = parts
            .iter()
            .find(|part| Some(&part.key) == chosen.as_ref())
            .map_or_else(|| strings::ALL_REPOSITORIES.to_owned(), name);
        let all = (None, strings::ALL_REPOSITORIES.to_owned(), String::new());
        let items = std::iter::once(all)
            .chain(parts.iter().map(|part| {
                let name = name(part);
                let folder = Some(part.folder.clone()).filter(|folder| *folder != name);
                (Some(part.key.clone()), name, folder.unwrap_or_default())
            }))
            .collect();
        Some(folder_menu(
            "diff-part",
            label,
            items,
            chosen,
            cx.entity(),
            |this, part, cx| {
                this.part = part;
                this.follow(cx);
                cx.notify();
            },
        ))
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.request += 1;
        cx.notify();
        let thread_id = self.context.read(cx).work_id().map(str::to_owned);
        let (Some(target), Some(thread_id)) = (self.target.clone(), thread_id) else {
            self.state = State::Idle;
            self.show(Loaded::default(), cx);
            return;
        };
        // The same comparison read again keeps what is on screen until the answer.
        if !(matches!(self.state, State::Ready) && self.shown == self.target) {
            self.state = State::Loading;
        }
        let request = self.request;
        live::run(
            cx,
            move |data| async move {
                let (method, payload) = target.request(&thread_id);
                let reply = data.call(None, method, payload).await?;
                Ok(target.read(reply))
            },
            move |this, answer, cx| {
                if this.request != request {
                    return;
                }
                match answer {
                    Ok(Some(loaded)) => {
                        this.state = State::Ready;
                        this.show(loaded, cx);
                    }
                    Ok(None) => this.state = State::Failed(strings::NO_PATCH.to_owned()),
                    Err(_)
                        if matches!(this.state, State::Ready)
                            && this.shown == this.target
                            && !is_connected(cx) =>
                    {
                        this.stale = true;
                    }
                    Err(error) => this.state = State::Failed(failure(&error)),
                }
                cx.notify();
            },
        );
    }

    /// Reads the patch of one file of a list.
    fn read_patch(&mut self, key: String, path: &str, cx: &mut Context<Self>) {
        let deferred = self.loaded.deferred.as_ref();
        let Some(payload) = deferred.and_then(|deferred| deferred.request(path)) else {
            return;
        };
        let request = self.request;
        live::run(
            cx,
            move |data| async move {
                let reply = data
                    .call(None, "review.getDiffPreview", payload.clone())
                    .await?;
                Ok(read_patch(reply, &payload))
            },
            move |this: &mut Self, answer, cx| {
                // An answer for a list that was asked for again is of no use.
                if this.request != request {
                    return;
                }
                let patch = answer.ok().flatten();
                this.diff
                    .update(cx, |diff, cx| diff.give_patch(&key, patch, cx));
                cx.notify();
            },
        );
    }

    /// Reads a file of the diff before and after, to show the lines the patch left out.
    fn read_file(&mut self, wanted: Wanted, window: AnyWindowHandle, cx: &mut Context<Self>) {
        // Only Git can name both sides; a turn or a tool call has its patch alone.
        let Some(Target::Git { selection, cwd, .. }) = &self.shown else {
            self.diff
                .update(cx, |diff, _| diff.contents_failed(&wanted.key));
            let failed = strings::NO_CONTENTS.to_owned();
            notify(window, Notification::error(failed), cx);
            return;
        };
        let kind = match selection {
            Selection::Commit(_) => "commit",
            Selection::Uncommitted => "working-tree",
            _ => "branch-range",
        };
        let payload = wanted.payload(json!({
            "cwd": cwd,
            "sourceKind": kind,
            "baseRef": self.loaded.base,
            "headRef": self.loaded.head,
        }));
        live::call(
            cx,
            "review.getDiffFileContents",
            payload,
            move |this: &mut Self, answer, cx| {
                let failed = match answer {
                    Ok(answer) => {
                        let text = |key: &str| answer[key].as_str().unwrap_or_default().to_owned();
                        let (old, new) = (text("oldContents"), text("newContents"));
                        let shown = this
                            .diff
                            .update(cx, |diff, cx| diff.give_contents(&wanted.key, old, new, cx));
                        (!shown).then(|| strings::FILE_CHANGED.to_owned())
                    }
                    Err(error) => Some(failure(&error)),
                };
                if let Some(failed) = failed {
                    this.diff
                        .update(cx, |diff, _| diff.contents_failed(&wanted.key));
                    notify(window, Notification::error(failed), cx);
                }
            },
        );
    }

    fn show(&mut self, mut loaded: Loaded, cx: &mut Context<Self>) {
        let listed = std::mem::take(&mut loaded.document);
        let is_listed = loaded.deferred.is_some();
        self.loaded = loaded;
        let same = self.shown.is_some() && self.shown == self.target;
        self.shown.clone_from(&self.target);
        let place = self.scroll.get(&self.section_id()).cloned();
        if is_listed {
            self.diff
                .update(cx, |diff, cx| diff.set_listed(listed, same, cx));
            if !same && let Some(place) = &place {
                self.diff
                    .update(cx, |diff, cx| diff.restore_scroll(place, cx));
            }
            let document = self.diff.read(cx).document().clone();
            let hide_tests = self.hide_tests;
            self.files.update(cx, |files, cx| {
                files.set_document(document, hide_tests, cx);
            });
            return;
        }
        let document = Arc::new(listed);
        let hide_tests = self.hide_tests;
        self.files.update(cx, |files, cx| {
            files.set_document(document.clone(), hide_tests, cx);
        });
        self.diff.update(cx, |diff, cx| {
            if same {
                diff.refresh_document(document, cx);
            } else {
                diff.set_document(document, cx);
                if let Some(place) = &place {
                    diff.restore_scroll(place, cx);
                }
            }
        });
    }

    fn remember_scroll(&mut self, cx: &App) {
        if let Some(place) = self.diff.read(cx).scroll_place() {
            self.scroll.insert(self.section_id(), place);
        }
    }

    /// Reads the commits and branches for the menus, once per folder and base.
    fn list(&mut self, cx: &mut Context<Self>) {
        if !is_connected(cx) || !may(READ_FILES, cx) {
            return;
        }
        let own = folder(self.context.read(cx), cx).map(|folder| folder.cwd);
        let Some(cwd) = self.git_cwd(cx) else {
            return;
        };
        let is_own = own.as_ref() == Some(&cwd);
        let key = (cwd.clone(), self.base.clone());
        if self.listed.as_ref() == Some(&key) {
            return;
        }
        self.listed = Some(key.clone());
        let mut commits = json!({ "cwd": cwd });
        if let Some(base) = &self.base {
            commits["baseRef"] = json!(base);
        }
        let asked = key.clone();
        live::call(
            cx,
            "review.getBranchCommits",
            commits,
            move |this: &mut Self, answer, cx| {
                if this.listed.as_ref() == Some(&asked) {
                    this.commits = Some(answer.map(|it| read_commits(&it)).unwrap_or_default());
                    cx.notify();
                }
            },
        );
        live::call(
            cx,
            "vcs.listRefs",
            json!({ "cwd": cwd, "limit": MOST_REFS }),
            move |this: &mut Self, answer, cx| {
                if this.listed.as_ref() == Some(&key) {
                    if is_own && let Ok(answer) = &answer {
                        let plain = answer["isRepo"] == Value::Bool(false);
                        if plain != this.plain_folder {
                            this.plain_folder = plain;
                            this.follow(cx);
                        }
                    }
                    this.refs = answer.map(|it| read_refs(&it)).unwrap_or_default();
                    cx.notify();
                }
            },
        );
    }

    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if self.selection != selection {
            self.remember_scroll(cx);
        }
        self.selection = selection;
        self.part = None;
        // What is held over a lost connection belongs to the choice before.
        if !is_connected(cx) {
            self.target = None;
            self.load(cx);
        }
        self.follow(cx);
        cx.notify();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.listed = None;
        self.asked_folders = None;
        self.ask_folders(cx);
        self.list(cx);
        self.load(cx);
    }

    /// The tab is in front again. Commits and edits made meanwhile end no turn, so the files
    /// are asked for again (`refreshOnShow`).
    pub fn shown_again(&mut self, cx: &mut Context<Self>) {
        let moves = matches!(self.selection, Selection::Branch | Selection::Uncommitted);
        if moves && self.target.is_some() && !self.diff.read(cx).is_writing() {
            self.load(cx);
        }
    }

    fn turn(&self) -> Option<&Turn> {
        let Selection::Turn(run) = &self.selection else {
            return None;
        };
        self.turns
            .iter()
            .find(|turn| turn.run == *run)
            .or(self.turns.first())
    }

    fn section_id(&self) -> String {
        match &self.selection {
            Selection::Branch => "branch".to_owned(),
            Selection::Uncommitted => "unstaged".to_owned(),
            Selection::Commit(sha) => format!("commit:{sha}"),
            Selection::Turn(run) => {
                format!("turn:{}", self.turn().map_or(run, |turn| &turn.run))
            }
            Selection::Tool(diff) => format!("tool-call:{}:{}", diff.thread, diff.item),
        }
    }

    fn section_title(&self) -> String {
        match &self.selection {
            Selection::Branch => strings::CHANGES.to_owned(),
            Selection::Uncommitted => strings::UNCOMMITTED.to_owned(),
            Selection::Commit(sha) => self
                .loaded
                .commit_subject
                .clone()
                .unwrap_or_else(|| strings::COMMIT.replace("{sha}", short(sha))),
            Selection::Turn(_) => match self.turn() {
                Some(turn) => format!("{} {}", strings::TURN, turn.count),
                None => strings::TURN.to_owned(),
            },
            Selection::Tool(_) => strings::TOOL_CALL.to_owned(),
        }
    }

    fn scope_label(&self) -> String {
        let latest = self.turns.first().map(|turn| &turn.run);
        match self.turn() {
            Some(turn) if Some(&turn.run) == latest => strings::LATEST_TURN.to_owned(),
            None if matches!(self.selection, Selection::Turn(_)) => strings::LATEST_TURN.to_owned(),
            _ => self.section_title(),
        }
    }

    /// The identity of the thread's repository, which says where its commits are on its host.
    fn repository_identity(&self, cx: &App) -> Value {
        let thread_id = self.context.read(cx).thread_id();
        let shell = Live::get(cx).and_then(Live::shell);
        let identity = shell
            .as_ref()
            .zip(thread_id)
            .and_then(|(shell, thread_id)| {
                let snapshot = shell.snapshot.as_ref()?;
                let thread = snapshot.threads.iter().find(|row| row.id() == thread_id)?;
                let project_id = thread.str("projectId")?;
                let project = snapshot
                    .projects
                    .iter()
                    .find(|row| row.id() == project_id)?;
                project.value().get("repositoryIdentity").cloned()
            });
        identity.unwrap_or_default()
    }

    /// The selected commit's name, a link where its host has a page for it.
    fn commit_link(&self, theme: &Theme, cx: &App) -> Option<AnyElement> {
        let Selection::Commit(sha) = &self.selection else {
            return None;
        };
        // The project's identity says nothing about another repository.
        let identity = match self.chosen(&self.repositories(cx)) {
            Some(_) => Value::Null,
            None => self.repository_identity(cx),
        };
        let text = div()
            .id("diff-commit")
            .flex_none()
            .text_xs()
            .font_family(theme.typography.code_font_family.clone())
            .text_color(theme.colors.muted_foreground)
            .child(short(sha).to_owned());
        Some(match commit_url(&identity, sha) {
            Some(url) => {
                let hint = SharedString::from(url.clone());
                text.underline()
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
                    .on_click(move |_, _, cx| cx.open_url(&url))
                    .into_any_element()
            }
            None => text.into_any_element(),
        })
    }

    fn scope_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let label = self.scope_label();
        let panel = cx.entity();
        let held = Rc::new(Scopes {
            selection: self.selection.clone(),
            turns: self.turns.clone(),
            commits: self.commits.clone(),
            identity: self.repository_identity(cx),
        });
        menu_button("diff-scope")
            .secondary()
            .accessibility_label(strings::SCOPE.replace("{scope}", &label))
            .label(label)
            .dropdown_caret(true)
            .max_w(px(240.))
            .dropdown_menu(move |menu, window, cx| held.menu(menu, &panel, window, cx))
    }

    fn base_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let refs = self.refs.clone();
        let base = self.base.clone();
        let panel = cx.entity();
        let label = self
            .loaded
            .base
            .clone()
            .or_else(|| self.base.clone())
            .unwrap_or_else(|| strings::AUTOMATIC.to_owned());
        menu_button("diff-base")
            .accessibility_label(strings::BASE)
            .tooltip(strings::BASE)
            .label(label)
            .dropdown_caret(true)
            .max_w(px(180.))
            .dropdown_menu(move |menu, _, _| {
                let choose = |to: Option<String>| {
                    let panel = panel.clone();
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        panel.update(cx, |this, cx| {
                            this.base.clone_from(&to);
                            this.follow(cx);
                            cx.notify();
                        });
                    }
                };
                let menu = menu.scrollable(true).max_h(px(320.)).item(
                    PopupMenuItem::new(strings::AUTOMATIC)
                        .checked(base.is_none())
                        .on_click(choose(None)),
                );
                if refs.is_empty() {
                    return menu.label(strings::NO_REFS);
                }
                refs.iter().fold(menu, |menu, name| {
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(base.as_ref() == Some(name))
                            .on_click(choose(Some(name.clone()))),
                    )
                })
            })
    }

    fn save(key: &'static str, value: serde_json::Value, cx: &mut App) {
        // The choice applies at once; only the next start would miss it.
        let _ = live::save_preferences(cx, &[(key, value)]);
    }

    fn render_toolbar(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let options = options(self.hide_tests, cx);
        let ignore_whitespace = preference("diffIgnoreWhitespace", true, cx);
        let document = self.diff.read(cx).document().clone();
        let tests = document
            .files
            .iter()
            .filter(|file| is_test_changed_file(&file.path))
            .count();
        let setting = |id: &'static str, icon: AssetIcon, label: String, on: bool, key, value| {
            tool_button(id, Icon::new(icon), label, on)
                .on_click(move |_, _, cx| Self::save(key, json!(value), cx))
        };
        let tests_label = match (self.hide_tests, tests) {
            (false, _) => strings::HIDE_TESTS.to_owned(),
            (true, 1) => strings::SHOW_TEST.to_owned(),
            (true, count) => strings::SHOW_TESTS.replace("{count}", &count.to_string()),
        };
        // Where there is little room the names give way, not the buttons.
        let refs = div()
            .flex()
            .flex_1()
            .items_center()
            .gap_2()
            .min_w_0()
            .overflow_hidden()
            .child(self.scope_menu(cx))
            .children(self.repository_menu(cx))
            .children(self.part_menu(cx))
            .children(self.commit_link(theme, cx))
            .when(self.selection == Selection::Branch, |bar| {
                let head = self.loaded.head.clone();
                bar.when_some(head, |bar, head| {
                    bar.child(
                        div()
                            .min_w_0()
                            .max_w(px(192.))
                            .truncate()
                            .text_xs()
                            .text_color(theme.colors.muted_foreground)
                            .child(head),
                    )
                    .child(
                        Icon::new(IconName::ArrowRight)
                            .size(px(14.))
                            .flex_none()
                            .text_color(theme.colors.muted_foreground.opacity(0.7)),
                    )
                })
                .child(self.base_menu(cx))
            });
        toolbar(theme, window)
            .px_2()
            .gap_2()
            .child(refs)
            .when(!document.files.is_empty(), |bar| {
                bar.child(stat(document.added, document.removed, code_font(cx), theme))
            })
            .child(
                tool_button("diff-refresh", IconName::RefreshCw, strings::REFRESH, false)
                    .loading(matches!(self.state, State::Loading))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(setting(
                "diff-fold-all",
                if options.collapsed {
                    AssetIcon::ChevronsUpDown
                } else {
                    AssetIcon::ChevronsDownUp
                },
                if options.collapsed {
                    strings::EXPAND_ALL
                } else {
                    strings::COLLAPSE_ALL
                }
                .to_owned(),
                false,
                "diffFilesCollapsed",
                json!(!options.collapsed),
            ))
            .child(setting(
                "diff-stacked",
                AssetIcon::Rows3,
                strings::STACKED.to_owned(),
                !options.split,
                "diffLayout",
                json!("stacked"),
            ))
            .child(setting(
                "diff-split",
                AssetIcon::Columns2,
                strings::SPLIT.to_owned(),
                options.split,
                "diffLayout",
                json!("split"),
            ))
            .child(setting(
                "diff-wrap",
                AssetIcon::TextWrap,
                if options.wrap {
                    strings::NO_WRAP
                } else {
                    strings::WRAP
                }
                .to_owned(),
                options.wrap,
                "wordWrap",
                json!(!options.wrap),
            ))
            .child(setting(
                "diff-whitespace",
                AssetIcon::Pilcrow,
                if ignore_whitespace {
                    strings::SHOW_WHITESPACE
                } else {
                    strings::HIDE_WHITESPACE
                }
                .to_owned(),
                ignore_whitespace,
                "diffIgnoreWhitespace",
                json!(!ignore_whitespace),
            ))
            .when(tests > 0, |bar| {
                bar.child(
                    tool_button(
                        "diff-tests",
                        Icon::new(AssetIcon::FlaskConicalOff),
                        tests_label,
                        self.hide_tests,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.hide_tests = !this.hide_tests;
                        let hide = this.hide_tests;
                        let document = this.diff.read(cx).document().clone();
                        this.files
                            .update(cx, |files, cx| files.set_document(document, hide, cx));
                        this.follow(cx);
                        cx.notify();
                    })),
                )
            })
            .child(
                tool_button(
                    "diff-tree",
                    Icon::new(AssetIcon::FolderTree),
                    if self.show_files {
                        strings::HIDE_TREE
                    } else {
                        strings::SHOW_TREE
                    },
                    self.show_files,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.show_files = !this.show_files;
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn render_body(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        // The view also holds a comment whose file left the diff.
        let diff = self.diff.read(cx);
        let has_files = !diff.document().files.is_empty() || diff.is_writing();
        let missing = self.turn().is_some_and(|turn| turn.missing);
        if self.context.read(cx).work_id().is_none() {
            return message("diff-empty", strings::NO_THREAD, theme);
        }
        if !has_files && !matches!(self.state, State::Failed(_)) {
            if !is_connected(cx) {
                return message("diff-empty", strings::NOT_CONNECTED, theme);
            }
            if !may(READ_FILES, cx) {
                return message("diff-empty", strings::NO_PERMISSION, theme);
            }
            if missing {
                return message("diff-empty", strings::NO_REPOSITORY, theme);
            }
        }
        match &self.state {
            State::Failed(error) => failed(
                "diff-failed",
                error.clone(),
                theme,
                cx.listener(|this, _, _, cx| this.refresh(cx)),
            ),
            State::Loading if !has_files => skeleton(match &self.selection {
                Selection::Branch => strings::LOADING_CHANGES,
                Selection::Uncommitted => strings::LOADING_UNCOMMITTED,
                Selection::Turn(_) => strings::LOADING_TURN,
                Selection::Commit(_) => strings::LOADING_COMMIT,
                Selection::Tool(_) => strings::LOADING_TOOL,
            }),
            State::Idle if matches!(self.selection, Selection::Turn(_)) => {
                message("diff-empty", strings::NO_TURNS, theme)
            }
            State::Idle => message("diff-empty", strings::NO_PATCH, theme),
            _ if !has_files && !self.loaded.content.is_empty() => self.render_content(theme, cx),
            _ if !has_files && matches!(self.selection, Selection::Tool(_)) => {
                message("diff-empty", strings::NO_PATCH, theme)
            }
            _ if !has_files => message("diff-empty", strings::NO_CHANGES, theme),
            _ => div()
                .flex()
                .size_full()
                .child(div().flex_1().min_w_0().h_full().child(self.diff.clone()))
                .when(self.show_files, |body| {
                    body.child(
                        div()
                            .flex_none()
                            // `FileExplorerPane` with `defaultWidthFraction={0.4}`.
                            .w(relative(0.4))
                            .min_w(px(160.))
                            .max_w(px(256.))
                            .h_full()
                            .border_l_1()
                            .border_color(theme.colors.border.opacity(0.6))
                            .child(self.files.clone()),
                    )
                })
                .into_any_element(),
        }
    }
}

impl DiffPanel {
    /// The file before and after, when the provider recorded no diff of it.
    fn render_content(&self, theme: &Theme, cx: &App) -> AnyElement {
        let muted = theme.colors.muted_foreground;
        let parts = self.loaded.content.iter().map(|(label, text)| {
            let text = if text.is_empty() {
                strings::EMPTY_CONTENT
            } else {
                text
            };
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_color(muted).child(*label))
                .child(
                    div()
                        .font_family(code_font(cx))
                        .text_size(theme.typography.text_2xs)
                        .child(text.to_owned()),
                )
        });
        div()
            .id("diff-content")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .text_xs()
            .child(div().text_color(muted).child(strings::NO_DIFF_RECORDED))
            .children(parts)
            .into_any_element()
    }

    /// Says that the record of a step left files out of its patch.
    fn omitted(&self, cx: &App) -> Option<String> {
        let shown = self.diff.read(cx).document().files.len();
        let omitted = self.loaded.recorded_files.saturating_sub(shown);
        (shown > 0 && omitted > 0).then(|| {
            strings::OMITTED_FILES
                .replace("{recorded}", &self.loaded.recorded_files.to_string())
                .replace("{omitted}", &omitted.to_string())
        })
    }
}

/// The revision the step of `diff` has now, while the timeline holds it.
fn revision(context: &ThreadContext, diff: &ToolDiff) -> Option<String> {
    let state = context.timeline()?.state();
    let rows = &state.projection.as_ref()?.visible_turn_items;
    let row = rows
        .iter()
        .find(|row| *row.source_thread_id == *diff.thread && *row.source_item_id == *diff.item)?;
    Some(crate::screens::thread::timeline::tools::detail::revision(
        &row.item,
    ))
}

/// The shape of a diff while it is read (`DiffPanelLoadingState`).
fn skeleton(label: &'static str) -> AnyElement {
    let bar = |id: &'static str, width: f32| {
        Skeleton::new(id)
            .shape(SkeletonShape::Pill)
            .size(px(width), px(10.))
    };
    div()
        .id("diff-loading")
        .role(Role::Status)
        .aria_label(label)
        .size_full()
        .flex()
        .flex_col()
        .gap_3()
        .px_3()
        .py_2()
        .child(bar("diff-loading-file", 220.))
        .child(bar("diff-loading-line-1", 300.))
        .child(bar("diff-loading-line-2", 360.))
        .child(bar("diff-loading-line-3", 270.))
        .child(bar("diff-loading-file-2", 180.))
        .child(bar("diff-loading-file-3", 260.))
        .into_any_element()
}

/// What the menu of comparisons lists.
struct Scopes {
    selection: Selection,
    turns: Vec<Turn>,
    commits: Option<(Vec<Commit>, bool)>,
    identity: Value,
}

impl Scopes {
    fn menu(
        self: &Rc<Self>,
        menu: PopupMenu,
        panel: &Entity<DiffPanel>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let latest = self.turns.first();
        let latest_run = latest.map(|turn| turn.run.clone()).unwrap_or_default();
        let is_latest = matches!(&self.selection, Selection::Turn(run) if *run == latest_run);
        let (turns, commits) = (Rc::clone(self), Rc::clone(self));
        let (turn_panel, commit_panel) = (panel.clone(), panel.clone());
        menu.item(self.item(strings::CHANGES, Selection::Branch, panel))
            .item(self.item(strings::UNCOMMITTED, Selection::Uncommitted, panel))
            .item(
                self.item(strings::LATEST_TURN, Selection::Turn(latest_run), panel)
                    .checked(is_latest),
            )
            .separator()
            .submenu(strings::TURN, window, cx, move |menu, _, _| {
                let menu = menu.scrollable(true).max_h(px(320.));
                if turns.turns.is_empty() {
                    return menu.label(strings::NO_TURNS);
                }
                turns.turns.iter().fold(menu, |menu, turn| {
                    let label = format!("{} {}", strings::TURN, turn.count);
                    menu.item(turns.item(label, Selection::Turn(turn.run.clone()), &turn_panel))
                })
            })
            .submenu(strings::COMMITS, window, cx, move |menu, _, _| {
                let menu = menu.scrollable(true).max_h(px(320.)).max_w(px(384.));
                let Some((list, truncated)) = &commits.commits else {
                    return menu.label(strings::LOADING_COMMITS);
                };
                if list.is_empty() {
                    return menu.label(strings::NO_COMMITS);
                }
                let menu = list.iter().fold(menu, |menu, commit| {
                    menu.item(commits.commit_item(commit, &commit_panel))
                });
                if *truncated {
                    menu.label(strings::LATEST_COMMITS.replace("{count}", &list.len().to_string()))
                } else {
                    menu
                }
            })
    }

    /// A commit: its subject, how long ago it was made, and its name, which opens its page.
    fn commit_item(&self, commit: &Commit, panel: &Entity<DiffPanel>) -> PopupMenuItem {
        let selection = Selection::Commit(commit.sha.clone());
        let checked = self.selection == selection;
        let url = commit_url(&self.identity, &commit.sha);
        let subject = SharedString::from(commit.subject.clone());
        let ago = relative_time(&commit.committed_at, now_ms());
        let name = SharedString::from(short(&commit.sha).to_owned());
        let id = SharedString::from(format!("diff-commit-{}", commit.sha));
        let panel = panel.clone();
        PopupMenuItem::element(move |_, cx| {
            let theme = Theme::installed(cx);
            let muted = theme.colors.muted_foreground;
            let sha = div()
                .id(id.clone())
                .flex_none()
                .font_family(theme.typography.code_font_family.clone())
                .text_color(muted)
                .child(name.clone());
            div()
                .flex()
                .w_full()
                .items_center()
                .gap_3()
                .child(div().flex_1().min_w_0().truncate().child(subject.clone()))
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(muted)
                        .child(ago.clone()),
                )
                .child(match url.clone() {
                    Some(url) => {
                        let hint = strings::OPEN_COMMIT.replace("{sha}", &name);
                        sha.text_xs()
                            .underline()
                            .cursor_pointer()
                            .aria_label(hint)
                            .on_click(move |_, _, cx| {
                                // The row under it would select the commit.
                                cx.stop_propagation();
                                cx.open_url(&url);
                            })
                    }
                    None => sha.text_xs(),
                })
        })
        .checked(checked)
        .on_click(move |_, _, cx| {
            panel.update(cx, |this, cx| this.select(selection.clone(), cx));
        })
    }

    fn item(
        &self,
        label: impl Into<SharedString>,
        selection: Selection,
        panel: &Entity<DiffPanel>,
    ) -> PopupMenuItem {
        let panel = panel.clone();
        PopupMenuItem::new(label)
            .checked(self.selection == selection)
            .on_click(move |_, _, cx| {
                panel.update(cx, |this, cx| this.select(selection.clone(), cx));
            })
    }
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

impl Render for DiffPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let truncated = self.diff.read(cx).document().truncated;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_toolbar(&theme, window, cx))
            .when(truncated, |panel| {
                panel.child(notice(strings::TRUNCATED, &theme))
            })
            .when_some(self.omitted(cx), |panel, text| {
                panel.child(notice(text, &theme))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_body(&theme, cx)),
            )
    }
}
