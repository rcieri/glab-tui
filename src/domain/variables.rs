//! CI/CD variables and secrets: the rows of the Variables tab, the write its
//! overlay submits, and the rules a value has to meet to be masked.
//!
//! * A [`Variable`] is one name in one place: a project or group on GitLab,
//!   a repository, one of its environments or an organization on GitHub
//!   (`environment` is `None` for every environment). It carries no value:
//!   neither the list calls nor the cache ever read one, so a value cannot
//!   reach the screen, the Terminal tab or the disk through a row.
//! * A value is read only for the overlay that edits it
//!   ([`Variable::is_write_only`] rows have none to read), and travels as a
//!   [`SecretText`] on stdin, never in a command line.
//! * GitLab marks a masked or hidden variable as a [`VariableKind::Secret`],
//!   the kind GitHub's `gh secret` lists. GitHub secrets and GitLab hidden
//!   variables are write only.
//! * [`broken_masking_rules`] is GitLab's rule set for a masked value, which
//!   the overlay turns into a warning while the user types.

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::domain::client::GitlabClient;
use crate::scope::Scope;
use crate::secret::SecretText;

/// What GitLab calls "all environments".
pub const ALL_ENVIRONMENTS: &str = "*";

/// Fewest characters GitLab masks.
pub const MASKED_VALUE_MIN_CHARS: usize = 8;

/// GitLab's longest variable key.
const GITLAB_MAX_KEY_CHARS: usize = 255;

/// Characters other than letters and digits that a masked value may hold
/// while its references are expanded.
const EXPANDED_MASKED_PUNCTUATION: &str = "_:@-+.~=/";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VariableKind {
    Variable,
    Secret,
}

impl VariableKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Variable => "variable",
            Self::Secret => "secret",
        }
    }
}

/// Which repositories an organization variable or secret is shared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    All,
    Private,
    Selected,
}

impl Visibility {
    /// The value `--visibility` takes.
    pub fn flag_value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Private => "private",
            Self::Selected => "selected",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::All => "all repos",
            Self::Private => "private repos",
            Self::Selected => "selected repos",
        }
    }

    fn from_api(text: &str) -> Option<Self> {
        match text {
            "all" => Some(Self::All),
            "private" => Some(Self::Private),
            "selected" => Some(Self::Selected),
            _ => None,
        }
    }
}

