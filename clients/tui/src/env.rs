//! `process.env`: a snapshot the client reads, updates and passes to children.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use indexmap::IndexMap;

/// Shared, mutable environment. Values are never printed by this crate.
#[derive(Clone, Default)]
pub struct Env(Rc<RefCell<IndexMap<String, String>>>);

impl Env {
    /// The real process environment. Undecodable bytes become U+FFFD, as in Node.
    pub fn from_process() -> Self {
        Self::from_pairs(std::env::vars_os().map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        }))
    }

    pub fn from_pairs<K: Into<String>, V: Into<String>>(
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        let map = pairs
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        Self(Rc::new(RefCell::new(map)))
    }

    /// `process.env[name]`; present-but-empty is `Some("")`.
    pub fn get(&self, name: &str) -> Option<String> {
        self.0.borrow().get(name).cloned()
    }

    /// `process.env[name] || undefined`.
    pub fn non_empty(&self, name: &str) -> Option<String> {
        self.get(name).filter(|value| !value.is_empty())
    }

    /// `process.env[name] ?? ""`.
    pub fn text(&self, name: &str) -> String {
        self.get(name).unwrap_or_default()
    }

    pub fn set(&self, name: &str, value: impl Into<String>) {
        self.0.borrow_mut().insert(name.into(), value.into());
    }

    pub fn remove(&self, name: &str) {
        self.0.borrow_mut().shift_remove(name);
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        self.0
            .borrow()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// `os.homedir()`.
    pub fn home(&self) -> PathBuf {
        let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        self.non_empty(name)
            .map(PathBuf::from)
            .or_else(std::env::home_dir)
            .unwrap_or_default()
    }

    /// The LangGraph base URL.
    pub fn api_url(&self) -> String {
        self.non_empty("DECEPTICON_API_URL")
            .unwrap_or_else(|| "http://localhost:2024".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_the_local_server() {
        let url = |value: &str| Env::from_pairs([("DECEPTICON_API_URL", value)]).api_url();
        assert_eq!(url(""), "http://localhost:2024");
        assert_eq!(url("http://a"), "http://a");
        assert_eq!(Env::default().api_url(), "http://localhost:2024");
    }
}
