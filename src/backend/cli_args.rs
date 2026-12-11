//! Field values both backends pass to their CLI in the same form: the
//! comma-separated lists the edit menu and creation forms produce, and the
//! single values `gh` reads as one CSV record each.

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

/// One value of a `gh` list flag such as `--remove-label`. `gh` reads each
/// value as a CSV record, so an unquoted `,` would split it in two and an
/// unquoted `"` would be refused.
pub(super) fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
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

    mod csv_field {
        use crate::backend::cli_args::csv_field;

        #[test]
        fn a_plain_value_is_passed_unchanged() {
            assert_eq!(csv_field("type::task"), "type::task");
            assert_eq!(csv_field("help wanted"), "help wanted");
        }

        #[test]
        fn a_value_holding_a_comma_or_a_quote_is_quoted() {
            assert_eq!(csv_field("type::Bug,triage"), "\"type::Bug,triage\"");
            assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        }
    }
}