/// What tells one row from another: a GitLab project can hold the same key
/// once per environment scope, and GitHub keeps variables and secrets apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VariableId {
    pub kind: VariableKind,
    pub key: String,
    pub environment: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Variable {
    pub key: String,
    pub kind: VariableKind,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub is_protected: bool,
    #[serde(default)]
    pub is_masked: bool,
    #[serde(default)]
    pub is_hidden: bool,
    /// GitLab expands `$OTHER` references in the value. The opposite of the
    /// API's `raw`.
    #[serde(default)]
    pub is_expanded: bool,
    #[serde(default)]
    pub is_file: bool,
    /// The host never returns this value, so an edit has to replace it.
    #[serde(default)]
    pub is_write_only: bool,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl Variable {
    /// A row with every flag off, in every environment.
    pub fn new(key: impl Into<String>, kind: VariableKind) -> Self {
        Self {
            key: key.into(),
            kind,
            environment: None,
            is_protected: false,
            is_masked: false,
            is_hidden: false,
            is_expanded: false,
            is_file: false,
            is_write_only: kind == VariableKind::Secret,
            visibility: None,
            description: String::new(),
            updated_at: None,
        }
    }

    pub fn id(&self) -> VariableId {
        VariableId {
            kind: self.kind,
            key: self.key.clone(),
            environment: self.environment.clone(),
        }
    }

    pub fn has_id(&self, id: &VariableId) -> bool {
        self.kind == id.kind && self.key == id.key && self.environment == id.environment
    }

    /// The environment scope as the Env column shows it.
    pub fn environment_label(&self) -> &str {
        self.environment.as_deref().unwrap_or(ALL_ENVIRONMENTS)
    }

    /// The flags the Flags column lists, in display order.
    pub fn flags(&self) -> Vec<&'static str> {
        let mut flags = Vec::new();
        if self.is_hidden {
            flags.push("hidden");
        }
        if self.is_masked {
            flags.push("masked");
        }
        if self.is_protected {
            flags.push("protected");
        }
        if self.is_expanded {
            flags.push("expanded");
        }
        if self.is_file {
            flags.push("file");
        }
        if let Some(visibility) = self.visibility {
            flags.push(visibility.label());
        }
        flags
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    Create,
    Update,
}

/// What the overlay submits: the variable's settings and its new value.
#[derive(Debug, Clone)]
pub struct VariableWrite {
    pub mode: WriteMode,
    pub variable: Variable,
    pub value: SecretText,
}

#[derive(Deserialize)]
struct GitlabVariable {
    key: String,
    #[serde(default)]
    variable_type: String,
    #[serde(default)]
    protected: bool,
    #[serde(default)]
    masked: bool,
    #[serde(default)]
    hidden: bool,
    #[serde(default)]
    raw: bool,
    #[serde(default)]
    environment_scope: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

impl From<GitlabVariable> for Variable {
    fn from(listed: GitlabVariable) -> Self {
        let is_secret = listed.masked || listed.hidden;
        Self {
            key: listed.key,
            kind: if is_secret {
                VariableKind::Secret
            } else {
                VariableKind::Variable
            },
            environment: listed
                .environment_scope
                .filter(|scope| !scope.is_empty() && scope != ALL_ENVIRONMENTS),
            is_protected: listed.protected,
            is_masked: listed.masked,
            is_hidden: listed.hidden,
            is_expanded: !listed.raw,
            is_file: listed.variable_type == "file",
            is_write_only: listed.hidden,
            visibility: None,
            description: listed.description.unwrap_or_default(),
            updated_at: None,
        }
    }
}

/// The rows of `glab variable list --output json`. Whatever else the reply
/// holds, the value included, is dropped.
pub fn parse_gitlab_variables(json: &str) -> Result<Vec<Variable>> {
    let listed: Vec<GitlabVariable> = serde_json::from_str(json)?;
    Ok(listed.into_iter().map(Variable::from).collect())
}

#[derive(Deserialize)]
struct GithubVariable {
    name: String,
    #[serde(default)]
    updated_at: Option<String>,
    #[serde(default)]
    visibility: Option<String>,
}

/// The rows `gh api --paginate --jq '.variables[] | {name, ..}'` (or
/// `.secrets[]`) prints, one JSON object per row and nothing for an empty
/// list, for `kind`, all in `environment`.
pub fn parse_github_variables(
    rows: &str,
    kind: VariableKind,
    environment: Option<&str>,
) -> Result<Vec<Variable>> {
    serde_json::Deserializer::from_str(rows)
        .into_iter::<GithubVariable>()
        .map(|listed| {
            let listed = listed?;
            Ok(Variable {
                environment: environment.map(str::to_string),
                visibility: listed.visibility.as_deref().and_then(Visibility::from_api),
                updated_at: listed.updated_at,
                ..Variable::new(listed.name, kind)
            })
        })
        .collect()
}

/// The value in the API's reply for one variable, which `gh api` and `glab
/// api` print whole.
pub fn parse_variable_value(json: &str) -> Result<SecretText> {
    #[derive(Deserialize)]
    struct Reply {
        value: Option<String>,
    }
    let reply: Reply = serde_json::from_str(json)?;
    Ok(SecretText::new(reply.value.unwrap_or_default()))
}

/// Why `key` cannot name a variable or secret on the host, or `None`.
pub fn key_problem(key: &str, is_github: bool) -> Option<String> {
    if key.is_empty() {
        return Some("The key is empty".to_string());
    }
    if let Some(bad) = key
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || *c == '_'))
    {
        return Some(format!(
            "The key may only hold letters, digits and _, not {bad:?}"
        ));
    }
    if is_github {
        if key.starts_with(|c: char| c.is_ascii_digit()) {
            return Some("The key may not start with a digit".to_string());
        }
        if key.to_ascii_uppercase().starts_with("GITHUB_") {
            return Some("The key may not start with GITHUB_".to_string());
        }
    } else if key.chars().count() > GITLAB_MAX_KEY_CHARS {
        return Some(format!(
            "The key may hold at most {GITLAB_MAX_KEY_CHARS} characters"
        ));
    }
    None
}

/// Why `value` would not be stored as written, or `None`. Both CLIs read the
/// value from stdin and trim it before sending it: glab 1.122 drops
/// whitespace at both ends, gh 2.102 the line breaks at the end.
pub fn value_problem(value: &str, host: crate::backend::BackendKind) -> Option<String> {
    match host {
        crate::backend::BackendKind::GitLab if value.trim() != value => Some(
            "glab drops the spaces and line breaks around the value: remove them first".to_string(),
        ),
        crate::backend::BackendKind::GitHub if value.ends_with(['\r', '\n']) => {
            Some("gh drops the line breaks at the end of the value: remove them first".to_string())
        }
        crate::backend::BackendKind::GitLab | crate::backend::BackendKind::GitHub => None,
    }
}

