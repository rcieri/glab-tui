//! `VariableForm`, the overlay behind `Modal::Variable` that creates a
//! variable or secret and edits one.
//!
//! * The value is a secret [`LineInput`]: masked until `v` reveals it, and
//!   overwritten when the overlay closes. `e` edits it in `$EDITOR`, which is
//!   how a multi-line value is typed.
//! * GitLab shows `Masked`, `Protected`, `Expand` and `File` toggles. Its
//!   environment scope is typed when creating and fixed afterwards, since
//!   `glab variable update` finds a project variable by its scope.
//! * GitHub has no flags, so the row where they would be names the scope the
//!   variable lives in. An organization's variable also picks who can read
//!   it, and a secret or a hidden GitLab variable shows no value: the new one
//!   replaces the current one.
//! * While `Masked` is ticked and the value breaks GitLab's masking rules, a
//!   warning names the rules (`domain::variables::masking_warning`).
//! * Save returns a `VariableWrite`, or the reason it cannot be sent yet.

use crate::backend::BackendKind;
use crate::domain::variables::{
    ALL_ENVIRONMENTS, Variable, VariableKind, VariableWrite, Visibility, WriteMode, key_problem,
    masking_warning, value_problem,
};
use crate::form::{
    Button, ButtonRow, ButtonTone, Form, FormAction, Group, GroupId, GroupKind, GroupPath,
    LineInput, Note, NoteLevel, Radio, Toggle, Toggles,
};
use crate::scope::Scope;
use crate::secret::SecretText;

const KEY: GroupId = GroupId("key");
const KIND: GroupId = GroupId("kind");
const VALUE: GroupId = GroupId("value");
const VALUE_HINT: GroupId = GroupId("value_hint");
const ENVIRONMENT: GroupId = GroupId("environment");
const FLAGS: GroupId = GroupId("flags");
const SCOPE: GroupId = GroupId("scope");
const VISIBILITY: GroupId = GroupId("visibility");
const MASKING: GroupId = GroupId("masking");

/// The toggles of GitLab's flags row, top to bottom.
#[derive(Clone, Copy)]
enum Flag {
    Masked,
    Protected,
    Expand,
    File,
}

impl Flag {
    const ALL: [Self; 4] = [Self::Masked, Self::Protected, Self::Expand, Self::File];

    fn label(self) -> &'static str {
        match self {
            Self::Masked => "Masked",
            Self::Protected => "Protected",
            Self::Expand => "Expand",
            Self::File => "File",
        }
    }

    fn row(self) -> usize {
        Self::ALL
            .iter()
            .position(|flag| flag.label() == self.label())
            .unwrap_or_default()
    }
}

/// The kinds of a GitHub create form's radio, in its order.
const GITHUB_KINDS: [VariableKind; 2] = [VariableKind::Variable, VariableKind::Secret];

/// What an organization variable's visibility radio offers, in its order.
/// `selected` is not offered: it needs a repository list the CLI takes only
/// with `--repos`.
const ORG_VISIBILITIES: [Visibility; 2] = [Visibility::All, Visibility::Private];

#[derive(Debug, Clone)]
pub struct VariableForm {
    mode: WriteMode,
    host: BackendKind,
    is_group_scope: bool,
    /// What the form does not edit: the description and hidden flag of a
    /// GitLab variable, and what a GitHub variable keeps of its scope.
    base: Variable,
    pub form: Form,
}

impl VariableForm {
    pub const SAVE_BUTTON_INDEX: usize = 0;

    /// An empty form for a new variable in `scope`.
    pub fn create(host: BackendKind, scope: &Scope) -> Self {
        let is_group_scope = scope.is_group();
        let mut groups = vec![
            Group::new(GroupKind::LineInput(LineInput::new(String::new(), None)))
                .with_id(KEY)
                .with_label("Key"),
        ];
        if host.is_github() {
            groups.push(
                Group::new(GroupKind::Radio(Radio::new(
                    GITHUB_KINDS
                        .iter()
                        .map(|kind| kind.label().to_string())
                        .collect(),
                    0,
                )))
                .with_id(KIND)
                .with_label("Kind"),
            );
        }
        groups.push(value_group(""));
        if !(host.is_github() && is_group_scope) {
            groups.push(
                Group::new(GroupKind::LineInput(LineInput::new(
                    if host.is_github() {
                        String::new()
                    } else {
                        ALL_ENVIRONMENTS.to_string()
                    },
                    None,
                )))
                .with_id(ENVIRONMENT)
                .with_label(if host.is_github() {
                    "Environment (blank: whole repository)"
                } else {
                    "Env"
                }),
            );
        }
        if host.is_gitlab() {
            groups.push(flags_group(&Variable::new("", VariableKind::Variable)));
            groups.push(masking_note_group());
        } else if is_group_scope {
            groups.push(
                Group::new(GroupKind::Radio(Radio::new(
                    ORG_VISIBILITIES
                        .iter()
                        .map(|visibility| visibility_label(*visibility).to_string())
                        .collect(),
                    1,
                )))
                .with_id(VISIBILITY)
                .with_label("Visible to"),
            );
        }
        let mut overlay = Self::assemble(
            WriteMode::Create,
            host,
            is_group_scope,
            Variable::new("", VariableKind::Variable),
            "New variable".to_string(),
            groups,
        );
        overlay.form.edit(KEY);
        overlay
    }

