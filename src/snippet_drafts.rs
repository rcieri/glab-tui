//! Edited snippet files the host has not confirmed (`App::snippet_drafts`).
//!
//! `handlers::snippets::push_edit` keeps the text before it sends it, and
//! only a successful push drops it, so a failed one never costs the edit:
//! the next edit of that file opens the draft instead of the host's text.
//! Drafts last for the session and outlive a scope switch, since a push can
//! fail after one.

use crate::domain::snippets::Snippet;
use std::collections::HashMap;

/// A file of a snippet, named by the snippet's page: its id alone repeats
/// across hosts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SnippetFileKey {
    web_url: String,
    file: String,
}

impl SnippetFileKey {
    pub fn new(snippet: &Snippet, file: &str) -> Self {
        Self {
            web_url: snippet.web_url.clone(),
            file: file.to_string(),
        }
    }

    pub fn file(&self) -> &str {
        &self.file
    }
}

#[derive(Debug, Default)]
pub struct SnippetDrafts(HashMap<SnippetFileKey, String>);

impl SnippetDrafts {
    pub fn keep(&mut self, key: SnippetFileKey, text: String) {
        self.0.insert(key, text);
    }

    pub fn find(&self, key: &SnippetFileKey) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn discard(&mut self, key: &SnippetFileKey) {
        self.0.remove(key);
    }

    /// Drops the draft of `key` once the host took `pushed`. A draft saved
    /// while that push ran holds another text and stays.
    pub fn confirm(&mut self, key: &SnippetFileKey, pushed: &str) {
        if self.find(key) == Some(pushed) {
            self.discard(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_push_keeps_the_draft_saved_while_it_ran() {
        let key = SnippetFileKey {
            web_url: "https://gitlab.example.com/-/snippets/2231".to_string(),
            file: "merge_args.rs".to_string(),
        };
        let mut drafts = SnippetDrafts::default();
        drafts.keep(key.clone(), "first".to_string());
        drafts.keep(key.clone(), "second".to_string());

        drafts.confirm(&key, "first");
        assert_eq!(drafts.find(&key), Some("second"));

        drafts.confirm(&key, "second");
        assert_eq!(drafts.find(&key), None);
    }
}
