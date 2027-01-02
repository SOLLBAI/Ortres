//! What the page and its two dialogs look like.

use super::*;
use crate::screens::thread::timeline::clock::Clock;

/// The icon the catalog names; brands without one get the catalog's plain box.
fn item_icon(name: &str) -> Icon {
    Icon::new(match name {
        "gitlab" => return gitlab_icon(),
        "slack" => return slack_icon(),
        "github" => IconName::Github,
        "send" => IconName::Send,
        "notebook" => IconName::NotebookText,
        "layers" => IconName::Layers,
        "brain" => IconName::Brain,
        "list-tree" => IconName::ListTree,
        "scan-search" => IconName::ScanSearch,
        "panels-top-left" => IconName::PanelsTopLeft,
        "bug" => IconName::Bug,
        "file-text" => IconName::FileText,
        "server" => IconName::Server,
        "network" => IconName::Network,
        "badge-check" => IconName::BadgeCheck,
        "shield-check" => IconName::ShieldCheck,
        "workflow" => IconName::Workflow,
        "clipboard-list" => IconName::ClipboardList,
        "plug-zap" => IconName::PlugZap,
        "blocks" => IconName::Blocks,
        "bot" => IconName::Bot,
        _ => IconName::Boxes,
    })
}

fn install_label(category: Category) -> &'static str {
    match category {
        Category::Integration => s::CONNECT,
        Category::Mcp => s::INSTALL,
        Category::Skill => s::INSTALL_SKILL,
        Category::AgentTemplate => s::USE_TEMPLATE,
    }
}

fn key(name: &str, id: &str) -> SharedString {
    format!("marketplace-{name}-{id}").into()
}

impl MarketplaceView {
    fn muted(&self, cx: &App) -> Hsla {
        Theme::installed(cx).colors.muted_foreground
    }

    fn note(&self, text: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .text_xs()
            .text_color(self.muted(cx))
            .child(text.into())
    }

    fn line(&self, text: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .text_sm()
            .text_color(self.muted(cx))
            .child(text.into())
    }

    fn icon_box(&self, item: &MarketplaceItem, side: f32, glyph: f32, cx: &App) -> Div {
        let accent = Rgba::try_from(item.accent.as_str())
            .map_or_else(|_| Theme::installed(cx).colors.foreground, Hsla::from);
        h_flex()
            .size(px(side))
            .flex_shrink_0()
            .justify_center()
            .rounded(px(if side < 32. { 6. } else { 12. }))
            .border_1()
            .border_color(white().opacity(0.08))
            .shadow_xs()
            .bg(accent.opacity(0.14))
            .text_color(accent)
            .child(item_icon(&item.icon).size(px(glyph)))
    }

    fn section_count(&self, section: Section) -> Option<usize> {
        matches!(section, Section::Installed | Section::Updates)
            .then(|| self.state.section_count(section))
    }