    /// A form editing `variable`, holding `value` unless the host never
    /// returns one.
    pub fn edit(variable: Variable, value: &SecretText, host: BackendKind, scope: &Scope) -> Self {
        let is_group_scope = scope.is_group();
        let mut groups = vec![value_group(value.expose())];
        if variable.is_write_only {
            groups.push(
                Group::note(NoteLevel::Info, "Write only: replaces current value")
                    .with_id(VALUE_HINT),
            );
        }
        if host.is_gitlab() {
            groups.push(
                Group::new(GroupKind::Radio(Radio::new(
                    vec![variable.environment_label().to_string()],
                    0,
                )))
                .with_id(ENVIRONMENT)
                .with_label("Env"),
            );
            groups.push(flags_group(&variable));
            groups.push(masking_note_group());
        } else {
            groups.push(
                Group::new(GroupKind::Radio(Radio::new(
                    vec![scope_summary(&variable, is_group_scope)],
                    0,
                )))
                .with_id(SCOPE)
                .with_label("Scope"),
            );
        }
        let title = format!("Edit {}", variable.key);
        let mut overlay = Self::assemble(
            WriteMode::Update,
            host,
            is_group_scope,
            variable,
            title,
            groups,
        );
        overlay.form.focus_group(VALUE);
        overlay.refresh_masking_note();
        overlay
    }

    fn assemble(
        mode: WriteMode,
        host: BackendKind,
        is_group_scope: bool,
        base: Variable,
        title: String,
        groups: Vec<Group>,
    ) -> Self {
        let form = Form::new(
            title,
            groups,
            ButtonRow::new(
                Button::new("Save", ButtonTone::Positive),
                [],
                Button::new("Cancel", ButtonTone::Neutral),
            ),
        );
        Self {
            mode,
            host,
            is_group_scope,
            base,
            form,
        }
    }

    pub fn mode(&self) -> WriteMode {
        self.mode
    }

    /// Where the value input sits, which is what `$EDITOR` may change.
    pub fn value_path(&self) -> Option<GroupPath> {
        self.form.path_of(VALUE)
    }

    /// Replaces the value with the text `$EDITOR` saved, line breaks kept.
    pub fn set_value(&mut self, text: &str) {
        if let Some(input) = self.form.line_input_mut(VALUE) {
            input.buffer.set_secret_value(text);
        }
        self.refresh_masking_note();
    }

    /// Hands a key to the form and brings the masking warning up to date.
    pub fn handle_form_action(
        &mut self,
        action: impl FnOnce(&mut Form) -> FormAction,
    ) -> FormAction {
        let outcome = action(&mut self.form);
        self.refresh_masking_note();
        outcome
    }

    fn is_flag_on(&self, flag: Flag) -> bool {
        self.form
            .toggles(FLAGS)
            .and_then(|toggles| toggles.items.get(flag.row()))
            .is_some_and(|toggle| toggle.is_on)
    }

    fn text_of(&self, id: GroupId) -> &str {
        self.form
            .line_input(id)
            .map_or("", |input| input.buffer.value())
    }

    /// Shows the masking warning while `Masked` is on and the value breaks a
    /// rule, and takes it away otherwise.
    pub fn refresh_masking_note(&mut self) {
        let warning = if self.is_flag_on(Flag::Masked) {
            masking_warning(self.text_of(VALUE), self.is_flag_on(Flag::Expand))
        } else {
            None
        };
        self.form.apply_loaded(MASKING, |kind| {
            *kind = GroupKind::Note(Note {
                level: NoteLevel::Warning,
                text: warning.unwrap_or_default(),
            });
        });
    }

