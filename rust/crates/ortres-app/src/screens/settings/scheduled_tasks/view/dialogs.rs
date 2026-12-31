//! The dialogs of the Scheduled tasks page: a task, and the requests of its webhook.

use super::*;

fn labelled(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1p5()
        .child(div().text_sm().child(label))
        .child(control)
}

fn note(words: &'static str, theme: &Theme) -> Div {
    div()
        .text_xs()
        .text_color(theme.colors.muted_foreground)
        .child(words)
}

impl ScheduledTasksScreen {
    fn input(
        &mut self,
        key: String,
        value: String,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let field = TextField::new(value, placeholder);
        self.form
            .draft(key, field, window, cx, |this: &mut Self, _, cx| {
                this.save(cx)
            })
    }

    fn field(
        &mut self,
        key: &'static str,
        label: &'static str,
        value: String,
        placeholder: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.input(key.to_owned(), value, placeholder, window, cx);
        labelled(
            label,
            InputField::new(key, state)
                .size(InputSize::Sm)
                .aria_label(label),
        )
    }

    fn pick(
        &self,
        id: &'static str,
        value: &str,
        options: &[(&'static str, &'static str)],
        label: &'static str,
        change: fn(&mut Draft, String),
        cx: &mut Context<Self>,
    ) -> Choice {
        Choice::new(id, value.to_owned())
            .options(options.iter().copied())
            .aria_label(label)
            .on_pick(cx.listener(move |this, value: &SharedString, _, cx| {
                let value = value.to_string();
                this.change(cx, |draft| change(draft, value));
            }))
    }