    /// The column of sections on a wide window.
    fn nav(&self, cx: &mut Context<Self>) -> Div {
        let theme = Theme::installed(cx).clone();
        let colors = theme.colors;
        let head = h_flex()
            .items_start()
            .gap_2p5()
            .mb_4()
            .pb_4()
            .px_2()
            .border_b_1()
            .border_color(colors.border.opacity(0.6))
            .child(
                h_flex()
                    .size(px(28.))
                    .flex_shrink_0()
                    .justify_center()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(colors.border.opacity(0.7))
                    .bg(colors.muted.opacity(0.4))
                    .text_color(colors.muted_foreground)
                    .child(Icon::new(IconName::Store).size(px(16.))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(s::MARKETPLACE),
                    )
                    .child(self.note(s::MARKETPLACE_TAGLINE, cx).mt_1()),
            );
        let rows = Section::ALL.map(|section| {
            let active = self.state.section == section;
            let hover = colors.accent.opacity(0.5);
            let count = self.section_count(section);
            let name = match count {
                Some(count) => format!("{} {count}", section.label()),
                None => section.label().to_owned(),
            };
            h_flex()
                .id(key("section", section.label()))
                .justify_between()
                .px_3()
                .py_2()
                .text_sm()
                .rounded(theme.sizes.radius_md)
                .control(Role::Button, name, cx)
                .aria_selected(active)
                .when(active, |row| row.bg(colors.accent))
                .when(!active, |row| {
                    row.text_color(colors.muted_foreground)
                        .hover(move |row| row.bg(hover))
                })
                .child(section.label())
                .children(count.map(|count| div().text_xs().child(count.to_string())))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(UiAction::SetSection(section), window, cx);
                }))
        });
        v_flex()
            .w(px(224.))
            .h_full()
            .flex_shrink_0()
            .p_3()
            .border_r_1()
            .border_color(colors.border)
            .child(head)
            .child(v_flex().gap_1().children(rows))
    }

    /// A rounded choice: a section on a narrow window, or a tag.
    fn pill(&self, id: SharedString, label: String, active: bool, cx: &App) -> Stateful<Div> {
        let colors = Theme::installed(cx).colors;
        h_flex()
            .id(id)
            .gap_1p5()
            .flex_shrink_0()
            .px_2p5()
            .py_1()
            .rounded_full()
            .border_1()
            .text_xs()
            .control(Role::Button, label.clone(), cx)
            .when(active, |pill| {
                pill.border_color(colors.primary.opacity(0.4))
                    .bg(colors.primary.opacity(0.1))
                    .text_color(colors.primary)
            })
            .when(!active, |pill| {
                pill.border_color(colors.border.opacity(0.7))
                    .text_color(colors.muted_foreground)
                    .hover(move |pill| pill.border_color(colors.border))
            })
            .child(label)
    }

    fn section_pills(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let pills = Section::ALL.map(|section| {
            let label = match self.section_count(section) {
                Some(count) => format!("{} {count}", section.label()),
                None => section.label().to_owned(),
            };
            let active = self.state.section == section;
            self.pill(key("pill", section.label()), label, active, cx)
                .aria_toggled(Toggled::from(active))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(UiAction::SetSection(section), window, cx);
                }))
        });
        h_flex()
            .id("marketplace-pills")
            .gap_1()
            .pb_1()
            .overflow_x_scroll()
            .children(pills)
    }

    fn heading(&self, narrow: bool, cx: &mut Context<Self>) -> Div {
        let machine = match self.state.environment_id() {
            // The page shows one server, so a pick has nothing to change.
            Some(id) => Choice::new("marketplace-environment", id)
                .options(
                    self.state
                        .machines
                        .iter()
                        .map(|machine| (machine.id.clone(), machine.label.clone())),
                )
                .aria_label(s::INSTALLING_ON)
                .xs()
                .width(208.)
                .into_any_element(),
            None => div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(Theme::installed(cx).colors.foreground)
                .child(s::NO_MACHINES)
                .into_any_element(),
        };
        let title = v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.state.section.label()),
            )
            .child(
                self.line(self.state.section.description(), cx)
                    .max_w(px(672.)),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .pt_1()
                    .text_xs()
                    .text_color(self.muted(cx))
                    .child(s::INSTALLING_ON)
                    .child(machine),
            );
        let mut search = v_flex().gap_2().child(
            InputField::new("marketplace-search", self.search.clone())
                .aria_label(s::SEARCH_MARKETPLACE),
        );
        if let Some(tag) = &self.state.tag {
            search = search.child(
                h_flex().child(
                    self.pill("marketplace-tag".into(), s::tag_value(tag), true, cx)
                        .child(Icon::new(IconName::X).size(px(12.)))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.act(UiAction::SetTag(None), window, cx);
                        })),
                ),
            );
        }
        search = search.children(self.suggestions(cx));
        let row = div().flex().gap_4();
        if narrow {
            row.flex_col().child(title).child(search.w_full())
        } else {
            row.items_end()
                .child(title)
                .child(search.w(px(384.)).flex_shrink_0())
        }
    }

    fn suggestions(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.state.suggestions_open {
            return None;
        }
        let found = search_suggestions(&self.state.items, &self.state.query, 6);
        if found.is_empty() {
            return None;
        }
        let theme = Theme::installed(cx).clone();
        let rows = found.into_iter().map(|item| {
            let id = item.id.clone();
            let hover = theme.colors.accent;
            h_flex()
                .id(key("suggestion", &item.id))
                .gap_2()
                .px_2()
                .py_1p5()
                .text_sm()
                .rounded(theme.sizes.radius_sm)
                .control(Role::Button, item.name.clone(), cx)
                .hover(move |row| row.bg(hover))
                .child(self.icon_box(item, 24., 14., cx))
                .child(div().flex_1().min_w_0().truncate().child(item.name.clone()))
                .child(self.note(item.category.label(), cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(UiAction::OpenItem(id.clone()), window, cx);
                }))
        });
        Some(
            v_flex()
                .p_1()
                .rounded(theme.sizes.radius_md)
                .border_1()
                .border_color(theme.colors.border.opacity(0.7))
                .bg(theme.colors.popover)
                .shadow_md()
                .children(rows),
        )
    }

    /// The sort list and the first twelve tags.
    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        let chosen = self.state.sort;
        // The web's trigger shows the value itself, its list the labels.
        let sort = Choice::new("marketplace-sort", chosen.value())
            .options(Sort::ALL.map(|sort| (sort.value(), sort.label())))
            .several(chosen.value(), [chosen.value()])
            .tall()
            .on_pick(move |value, window, cx| {
                let Some(sort) = Sort::ALL
                    .into_iter()
                    .find(|sort| sort.value() == value.as_ref())
                else {
                    return;
                };
                let _ = view.update(cx, |this, cx| {
                    this.act(UiAction::SetSort(sort), window, cx);
                });
            });
        let mut row = h_flex().flex_wrap().items_center().gap_2().child(sort);
        for tag in all_tags(&self.state.items).into_iter().take(12) {
            let active = self.state.tag.as_ref() == Some(&tag);
            let chosen = (!active).then(|| tag.clone());
            row = row.child(
                self.pill(key("filter", &tag), tag, active, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(UiAction::SetTag(chosen.clone()), window, cx);
                    })),
            );
        }
        if self.state.tag.is_some() {
            row = row.child(
                self.pill("marketplace-clear".into(), s::CLEAR.to_owned(), true, cx)
                    .child(Icon::new(IconName::X).size(px(12.)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act(UiAction::SetTag(None), window, cx);
                    })),
            );
        }
        row
    }

    /// `count` is the number the shelf of the card is about.
    fn card(
        &self,
        item: &MarketplaceItem,
        count: Option<String>,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = Theme::installed(cx).clone();
        let colors = theme.colors;
        let can = self.state.can_operate();
        let busy = self.state.busy_ids.contains(&item.id);
        let (reach, names) = marketplace_reach(item);
        let badge = match &item.installation {
            Some(installation) => Badge::new(key("status", &item.id), status_label(installation))
                .variant(status_variant(installation)),
            None => Badge::new(key("category", &item.id), item.category.label())
                .variant(BadgeVariant::Outline),
        };
        let mut meta = item.publisher.clone();
        if let Some(version) = &item.version {
            meta = format!("{meta} · v{version}");
        }
        if let Some(count) = count {
            meta = format!("{count} · {meta}");
        }
        let meta = self.note(meta, cx).mt_0p5().min_w_0().truncate();
        let mut badge = Some(badge.size(BadgeSize::Sm));
        let meta = if compact {
            h_flex().gap_1().child(meta.flex_1()).children(badge.take())
        } else {
            meta
        };
        let head = h_flex()
            .items_start()
            .gap_3()
            .when(compact, |head| head.gap_2())
            .child(self.icon_box(item, 40., 20., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.name.clone()),
                    )
                    .child(meta),
            )
            .children(badge);
        let chips = item.capabilities.iter().take(2).map(|capability| {
            div()
                .px_1p5()
                .py_0p5()
                .rounded(theme.sizes.radius_sm)
                .bg(colors.muted.opacity(0.5))
                .text_size(px(11.))
                .text_color(colors.muted_foreground)
                .child(capability.clone())
        });
        let mut reach = s::count_harnesses(reach);
        if !names.is_empty() {
            reach = format!("{reach} · {names}");
        }
        let uninstall = item.installed().then(|| {
            let id = item.id.clone();
            Button::new(key("uninstall", &item.id))
                .label(s::UNINSTALL)
                .variant(ButtonVariant::GhostDestructive)
                .size(ButtonSize::Xs)
                .disabled(busy || !can)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.ask_uninstall(&id, window, cx);
                }))
        });
        let installed = item.installed();
        let id = item.id.clone();
        let label = if installed {
            s::MANAGE
        } else {
            install_label(item.category)
        };
        let main = Button::new(key("main", &item.id))
            .label(label)
            .variant(if installed {
                ButtonVariant::Outline
            } else {
                ButtonVariant::Secondary
            })
            .size(ButtonSize::Xs)
            .disabled(busy || (!installed && !can))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                let action = if installed {
                    UiAction::OpenItem(id.clone())
                } else {
                    UiAction::OpenInstall(id.clone())
                };
                this.act(action, window, cx);
            }));
        let footer = h_flex()
            .justify_between()
            .gap_3()
            .mt_3()
            .pt_3()
            .border_t_1()
            .border_color(colors.border.opacity(0.6))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(colors.muted_foreground.opacity(0.8))
                    .child(reach),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1p5()
                    .children(uninstall)
                    .when(busy, |row| row.child(Spinner::new(key("busy", &item.id))))
                    .child(main),
            );
        let open = item.id.clone();
        v_flex()
            .id(key("card", &item.id))
            .min_h(px(208.))
            .min_w_0()
            .p_4()
            .rounded(theme.sizes.radius_2xl)
            .border_1()
            .border_color(colors.border.opacity(0.7))
            .bg(colors.card.opacity(0.6))
            .shadow_xs()
            .control(Role::Button, item.name.clone(), cx)
            .hover(move |card| card.border_color(colors.border).bg(colors.card))
            .child(head)
            .child(
                self.line(item.summary.clone(), cx)
                    .mt_3()
                    .line_height(px(20.))
                    .line_clamp(2)
                    .text_ellipsis(),
            )
            .child(
                h_flex()
                    .flex_grow(1.0)
                    .items_end()
                    .flex_wrap()
                    .gap_1p5()
                    .pt_4()
                    .children(chips),
            )
            .child(footer)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.act(UiAction::OpenItem(open.clone()), window, cx);
            }))
    }

    fn shelf_title(&self, title: &'static str, hint: Option<&'static str>, cx: &App) -> Div {
        v_flex()
            .min_w_0()
            .gap_0p5()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(hint.map(|hint| self.note(hint, cx)))
    }

    /// The cards, or why there are none.
    fn catalog(&self, columns: u16, cx: &mut Context<Self>) -> Div {
        if let CatalogLoad::Failed(message) = &self.state.catalog {
            let retry = Button::new("marketplace-retry")
                .label(s::TRY_AGAIN)
                .on_click(cx.listener(|this, _, _, cx| this.load(cx)));
            return div().min_h(px(288.)).child(
                Empty::new("marketplace-failed")
                    .icon(Icon::new(IconName::PlugZap), EmptyMediaVariant::Icon)
                    .title(s::MARKETPLACE_UNAVAILABLE)
                    .description(message.clone())
                    .action(retry),
            );
        }
        let grid = || div().grid().grid_cols(columns).gap_4();
        if self.state.catalog == CatalogLoad::Loading {
            let theme = Theme::installed(cx);
            let cards = (0..6).map(|_| {
                div()
                    .h(px(208.))
                    .rounded(theme.sizes.radius_2xl)
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.7))
                    .bg(theme.colors.muted.opacity(0.3))
            });
            return grid().children(cards);
        }
        let items = self.state.visible_items();
        let body = if items.is_empty() {
            div().min_h(px(288.)).child(
                Empty::new("marketplace-empty")
                    .icon(Icon::new(IconName::Store), EmptyMediaVariant::Icon)
                    .title(s::NO_RESOURCES)
                    .description(s::NO_RESOURCES_DESC),
            )
        } else {
            grid().children(items.iter().map(|item| {
                let count = self.state.shelf.and_then(|shelf| shelf.note(item));
                self.card(item, count, columns == 4, cx)
            }))
        };
        if let Some(shelf) = self.state.shelf {
            let back = Button::new("marketplace-shelf-back")
                .label(s::BACK_TO_DISCOVER)
                .icon(IconName::ArrowLeft)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.act(UiAction::CloseShelf, window, cx);
                }));
            let title = self.shelf_title(shelf.label(), Some(shelf.description()), cx);
            return v_flex()
                .gap_5()
                .child(h_flex().gap_3().child(back).child(title))
                .child(body);
        }
        let shelves = self.state.shelves();
        let has_shelves = !shelves.is_empty();
        let shelves: Vec<_> = (shelves.into_iter())
            .map(|(shelf, items)| {
                let cards: Vec<_> = (items.iter())
                    .map(|item| self.card(item, shelf.note(item), columns == 4, cx))
                    .collect();
                let all = Button::new(key("see-all", shelf.label()))
                    .label(s::SEE_ALL)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(UiAction::OpenShelf(shelf), window, cx);
                    }));
                let title = self.shelf_title(shelf.label(), Some(shelf.description()), cx);
                // The same card also stands under All, so each shelf has ids of its own.
                v_flex()
                    .id(key("shelf", shelf.label()))
                    .gap_3()
                    .child(h_flex().justify_between().gap_3().child(title).child(all))
                    .child(grid().children(cards))
            })
            .collect();
        v_flex()
            .gap_5()
            .children(shelves)
            .when(has_shelves, |page| {
                page.child(self.shelf_title(s::ALL, None, cx).pt_2())
            })
            .when(self.state.section != Section::Installed, |page| {
                page.child(self.filters(cx))
            })
            .child(body)
    }

    pub(super) fn page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = Theme::installed(cx).colors;
        let width = window.viewport_size().width;
        let narrow = width < px(768.);
        let columns = if width >= px(1440.) {
            4
        } else if width >= px(1280.) {
            3
        } else if width >= px(640.) {
            2
        } else {
            1
        };
        let content = v_flex()
            .w_full()
            .max_w(px(1152.))
            .p_6()
            .pb_12()
            .gap_5()
            .when(narrow, |page| page.child(self.section_pills(cx)))
            .child(self.heading(narrow, cx))
            .child(self.catalog(columns, cx))
            .when(self.state.section == Section::Installed, |page| {
                let muted = colors.muted_foreground;
                let library = self.library(cx);
                page.child(
                    v_flex()
                        .gap_4()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(s::LIBRARY_TITLE),
                                )
                                .child(
                                    div()
                                        .max_w(px(672.))
                                        .text_sm()
                                        .text_color(muted)
                                        .child(s::LIBRARY_HINT),
                                ),
                        )
                        .child(library),
                )
            });
        div()
            .id("marketplace-screen")
            .relative()
            .flex()
            .size_full()
            .bg(colors.background)
            .text_color(colors.foreground)
            .text_size(rems(1.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .when(!narrow, |page| page.child(self.nav(cx)))
            .child(
                div()
                    .id("marketplace-scroll")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .child(h_flex().w_full().justify_center().child(content)),
            )
            .children(self.detail(window, cx))
            .children(self.install_dialog(window, cx))
    }

    /// A dialog with its header, a body that scrolls, and a footer.
    fn dialog(
        &self,
        id: &'static str,
        width: f32,
        header: Div,
        body: Div,
        footer: Div,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Dialog {
        let view = cx.weak_entity();
        Dialog::new(id)
            .open(true)
            .max_width(px(width))
            .on_open_change(move |open, window, cx| {
                if !open {
                    let _ = view.update(cx, |this, cx| {
                        let mut calls = Calls::default();
                        activate_intent(&mut this.state, Intent::Close, &mut calls);
                        this.focus.focus(window, cx);
                        cx.notify();
                    });
                }
            })
            .child(header.p_6().pb_3().pr_12())
            .child(
                div()
                    .id(key("dialog-body", id))
                    .max_h(height * 0.6)
                    .overflow_y_scroll()
                    .px_6()
                    .pb_4()
                    .child(body),
            )
            .footer(footer)
    }

    fn section(&self, title: &'static str) -> Div {
        v_flex().gap_2().child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
    }

    fn sub(&self, title: &'static str, cx: &App) -> Div {
        self.note(title.to_uppercase(), cx)
            .font_weight(FontWeight::SEMIBOLD)
    }

    fn boxed(&self, cx: &App) -> Div {
        let theme = Theme::installed(cx);
        div()
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .px_3()
            .py_2()
    }

    fn code(&self, text: String, cx: &App) -> Div {
        let theme = Theme::installed(cx);
        div()
            .rounded(theme.sizes.radius_md)
            .bg(theme.colors.muted.opacity(0.5))
            .px_3()
            .py_2()
            .font_family(theme.typography.code_font_family.clone())
            .text_xs()
            .child(text)
    }

    fn link(&self, id: &'static str, label: &'static str, url: &str, cx: &App) -> Stateful<Div> {
        let url = url.to_owned();
        h_flex()
            .id(id)
            .gap_1()
            .control(Role::Link, label, cx)
            .text_color(Theme::installed(cx).colors.primary)
            .child(label)
            .child(Icon::new(IconName::ExternalLink).size(px(14.)))
            .on_click(move |_, _, cx| {
                // The catalog's text decides the address, so only web pages are opened.
                if url.starts_with("https://") || url.starts_with("http://") {
                    cx.open_url(&url);
                }
            })
    }

    fn dependencies(&self, item: &MarketplaceItem, cx: &App) -> Vec<Div> {
        agent_template_dependencies(item, &self.state.items)
            .into_iter()
            .map(|dependency| {
                let (label, variant) = if dependency.installed {
                    (s::INSTALLED, BadgeVariant::Success)
                } else {
                    (s::MISSING, BadgeVariant::Warning)
                };
                let badge = Badge::new(key("dependency", &dependency.id), label)
                    .variant(variant)
                    .size(BadgeSize::Sm);
                self.boxed(cx).child(
                    h_flex()
                        .justify_between()
                        .text_sm()
                        .child(dependency.label)
                        .child(badge),
                )
            })
            .collect()
    }

    /// What the item is and needs, by kind.
    fn facts(&self, item: &MarketplaceItem, cx: &mut Context<Self>) -> Vec<Div> {
        let mut sections = Vec::new();
        if let Some(info) = &item.integration {
            sections.push(
                self.section(s::INTEGRATION_DETAILS)
                    .child(self.line(s::auth_methods(&info.auth_methods.join(", ")), cx))
                    .child(self.line(s::capabilities_list(&info.capabilities.join(", ")), cx))
                    .children(info.docs_url.as_ref().map(|url| {
                        h_flex().text_sm().child(self.link(
                            "marketplace-docs",
                            s::DOCUMENTATION,
                            url,
                            cx,
                        ))
                    })),
            );
        }
        if let Some(info) = &item.mcp {
            let command = info.command.clone().unwrap_or_else(|| s::REMOTE.to_owned());
            let mut section = self
                .section(s::MCP_DETAILS)
                .child(self.line(s::transport(&info.transport), cx))
                .child(self.line(s::command(&command), cx));
            if !info.args.is_empty() {
                let full = format!(
                    "{} {}",
                    info.command.clone().unwrap_or_default(),
                    info.args.join(" ")
                );
                section = section.child(self.code(full, cx));
            }
            if !info.required_env.is_empty() {
                section = section
                    .child(self.sub(s::REQUIRED_ENVIRONMENT, cx))
                    .children(
                        info.required_env
                            .iter()
                            .map(|it| self.line(format!("{} ({})", it.label, it.key), cx)),
                    );
            }
            if !info.tools.is_empty() {
                let tools = info.tools.iter().map(|tool| {
                    Badge::new(key("tool", &tool.name), tool.name.clone())
                        .variant(BadgeVariant::Outline)
                });
                section = section
                    .child(self.sub(s::TOOLS, cx))
                    .child(h_flex().flex_wrap().gap_1p5().children(tools));
            }
            sections.push(
                section.children(
                    info.install_instructions
                        .clone()
                        .map(|text| self.note(text, cx)),
                ),
            );
        }
        if let Some(info) = &item.skill {
            let file = info.files.first();
            let path = file.map_or_else(|| s::SKILL_MD.to_owned(), |it| it.path.clone());
            let contents = file.map(|it| it.contents.clone()).unwrap_or_default();
            let format = format!(
                "{} · {}",
                s::format_value(&info.format),
                s::environments_value(&info.environments.join(", "))
            );
            let mut section = self.section(s::SKILL_DETAILS).child(self.line(format, cx));
            if !info.dependencies.is_empty() {
                let text = s::dependencies_value(&info.dependencies.join(", "));
                section = section.child(self.line(text, cx));
            }
            sections.push(
                section.child(
                    self.boxed(cx)
                        .child(self.note(path, cx))
                        .child(div().text_xs().child(contents)),
                ),
            );
        }
        if let Some(info) = &item.agent_template {
            let tools = if info.recommended_tools.is_empty() {
                s::NONE.to_owned()
            } else {
                info.recommended_tools.join(", ")
            };
            let any = || s::ANY_COMPATIBLE.to_owned();
            let model = info.recommended_model.clone().unwrap_or_else(any);
            let harness = info.recommended_harness.clone().unwrap_or_else(any);
            let mut section = self
                .section(s::AGENT_TEMPLATE_DETAILS)
                .child(self.line(s::role_value(&info.role), cx))
                .child(self.line(s::recommended_tools(&tools), cx))
                .child(self.line(s::recommended_model(&model), cx))
                .child(self.line(s::recommended_harness(&harness), cx))
                .child(self.line(s::execution_behavior(&info.execution_behavior), cx));
            let dependencies = self.dependencies(item, cx);
            if !dependencies.is_empty() {
                section = section
                    .child(self.sub(s::DEPENDENCIES, cx))
                    .children(dependencies);
                if !missing_agent_template_dependencies(item, &self.state.items).is_empty() {
                    let disabled =
                        !self.state.can_operate() || self.state.busy_ids.contains(&item.id);
                    section = section.child(
                        h_flex().child(
                            Button::new("marketplace-missing")
                                .label(s::INSTALL_MISSING_DEPS)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm)
                                .disabled(disabled)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    let action = UiAction::InstallMissingDependencies;
                                    this.act(action, window, cx);
                                })),
                        ),
                    );
                }
            }
            sections.push(
                section.child(self.sub(s::INSTRUCTIONS, cx)).child(
                    self.boxed(cx)
                        .child(div().text_xs().child(info.instructions.clone())),
                ),
            );
        }
        sections
    }

    /// The installed item's state, its tools and what can be done to it.
    fn installation(
        &self,
        item: &MarketplaceItem,
        installation: &Installation,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = Theme::installed(cx).clone();
        let can = self.state.can_operate();
        let busy = self.state.busy_ids.contains(&item.id);
        let version = installation
            .version
            .clone()
            .unwrap_or_else(|| s::UNKNOWN.to_owned());
        let mut facts = h_flex()
            .flex_wrap()
            .gap_x_4()
            .gap_y_1()
            .child(self.note(s::version_value(&version), cx));
        if marketplace_scope_enforced(item.category) {
            let scope = installed_scope_label(installation);
            facts = facts.child(self.note(s::scope_value(&scope), cx));
        }
        facts = facts.child(self.note(
            s::updated_date(&date_time(&installation.updated_at, Clock::new(""))),
            cx,
        ));
        if let Some(account) = &installation.account_label {
            facts = facts.child(self.note(s::account_value(account), cx));
        }
        let tools = installation.tools.iter().map(|tool| {
            let id = item.id.clone();
            let name = tool.name.clone();
            let view = cx.weak_entity();
            self.boxed(cx).child(
                h_flex()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tool.name.clone()),
                            )
                            .children(
                                tool.description
                                    .clone()
                                    .map(|text| self.note(text, cx).truncate()),
                            ),
                    )
                    .child(
                        Switch::new(key("toggle", &tool.name))
                            .checked(tool.enabled)
                            .disabled(!can)
                            .aria_label(tool.name.clone())
                            .on_change(move |enabled, _, cx| {
                                let enabled = *enabled;
                                let _ = view.update(cx, |this, cx| {
                                    let mutation = Mutation::SetToolEnabled {
                                        item_id: id.clone(),
                                        tool: name.clone(),
                                        enabled,
                                    };
                                    this.send_if_allowed(mutation, cx);
                                });
                            }),
                    ),
            )
        });
        let tools: Vec<Div> = tools.collect();
        let id = item.id.clone();
        let test = Button::new("marketplace-test")
            .label(s::TEST)
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(!can || busy)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.send_if_allowed(
                    Mutation::Test {
                        item_id: id.clone(),
                    },
                    cx,
                );
            }));
        let id = item.id.clone();
        let configure = Button::new("marketplace-configure")
            .label(s::CONFIGURE)
            .icon(Icon::new(IconName::Settings2))
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .disabled(!can)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.act(UiAction::OpenInstall(id.clone()), window, cx);
            }));
        let mut actions = h_flex()
            .flex_wrap()
            .gap_2()
            .when(busy, |row| row.child(Spinner::new("marketplace-working")))
            .child(test)
            .child(configure);
        if marketplace_scope_applies(item) {
            actions = actions.child(self.toggle_enabled(item, installation.enabled, true, cx));
        }
        if installation.update_available {
            let id = item.id.clone();
            actions = actions.child(
                Button::new("marketplace-update")
                    .label(s::UPDATE)
                    .size(ButtonSize::Sm)
                    .disabled(!can || busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_if_allowed(
                            Mutation::Update {
                                item_id: id.clone(),
                            },
                            cx,
                        );
                    })),
            );
        }
        let id = item.id.clone();
        actions = actions.child(
            Button::new("marketplace-remove")
                .label(s::UNINSTALL)
                .variant(ButtonVariant::Destructive)
                .size(ButtonSize::Sm)
                .disabled(!can || busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_uninstall(&id, window, cx);
                })),
        );
        v_flex()
            .gap_3()
            .p_4()
            .rounded(theme.sizes.radius_2xl)
            .border_1()
            .border_color(theme.colors.border.opacity(0.7))
            .bg(theme.colors.muted.opacity(0.2))
            .child(
                h_flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_3()
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(s::INSTALLATION),
                            )
                            .child(self.note(
                                s::installed_date(&date_time(
                                    &installation.installed_at,
                                    Clock::new(""),
                                )),
                                cx,
                            )),
                    )
                    .child(
                        Badge::new("marketplace-health", status_label(installation))
                            .variant(status_variant(installation)),
                    ),
            )
            .child(facts)
            .children(
                installation
                    .health_message
                    .clone()
                    .map(|text| self.line(text, cx)),
            )
            .when(!tools.is_empty(), |card| {
                card.child(self.sub(s::DISCOVERED_TOOLS, cx))
                    .children(tools)
            })
            .child(actions)
    }

    fn toggle_enabled(
        &self,
        item: &MarketplaceItem,
        enabled: bool,
        small: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let id = item.id.clone();
        let size = if small {
            ButtonSize::Sm
        } else {
            ButtonSize::Default
        };
        Button::new(if small {
            "marketplace-enable"
        } else {
            "marketplace-enable-footer"
        })
        .label(if enabled { s::DISABLE } else { s::ENABLE })
        .variant(ButtonVariant::Outline)
        .size(size)
        .disabled(!self.state.can_operate() || self.state.busy_ids.contains(&item.id))
        .on_click(cx.listener(move |this, _, _, cx| {
            let mutation = Mutation::SetEnabled {
                item_id: id.clone(),
                enabled: !enabled,
            };
            this.send_if_allowed(mutation, cx);
        }))
    }

    fn detail(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Dialog> {
        let item = self.state.selected_item()?.clone();
        let can = self.state.can_operate();
        let mut meta = item.publisher.clone();
        if let Some(version) = &item.version {
            meta = format!("{meta} · v{version}");
        }
        if let Some(updated) = &item.updated_at {
            meta = format!("{meta} · {}", date(updated, Clock::new("")));
        }
        let header = h_flex()
            .items_start()
            .gap_3()
            .child(self.icon_box(&item, 40., 20., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(item.name.clone()),
                    )
                    .child(self.line(meta, cx)),
            )
            .child(
                Badge::new("marketplace-detail-category", item.category.label())
                    .variant(BadgeVariant::Outline),
            );
        let capabilities = item.capabilities.iter().map(|capability| {
            Badge::new(key("capability", capability), capability.clone())
                .variant(BadgeVariant::Outline)
        });
        let mut platforms = item.compatibility.platforms.join(", ");
        if !item.compatibility.harnesses.is_empty() {
            platforms = format!("{platforms} · {}", item.compatibility.harnesses.join(", "));
        }
        let mut body = v_flex()
            .gap_6()
            .child(
                div()
                    .text_sm()
                    .line_height(px(24.))
                    .child(item.description.clone()),
            )
            .child(
                self.section(s::CAPABILITIES)
                    .child(h_flex().flex_wrap().gap_2().children(capabilities)),
            )
            .child(
                self.section(s::COMPATIBILITY)
                    .child(self.line(platforms, cx))
                    .children(
                        item.compatibility
                            .notes
                            .clone()
                            .map(|notes| self.note(notes, cx)),
                    ),
            );
        if !item.permissions.is_empty() {
            let permissions = item.permissions.iter().map(|permission| {
                let sensitive = permission.sensitive.then(|| {
                    Badge::new(key("sensitive", &permission.label), s::SENSITIVE)
                        .variant(BadgeVariant::Warning)
                        .size(BadgeSize::Sm)
                });
                self.boxed(cx)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::ShieldCheck).size(px(14.)))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(permission.label.clone()),
                            )
                            .children(sensitive),
                    )
                    .child(self.note(permission.description.clone(), cx).mt_1())
            });
            body = body.child(self.section(s::PERMISSIONS).children(permissions));
        }
        body = body.children(self.facts(&item, cx));
        body = match &item.installation {
            Some(installation) => body.child(self.installation(&item, installation, cx)),
            None => {
                let id = item.id.clone();
                body.child(
                    h_flex().child(
                        Button::new("marketplace-detail-install")
                            .label(install_label(item.category))
                            .disabled(!can)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.act(UiAction::OpenInstall(id.clone()), window, cx);
                            })),
                    ),
                )
            }
        };
        let mut links = h_flex().flex_wrap().gap_3().text_xs();
        if let Some(url) = &item.source_url {
            links = links.child(self.link("marketplace-source", s::SOURCE, url, cx));
        }
        if let Some(url) = &item.repository_url {
            links = links.child(self.link("marketplace-repository", s::REPOSITORY, url, cx));
        }
        for tag in &item.tags {
            let chosen = tag.clone();
            links = links.child(
                self.pill(key("detail-tag", tag), tag.clone(), false, cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.act(UiAction::SetTag(Some(chosen.clone())), window, cx);
                        this.act(UiAction::CloseItem, window, cx);
                    })),
            );
        }
        body = body.child(links);
        let mut footer = h_flex().justify_end().flex_wrap().gap_2();
        if let Some(installation) = &item.installation {
            if marketplace_scope_applies(&item) {
                footer = footer.child(self.toggle_enabled(&item, installation.enabled, false, cx));
            }
            let id = item.id.clone();
            footer = footer.child(
                Button::new("marketplace-remove-footer")
                    .label(s::UNINSTALL)
                    .variant(ButtonVariant::Destructive)
                    .disabled(!can || self.state.busy_ids.contains(&item.id))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.ask_uninstall(&id, window, cx);
                    })),
            );
        }
        footer = footer.child(
            Button::new("marketplace-close")
                .label(s::CLOSE)
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.act(UiAction::CloseItem, window, cx);
                })),
        );
        // The install dialog covers this one while it is open.
        if self.state.install_dialog.is_some() {
            return None;
        }
        let height = window.viewport_size().height;
        Some(self.dialog("marketplace-detail", 896., header, body, footer, height, cx))
    }

    fn install_dialog(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Dialog> {
        let dialog = self.state.install_dialog.clone()?;
        let target = self.state.install_target()?.clone();
        let theme = Theme::installed(cx).clone();
        let installed = target.installed();
        let title = if installed {
            s::configure_name(&target.name)
        } else {
            s::install_name(&target.name)
        };
        let header = v_flex()
            .gap_2()
            .child(
                div()
                    .text_base()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(self.line(target.summary.clone(), cx));
        let mut body = v_flex().gap_4();
        if let Some(error) = &dialog.error {
            body = body.child(
                v_flex()
                    .px_3()
                    .py_2()
                    .gap_0p5()
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(theme.colors.destructive.opacity(0.4))
                    .bg(theme.colors.destructive.opacity(0.1))
                    .text_sm()
                    .text_color(theme.colors.destructive)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(s::ACTION_FAILED),
                    )
                    .child(error.clone()),
            );
        }
        let dependencies = self.dependencies(&target, cx);
        if !dependencies.is_empty() {
            body = body.child(
                v_flex()
                    .gap_2()
                    .child(self.sub(s::DEPENDENCIES, cx))
                    .children(dependencies),
            );
        }
        let configured = target
            .installation
            .as_ref()
            .map(|it| it.configured_credential_keys.clone())
            .unwrap_or_default();
        for field in &target.credential_fields {
            let input = self
                .credentials
                .iter()
                .find(|(key, _)| key == &field.key)
                .map(|(_, input)| input.clone());
            let Some(input) = input else {
                continue;
            };
            let saved = configured.contains(&field.key);
            let cleared = dialog.cleared_credential_keys.contains(&field.key);
            let mut label = h_flex().gap_1p5().child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(field.label.clone()),
            );
            if saved {
                label = label.child(
                    Badge::new(key("saved", &field.key), s::SAVED)
                        .variant(BadgeVariant::Secondary)
                        .size(BadgeSize::Sm),
                );
            }
            if cleared {
                label = label.child(
                    Badge::new(key("cleared", &field.key), s::WILL_BE_REMOVED)
                        .variant(BadgeVariant::Error)
                        .size(BadgeSize::Sm),
                );
            }
            let toggle = saved.then(|| {
                let chosen = field.key.clone();
                let (icon, name) = if cleared {
                    (IconName::Check, s::keep_label(&field.label))
                } else {
                    (IconName::X, s::remove_label(&field.label))
                };
                Button::new(key("clear", &field.key))
                    .icon(Icon::new(icon))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::IconSm)
                    .aria_label(name)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let action = UiAction::ToggleClearedCredential(chosen.clone());
                        this.act(action, window, cx);
                    }))
            });
            body = body.child(
                v_flex()
                    .gap_1p5()
                    .child(label)
                    .children(field.description.clone().map(|text| self.note(text, cx)))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div().flex_1().min_w_0().child(
                                    InputField::new(key("field", &field.key), input)
                                        .aria_label(field.label.clone()),
                                ),
                            )
                            .children(toggle),
                    ),
            );
        }
        if marketplace_scope_enforced(target.category) {
            body = body.child(self.scope(dialog.scope, cx));
            let environment = self.state.environment_id();
            if dialog.scope == InstallScope::Project {
                let options =
                    marketplace_project_options(&self.state.projects, environment.as_deref());
                body = body.child(self.choices(
                    s::PROJECTS,
                    s::NO_PROJECTS,
                    options,
                    &dialog.project_ids,
                    UiAction::ToggleProject,
                    cx,
                ));
            } else if dialog.scope == InstallScope::Agent {
                let options =
                    marketplace_agent_options(&self.state.providers, environment.as_deref());
                body = body.child(self.choices(
                    s::AGENTS,
                    s::NO_AGENTS,
                    options,
                    &dialog.agent_ids,
                    UiAction::ToggleAgent,
                    cx,
                ));
            }
        }
        let submit = Button::new("marketplace-submit")
            .label(if installed { s::SAVE } else { s::INSTALL })
            .icon(Icon::new(IconName::Check))
            .disabled(!self.state.can_submit_dialog())
            .on_click(cx.listener(|this, _, window, cx| {
                this.act(UiAction::SubmitInstall, window, cx);
            }));
        let footer = h_flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("marketplace-cancel")
                    .label(s::CANCEL)
                    .variant(ButtonVariant::Outline)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.act(UiAction::CloseInstall, window, cx);
                    })),
            )
            .when(dialog.submitting, |row| {
                row.child(Spinner::new("marketplace-submitting"))
            })
            .child(submit);
        let height = window.viewport_size().height;
        Some(self.dialog(
            "marketplace-install",
            672.,
            header,
            body,
            footer,
            height,
            cx,
        ))
    }

    fn scope(&self, chosen: InstallScope, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        // As the sort list: the value on the trigger, the labels in the list.
        let select = Choice::new("marketplace-scope", chosen.value())
            .options(InstallScope::ALL.map(|scope| (scope.value(), scope.label())))
            .several(chosen.value(), [chosen.value()])
            .aria_label(s::SCOPE)
            .tall()
            .fill()
            .on_pick(move |value, window, cx| {
                let Some(scope) = InstallScope::ALL
                    .into_iter()
                    .find(|scope| scope.value() == value.as_ref())
                else {
                    return;
                };
                let _ = view.update(cx, |this, cx| {
                    this.act(UiAction::SetDialogScope(scope), window, cx);
                });
            });
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(s::SCOPE),
            )
            .child(select)
    }

    fn choices(
        &self,
        title: &'static str,
        none: &'static str,
        options: Vec<(String, String)>,
        chosen: &[String],
        toggle: fn(String) -> UiAction,
        cx: &mut Context<Self>,
    ) -> Div {
        let heading = div().text_sm().font_weight(FontWeight::MEDIUM).child(title);
        if options.is_empty() {
            return v_flex().gap_2().child(heading).child(self.note(none, cx));
        }
        let rows = options.into_iter().map(|(id, label)| {
            let view = cx.weak_entity();
            let checked = chosen.contains(&id);
            Checkbox::new(key("choice", &id))
                .label(label)
                .checked(checked)
                .on_click(move |_, window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.act(toggle(id.clone()), window, cx);
                    });
                })
        });
        let rows: Vec<Checkbox> = rows.collect();
        v_flex()
            .gap_2()
            .child(heading)
            .child(self.boxed(cx).child(v_flex().gap_2().children(rows)))
    }
}

/// `toLocaleString` of an instant: the day and the time on this computer's clock.
fn date_time(instant: &str, clock: Clock) -> String {
    ortres_shared::date_parse::date_parse(instant).map_or_else(
        || instant.to_owned(),
        // Seen from more than a year later, a time is named with its whole date.
        |at| clock.day_aware(at, at + 800 * 86_400_000),
    )
}

/// `toLocaleDateString`
fn date(instant: &str, clock: Clock) -> String {
    let full = date_time(instant, clock);
    full.split_once(' ')
        .map_or(full.as_str(), |(day, _)| day)
        .to_owned()
}

#[cfg(test)]
mod date_tests {
    use core::prelude::v1::test;

    use super::*;

    #[test]
    fn dates_read_as_the_web_app_writes_them() {
        let clock = Clock::utc(true);
        assert_eq!(date("2026-12-20T18:30:00Z", clock), "12/20/2026");
        assert_eq!(
            date_time("2026-12-20T18:30:00Z", clock),
            "12/20/2026 6:30 PM"
        );
        assert_eq!(date("soon", clock), "soon");
    }
}