    /// The text of the masking warning on screen, if any.
    pub fn masking_warning_text(&self) -> Option<&str> {
        match &self.form.group(MASKING)?.kind {
            GroupKind::Note(note) if !note.text.is_empty() => Some(&note.text),
            _ => None,
        }
    }

    /// The write the form describes, or why it cannot be sent.
    pub fn to_write(&self) -> Result<VariableWrite, String> {
        let mut variable = self.base.clone();
        if self.mode == WriteMode::Create {
            let key = self.text_of(KEY).trim().to_string();
            if let Some(problem) = key_problem(&key, self.host.is_github()) {
                return Err(problem);
            }
            variable.key = key;
            let environment = self.text_of(ENVIRONMENT).trim();
            variable.environment = (!environment.is_empty() && environment != ALL_ENVIRONMENTS)
                .then(|| environment.to_string());
            if let Some(kind) = self.form.radio(KIND) {
                variable.kind = GITHUB_KINDS[kind.selected.min(GITHUB_KINDS.len() - 1)];
            }
            if let Some(visibility) = self.form.radio(VISIBILITY) {
                variable.visibility =
                    Some(ORG_VISIBILITIES[visibility.selected.min(ORG_VISIBILITIES.len() - 1)]);
            }
        }
        if self.host.is_gitlab() {
            variable.is_masked = self.is_flag_on(Flag::Masked);
            variable.is_protected = self.is_flag_on(Flag::Protected);
            variable.is_expanded = self.is_flag_on(Flag::Expand);
            variable.is_file = self.is_flag_on(Flag::File);
            variable.kind = if variable.is_masked || variable.is_hidden {
                VariableKind::Secret
            } else {
                VariableKind::Variable
            };
            variable.is_write_only = variable.is_hidden;
        } else {
            variable.is_write_only = variable.kind == VariableKind::Secret;
        }
        let value = self.text_of(VALUE);
        if value.is_empty() {
            return Err(if self.base.is_write_only {
                "Enter the new value: it replaces the current one".to_string()
            } else {
                "Enter a value".to_string()
            });
        }
        if let Some(problem) = value_problem(value, self.host) {
            return Err(problem);
        }
        if self.is_group_scope && self.host.is_github() && variable.visibility.is_none() {
            variable.visibility = Some(Visibility::Private);
        }
        Ok(VariableWrite {
            mode: self.mode,
            variable,
            value: SecretText::new(value.to_string()),
        })
    }
}

fn value_group(value: &str) -> Group {
    Group::new(GroupKind::LineInput(LineInput::secret(value)))
        .with_id(VALUE)
        .with_label("Value")
}

fn flags_group(variable: &Variable) -> Group {
    let toggles = Flag::ALL
        .iter()
        .map(|flag| {
            let is_on = match flag {
                Flag::Masked => variable.is_masked,
                Flag::Protected => variable.is_protected,
                Flag::Expand => variable.is_expanded,
                Flag::File => variable.is_file,
            };
            Toggle::new(flag.label(), is_on)
        })
        .collect();
    Group::new(GroupKind::Toggles(Toggles::new(toggles)))
        .with_id(FLAGS)
        .with_label("Flags")
}

/// The masking warning's place in the form, empty until a rule is broken.
fn masking_note_group() -> Group {
    Group::note(NoteLevel::Warning, "").with_id(MASKING)
}

fn visibility_label(visibility: Visibility) -> &'static str {
    match visibility {
        Visibility::All => "All repos",
        Visibility::Private => "Private repos",
        Visibility::Selected => "Selected repos",
    }
}

