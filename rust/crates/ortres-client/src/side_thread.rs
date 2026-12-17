//! Side thread kind, composer and open target, ported from
//! `packages/client-runtime/src/sideThread.ts`.

/// TS `SideThreadKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideThreadKind {
    SideChat,
    Subagent,
    ProviderSubagent,
    Linked,
}

/// `lineage.relationshipToParent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationshipToParent {
    Fork,
    Subagent,
}

/// The fields of `OrchestrationV2AppThread` that `side_thread_kind_of` reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideThreadLineage {
    pub parent_thread_id: Option<String>,
    pub relationship_to_parent: Option<RelationshipToParent>,
    pub side_chat: Option<bool>,
}

/// `None` = the thread is not loaded. `creation_source` is the raw `creationSource` string
/// (`"web"`, `"mobile"`, `"mcp"`, `"provider"`, …) or `None` when the row does not carry it.
/// Never returns `Some(SideThreadKind::Linked)`.
pub fn side_thread_kind_of(
    thread: Option<(&SideThreadLineage, Option<&str>)>,
) -> Option<SideThreadKind> {
    let (lineage, creation_source) = thread?;
    if lineage.side_chat == Some(true) && lineage.parent_thread_id.is_some() {
        return Some(SideThreadKind::SideChat);
    }
    if lineage.relationship_to_parent != Some(RelationshipToParent::Subagent) {
        return None;
    }
    Some(if creation_source == Some("provider") {
        SideThreadKind::ProviderSubagent
    } else {
        SideThreadKind::Subagent
    })
}

/// TS `SideThreadComposer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideThreadComposer {
    Composer,
    ReadOnly,
    ReadOnlyConnect,
}

pub fn side_thread_composer(kind: SideThreadKind) -> SideThreadComposer {
    match kind {
        SideThreadKind::Linked => SideThreadComposer::ReadOnlyConnect,
        SideThreadKind::ProviderSubagent => SideThreadComposer::ReadOnly,
        SideThreadKind::SideChat | SideThreadKind::Subagent => SideThreadComposer::Composer,
    }
}

/// TS `SideThreadOpenTarget`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideThreadOpenTarget {
    Panel,
    Main,
}

/// TS `SideThreadOpenIntent = "primary" | "alternate" | SideThreadOpenTarget`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideThreadOpenIntent {
    Primary,
    Alternate,
    Target(SideThreadOpenTarget),
}

pub fn resolve_side_thread_open_target(
    preference: SideThreadOpenTarget,
    intent: SideThreadOpenIntent,
    panel_available: bool,
) -> SideThreadOpenTarget {
    if !panel_available {
        return SideThreadOpenTarget::Main;
    }
    match intent {
        SideThreadOpenIntent::Primary => preference,
        SideThreadOpenIntent::Alternate => match preference {
            SideThreadOpenTarget::Panel => SideThreadOpenTarget::Main,
            SideThreadOpenTarget::Main => SideThreadOpenTarget::Panel,
        },
        SideThreadOpenIntent::Target(target) => target,
    }
}

