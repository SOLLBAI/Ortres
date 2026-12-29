//! A request to run or change something, from `TimelinePendingApprovalRow.tsx` and
//! `ComposerPendingApprovalActions.tsx` in the web app.

use eframe::egui::{Frame, Id, Label, Margin, RichText, ScrollArea, Stroke, Ui};
use ortres_client::thread_requests::{
    ApprovalOption, FULL_ACCESS_OVERRIDE_QUESTION, PendingApproval,
    full_access_override_explanation,
};

use super::small_button;
use crate::i18n::{I18n, msg};
use crate::views::{ViewContext, color};

const DETAIL_HEIGHT: f32 = 160.0;

/// `APPROVAL_PRESENTATION`
fn title(kind: &str) -> &'static str {
    match kind {
        "command" => msg("Command approval"),
        "file-change" => msg("File change approval"),
        "file-read" => msg("File read approval"),
        "mcp-elicitation" => msg("App access approval"),
        _ => msg("App permission approval"),
    }
}

/// `DEFAULT_APPROVAL_OPTIONS`; a provider's own choices come in its own words.
fn options(approval: &PendingApproval, i18n: &I18n) -> Vec<ApprovalOption> {
    if let Some(options) = &approval.options {
        return options.clone();
    }
    [
        (
            "cancel",
            i18n.in_context("verb, response to an approval request", "Cancel"),
        ),
        (
            "decline",
            i18n.in_context("verb, response to an approval request", "Decline"),
        ),
        ("acceptForSession", i18n.t("Always allow this session")),
        (
            "accept",
            i18n.in_context("verb, response to an approval request", "Approve"),
        ),
    ]
    .map(|(decision, label)| ApprovalOption {
        decision: decision.to_owned(),
        label,
        warning: None,
    })
    .into()
}

fn is_primary(option: &ApprovalOption) -> bool {
    matches!(&*option.decision, "decline" | "accept")
}

fn option_button(ui: &mut Ui, id: Id, enabled: bool, option: &ApprovalOption) -> bool {
    let Some(warning) = &option.warning else {
        return small_button(ui, id, enabled, &option.label).clicked();
    };
    small_button(ui, id, enabled, &format!("⚠ {}", option.label))
        .on_hover_text(warning)
        .clicked()
}

/// Draws one request and returns the decision the user clicked. `deciding` while one is on its
/// way to the server. `from` is the title of the child thread that asks.
pub fn show(
    ui: &mut Ui,
    cx: &ViewContext<'_>,
    approval: &PendingApproval,
    deciding: bool,
    from: Option<&str>,
) -> Option<String> {
    let muted = |text: String| RichText::new(text).small().color(color(cx.tokens.muted));
    let id = |part: &str| Id::unique(("approval", part.to_owned(), &approval.request_id));
    let mut decision = None;
    let title = match from {
        Some(from) => cx.i18n.with("Approval from {title}", &[("title", from)]),
        None => cx.i18n.t(title(&approval.kind)),
    };
    let card = Frame::new()
        .stroke(Stroke::new(1.0, color(cx.tokens.border)))
        .corner_radius(10)
        .inner_margin(Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let heading = match from {
                Some(from) => {
                    let said = "Approval needed from {title}";
                    let said = cx.i18n.with(said, &[("title", from)]);
                    RichText::new(said).small().strong()
                }
                None => muted(title.clone()),
            };
            ui.add(Label::new(heading).selectable(false).wrap());
            let detail = approval.detail.as_ref();
            let detail = detail.or(from.map(|_| &approval.kind));
            if let Some(detail) = detail {
                ScrollArea::vertical()
                    .id_salt(id("detail"))
                    .max_height(DETAIL_HEIGHT)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let detail = RichText::new(detail).monospace();
                        ui.add(Label::new(detail.color(color(cx.tokens.foreground))).wrap());
                    });
            }
            for said in [&approval.app_name, &approval.reason].into_iter().flatten() {
                ui.add(Label::new(muted(said.clone())).wrap());
            }
            ui.horizontal_wrapped(|ui| {
                if approval.live {
                    ui.label(muted(cx.i18n.t("Waiting for approval")));
                    let options = options(approval, cx.i18n);
                    for option in options.iter().filter(|option| is_primary(option)) {
                        if option_button(ui, id(&option.decision), !deciding, option) {
                            decision = Some(option.decision.clone());
                        }
                    }
                    if options.iter().any(|option| !is_primary(option)) {
                        let more = cx
                            .i18n
                            .in_context("button that opens more approval options", "More");
                        ui.add_enabled_ui(!deciding, |ui| {
                            let menu = ui.menu_button(RichText::new(more).small(), |ui| {
                                for option in options.iter().filter(|option| !is_primary(option)) {
                                    if option_button(ui, id(&option.decision), true, option) {
                                        decision = Some(option.decision.clone());
                                        ui.close();
                                    }
                                }
                            });
                            let opener = menu.response;
                            ui.interact(opener.rect, id("more"), eframe::egui::Sense::hover());
                            opener.on_hover_text(cx.i18n.t("More approval options"));
                        });
                    }
                } else {
                    let gone = if from.is_some() {
                        msg("Provider process is gone. Interrupt or restart the child thread to respond.")
                    } else {
                        msg("Provider process is gone. Interrupt or restart the run to respond.")
                    };
                    ui.label(muted(cx.i18n.t(gone)));
                }
                if let Some(reason) = &approval.full_access_override {
                    ui.label(muted(cx.i18n.t(FULL_ACCESS_OVERRIDE_QUESTION)))
                        .on_hover_text(cx.i18n.t(full_access_override_explanation(reason)));
                }
            });
        });
    card.response.widget_info(|| {
        eframe::egui::WidgetInfo::labeled(eframe::egui::Role::GenericContainer, true, title.clone())
    });
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_the_web_apps_choices_unless_the_provider_names_its_own() {
        let mut approval = PendingApproval::default();
        let labels = |approval: &PendingApproval| {
            let options = options(approval, &I18n::default()).into_iter();
            options
                .map(|option| (option.decision, option.label))
                .collect::<Vec<_>>()
        };
        let expected = [
            ("cancel", "Cancel"),
            ("decline", "Decline"),
            ("acceptForSession", "Always allow this session"),
            ("accept", "Approve"),
        ];
        assert_eq!(
            labels(&approval),
            expected.map(|(decision, label)| (decision.to_owned(), label.to_owned()))
        );
        approval.options = Some(vec![ApprovalOption {
            decision: "accept".to_owned(),
            label: "Allow once".to_owned(),
            warning: None,
        }]);
        assert_eq!(
            labels(&approval),
            [("accept".to_owned(), "Allow once".to_owned())]
        );
    }
}
