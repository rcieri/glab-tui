//! Locking the conversation of an issue or an MR/PR.
//!
//! GitHub restricts a lock to collaborators and records why, one of four
//! reasons or none. GitLab has only the on/off flag `discussion_locked`, so it
//! takes no reason.

/// Why a GitHub conversation is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockReason {
    OffTopic,
    Resolved,
    Spam,
    TooHeated,
}

impl LockReason {
    pub const ALL: [Self; 4] = [Self::OffTopic, Self::Resolved, Self::Spam, Self::TooHeated];

    pub fn label(self) -> &'static str {
        match self {
            Self::OffTopic => "Off-topic",
            Self::Resolved => "Resolved",
            Self::Spam => "Spam",
            Self::TooHeated => "Too heated",
        }
    }

    /// The value `gh issue lock --reason` and `gh pr lock --reason` take.
    pub fn flag_value(self) -> &'static str {
        match self {
            Self::OffTopic => "off_topic",
            Self::Resolved => "resolved",
            Self::Spam => "spam",
            Self::TooHeated => "too_heated",
        }
    }
}

/// What a lock dialog acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThreadKind {
    Issue,
    MergeRequest,
}

/// What a lock dialog's form asks for, read once its Lock or Unlock button
/// is pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadLock {
    pub kind: ThreadKind,
    pub iid: u64,
    pub change: LockChange,
    /// Close the issue or MR/PR once it is locked.
    pub also_close: bool,
}

/// The change a lock dialog asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockChange {
    /// `comment` is posted after the lock: whoever may lock may still
    /// comment, and a failed lock then leaves no comment for a retry to post
    /// twice.
    Lock {
        reason: Option<LockReason>,
        comment: Option<String>,
    },
    Unlock,
}

#[cfg(test)]
mod tests {
    use super::LockReason;

    #[test]
    fn reasons_are_sent_as_the_values_gh_accepts() {
        let flags: Vec<&str> = LockReason::ALL.iter().map(|r| r.flag_value()).collect();
        assert_eq!(flags, ["off_topic", "resolved", "spam", "too_heated"]);
    }
}