/// Returns only `Primary` or `Alternate`. `button` is `None` for key events.
pub fn side_thread_open_intent_of(
    meta_key: bool,
    ctrl_key: bool,
    button: Option<i32>,
    mac: bool,
) -> SideThreadOpenIntent {
    if button == Some(1) {
        return SideThreadOpenIntent::Alternate;
    }
    if if mac { meta_key } else { ctrl_key } {
        SideThreadOpenIntent::Alternate
    } else {
        SideThreadOpenIntent::Primary
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileSideThreadPresentation {
    Inspector,
    FullScreen,
}

pub fn resolve_mobile_side_thread_presentation(
    inspector_available: bool,
) -> MobileSideThreadPresentation {
    if inspector_available {
        MobileSideThreadPresentation::Inspector
    } else {
        MobileSideThreadPresentation::FullScreen
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::{
        MobileSideThreadPresentation, RelationshipToParent, SideThreadComposer, SideThreadKind,
        SideThreadLineage, SideThreadOpenIntent, SideThreadOpenTarget,
        resolve_mobile_side_thread_presentation, resolve_side_thread_open_target,
        side_thread_composer, side_thread_kind_of, side_thread_open_intent_of,
    };

    fn lineage() -> SideThreadLineage {
        SideThreadLineage {
            parent_thread_id: Some("parent".to_string()),
            relationship_to_parent: None,
            side_chat: None,
        }
    }

    fn kind(lineage: &SideThreadLineage, creation_source: Option<&str>) -> Option<SideThreadKind> {
        side_thread_kind_of(Some((lineage, creation_source)))
    }

    #[test]
    fn side_thread_kind_of_cases() {
        let side_chat = SideThreadLineage {
            relationship_to_parent: Some(RelationshipToParent::Fork),
            side_chat: Some(true),
            ..lineage()
        };
        assert_eq!(kind(&side_chat, None), Some(SideThreadKind::SideChat));

        let subagent = SideThreadLineage {
            relationship_to_parent: Some(RelationshipToParent::Subagent),
            ..lineage()
        };
        assert_eq!(kind(&subagent, None), Some(SideThreadKind::Subagent));
        assert_eq!(
            kind(&subagent, Some("provider")),
            Some(SideThreadKind::ProviderSubagent)
        );

        let fork = SideThreadLineage {
            relationship_to_parent: Some(RelationshipToParent::Fork),
            ..lineage()
        };
        assert_eq!(kind(&fork, None), None);

        let no_parent = SideThreadLineage {
            parent_thread_id: None,
            ..lineage()
        };
        assert_eq!(kind(&no_parent, None), None);
        let orphan_side_chat = SideThreadLineage {
            parent_thread_id: None,
            side_chat: Some(true),
            ..lineage()
        };
        assert_eq!(kind(&orphan_side_chat, None), None);

        assert_eq!(side_thread_kind_of(None), None);
    }

    #[test]
    fn side_thread_composer_cases() {
        assert_eq!(
            side_thread_composer(SideThreadKind::SideChat),
            SideThreadComposer::Composer
        );
        assert_eq!(
            side_thread_composer(SideThreadKind::Subagent),
            SideThreadComposer::Composer
        );
        assert_eq!(
            side_thread_composer(SideThreadKind::ProviderSubagent),
            SideThreadComposer::ReadOnly
        );
        assert_eq!(
            side_thread_composer(SideThreadKind::Linked),
            SideThreadComposer::ReadOnlyConnect
        );
    }

    #[test]
    fn resolve_side_thread_open_target_cases() {
        use SideThreadOpenIntent::{Alternate, Primary, Target};
        use SideThreadOpenTarget::{Main, Panel};

        let cases = [
            (Panel, Primary, true, Panel),
            (Panel, Alternate, true, Main),
            (Main, Primary, true, Main),
            (Main, Alternate, true, Panel),
            (Panel, Target(Main), true, Main),
            (Main, Target(Panel), true, Panel),
            (Panel, Primary, false, Main),
            (Main, Alternate, false, Main),
            (Main, Target(Panel), false, Main),
        ];
        for (preference, intent, panel_available, expected) in cases {
            assert_eq!(
                resolve_side_thread_open_target(preference, intent, panel_available),
                expected,
                "preference {preference:?}, intent {intent:?}, panel {panel_available}"
            );
        }
    }

    #[test]
    fn side_thread_open_intent_of_cases() {
        use SideThreadOpenIntent::{Alternate, Primary};

        let cases = [
            (false, false, Some(0), true, Primary),
            (true, false, Some(0), true, Alternate),
            (false, true, Some(0), false, Alternate),
            (false, false, Some(1), false, Alternate),
            (true, false, None, true, Alternate),
            (false, true, Some(0), true, Primary),
            (true, false, Some(0), false, Primary),
        ];
        for (meta_key, ctrl_key, button, mac, expected) in cases {
            assert_eq!(
                side_thread_open_intent_of(meta_key, ctrl_key, button, mac),
                expected,
                "meta {meta_key}, ctrl {ctrl_key}, button {button:?}, mac {mac}"
            );
        }
    }

    #[test]
    fn resolve_mobile_side_thread_presentation_cases() {
        assert_eq!(
            resolve_mobile_side_thread_presentation(true),
            MobileSideThreadPresentation::Inspector
        );
        assert_eq!(
            resolve_mobile_side_thread_presentation(false),
            MobileSideThreadPresentation::FullScreen
        );
    }
}
