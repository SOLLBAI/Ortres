use gpui_kit::AppContext as _;
use gpui_kit::component::searchable_list::{SearchableListDelegate, SearchableListItem};
use gpui_kit::component::select::{Select as KitSelect, SelectState as KitSelectState};
use gpui_kit::component::{Disableable as _, IconName, IndexPath, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// One option in a select.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SelectOption {
    value: SharedString,
    label: SharedString,
    disabled: bool,
}

impl SelectOption {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
            disabled: false,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn label(&self) -> &SharedString {
        &self.label
    }

    pub fn value(&self) -> &SharedString {
        &self.value
    }
}

impl SearchableListItem for SelectOption {
    type Value = SharedString;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }

    fn disabled(&self) -> bool {
        self.disabled
    }
}

/// The delegate gpui-component's select reads.
#[derive(Clone, Default)]
pub struct SelectList {
    items: Vec<SelectOption>,
}

impl SelectList {
    pub fn new(items: Vec<SelectOption>) -> Self {
        Self { items }
    }

    pub fn items(&self) -> &[SelectOption] {
        &self.items
    }
}

impl SearchableListDelegate for SelectList {
    type Item = SelectOption;

    fn items_count(&self, section: usize) -> usize {
        if section == 0 { self.items.len() } else { 0 }
    }

    fn item(&self, ix: IndexPath) -> Option<&Self::Item> {
        if ix.section == 0 {
            self.items.get(ix.row)
        } else {
            None
        }
    }

    fn position<V>(&self, value: &V) -> Option<IndexPath>
    where
        Self::Item: SearchableListItem<Value = V>,
        V: PartialEq,
    {
        self.items
            .iter()
            .position(|item| item.value() == value)
            .map(IndexPath::new)
    }
}

pub type SelectState = KitSelectState<SelectList>;

/// Create select state with options and an optional initially selected index.
pub fn select_state(
    items: Vec<SelectOption>,
    selected: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SelectState> {
    cx.new(|cx| {
        KitSelectState::new(
            SelectList::new(items),
            selected.map(IndexPath::new),
            window,
            cx,
        )
    })
}

/// A select control matching the web app's `Select`.
pub struct Select {
    id: SharedString,
    state: Entity<SelectState>,
    placeholder: Option<SharedString>,
    size: SelectSize,
    icon: Option<IconName>,
    disabled: bool,
    searchable: bool,
    aria_label: Option<SharedString>,
}

/// Select trigger size.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SelectSize {
    Xs,
    Sm,
    #[default]
    Default,
    Lg,
    Compact,
}

impl Select {
    pub fn new(id: impl Into<SharedString>, state: Entity<SelectState>) -> Self {
        Self {
            id: id.into(),
            state,
            placeholder: None,
            size: SelectSize::Default,
            icon: None,
            disabled: false,
            searchable: false,
            aria_label: None,
        }
    }

    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = Some(placeholder.into());
        self
    }

    pub fn size(mut self, size: SelectSize) -> Self {
        self.size = size;
        self
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn searchable(mut self, searchable: bool) -> Self {
        self.searchable = searchable;
        self
    }

    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    fn kit_size(&self) -> Size {
        match self.size {
            SelectSize::Xs => Size::XSmall,
            SelectSize::Sm => Size::Small,
            SelectSize::Lg => Size::Large,
            SelectSize::Compact | SelectSize::Default => Size::Medium,
        }
    }
}

impl RenderOnce for Select {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let mut select = KitSelect::new(&self.state)
            .id(ElementId::Name(self.id))
            .with_size(self.kit_size())
            .disabled(self.disabled)
            .searchable(self.searchable);
        if let Some(placeholder) = self.placeholder {
            select = select.placeholder(placeholder);
        }
        if let Some(icon) = self.icon {
            select = select.icon(icon);
        }
        if let Some(label) = self.aria_label {
            select = select.accessibility_label(label);
        }
        select.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_finds_items_by_value() {
        let list = SelectList::new(vec![
            SelectOption::new("a", "Alpha"),
            SelectOption::new("b", "Beta"),
        ]);
        assert_eq!(list.items_count(0), 2);
        assert_eq!(list.items_count(1), 0);
        assert_eq!(
            list.item(IndexPath::new(1))
                .map(|item| item.label().clone()),
            Some(SharedString::from("Beta"))
        );
        assert_eq!(list.position(&"b".into()), Some(IndexPath::new(1)));
        assert_eq!(list.position(&"missing".into()), None);
    }
}