/// One requirement GitLab puts on a masked value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskingRule {
    MinimumLength,
    SingleLine,
    NoSpaces,
    /// While references are expanded, only letters, digits and a few
    /// punctuation marks.
    ExpandableCharacters,
}

impl MaskingRule {
    pub fn requirement(self) -> &'static str {
        match self {
            Self::MinimumLength => "at least 8 chars",
            Self::SingleLine => "one line",
            Self::NoSpaces => "no spaces",
            Self::ExpandableCharacters => {
                "only letters, digits and _ : @ - + . ~ = / (or Expand off)"
            }
        }
    }
}

/// The rules `value` breaks if it is masked on a variable that does
/// (`expands_references`) or does not expand `$OTHER` references. Empty when
/// the value can be masked, and for no value at all.
pub fn broken_masking_rules(value: &str, expands_references: bool) -> Vec<MaskingRule> {
    if value.is_empty() {
        return Vec::new();
    }
    let mut broken = Vec::new();
    if value.chars().count() < MASKED_VALUE_MIN_CHARS {
        broken.push(MaskingRule::MinimumLength);
    }
    if value.contains(['\n', '\r']) {
        broken.push(MaskingRule::SingleLine);
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() && !matches!(c, '\n' | '\r'))
    {
        broken.push(MaskingRule::NoSpaces);
    }
    if expands_references
        && value.chars().any(|c| {
            !c.is_whitespace()
                && !c.is_ascii_alphanumeric()
                && !EXPANDED_MASKED_PUNCTUATION.contains(c)
        })
    {
        broken.push(MaskingRule::ExpandableCharacters);
    }
    broken
}

/// The warning the overlay shows under a masked variable's value, or `None`
/// when the value can be masked.
pub fn masking_warning(value: &str, expands_references: bool) -> Option<String> {
    let broken = broken_masking_rules(value, expands_references);
    if broken.is_empty() {
        return None;
    }
    let requirements: Vec<&str> = broken.into_iter().map(MaskingRule::requirement).collect();
    Some(format!("Masked needs: {}", requirements.join(", ")))
}

/// What one refresh of the Variables tab read: the rows, and the places the
/// host could not list, which the tab names in an error while it shows the
/// rows of the others.
#[derive(Debug, Default, Clone)]
pub struct VariableListing {
    pub variables: Vec<Variable>,
    pub unread_places: Vec<String>,
}

impl VariableListing {
    pub fn complete(variables: Vec<Variable>) -> Self {
        Self {
            variables,
            unread_places: Vec::new(),
        }
    }

    /// Keeps the rows of every place that was listed and names the others,
    /// so one place the user may not read (secrets, often) or one failing
    /// request does not hide the rest. Fails with the last place's error
    /// only when no place was listed, which an empty tab could not tell
    /// apart from a host holding no variables.
    pub fn from_places(places: Vec<(String, Result<Vec<Variable>>)>) -> Result<Self> {
        let mut listing = Self::default();
        let mut is_any_place_listed = false;
        let mut last_error = None;
        for (place, rows) in places {
            match rows {
                Ok(rows) => {
                    is_any_place_listed = true;
                    listing.variables.extend(rows);
                }
                Err(error) => {
                    listing.unread_places.push(place);
                    last_error = Some(error);
                }
            }
        }
        match last_error {
            Some(error) if !is_any_place_listed => Err(error),
            _ => Ok(listing),
        }
    }
}

pub async fn list_variables(client: &GitlabClient, scope: &Scope) -> Result<VariableListing> {
    client.backend.list_variables(scope, client.page_size).await
}

pub async fn fetch_variable_value(
    client: &GitlabClient,
    scope: &Scope,
    variable: &Variable,
) -> Result<SecretText> {
    client.backend.fetch_variable_value(scope, variable).await
}

pub async fn save_variable(
    client: &GitlabClient,
    scope: &Scope,
    write: &VariableWrite,
) -> Result<()> {
    client.backend.save_variable(scope, write).await
}

