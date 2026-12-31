//! A manager's plan or workflow that waits for the team's owner (`TeamProposalsPanel.tsx`,
//! `proposalDiff.ts`).

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::TeamTasks;
use super::strings as s;
use crate::screens::agents::strings::{WORKFLOW, with};
use crate::screens::agents::workspace::board_edits;
use crate::screens::agents::workspace::document::{list, members, some_text, text};
use crate::theme::Theme;
use crate::ui::{Button, ButtonSize, ButtonVariant};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub name: String,
    pub before: String,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub added: bool,
    pub source: String,
    pub target: String,
    pub kind: String,
}

/// `workflowProposalChanges`: what a workflow proposal changes against the team as it stands.
pub fn changes(doc: &Value, team: &str, proposal: &Value) -> (Vec<Prompt>, Vec<Link>) {
    if text(proposal, "kind") != "workflow" {
        return (Vec::new(), Vec::new());
    }
    let current: HashMap<&str, &Value> = members(doc, team)
        .into_iter()
        .map(|member| (text(member, "id"), member))
        .collect();
    let prompts = list(proposal, "agents")
        .iter()
        .filter_map(|next| {
            let after = next.get("instructions")?.as_str()?;
            let member = current.get(text(next, "id"))?;
            let before = text(member, "instructions");
            (before != after).then(|| Prompt {
                name: text(member, "name").to_owned(),
                before: before.to_owned(),
                after: after.to_owned(),
            })
        })
        .collect();
    let team: HashSet<&str> = list(proposal, "agents")
        .iter()
        .map(|agent| text(agent, "id"))
        .collect();
    let inside =
        |edge: &&Value| team.contains(text(edge, "source")) && team.contains(text(edge, "target"));
    let key = |edge: &Value| {
        ["source", "target", "kind", "condition"].map(|field| text(edge, field).to_owned())
    };
    let present: Vec<&Value> = list(doc, "edges").iter().filter(inside).collect();
    let proposed: Vec<&Value> = list(proposal, "edges").iter().filter(inside).collect();
    let only_in = |edges: &[&Value], others: &[&Value], added: bool| -> Vec<Link> {
        let others: HashSet<_> = others.iter().map(|edge| key(edge)).collect();
        let mut seen = HashSet::new();
        let name = |id: &str| {
            current
                .get(id)
                .map_or_else(|| id.to_owned(), |member| text(member, "name").to_owned())
        };
        edges
            .iter()
            .filter(|edge| !others.contains(&key(edge)) && seen.insert(key(edge)))
            .map(|edge| Link {
                added,
                source: name(text(edge, "source")),
                target: name(text(edge, "target")),
                kind: text(edge, "kind").to_owned(),
            })
            .collect()
    };
    let mut links = only_in(&present, &proposed, false);
    links.extend(only_in(&proposed, &present, true));
    (prompts, links)
}

impl TeamTasks {
    pub(super) fn draw_proposals(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let workspace = self.workspace.read(cx);
        let doc = workspace.doc();
        let can_edit = workspace.can_edit();
        let proposals: Vec<Value> = list(doc, "proposals")
            .iter()
            .filter(|proposal| {
                members(doc, &self.team)
                    .iter()
                    .any(|member| text(member, "id") == text(proposal, "createdBy"))
            })
            .cloned()
            .collect();
        if proposals.is_empty() {
            return None;
        }
        let shown: Vec<_> = proposals
            .iter()
            .map(|proposal| {
                let author = members(doc, &self.team)
                    .into_iter()
                    .find(|member| text(member, "id") == text(proposal, "createdBy"))
                    .map(|member| text(member, "name").to_owned())
                    .unwrap_or_default();
                (author, changes(doc, &self.team, proposal))
            })
            .collect();
        let colors = &theme.colors;
        Some(
            div()
                .id("tasks-proposals")
                .flex_none()
                .max_h(relative(0.5))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .border_b_1()
                .border_color(colors.border)
                .bg(colors.primary.opacity(0.05))
                .p_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(theme.typography.text_3xs)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.muted_foreground)
                        .child(Icon::new(IconName::ClipboardList).size(px(12.)))
                        .child(s::APPROVAL),
                )
                .children(
                    proposals.iter().zip(shown).map(|(proposal, shown)| {
                        draw_proposal(proposal, shown, can_edit, theme, cx)
                    }),
                ),
        )
    }

    fn answer(&mut self, id: &str, approve: bool, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.workspace.update(cx, |workspace, cx| {
            workspace.edit(
                move |doc| {
                    if approve {
                        board_edits::approve(doc, &id);
                    } else {
                        board_edits::reject(doc, &id);
                    }
                },
                cx,
            );
            // At once, so that no later merge shows it as waiting again.
            workspace.save_now(cx);
        });
    }
}

