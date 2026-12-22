//! The window's language.

use ortres_i18n::{Catalog, translate};

pub struct I18n {
    catalog: Catalog,
}

impl Default for I18n {
    fn default() -> Self {
        Self {
            catalog: Catalog::empty(),
        }
    }
}

impl I18n {
    /// `message` in the current language, or itself when it has no translation.
    pub fn t(&self, message: &str) -> String {
        self.with(message, &[])
    }

    /// As [`Self::t`], filling `{name}` placeholders.
    pub fn with(&self, message: &str, vars: &[(&str, &str)]) -> String {
        translate(&self.catalog, message, None, vars)
    }
}