/// Where a GitHub variable or secret lives, for the row that stands in for
/// GitLab's flags.
pub fn scope_summary(variable: &Variable, is_group_scope: bool) -> String {
    let place = match (&variable.environment, is_group_scope) {
        (Some(environment), _) => format!("environment {environment}"),
        (None, true) => "organization".to_string(),
        (None, false) => "repository".to_string(),
    };
    match variable.visibility {
        Some(visibility) => format!(
            "{place} {}, visible to {}",
            variable.kind.label(),
            visibility_label(visibility).to_lowercase()
        ),
        None => format!("{place} {}", variable.kind.label()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form::Echo;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn gitlab_project() -> (BackendKind, Scope) {
        (
            BackendKind::GitLab,
            Scope::Repository("group/project".to_string()),
        )
    }

    fn github_repository() -> (BackendKind, Scope) {
        (
            BackendKind::GitHub,
            Scope::Repository("owner/repo".to_string()),
        )
    }

    fn press_with(overlay: &mut VariableForm, code: KeyCode, modifiers: KeyModifiers) {
        overlay.handle_form_action(|form| form.handle_key(&KeyEvent::new(code, modifiers)));
    }

    fn press(overlay: &mut VariableForm, code: KeyCode) {
        press_with(overlay, code, KeyModifiers::NONE);
    }

    fn type_text(overlay: &mut VariableForm, text: &str) {
        for c in text.chars() {
            press(overlay, KeyCode::Char(c));
        }
    }

    fn masked_gitlab_variable() -> Variable {
        let mut variable = Variable::new("DEPLOY_TOKEN", VariableKind::Secret);
        variable.environment = Some("production".to_string());
        variable.is_masked = true;
        variable.is_protected = true;
        variable.is_write_only = false;
        variable
    }

    #[test]
    fn a_new_gitlab_variable_is_written_from_what_was_typed() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "DEPLOY_REGION");
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "eu-west-1");

        let write = overlay.to_write().unwrap();

        assert_eq!(write.mode, WriteMode::Create);
        assert_eq!(write.variable.key, "DEPLOY_REGION");
        assert_eq!(write.variable.environment, None);
        assert_eq!(write.variable.kind, VariableKind::Variable);
        assert!(!write.variable.is_masked);
        assert_eq!(write.value.expose(), "eu-west-1");
    }

    #[test]
    fn a_typed_environment_scope_is_kept_and_a_star_means_every_environment() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "REGION");
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "eu-west-1");
        press(&mut overlay, KeyCode::Tab);
        for _ in 0..ALL_ENVIRONMENTS.len() {
            press(&mut overlay, KeyCode::Backspace);
        }
        type_text(&mut overlay, "production");

        assert_eq!(
            overlay.to_write().unwrap().variable.environment,
            Some("production".to_string())
        );
    }

    #[test]
    fn ticking_masked_makes_a_gitlab_variable_a_secret() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "TOKEN");
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "abcd1234");
        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Char(' '));

        let write = overlay.to_write().unwrap();

        assert!(write.variable.is_masked);
        assert_eq!(write.variable.kind, VariableKind::Secret);
    }

    #[test]
    fn the_masking_warning_shows_only_while_masked_is_ticked_and_a_rule_is_broken() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "TOKEN");
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "short");
        assert_eq!(overlay.masking_warning_text(), None);

        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Char(' '));
        assert_eq!(
            overlay.masking_warning_text(),
            Some("Masked needs: at least 8 chars")
        );

        press(&mut overlay, KeyCode::Char(' '));
        assert_eq!(overlay.masking_warning_text(), None);
    }

    #[test]
    fn the_masking_warning_follows_the_expand_toggle() {
        let (host, scope) = gitlab_project();
        let mut variable = masked_gitlab_variable();
        variable.is_expanded = true;
        let overlay = VariableForm::edit(
            variable,
            &SecretText::new("pa$$w0rd!".to_string()),
            host,
            &scope,
        );

        assert_eq!(
            overlay.masking_warning_text(),
            Some("Masked needs: only letters, digits and _ : @ - + . ~ = / (or Expand off)")
        );
    }

    #[test]
    fn editing_a_variable_keeps_its_scope_and_flags_and_sends_the_value_back() {
        let (host, scope) = gitlab_project();
        let overlay = VariableForm::edit(
            masked_gitlab_variable(),
            &SecretText::new("s3cr3t-token".to_string()),
            host,
            &scope,
        );

        let write = overlay.to_write().unwrap();

        assert_eq!(write.mode, WriteMode::Update);
        assert_eq!(write.variable, masked_gitlab_variable());
        assert_eq!(write.value.expose(), "s3cr3t-token");
        assert_eq!(overlay.masking_warning_text(), None);
    }

    #[test]
    fn a_write_only_value_must_be_replaced_before_it_can_be_saved() {
        let (host, scope) = github_repository();
        let mut overlay = VariableForm::edit(
            Variable::new("NPM_TOKEN", VariableKind::Secret),
            &SecretText::default(),
            host,
            &scope,
        );

        assert_eq!(
            overlay.to_write().unwrap_err(),
            "Enter the new value: it replaces the current one"
        );

        overlay.set_value("npm_new");
        let write = overlay.to_write().unwrap();
        assert_eq!(write.value.expose(), "npm_new");
        assert_eq!(write.variable.kind, VariableKind::Secret);
        assert!(write.variable.is_write_only);
    }

    #[test]
    fn a_key_the_host_would_refuse_is_reported_before_anything_is_sent() {
        let (host, scope) = github_repository();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "1BAD");

        assert_eq!(
            overlay.to_write().unwrap_err(),
            "The key may not start with a digit"
        );
    }

    #[test]
    fn a_gitlab_value_glab_would_trim_is_refused_even_when_saved_unchanged() {
        let (host, scope) = gitlab_project();
        let overlay = VariableForm::edit(
            Variable::new("PADDED", VariableKind::Variable),
            &SecretText::new(" token\n".to_string()),
            host,
            &scope,
        );

        assert_eq!(
            overlay.to_write().unwrap_err(),
            "glab drops the spaces and line breaks around the value: remove them first"
        );
    }

    #[test]
    fn a_github_value_gh_would_trim_is_refused_but_its_other_whitespace_is_kept() {
        let (host, scope) = github_repository();
        let mut overlay = VariableForm::edit(
            Variable::new("REGION", VariableKind::Variable),
            &SecretText::new("abc\r\n".to_string()),
            host,
            &scope,
        );
        assert_eq!(
            overlay.to_write().unwrap_err(),
            "gh drops the line breaks at the end of the value: remove them first"
        );

        overlay.set_value(" abc ");
        assert_eq!(overlay.to_write().unwrap().value.expose(), " abc ");
    }

    #[test]
    fn a_new_github_secret_takes_the_kind_and_environment_that_were_picked() {
        let (host, scope) = github_repository();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "NPM_TOKEN");
        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Char('l'));
        press(&mut overlay, KeyCode::Char(' '));
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "npm_abc");
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "production");

        let write = overlay.to_write().unwrap();

        assert_eq!(write.variable.kind, VariableKind::Secret);
        assert_eq!(write.variable.environment, Some("production".to_string()));
        assert!(write.variable.is_write_only);
        assert_eq!(write.variable.visibility, None);
    }

    #[test]
    fn a_new_organization_variable_is_private_unless_another_visibility_is_picked() {
        let overlay_scope = Scope::Group("acme".to_string());
        let mut overlay = VariableForm::create(BackendKind::GitHub, &overlay_scope);
        type_text(&mut overlay, "ORG_REGION");
        press(&mut overlay, KeyCode::Tab);
        press(&mut overlay, KeyCode::Tab);
        type_text(&mut overlay, "eu");

        let write = overlay.to_write().unwrap();

        assert_eq!(write.variable.visibility, Some(Visibility::Private));
        assert_eq!(write.variable.environment, None);
    }

    #[test]
    fn the_value_from_the_editor_keeps_its_line_breaks() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::create(host, &scope);
        type_text(&mut overlay, "KUBE_CA");
        overlay.set_value("-----BEGIN-----\nabc\n-----END-----");

        assert_eq!(
            overlay.to_write().unwrap().value.expose(),
            "-----BEGIN-----\nabc\n-----END-----"
        );
    }

    #[test]
    fn the_value_is_masked_until_v_reveals_it_and_ctrl_v_toggles_it_while_typing() {
        let (host, scope) = gitlab_project();
        let mut overlay = VariableForm::edit(
            masked_gitlab_variable(),
            &SecretText::new("s3cr3t-token".to_string()),
            host,
            &scope,
        );
        let echo = |overlay: &VariableForm| overlay.form.line_input(VALUE).unwrap().echo;
        assert_eq!(echo(&overlay), Echo::Masked);

        press(&mut overlay, KeyCode::Char('v'));
        assert_eq!(echo(&overlay), Echo::Revealed);

        press(&mut overlay, KeyCode::Char('i'));
        press(&mut overlay, KeyCode::Char('v'));
        assert_eq!(
            overlay.to_write().unwrap().value.expose(),
            "s3cr3t-tokenv",
            "v is a character while typing"
        );
        press_with(&mut overlay, KeyCode::Char('v'), KeyModifiers::CONTROL);
        assert_eq!(echo(&overlay), Echo::Masked);
    }

    #[test]
    fn a_github_row_names_its_scope_where_gitlab_shows_flags() {
        let mut variable = Variable::new("REGION", VariableKind::Variable);
        assert_eq!(scope_summary(&variable, false), "repository variable");
        variable.environment = Some("production".to_string());
        assert_eq!(
            scope_summary(&variable, false),
            "environment production variable"
        );
        let mut org_secret = Variable::new("TOKEN", VariableKind::Secret);
        org_secret.visibility = Some(Visibility::Private);
        assert_eq!(
            scope_summary(&org_secret, true),
            "organization secret, visible to private repos"
        );
    }
}
