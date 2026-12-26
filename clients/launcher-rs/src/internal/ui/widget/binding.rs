//! Key bindings and the hints shown for them.

use crate::internal::ui::tea::Key;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Binding {
    keys: Vec<&'static str>,
    pub help_key: String,
    pub help_text: String,
    disabled: bool,
}

impl Binding {
    pub fn new(keys: &[&'static str], help_key: &str, help_text: &str) -> Self {
        Binding {
            keys: keys.to_vec(),
            help_key: help_key.to_string(),
            help_text: help_text.to_string(),
            disabled: false,
        }
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.disabled = !enabled;
    }

    pub fn enabled(&self) -> bool {
        !self.disabled && !self.keys.is_empty()
    }

    pub fn matches(&self, key: &Key) -> bool {
        self.enabled() && self.keys.contains(&key.name())
    }
}
