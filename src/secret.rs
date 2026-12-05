//! Text that must not outlive its use: a variable or secret value.
//!
//! [`SecretText`] is what a value travels in between the overlay that typed
//! it and the CLI that reads it from stdin. It never prints (its `Debug` is
//! redacted) and overwrites its memory when dropped. [`wipe`] does the same
//! for a text a form owns. Both are best effort: a `String` that grew past
//! its capacity left a copy in freed memory, which is why a secret input
//! reserves `SECRET_CAPACITY_BYTES` up front.

/// What a secret input reserves, so typing into it does not move the text
/// to a larger allocation and leave the old one unwiped.
pub const SECRET_CAPACITY_BYTES: usize = 64 * 1024;

/// Empties `text` and overwrites everything its allocation held.
pub fn wipe(text: &mut String) {
    let mut bytes = std::mem::take(text).into_bytes();
    let capacity = bytes.capacity();
    bytes.clear();
    bytes.resize(capacity, 0);
    std::hint::black_box(&bytes);
}

/// A value read from the user or the forge.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretText(String);

impl SecretText {
    pub fn new(text: String) -> Self {
        Self(text)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `text` with every copy of this value replaced, for output that must
    /// not echo it back.
    pub fn redact_in(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.0, "***")
        }
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretText(***)")
    }
}

impl Drop for SecretText {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_value() {
        let secret = SecretText::new("hunter2-token".to_string());
        assert_eq!(format!("{secret:?}"), "SecretText(***)");
    }

    #[test]
    fn redact_in_replaces_every_copy_of_the_value() {
        let secret = SecretText::new("s3cr3t-value".to_string());
        assert_eq!(
            secret.redact_in("rejected s3cr3t-value: s3cr3t-value is invalid"),
            "rejected ***: *** is invalid"
        );
    }

    #[test]
    fn redact_in_leaves_text_alone_for_an_empty_value() {
        assert_eq!(SecretText::default().redact_in("plain"), "plain");
    }

    #[test]
    fn wipe_empties_the_text_and_keeps_it_usable() {
        let mut text = String::with_capacity(32);
        text.push_str("token");
        wipe(&mut text);
        assert_eq!(text, "");
        text.push('x');
        assert_eq!(text, "x");
    }
}
