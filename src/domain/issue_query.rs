//! The Issues search text: free words for the fuzzy match, plus the
//! `type:`, `sev:` (or `severity:`) and `epic:` qualifiers, which narrow the
//! list before it. A qualifier value is matched by prefix (`type:inc` finds
//! incidents, `sev:1` and `sev:s1` and `sev:crit` find S1) and `none` finds the
//! issues without one. An epic value is a part of the epic's number or title.
//! Qualifiers all have to hold. A qualifier typed without a value is ignored,
//! so the list does not empty while the user is still typing.

use crate::domain::issues::Issue;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Field {
    Type,
    Severity,
    Epic,
}

impl Field {
    fn from_key(key: &str) -> Option<Self> {
        match key.to_lowercase().as_str() {
            "type" => Some(Field::Type),
            "sev" | "severity" => Some(Field::Severity),
            "epic" => Some(Field::Epic),
            _ => None,
        }
    }
}

const NO_VALUE: &str = "none";

#[derive(Debug, Default, PartialEq, Eq, Hash)]
pub struct IssueQuery {
    /// What is left of the search text once the qualifiers are taken out.
    pub text: String,
    qualifiers: Vec<(Field, String)>,
}

impl IssueQuery {
    pub fn parse(query: &str) -> Self {
        let mut words = Vec::new();
        let mut qualifiers = Vec::new();
        for token in query.split_whitespace() {
            let qualifier = token
                .split_once(':')
                .and_then(|(key, value)| Some((Field::from_key(key)?, value.to_lowercase())));
            match qualifier {
                Some((_, value)) if value.is_empty() => {}
                Some(qualifier) => qualifiers.push(qualifier),
                None => words.push(token),
            }
        }
        Self {
            text: words.join(" "),
            qualifiers,
        }
    }

    /// Whether `issue` holds every qualifier. The free text is not looked at.
    pub fn accepts(&self, issue: &Issue) -> bool {
        self.qualifiers
            .iter()
            .all(|(field, value)| field_accepts(*field, value, issue))
    }
}

fn field_accepts(field: Field, value: &str, issue: &Issue) -> bool {
    match field {
        Field::Type => match &issue.issue_type {
            None => value == NO_VALUE,
            Some(issue_type) => issue_type.name().to_lowercase().starts_with(value),
        },
        Field::Severity => match issue.severity {
            None => value == NO_VALUE,
            Some(severity) => severity.starts_with(value),
        },
        Field::Epic => match &issue.epic {
            None => value == NO_VALUE,
            Some(epic) => {
                let wanted = value.trim_start_matches(['&', '#']);
                epic.label('#')
                    .trim_start_matches('#')
                    .to_lowercase()
                    .contains(wanted)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(json_fields: &str) -> Issue {
        serde_json::from_str(&format!(
            r#"{{"iid": 1, "title": "t", "state": "opened", "updated_at": "2026-07-03T00:00:00Z",
                "author": {{"username": "a"}}{json_fields}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn qualifiers_are_taken_out_of_the_free_text() {
        let query = IssueQuery::parse("login type:incident  sev:s1 loop");

        assert_eq!(query.text, "login loop");
        assert_eq!(query.qualifiers.len(), 2);
    }

    #[test]
    fn a_qualifier_without_a_value_is_ignored() {
        let query = IssueQuery::parse("type: epic:");

        assert_eq!(query, IssueQuery::default());
    }

    #[test]
    fn a_word_with_a_colon_that_is_no_qualifier_stays_free_text() {
        assert_eq!(IssueQuery::parse("fix: crash").text, "fix: crash");
    }

    #[test]
    fn type_matches_by_prefix_and_ignores_case() {
        let incident = issue(r#", "issue_type": "incident""#);

        assert!(IssueQuery::parse("type:INC").accepts(&incident));
        assert!(!IssueQuery::parse("type:task").accepts(&incident));
    }

    #[test]
    fn severity_accepts_label_number_and_name() {
        let critical = issue(r#", "severity": "CRITICAL""#);

        for typed in ["sev:s1", "sev:1", "severity:crit", "sev:S1"] {
            assert!(IssueQuery::parse(typed).accepts(&critical), "{typed}");
        }
        assert!(!IssueQuery::parse("sev:s2").accepts(&critical));
    }

    #[test]
    fn none_finds_the_issues_without_the_field() {
        let plain = issue("");
        let incident = issue(
            r#", "issue_type": "incident", "severity": "LOW", "epic": {"id": 5, "iid": 12, "title": "Auth"}"#,
        );

        for typed in ["type:none", "sev:none", "epic:none"] {
            assert!(IssueQuery::parse(typed).accepts(&plain), "{typed}");
            assert!(!IssueQuery::parse(typed).accepts(&incident), "{typed}");
        }
    }

    #[test]
    fn epic_matches_a_part_of_its_title_or_number() {
        let in_epic = issue(r#", "epic": {"id": 5, "iid": 12, "title": "Auth hardening"}"#);

        for typed in ["epic:auth", "epic:&12", "epic:12", "epic:#12"] {
            assert!(IssueQuery::parse(typed).accepts(&in_epic), "{typed}");
        }
        assert!(!IssueQuery::parse("epic:docs").accepts(&in_epic));
    }

    #[test]
    fn every_qualifier_has_to_hold() {
        let incident = issue(r#", "issue_type": "incident", "severity": "LOW""#);

        assert!(IssueQuery::parse("type:incident sev:s4").accepts(&incident));
        assert!(!IssueQuery::parse("type:incident sev:s1").accepts(&incident));
    }
}