pub async fn delete_variable(
    client: &GitlabClient,
    scope: &Scope,
    variable: &Variable,
) -> Result<()> {
    client.backend.delete_variable(scope, variable).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed_place(place: &str, keys: &[&str]) -> (String, Result<Vec<Variable>>) {
        let rows = keys
            .iter()
            .map(|key| Variable::new(*key, VariableKind::Variable))
            .collect();
        (place.to_string(), Ok(rows))
    }

    fn failed_place(place: &str) -> (String, Result<Vec<Variable>>) {
        (
            place.to_string(),
            Err(anyhow::anyhow!("{place}: HTTP 403: Forbidden")),
        )
    }

    #[test]
    fn listing_keeps_the_places_that_were_read_and_names_the_others() {
        let listing = VariableListing::from_places(vec![
            failed_place("environments"),
            listed_place("repository variables", &["DEPLOY_REGION"]),
            failed_place("repository secrets"),
            listed_place("variables of environment production", &[]),
        ])
        .unwrap();

        let keys: Vec<&str> = listing.variables.iter().map(|v| v.key.as_str()).collect();
        assert_eq!(keys, ["DEPLOY_REGION"]);
        assert_eq!(
            listing.unread_places,
            ["environments", "repository secrets"]
        );
    }

    #[test]
    fn listing_fails_with_the_last_error_when_no_place_was_read() {
        let error = VariableListing::from_places(vec![
            failed_place("repository variables"),
            failed_place("repository secrets"),
        ])
        .unwrap_err();

        assert_eq!(error.to_string(), "repository secrets: HTTP 403: Forbidden");
    }

    #[test]
    fn gitlab_variables_keep_their_scope_flags_and_never_their_value() {
        let variables = parse_gitlab_variables(
            r#"[
                {"key": "DEPLOY_TOKEN", "value": "s3cr3t-token", "variable_type": "env_var",
                 "protected": true, "masked": true, "hidden": false, "raw": true,
                 "environment_scope": "production", "description": "deploys"},
                {"key": "CARGO_TERM_COLOR", "value": "always", "variable_type": "env_var",
                 "protected": false, "masked": false, "raw": false,
                 "environment_scope": "*"},
                {"key": "SIGNING_KEY", "variable_type": "file", "masked": false,
                 "hidden": true, "raw": true, "environment_scope": "*"}
            ]"#,
        )
        .unwrap();

        let mut token = Variable::new("DEPLOY_TOKEN", VariableKind::Secret);
        token.environment = Some("production".to_string());
        token.is_masked = true;
        token.is_protected = true;
        token.is_write_only = false;
        token.description = "deploys".to_string();
        let mut color = Variable::new("CARGO_TERM_COLOR", VariableKind::Variable);
        color.is_expanded = true;
        let mut signing = Variable::new("SIGNING_KEY", VariableKind::Secret);
        signing.is_hidden = true;
        signing.is_file = true;
        assert_eq!(variables, [token, color, signing]);
    }

    #[test]
    fn github_rows_take_the_kind_and_environment_of_the_call_that_listed_them() {
        let variables = parse_github_variables(
            "{\"name\":\"REGION\",\"updated_at\":\"2026-11-02T10:00:00Z\",\"visibility\":null}\n\
             {\"name\":\"ORG_LEVEL\",\"updated_at\":null,\"visibility\":\"selected\"}\n",
            VariableKind::Variable,
            Some("production"),
        )
        .unwrap();

        let mut region = Variable::new("REGION", VariableKind::Variable);
        region.environment = Some("production".to_string());
        region.updated_at = Some("2026-11-02T10:00:00Z".to_string());
        let mut org_level = Variable::new("ORG_LEVEL", VariableKind::Variable);
        org_level.environment = Some("production".to_string());
        org_level.visibility = Some(Visibility::Selected);
        assert_eq!(variables, [region, org_level]);
    }

    #[test]
    fn github_secrets_are_write_only() {
        let secrets =
            parse_github_variables(r#"{"name":"NPM_TOKEN"}"#, VariableKind::Secret, None).unwrap();

        assert!(secrets[0].is_write_only);
    }

    #[test]
    fn github_list_printing_nothing_holds_no_rows() {
        let variables = parse_github_variables("", VariableKind::Variable, None).unwrap();

        assert!(variables.is_empty());
    }

    #[test]
    fn flags_list_what_is_set_in_display_order() {
        let mut variable = Variable::new("A", VariableKind::Secret);
        variable.is_masked = true;
        variable.is_protected = true;
        variable.is_file = true;
        variable.visibility = Some(Visibility::Private);

        assert_eq!(
            variable.flags(),
            ["masked", "protected", "file", "private repos"]
        );
    }

    #[test]
    fn the_environment_label_is_a_star_for_every_environment() {
        let mut variable = Variable::new("A", VariableKind::Variable);
        assert_eq!(variable.environment_label(), "*");
        variable.environment = Some("staging".to_string());
        assert_eq!(variable.environment_label(), "staging");
    }

    #[test]
    fn a_variable_value_is_read_from_the_get_reply() {
        let value = parse_variable_value(r#"{"key": "A", "value": "hunter2"}"#).unwrap();
        assert_eq!(value.expose(), "hunter2");
    }

    #[test]
    fn an_unreadable_value_reads_as_empty() {
        let value = parse_variable_value(r#"{"key": "A", "value": null}"#).unwrap();
        assert_eq!(value.expose(), "");
    }

    #[test]
    fn keys_follow_each_hosts_naming_rules() {
        let problem = key_problem;
        assert_eq!(problem("DEPLOY_TOKEN", false), None);
        assert_eq!(problem("DEPLOY_TOKEN", true), None);
        assert_eq!(problem("", false), Some("The key is empty".to_string()));
        assert_eq!(
            problem("DEPLOY-TOKEN", false),
            Some("The key may only hold letters, digits and _, not '-'".to_string())
        );
        assert_eq!(
            problem("1_TOKEN", true),
            Some("The key may not start with a digit".to_string())
        );
        assert_eq!(problem("1_TOKEN", false), None);
        assert_eq!(
            problem("github_token", true),
            Some("The key may not start with GITHUB_".to_string())
        );
        assert_eq!(problem("GITHUB_TOKEN", false), None);
        assert_eq!(
            problem(&"K".repeat(256), false),
            Some("The key may hold at most 255 characters".to_string())
        );
        assert_eq!(problem(&"K".repeat(256), true), None);
    }

    #[test]
    fn a_value_of_eight_plain_characters_can_be_masked() {
        assert_eq!(broken_masking_rules("abcd1234", true), []);
        assert_eq!(broken_masking_rules("abcd1234", false), []);
    }

    #[test]
    fn a_short_value_breaks_the_minimum_length() {
        assert_eq!(
            broken_masking_rules("abc1234", false),
            [MaskingRule::MinimumLength]
        );
    }

    #[test]
    fn length_counts_characters_not_bytes() {
        assert_eq!(
            broken_masking_rules("ééééééé", false),
            [MaskingRule::MinimumLength]
        );
        assert_eq!(broken_masking_rules("éééééééé", false), []);
    }

    #[test]
    fn a_value_with_a_line_break_breaks_the_single_line_rule() {
        assert_eq!(
            broken_masking_rules("abcd1234\nefgh5678", false),
            [MaskingRule::SingleLine]
        );
    }

    #[test]
    fn a_value_with_a_space_breaks_the_no_spaces_rule() {
        assert_eq!(
            broken_masking_rules("abcd 1234", false),
            [MaskingRule::NoSpaces]
        );
        assert_eq!(
            broken_masking_rules("abcd\t1234", false),
            [MaskingRule::NoSpaces]
        );
    }

    #[test]
    fn punctuation_only_matters_while_references_are_expanded() {
        assert_eq!(
            broken_masking_rules("pa$$w0rd!", true),
            [MaskingRule::ExpandableCharacters]
        );
        assert_eq!(broken_masking_rules("pa$$w0rd!", false), []);
    }

    #[test]
    fn the_punctuation_gitlab_allows_while_expanding_is_accepted() {
        assert_eq!(broken_masking_rules("a_:@-+.~=/Z9", true), []);
    }

    #[test]
    fn a_value_reports_every_rule_it_breaks_once() {
        assert_eq!(
            broken_masking_rules("a b\n$", true),
            [
                MaskingRule::MinimumLength,
                MaskingRule::SingleLine,
                MaskingRule::NoSpaces,
                MaskingRule::ExpandableCharacters,
            ]
        );
    }

    #[test]
    fn an_empty_value_is_not_warned_about() {
        assert_eq!(broken_masking_rules("", true), []);
        assert_eq!(masking_warning("", true), None);
    }

    #[test]
    fn the_warning_names_only_the_rules_that_are_broken() {
        assert_eq!(masking_warning("abcd1234", true), None);
        assert_eq!(
            masking_warning("abc 12", false),
            Some("Masked needs: at least 8 chars, no spaces".to_string())
        );
    }
}
