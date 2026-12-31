use std::rc::Rc;

/// Where a popup opens relative to its anchor.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum PopupSide {
    #[default]
    Bottom,
    Top,
    Left,
    Right,
    InlineEnd,
}

/// How a popup lines up with its anchor along the cross axis.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum PopupAlign {
    #[default]
    Center,
    Start,
    End,
}

/// The web positioner's props for menus, submenus and combobox popups.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct PopupPlacement {
    pub side: PopupSide,
    pub align: PopupAlign,
    pub side_offset: f32,
    pub align_offset: f32,
}

impl Default for PopupPlacement {
    fn default() -> Self {
        Self {
            side: PopupSide::Bottom,
            align: PopupAlign::Center,
            side_offset: 4.0,
            align_offset: 0.0,
        }
    }
}

impl PopupPlacement {
    pub fn side(mut self, side: PopupSide) -> Self {
        self.side = side;
        self
    }

    pub fn align(mut self, align: PopupAlign) -> Self {
        self.align = align;
        self
    }

    pub fn side_offset(mut self, offset: f32) -> Self {
        self.side_offset = offset;
        self
    }

    pub fn align_offset(mut self, offset: f32) -> Self {
        self.align_offset = offset;
        self
    }

    pub fn submenu_default() -> Self {
        Self {
            side: PopupSide::InlineEnd,
            align: PopupAlign::Start,
            side_offset: 0.0,
            align_offset: -5.0,
        }
    }
}

/// Keeps the last open placement while a popup closes, matching `closing-positioner.tsx`:
/// a closing popup does not jump back to an unpositioned box before its exit finishes.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct ClosingPositioner {
    open_placement: Option<PopupPlacement>,
}

impl ClosingPositioner {
    pub fn new() -> Self {
        Self::default()
    }

    /// The placement to draw this frame. Open popups update the retained placement; closed ones
    /// reuse the placement they last opened with.
    pub fn placement_for(&mut self, open: bool, placement: PopupPlacement) -> PopupPlacement {
        if open {
            self.open_placement = Some(placement);
            placement
        } else {
            self.open_placement.unwrap_or(placement)
        }
    }

    pub fn retained(&self) -> Option<PopupPlacement> {
        self.open_placement
    }

    pub fn reset(&mut self) {
        self.open_placement = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_last_open_placement_while_closing() {
        let mut positioner = ClosingPositioner::new();
        let placement = PopupPlacement::default()
            .side(PopupSide::Top)
            .align(PopupAlign::End)
            .side_offset(8.0)
            .align_offset(-2.0);
        assert_eq!(positioner.retained(), None);
        assert_eq!(positioner.placement_for(false, placement), placement);
        assert_eq!(positioner.placement_for(true, placement), placement);
        assert_eq!(positioner.retained(), Some(placement));
        let other = PopupPlacement::default();
        assert_eq!(positioner.placement_for(false, other), placement);
        positioner.reset();
        assert_eq!(positioner.placement_for(false, other), other);
    }

    #[test]
    fn submenu_placement_matches_web_defaults() {
        let submenu = PopupPlacement::submenu_default();
        assert_eq!(submenu.side, PopupSide::InlineEnd);
        assert_eq!(submenu.align, PopupAlign::Start);
        assert_eq!(submenu.side_offset, 0.0);
        assert_eq!(submenu.align_offset, -5.0);
    }
}
