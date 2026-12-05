//! Field values both backends pass to their CLI in the same form: the
//! comma-separated lists the edit menu and creation forms produce.

/// `"@a, b"` → `"a,b"`: drops each name's leading `@` and the spaces
/// around the commas.
pub(super) fn strip_ats(s: &str) -> String {
    if s.is_empty() {
        return s.to_string();
    }
    s.split(',')
        .map(|a| a.trim().trim_start_matches('@').to_string())
        .collect::<Vec<_>>()
        .join(",")
}

/// `"bug, feature"` → `"bug,feature"`.
pub(super) fn normalize_labels(s: &str) -> String {
    s.replace(", ", ",")
}

#[cfg(test)]
mod tests {
    mod strip_ats {
        use crate::backend::cli_args::strip_ats;

        #[test]
        fn each_leading_at_is_dropped() {
            assert_eq!(strip_ats("@user1"), "user1");
            assert_eq!(strip_ats("@user1,@user2"), "user1,user2");
            assert_eq!(strip_ats("user1"), "user1");
        }

        #[test]
        fn spaces_around_commas_are_dropped() {
            assert_eq!(strip_ats("@user1, @user2"), "user1,user2");
            assert_eq!(strip_ats("user1 , user2"), "user1,user2");
            assert_eq!(strip_ats("user1, @user2, @user3"), "user1,user2,user3");
        }

        #[test]
        fn an_empty_list_stays_empty() {
            assert_eq!(strip_ats(""), "");
        }
    }

    mod normalize_labels {
        use crate::backend::cli_args::normalize_labels;

        #[test]
        fn the_space_after_each_comma_is_dropped() {
            assert_eq!(normalize_labels(""), "");
            assert_eq!(normalize_labels("bug, feature"), "bug,feature");
            assert_eq!(normalize_labels("bug,feature"), "bug,feature");
            assert_eq!(normalize_labels("bug"), "bug");
        }
    }
}