fn draw_proposal(
    proposal: &Value,
    (author, (prompts, links)): (String, (Vec<Prompt>, Vec<Link>)),
    can_edit: bool,
    theme: &Theme,
    cx: &mut Context<TeamTasks>,
) -> Div {
    let colors = &theme.colors;
    let small = theme.typography.text_3xs;
    let id = text(proposal, "id").to_owned();
    let is_workflow = text(proposal, "kind") == "workflow";
    let (icon, kind) = if is_workflow {
        (IconName::Workflow, WORKFLOW)
    } else {
        (IconName::ClipboardList, s::TASK_PLAN)
    };
    let part = |title: &'static str| {
        div()
            .mt_2()
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_lg)
            .bg(colors.muted.opacity(0.5))
            .px_2()
            .py(px(6.))
            .text_size(small)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.muted_foreground)
                    .child(title),
            )
    };
    let answer = |approve: bool, cx: &mut Context<TeamTasks>| {
        let (name, label, icon) = if approve {
            ("approve", s::APPROVE, IconName::Check)
        } else {
            ("reject", s::REJECT, IconName::X)
        };
        let proposal = id.clone();
        Button::new(format!("{name}-{id}"))
            .label(label)
            .icon(icon)
            .size(ButtonSize::Xs)
            .variant(if approve {
                ButtonVariant::Default
            } else {
                ButtonVariant::Outline
            })
            .disabled(!can_edit)
            .on_click(cx.listener(move |this, _, _, cx| this.answer(&proposal, approve, cx)))
    };
    div()
        .flex()
        .flex_wrap()
        .items_start()
        .gap_2()
        .rounded(theme.sizes.radius_xl)
        .border_1()
        .border_color(colors.primary.opacity(0.3))
        .bg(colors.card)
        .px_3()
        .py_2()
        .child(
            Icon::new(icon)
                .size_4()
                .mt(px(2.))
                .text_color(colors.primary),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(160.))
                .child(
                    div()
                        .flex()
                        .gap(px(6.))
                        .text_xs()
                        .child(div().font_weight(FontWeight::MEDIUM).child(kind))
                        .child(div().text_color(colors.muted_foreground).child(with(
                            s::FROM,
                            "name",
                            &author,
                        ))),
                )
                .children(some_text(proposal, "summary").map(|summary| {
                    div()
                        .text_size(small)
                        .text_color(colors.muted_foreground)
                        .child(summary.to_owned())
                }))
                .when(!prompts.is_empty(), |this| {
                    this.child(part(s::PROMPT_CHANGES).gap(px(6.)).children(
                        prompts.into_iter().map(|prompt| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().font_weight(FontWeight::MEDIUM).child(prompt.name))
                                .when(!prompt.before.trim().is_empty(), |this| {
                                    this.child(
                                        div()
                                            .line_through()
                                            .text_color(colors.muted_foreground)
                                            .child(prompt.before),
                                    )
                                })
                                .child(prompt.after)
                        }),
                    ))
                })
                .when(!links.is_empty(), |this| {
                    this.child(
                        part(s::LINK_CHANGES)
                            .gap_1()
                            .children(links.into_iter().map(|link| {
                                let quiet = || {
                                    div()
                                        .font_family(theme.typography.code_font_family.clone())
                                        .text_color(colors.muted_foreground)
                                };
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_1()
                                    .child(quiet().child(if link.added { "+" } else { "−" }))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(link.source))
                                    .child(div().text_color(colors.muted_foreground).child("→"))
                                    .child(div().font_weight(FontWeight::MEDIUM).child(link.target))
                                    .child(quiet().child(link.kind))
                            })),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(answer(true, cx))
                .child(answer(false, cx)),
        )
}