    fn select(
        &mut self,
        key: &'static str,
        options: Vec<SelectOption>,
        selected: &str,
        label: &'static str,
        commit: fn(&mut Self, String, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = self.form.select(key, options, selected, window, cx, commit);
        labelled(label, Select::new(key, state).aria_label(label))
    }

    fn schedule_fields(
        &mut self,
        draft: &Draft,
        removed: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let kind = self.pick(
            "task-mode",
            &draft.mode,
            &[
                ("fixed_time", copy::AT_A_TIME),
                ("once", copy::ONCE_LABEL),
                ("interval", copy::EVERY_INTERVAL),
                ("webhook", copy::ON_WEBHOOK),
            ],
            copy::SCHEDULE_TYPE,
            |draft, mode| draft.mode = mode,
            cx,
        );
        let mut fields = div().flex().flex_col().gap_3().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .text_sm()
                .child(copy::SCHEDULE)
                .child(kind),
        );
        match draft.mode.as_str() {
            "interval" => {
                let minutes = draft.minutes.clone();
                fields = fields.child(
                    self.field("task-minutes", copy::RUN_EVERY, minutes, "", window, cx)
                        .child(div().text_xs().child(copy::MINUTES)),
                );
            }
            "once" => {
                let run_at = draft.run_at.replace('T', " ");
                fields = fields.child(self.field(
                    "task-run-at",
                    copy::RUN_AT,
                    run_at,
                    "YYYY-MM-DD HH:MM",
                    window,
                    cx,
                ));
            }
            "webhook" => fields = fields.child(self.webhook(draft, removed, window, cx)),
            _ => {
                let time = draft.time.clone();
                fields =
                    fields.child(self.field("task-time", copy::RUN_AT, time, "HH:MM", window, cx));
                let mut days = div().flex().gap_1();
                for (day, name) in DAYS {
                    let is_on = draft.weekdays.contains(&day);
                    days = days.child(
                        Button::new(format!("task-day-{day}"))
                            .label(name)
                            .variant(if is_on {
                                ButtonVariant::Default
                            } else {
                                ButtonVariant::Outline
                            })
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.change(cx, |draft| {
                                    if draft.weekdays.contains(&day) {
                                        draft.weekdays.retain(|other| *other != day);
                                    } else {
                                        draft.weekdays.push(day);
                                    }
                                });
                            })),
                    );
                }
                fields = fields.child(labelled(copy::DAYS_TO_RUN, days));
            }
        }
        fields
    }

    fn webhook(
        &mut self,
        draft: &Draft,
        removed: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let endpoint = &draft.task["webhook"];
        let address = match (text(endpoint, "url"), text(endpoint, "path")) {
            (Some(url), _) => Some(url.to_owned()),
            (None, Some(path)) => {
                let base = Live::get(cx).and_then(Live::web_base_url);
                let base = base.unwrap_or_default().trim_end_matches('/');
                Some(format!("{base}{path}"))
            }
            (None, None) => None,
        };
        let mut section = div().flex().flex_col().gap_2();
        section = match address {
            None => section.child(
                div()
                    .text_sm()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::URL_AFTER_SAVE),
            ),
            Some(address) => {
                let copied = address.clone();
                let copy_button = Button::new("task-webhook-copy")
                    .label(if self.copied {
                        copy::COPIED
                    } else {
                        copy::COPY
                    })
                    .icon(IconName::Copy)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                        this.copied = true;
                        cx.notify();
                    }));
                let question = Question {
                    title: copy::ROTATE_TITLE.into(),
                    description: copy::ROTATE_DETAIL.into(),
                    confirm: copy::ROTATE.into(),
                    destructive: true,
                };
                let (screen, id) = (cx.weak_entity(), draft.task["id"].clone());
                let rotate = Button::new("task-webhook-rotate")
                    .label(copy::ROTATE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Sm)
                    .disabled(!self.can_operate(cx))
                    .on_click(move |_, window, cx| {
                        let (screen, id) = (screen.clone(), id.clone());
                        ask(window, cx, question.clone(), move |_, cx| {
                            let id = id.clone();
                            let _ = screen.update(cx, |this, cx| this.rotate(id, cx));
                        });
                    });
                section.child(labelled(
                    copy::WEBHOOK_URL,
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(address))
                        .child(copy_button)
                        .child(rotate),
                ))
            }
        };
        let add = Button::new("task-filter-add")
            .label(copy::ADD_FILTER)
            .icon(IconName::Plus)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(draft.filters.len() >= 16)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.collect(cx);
                this.change(cx, |draft| {
                    draft.filters.push(Filter {
                        op: "equals".to_owned(),
                        ..Filter::default()
                    });
                });
            }));
        let max_age = self.field(
            "task-max-age",
            copy::MAX_AGE,
            draft.max_age.clone(),
            copy::RUN_EVERY_REQUEST,
            window,
            cx,
        );
        section = section.child(max_age.child(note(copy::MAX_AGE_HINT, &theme)));
        section = section.child(
            div()
                .flex()
                .justify_between()
                .gap_2()
                .child(labelled(
                    copy::FILTERS,
                    div()
                        .max_w(px(320.))
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child(copy::FILTERS_ABOUT),
                ))
                .child(add),
        );
        for (index, filter) in draft.filters.iter().enumerate() {
            section = section.child(self.filter(index, filter, removed, window, cx));
        }
        section.child(self.deliveries_and_signature(draft, window, cx))
    }

    /// Duplicate requests, coalescing and the signature check of a webhook.
    fn deliveries_and_signature(
        &mut self,
        draft: &Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let replay = self.field(
            "task-replay-key",
            copy::REPLAY_KEY,
            draft.replay_key.clone(),
            "{{headers.delivery-id}}",
            window,
            cx,
        );
        let coalesce = self.field(
            "task-coalesce-key",
            copy::COALESCE_KEY,
            draft.coalesce_key.clone(),
            "{{body.id}}",
            window,
            cx,
        );
        let window_field = self.field(
            "task-coalesce-window",
            copy::COALESCE_WINDOW,
            draft.coalesce_window.clone(),
            "120",
            window,
            cx,
        );
        let toggle = Switch::new("task-signature")
            .checked(draft.signature_enabled)
            .aria_label(copy::REQUIRE_SIGNATURE)
            .on_change(cx.listener(|this, on: &bool, _: &mut Window, cx| {
                this.collect(cx);
                let on = *on;
                this.change(cx, |draft| draft.signature_enabled = on);
            }));
        let mut section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(replay.child(note(copy::TEMPLATE_OPTIONAL, &theme)))
            .child(note(copy::REPLAY_ABOUT, &theme))
            .child(coalesce.child(note(copy::TEMPLATE_OPTIONAL, &theme)))
            .child(window_field.child(note(copy::WINDOW_HINT, &theme)))
            .child(note(copy::COALESCE_ABOUT, &theme))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .child(labelled(
                        copy::REQUIRE_SIGNATURE,
                        note(copy::SIGNATURE_ABOUT, &theme),
                    ))
                    .child(toggle),
            );
        if !draft.signature_enabled {
            return section;
        }
        let header = self.field(
            "task-signature-header",
            copy::HEADER,
            draft.signature_header.clone(),
            "",
            window,
            cx,
        );
        let prefix = self.field(
            "task-signature-prefix",
            copy::PREFIX,
            draft.signature_prefix.clone(),
            copy::NONE,
            window,
            cx,
        );
        let encoding = self.pick(
            "task-signature-encoding",
            &draft.signature_encoding,
            &[("hex", "hex"), ("base64", "base64")],
            copy::ENCODING,
            |draft, encoding| draft.signature_encoding = encoding,
            cx,
        );
        let placeholder = if draft.has_secret() {
            copy::UNCHANGED
        } else {
            copy::SHARED_SECRET
        };
        let secret = self.form.draft(
            "task-signature-secret",
            TextField::secret(placeholder),
            window,
            cx,
            |this: &mut Self, _, cx| this.save(cx),
        );
        section = section
            .child(header)
            .child(prefix)
            .child(labelled(copy::ENCODING, encoding))
            .child(labelled(
                copy::SECRET,
                InputField::new("task-signature-secret", secret)
                    .size(InputSize::Sm)
                    .aria_label(copy::SECRET),
            ));
        section
    }

    fn filter(
        &mut self,
        index: usize,
        filter: &Filter,
        removed: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let number = (index + 1).to_string();
        let named = |label: &str| label.replace("{number}", &number);
        let key = format!("task-path-{removed}-{index}");
        let path = self.input(key.clone(), filter.path.clone(), "body.action", window, cx);
        let remove = Button::new(format!("task-filter-remove-{index}"))
            .icon(IconName::Close)
            .aria_label(named(copy::REMOVE_FILTER))
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.collect(cx);
                if let Some(Open::Editor { draft, removed, .. }) = &mut this.open {
                    draft.filters.remove(index);
                    *removed += 1;
                    cx.notify();
                }
            }));
        let op = Choice::new(format!("task-filter-op-{index}"), filter.op.clone())
            .options([
                ("equals", "equals"),
                ("notEquals", "does not equal"),
                ("in", "is one of"),
                ("startsWith", "starts with"),
                ("exists", "exists"),
            ])
            .aria_label(named(copy::FILTER_TEST_LABEL))
            .on_pick(cx.listener(move |this, value: &SharedString, _, cx| {
                let value = value.to_string();
                this.change(cx, |draft| {
                    if let Some(filter) = draft.filters.get_mut(index) {
                        filter.op = value;
                    }
                });
            }));
        let mut second = div().flex().items_center().gap_2().child(op);
        if filter.op != "exists" {
            let hint = if filter.op == "in" {
                "opened, reopened"
            } else {
                "opened"
            };
            let key = format!("task-value-{removed}-{index}");
            let value = self.input(key.clone(), filter.value.clone(), hint, window, cx);
            second = second.child(
                div().flex_1().child(
                    InputField::new(key, value)
                        .size(InputSize::Sm)
                        .aria_label(named(copy::FILTER_VALUE_LABEL)),
                ),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().child(
                            InputField::new(key, path)
                                .size(InputSize::Sm)
                                .aria_label(named(copy::FILTER_PATH_LABEL)),
                        ),
                    )
                    .child(remove),
            )
            .child(second)
    }

    fn rotate(&mut self, id: Value, cx: &mut Context<Self>) {
        live::call(
            cx,
            "scheduledTasks.rotateWebhookToken",
            json!({ "id": id }),
            |this: &mut Self, answer, cx| {
                match answer {
                    Ok(answer) => {
                        this.copied = false;
                        if let Some(Open::Editor { draft, .. }) = &mut this.open {
                            draft.task["webhook"] = answer["task"]["webhook"].clone();
                        }
                    }
                    Err(error) => {
                        this.notice = Some(Notice::error(copy::NOT_ROTATED, reason(&error)));
                    }
                }
                cx.notify();
            },
        );
    }

    fn editor(
        &mut self,
        draft: &Draft,
        removed: usize,
        base: Option<Entity<BaseBranchPicker>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let projects = self.projects(cx);
        let project_options = projects
            .iter()
            .filter_map(|project| {
                let id = text(project, "id")?.to_owned();
                Some(SelectOption::new(id, text(project, "title")?.to_owned()))
            })
            .collect();
        let name = self.field(
            "task-title",
            copy::NAME,
            draft.title.clone(),
            copy::NAME_PLACEHOLDER,
            window,
            cx,
        );
        let project = self.select(
            "task-project",
            project_options,
            &draft.project_id,
            copy::PROJECT,
            |this, id, window, cx| {
                this.change(cx, |draft| {
                    if draft.project_id != id {
                        draft.project_id = id;
                        draft.thread_id.clear();
                        draft.base_ref.clear();
                        if draft.workspace == "root" && draft.thread_mode != "new_thread" {
                            draft.workspace = "worktree".to_owned();
                        }
                    }
                });
                this.refresh_base(window, cx);
            },
            window,
            cx,
        );
        let threads = Self::threads(&draft.project_id, cx);
        let thread_options = std::iter::once(SelectOption::new(
            "",
            if draft.thread_mode == "new_thread" {
                copy::NEW_THREAD_EACH_RUN
            } else {
                copy::STARTED_BY_FIRST_RUN
            },
        ))
        .chain(
            threads
                .into_iter()
                .map(|(id, title)| SelectOption::new(id, title)),
        )
        .collect();
        let destination = self.select(
            "task-thread",
            thread_options,
            &draft.thread_id,
            copy::DESTINATION,
            |this, id, _, cx| {
                this.change(cx, |draft| {
                    if !id.is_empty() && draft.thread_mode == "new_thread" {
                        draft.thread_mode = "continue".to_owned();
                    }
                    draft.thread_id = id;
                });
            },
            window,
            cx,
        );
        let mode = self.pick(
            "task-thread-mode",
            &draft.thread_mode,
            &[
                ("new_thread", copy::NEW_THREAD_EACH_RUN),
                ("continue", copy::CONTINUE_THREAD),
                ("fresh_session", copy::FRESH_SESSION),
            ],
            copy::DESTINATION_THREAD,
            |draft, mode| {
                if mode == "new_thread" {
                    draft.thread_id.clear();
                }
                draft.thread_mode = mode;
            },
            cx,
        );
        let destination = destination.child(div().flex().child(mode));
        let mut body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(name)
            .child(project)
            .child(destination);
        // A task that continues a thread runs where that thread is, with its model.
        if draft.thread_id.is_empty() || draft.thread_mode != "continue" {
            let workspace = self.pick(
                "task-workspace",
                &draft.workspace,
                &[
                    ("worktree", copy::NEW_WORKTREE),
                    ("root", copy::PROJECT_CHECKOUT),
                    ("existing_worktree", copy::SPECIFIC_CHECKOUT),
                ],
                copy::WORKSPACE,
                |draft, workspace| draft.workspace = workspace,
                cx,
            );
            body = body.child(labelled(copy::WORKSPACE, div().flex().child(workspace)));
            if draft.workspace == "worktree" {
                body = body.children(
                    base.map(|picker| labelled(copy::BASE_BRANCH, div().flex().child(picker))),
                );
            } else if draft.workspace == "existing_worktree" {
                let path = draft.checkout.clone();
                body = body.child(self.field(
                    "task-checkout",
                    copy::CHECKOUT_PATH,
                    path,
                    "",
                    window,
                    cx,
                ));
            }
        }
        let prompt = {
            let field = TextField::new(draft.prompt.clone(), copy::PROMPT_PLACEHOLDER);
            let state = self.form.area(
                "task-prompt",
                field,
                window,
                cx,
                |this: &mut Self, value, cx| this.change(cx, |draft| draft.prompt = value),
            );
            // The area hands its text over only when it is left, so a save reads it from here.
            self.prompt = Some(state.clone());
            TextareaField::new("task-prompt-field", state)
                .height(px(96.))
                .aria_label(copy::PROMPT)
        };
        body = body.child(labelled(copy::PROMPT, prompt));
        if let Some(config) = self.config(cx) {
            let picker = ModelChoice {
                key: "task-model",
                label: copy::MODEL,
                config: &config,
                selection: Some(draft.model.clone()).filter(Value::is_object),
                none: None,
                writes_text: false,
                is_locked: false,
                commit: |this: &mut Self, model, cx| {
                    this.change(cx, |draft| draft.model = model);
                },
            }
            .draw(self, window, cx);
            body = body.child(labelled(copy::MODEL, div().flex().child(picker)));
        }
        let enabled = Switch::new("task-enabled")
            .checked(draft.enabled)
            .aria_label(copy::ENABLED)
            .on_change(cx.listener(|this, enabled: &bool, _, cx| {
                let enabled = *enabled;
                this.change(cx, |draft| draft.enabled = enabled);
            }));
        body.child(self.schedule_fields(draft, removed, window, cx))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .child(labelled(
                        copy::ENABLED,
                        div().text_xs().child(copy::DISABLED_TASKS),
                    ))
                    .child(enabled),
            )
    }

    fn delivery_view(&self, delivery: &Value) -> Div {
        let block =
            |title: &'static str, body: String| labelled(title, div().text_xs().child(body));
        let received = text(delivery, "receivedAt").unwrap_or_default();
        let mut about = format!(
            "{} · {} · {}",
            super::super::delivery_label(delivery),
            text(delivery, "method").unwrap_or_default(),
            super::super::relative_label(received, now_ms()),
        );
        if flag(delivery, "signatureVerified") == Some(true) {
            about.push_str(" · ");
            about.push_str(copy::SIGNATURE_VERIFIED);
        }
        let headers = delivery["headers"].as_object();
        let headers = headers
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name}: {}", value.as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n");
        let mut view = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().text_sm().child(about));
        if let Some(error) = text(delivery, "error") {
            view = view.child(div().text_sm().child(error.to_owned()));
        }
        view = view
            .child(block(
                copy::PROMPT_SENT,
                text(delivery, "renderedPrompt")
                    .unwrap_or(copy::NO_RUN)
                    .to_owned(),
            ))
            .child(block(copy::HEADERS, headers));
        if let Some(query) = text(delivery, "query") {
            view = view.child(block(copy::QUERY, query.to_owned()));
        }
        view.child(block(
            if flag(delivery, "bodyTruncated") == Some(true) {
                copy::BODY_TRUNCATED
            } else {
                copy::BODY
            },
            text(delivery, "body")
                .unwrap_or(copy::EMPTY_BODY)
                .to_owned(),
        ))
    }

    pub(super) fn dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<Dialog> {
        let close = cx.listener(|this, open: &bool, _: &mut Window, cx| {
            if !*open && !this.saving {
                this.open = None;
                this.notice = None;
                cx.notify();
            }
        });
        let mut body = div()
            .id("task-dialog-body")
            .px_6()
            .pb_4()
            .max_h(px(480.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_4();
        if let Some(notice) = &self.notice {
            body = body.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        let cancel = Button::new("task-cancel")
            .label(copy::CANCEL)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.open = None;
                this.notice = None;
                cx.notify();
            }));
        let mut footer = div().flex().justify_end().gap_2().child(cancel);
        let (title, description) = match &self.open {
            None => return None,
            Some(Open::Editor {
                draft,
                removed,
                base,
            }) => {
                let (draft, removed) = ((**draft).clone(), *removed);
                let base = base.as_ref().map(|(picker, _)| picker.clone());
                let is_new = draft.task.is_null();
                body = body.child(self.editor(&draft, removed, base, window, cx));
                footer = footer.child(
                    Button::new("task-save")
                        .label(if is_new {
                            copy::CREATE_TASK
                        } else {
                            copy::SAVE_TASK
                        })
                        .size(ButtonSize::Sm)
                        .disabled(self.saving || !self.can_operate(cx))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx))),
                );
                (
                    if is_new {
                        copy::NEW_TASK.to_owned()
                    } else {
                        copy::EDIT_TASK.to_owned()
                    },
                    copy::ABOUT,
                )
            }
            Some(Open::Deliveries {
                task,
                deliveries,
                selected,
                waiting,
                error,
            }) => {
                let title = format!(
                    "{} · {}",
                    copy::DELIVERIES,
                    text(task, "title").unwrap_or_default()
                );
                let note = |text: &str| div().text_sm().child(text.to_owned());
                body = match (error, selected, deliveries) {
                    (Some(error), _, _) => body.child(note(error)),
                    (None, Some(delivery), _) => body.child(self.delivery_view(delivery)),
                    (None, None, _) if *waiting => body.child(note(copy::LOADING_DELIVERY)),
                    (None, None, None) => body.child(note(copy::LOADING_DELIVERIES)),
                    (None, None, Some(deliveries)) if deliveries.is_empty() => {
                        body.child(note(copy::NO_REQUESTS))
                    }
                    (None, None, Some(deliveries)) => {
                        let rows = deliveries.iter().enumerate().map(|(index, delivery)| {
                            let id = delivery["id"].clone();
                            let received = text(delivery, "receivedAt").unwrap_or_default();
                            let label = format!(
                                "{} · {} · {}",
                                super::super::delivery_label(delivery),
                                text(delivery, "method").unwrap_or_default(),
                                super::super::relative_label(received, now_ms()),
                            );
                            Button::new(format!("delivery-{index}"))
                                .label(label)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.delivery(id.clone(), cx);
                                }))
                        });
                        let rows: Vec<Button> = rows.collect();
                        body.children(rows)
                    }
                };
                (title, copy::DELIVERIES_ABOUT)
            }
        };
        Some(
            Dialog::new("task-dialog")
                .open(true)
                .title(title)
                .description(description)
                .on_open_change(move |open, window, cx| close(&open, window, cx))
                .child(body)
                .footer(footer),
        )
    }
}
