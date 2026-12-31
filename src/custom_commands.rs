//! User-defined shell commands bound to keys through
//! `[[custom_keybindings.<pane>]]`, following gh-dash's keybinding model and
//! template argument names so its examples port unchanged.
//!
//! Built-in actions come first: `bound_command` finds a command only for a key
//! no built-in action takes on the active tab, by the rule in `keymap`, and
//! `runnable_commands` lists the commands it can find there. Host and scope
//! can change while glab-tui runs, so `CustomCommands::load` drops and reports
//! a command only when a built-in takes its key on every host, in every scope
//! and on every tab it applies to.

//! User-defined shell commands bound to keys through
//! `[[custom_keybindings.<pane>]]`, following gh-dash's keybinding model and
//! template argument names so its examples port unchanged (`prs` is a serde
//! alias of `mrs`, normalized per file before global/repo-local merge).
//!
//! Built-in actions come first: `bound_command` finds a command only for a key
//! no built-in action takes on the active tab, by the rule in `keymap`, and
//! `runnable_commands` lists the commands it can find there. Host and scope
//! can change while glab-tui runs, so `CustomCommands::load` drops and reports
//! a command only when a built-in takes its key on every host, in every scope
//! and on every tab it applies to.
//!
//! # Panes, Dispatch & Execution
//!
//! - Panes: `universal`, `issues`, `mrs`, `pipelines` (`PipelineId`, `Ref`,
//!   `Sha`), `jobs` (`JobId`, `JobName` = `Job::api_name`, `Stage` GitLab-only,
//!   `Status`), `branches` (`BranchName`, `CommitSha`), and `diff`
//!   (`FilePath`, `LineNumber` from `DiffView::cursor_file_position()`).
//!   `diff_view_action()` reports shadowed keys from `KeyContext::DiffView` +
//!   `DIFF_VIEW_GLOBAL_ACTIONS` (guarded by `diff_shadow_report_matches_what_the_key_router_lets_through`).
//! - Template arguments live in `CommandPane::template_arguments()`; row
//!   values are resolved in `handlers::custom_commands` (`RepoPath` via
//!   `local_checkout::for_project`).
//! - Non-empty `selected_*` turns a command into a bulk run (`targets()`),
//!   executing inside one `editor::suspend_while` handoff.
//! - `background = true` skips the handoff (`Handoff::Background`,
//!   `setsid(2)` via `detach_from_terminal()` so Go/termenv tools do not
//!   query `/dev/tty` for background color) and sends
//!   `Event::CustomCommandFinished(RunReport)`.
//! - Custom-command log rows start with `CUSTOM_COMMAND_LOG_PREFIX` so
//!   `App::latest_running_cli_command()` skips them.
//! - `render()` splices a value into `sh -c` only when it is a single plain
//!   word (rejects `-`/`+` prefixes, whitespace, control chars, and
//!   `SHELL_SIGNIFICANT_CHARACTERS`). Every value is also exported as
//!   `GLAB_TUI_<NAME>`.

use crate::app::App;
use crate::backend::{BackendKind, Capabilities};
use crate::config::{Config, CustomKeybinding};
use crate::keybinding::{KeyPress, binding_key_event, keybinding_matches};
use crate::keymap::{Action, DIFF_VIEW_GLOBAL_ACTIONS, KeyContext, Keymap, Place};
use crate::scope::Scope;
use crate::tab::Tab;

/// Characters a POSIX shell, bash or zsh acts on in an unquoted word: quoting,
/// substitution, separators, redirection, globbing, brace and tilde expansion,
/// comments and assignments. A template value holding one could run commands
/// or pass words the user never wrote, so it is refused. Whitespace and
/// control characters, which split words or end the command, are refused too.
const SHELL_SIGNIFICANT_CHARACTERS: &[char] = &[
    '`', '$', ';', '&', '|', '<', '>', '(', ')', '\\', '"', '\'', '~', '*', '?', '[', ']', '{',
    '}', '#', '=',
];

const ENVIRONMENT_PREFIX: &str = "GLAB_TUI_";

/// The built-in action that takes `event` on `tab`'s list view before any
/// custom binding is consulted.
fn builtin_action(keybindings: &Keymap, tab: Tab, event: &KeyPress) -> Option<Action> {
    [
        KeyContext::Global,
        KeyContext::Tab(tab),
        KeyContext::ListView,
    ]
    .into_iter()
    .find_map(|context| keybindings.resolve(context, event))
}

fn limited_to(keybindings: &Keymap, place: &Place) -> Keymap {
    let mut keybindings = keybindings.clone();
    keybindings.limit_to(place);
    keybindings
}

pub fn bound_command<'a>(app: &'a App, event: &KeyPress) -> Option<&'a CustomCommand> {
    let place = app.place();
    let keybindings = limited_to(&app.config.keybindings, &place);
    app.custom_commands
        .bound(&keybindings, &place, app.active_tab, event)
}

/// The commands a keypress on the active tab can run, pane-specific ones
/// first.
pub fn runnable_commands(app: &App) -> Vec<&CustomCommand> {
    let place = app.place();
    let keybindings = limited_to(&app.config.keybindings, &place);
    app.custom_commands
        .runnable(&keybindings, &place, app.active_tab)
}

/// The built-in action that takes `event` in the diff view before any custom
/// binding.
fn diff_view_action(config: &Config, event: &KeyPress) -> Option<Action> {
    DIFF_VIEW_GLOBAL_ACTIONS
        .iter()
        .copied()
        .find(|action| config.keybindings.matches(*action, event))
        .or_else(|| config.keybindings.resolve(KeyContext::DiffView, event))
}

/// The pane a custom keybinding table belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPane {
    Universal,
    Issues,
    MergeRequests,
    Pipelines,
    Jobs,
    Branches,
    /// The MR/PR diff view, which is not a tab.
    Diff,
}

impl CommandPane {
    /// Pane-specific tables first: on a shared key the more specific binding
    /// wins over a universal one.
    const LOOKUP_ORDER: [CommandPane; 7] = [
        CommandPane::Issues,
        CommandPane::MergeRequests,
        CommandPane::Pipelines,
        CommandPane::Jobs,
        CommandPane::Branches,
        CommandPane::Diff,
        CommandPane::Universal,
    ];

    pub fn config_table(self) -> &'static str {
        match self {
            CommandPane::Universal => "custom_keybindings.universal",
            CommandPane::Issues => "custom_keybindings.issues",
            CommandPane::MergeRequests => "custom_keybindings.mrs",
            CommandPane::Pipelines => "custom_keybindings.pipelines",
            CommandPane::Jobs => "custom_keybindings.jobs",
            CommandPane::Branches => "custom_keybindings.branches",
            CommandPane::Diff => "custom_keybindings.diff",
        }
    }

    /// The `{{.Name}}` arguments a command in this pane can reference.
    pub fn template_arguments(self) -> &'static [&'static str] {
        match self {
            CommandPane::Universal => &["RepoName", "RepoPath"],
            CommandPane::Issues => &[
                "RepoName",
                "RepoPath",
                "IssueNumber",
                "IssueTitle",
                "Author",
            ],
            CommandPane::MergeRequests => &[
                "RepoName",
                "RepoPath",
                "PrNumber",
                "HeadRefName",
                "BaseRefName",
                "Author",
            ],
            CommandPane::Pipelines => &["RepoName", "RepoPath", "PipelineId", "Ref", "Sha"],
            CommandPane::Jobs => &[
                "RepoName", "RepoPath", "JobId", "JobName", "Stage", "Status",
            ],
            CommandPane::Branches => &["RepoName", "RepoPath", "BranchName", "CommitSha"],
            CommandPane::Diff => &[
                "RepoName",
                "RepoPath",
                "PrNumber",
                "HeadRefName",
                "BaseRefName",
                "Author",
                "FilePath",
                "LineNumber",
            ],
        }
    }

    /// Whether this pane's commands run from `tab`'s list view on a backend
    /// with `capabilities`. All but the universal ones act on a row, so their
    /// tab has to be listable.
    fn applies_to(self, tab: Tab, capabilities: Capabilities) -> bool {
        let own_tab = match self {
            CommandPane::Universal => return true,
            CommandPane::Issues => Tab::Issues,
            CommandPane::MergeRequests => Tab::MergeRequests,
            CommandPane::Pipelines => Tab::Pipelines,
            CommandPane::Jobs => Tab::Jobs,
            CommandPane::Branches => Tab::Branches,
            CommandPane::Diff => return false,
        };
        tab == own_tab && tab.is_listable_with(capabilities)
    }

    fn bindings(self, config: &Config) -> &[CustomKeybinding] {
        let tables = &config.custom_keybindings;
        match self {
            CommandPane::Universal => &tables.universal,
            CommandPane::Issues => &tables.issues,
            CommandPane::MergeRequests => &tables.mrs,
            CommandPane::Pipelines => &tables.pipelines,
            CommandPane::Jobs => &tables.jobs,
            CommandPane::Branches => &tables.branches,
            CommandPane::Diff => &tables.diff,
        }
    }
}

/// A validated custom keybinding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCommand {
    pub pane: CommandPane,
    pub key: String,
    pub name: Option<String>,
    pub command: String,
    pub background: bool,
}

impl CustomCommand {
    /// What the help modal and error messages call this command.
    pub fn label(&self) -> &str {
        self.name
            .as_deref()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.command)
    }
}

/// A config entry that is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigProblem {
    /// Which entry: its table, position and key.
    pub binding: String,
    pub problem: String,
}

#[derive(Debug, Clone, Default)]
pub struct CustomCommands {
    commands: Vec<CustomCommand>,
}

impl CustomCommands {
    /// Validates every custom keybinding in `config`, keeping the usable ones
    /// and describing every entry that is dropped.
    pub fn load(config: &Config) -> (Self, Vec<ConfigProblem>) {
        let mut commands: Vec<CustomCommand> = Vec::new();
        let mut problems: Vec<ConfigProblem> = config
            .custom_keybindings
            .unsupported_panes
            .keys()
            .map(|pane| ConfigProblem {
                binding: format!("[custom_keybindings.{pane}]"),
                problem:
                    "unsupported pane; use universal, issues, mrs, pipelines, jobs, branches or diff"
                        .to_string(),
            })
            .collect();

        for pane in CommandPane::LOOKUP_ORDER {
            for (index, binding) in pane.bindings(config).iter().enumerate() {
                let description = format!(
                    "[{}] entry {} (key \"{}\")",
                    pane.config_table(),
                    index + 1,
                    binding.key
                );
                match validate(config, pane, binding, &commands) {
                    Ok(command) => commands.push(command),
                    Err(problem) => problems.push(ConfigProblem {
                        binding: description,
                        problem,
                    }),
                }
            }
        }
        (Self { commands }, problems)
    }

    /// The command `event` runs on `tab` in `place`, which `keybindings` are
    /// limited to.
    fn bound(
        &self,
        keybindings: &Keymap,
        place: &Place,
        tab: Tab,
        event: &KeyPress,
    ) -> Option<&CustomCommand> {
        if builtin_action(keybindings, tab, event).is_some() {
            return None;
        }
        self.commands.iter().find(|command| {
            command.pane.applies_to(tab, place.capabilities())
                && keybinding_matches(&command.key, event)
        })
    }

    fn runnable(&self, keybindings: &Keymap, place: &Place, tab: Tab) -> Vec<&CustomCommand> {
        self.commands
            .iter()
            .filter(|command| {
                binding_key_event(&command.key)
                    .and_then(|event| self.bound(keybindings, place, tab, &KeyPress::Key(event)))
                    .is_some_and(|bound| std::ptr::eq(bound, *command))
            })
            .collect()
    }

    /// The diff-view command `event` runs, if a custom binding claims it.
    pub fn find_in_diff(&self, event: &KeyPress) -> Option<&CustomCommand> {
        self.in_diff()
            .find(|command| keybinding_matches(&command.key, event))
    }

    /// Commands a keypress in the diff view can run.
    pub fn in_diff(&self) -> impl Iterator<Item = &CustomCommand> {
        self.commands
            .iter()
            .filter(|command| command.pane == CommandPane::Diff)
    }
}

/// Checks one entry, returning the command or why it is dropped.
fn validate(
    config: &Config,
    pane: CommandPane,
    binding: &CustomKeybinding,
    accepted: &[CustomCommand],
) -> Result<CustomCommand, String> {
    if binding.key.trim().is_empty() {
        return Err("missing `key`".to_string());
    }
    if binding.command.trim().is_empty() {
        return Err("missing `command`".to_string());
    }
    let event = binding_key_event(&binding.key)
        .map(KeyPress::Key)
        .ok_or_else(|| format!("\"{}\" is not a key glab-tui can bind", binding.key))?;
    for argument in template_argument_names(&binding.command)? {
        if !pane.template_arguments().contains(&argument) {
            return Err(format!(
                "{{{{.{argument}}}}} is not available in {}; use {}",
                pane.config_table(),
                pane.template_arguments().join(", ")
            ));
        }
    }
    if accepted
        .iter()
        .any(|command| command.pane == pane && keybinding_matches(&command.key, &event))
    {
        return Err("an earlier entry in the same table already binds this key".to_string());
    }

    let command = CustomCommand {
        pane,
        key: binding.key.clone(),
        name: binding.name.clone(),
        command: binding.command.clone(),
        background: binding.background,
    };
    let takers = if pane == CommandPane::Diff {
        diff_view_action(config, &event).map(|action| vec![action])
    } else {
        builtins_taking_everywhere(config, pane, &event)
    };
    match takers {
        Some(actions) => {
            let config_keys: Vec<String> = actions.into_iter().map(Action::config_key).collect();
            Err(format!(
                "never runs: {} takes the key first",
                config_keys.join(", ")
            ))
        }
        None => Ok(command),
    }
}

/// The built-in actions that take `event` on every host, in every scope and on
/// every tab a command of `pane` applies to, or `None` when one of these
/// places leaves the key to the command.
fn builtins_taking_everywhere(
    config: &Config,
    pane: CommandPane,
    event: &KeyPress,
) -> Option<Vec<Action>> {
    let mut actions: Vec<Action> = Vec::new();
    for kind in [BackendKind::GitLab, BackendKind::GitHub] {
        for scope in [
            Scope::Repository(String::new()),
            Scope::Group(String::new()),
        ] {
            let place = Place { kind, scope };
            let keybindings = limited_to(&config.keybindings, &place);
            for tab in Tab::ALL {
                if !pane.applies_to(tab, place.capabilities()) {
                    continue;
                }
                let action = builtin_action(&keybindings, tab, event)?;
                if !actions.contains(&action) {
                    actions.push(action);
                }
            }
        }
    }
    Some(actions)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Segment<'a> {
    Text(&'a str),
    Argument(&'a str),
}

/// Splits a gh-dash style template into literal text and `{{.Name}}`
/// arguments. Only bare arguments are supported, not Go template pipelines.
fn parse_template(template: &str) -> Result<Vec<Segment<'_>>, String> {
    let mut segments = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        if open > 0 {
            segments.push(Segment::Text(&rest[..open]));
        }
        let after_open = &rest[open + 2..];
        let close = after_open
            .find("}}")
            .ok_or_else(|| "a `{{` is never closed with `}}`".to_string())?;
        let expression = after_open[..close].trim();
        let name = expression
            .strip_prefix('.')
            .filter(|name| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .ok_or_else(|| {
                format!(
                    "`{{{{{expression}}}}}` is not supported; only `{{{{.Name}}}}` arguments are"
                )
            })?;
        segments.push(Segment::Argument(name));
        rest = &after_open[close + 2..];
    }
    if !rest.is_empty() {
        segments.push(Segment::Text(rest));
    }
    Ok(segments)
}

/// The argument names a template references, in order of appearance.
pub fn template_argument_names(template: &str) -> Result<Vec<&str>, String> {
    Ok(parse_template(template)?
        .into_iter()
        .filter_map(|segment| match segment {
            Segment::Argument(name) => Some(name),
            Segment::Text(_) => None,
        })
        .collect())
}

/// `HeadRefName` → `GLAB_TUI_HEAD_REF_NAME`.
pub fn environment_variable(argument: &str) -> String {
    let mut name = String::from(ENVIRONMENT_PREFIX);
    for (index, c) in argument.chars().enumerate() {
        if c.is_ascii_uppercase() && index > 0 {
            name.push('_');
        }
        name.push(c.to_ascii_uppercase());
    }
    name
}

/// Template argument values for one keypress. An argument can be known to be
/// unavailable, with the reason shown if the command references it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateValues {
    values: Vec<(&'static str, Result<String, String>)>,
}

impl TemplateValues {
    /// Records `value`; an empty value counts as unavailable.
    pub fn insert(&mut self, argument: &'static str, value: String) {
        let value = if value.is_empty() {
            Err("it is empty for this row".to_string())
        } else {
            Ok(value)
        };
        self.values.push((argument, value));
    }

    pub fn insert_unavailable(&mut self, argument: &'static str, reason: String) {
        self.values.push((argument, Err(reason)));
    }

    fn get(&self, argument: &str) -> Option<&Result<String, String>> {
        self.values
            .iter()
            .find(|(name, _)| *name == argument)
            .map(|(_, value)| value)
    }

    /// `GLAB_TUI_*` variables for every available value. Referencing these
    /// from the shell is safe for any content, unlike template substitution.
    pub fn environment(&self) -> impl Iterator<Item = (String, &str)> {
        self.values.iter().filter_map(|(argument, value)| {
            value
                .as_deref()
                .ok()
                .map(|value| (environment_variable(argument), value))
        })
    }
}

/// Substitutes `values` into `template`. Fails when a referenced argument is
/// unavailable, starts with `-` or `+`, or holds whitespace or a character the
/// shell interprets, since issue titles and branch names are third-party text.
pub fn render(template: &str, values: &TemplateValues) -> Result<String, String> {
    let mut rendered = String::with_capacity(template.len());
    for segment in parse_template(template)? {
        let argument = match segment {
            Segment::Text(text) => {
                rendered.push_str(text);
                continue;
            }
            Segment::Argument(argument) => argument,
        };
        let value = match values.get(argument) {
            Some(Ok(value)) => value,
            Some(Err(reason)) => {
                return Err(format!("{{{{.{argument}}}}} is unavailable: {reason}"));
            }
            None => return Err(format!("{{{{.{argument}}}}} is unavailable here")),
        };
        if let Some(prefix) = value.chars().next().filter(|c| matches!(c, '-' | '+')) {
            return Err(format!(
                "{{{{.{argument}}}}} starts with '{prefix}', so the command could read it as an option; \
                 pass -- \"${}\" in the command instead",
                environment_variable(argument)
            ));
        }
        if let Some(unsafe_char) = value.chars().find(|c| {
            SHELL_SIGNIFICANT_CHARACTERS.contains(c) || c.is_whitespace() || c.is_control()
        }) {
            return Err(format!(
                "{{{{.{argument}}}}} contains {unsafe_char:?}, which the shell would interpret; \
                 use \"${}\" in the command instead",
                environment_variable(argument)
            ));
        }
        rendered.push_str(value);
    }
    Ok(rendered)
}

/// `$SHELL -c <command>`, so pipes, quotes and `&&` behave as typed. Falls
/// back to `sh`, or `cmd /C` on Windows where `SHELL` is normally unset.
pub fn shell_process(command: &str) -> std::process::Command {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.trim().is_empty());
    let (program, flag) = match shell {
        Some(shell) => (shell, "-c"),
        None if cfg!(windows) => ("cmd".to_string(), "/C"),
        None => ("sh".to_string(), "-c"),
    };
    let mut process = std::process::Command::new(program);
    process.arg(flag).arg(command);
    process
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with(custom_keybindings: &str) -> Config {
        let custom: crate::config::CustomKeybindingConfig =
            toml::from_str(custom_keybindings).expect("custom keybindings parse");
        Config {
            custom_keybindings: custom,
            ..Config::default()
        }
    }

    fn key(c: char) -> KeyPress {
        KeyPress::Key(binding_key_event(&c.to_string()).expect("plain character key"))
    }

    /// Lookups on a tab of a GitLab repository with the default keys.
    impl CustomCommands {
        fn find(&self, tab: Tab, event: &KeyPress) -> Option<&CustomCommand> {
            let place = gitlab_repository();
            self.bound(&limited_to(&Keymap::default(), &place), &place, tab, event)
        }

        fn reachable_on(&self, tab: Tab) -> impl Iterator<Item = &CustomCommand> {
            let place = gitlab_repository();
            self.runnable(&limited_to(&Keymap::default(), &place), &place, tab)
                .into_iter()
        }
    }

    fn gitlab_repository() -> Place {
        Place {
            kind: BackendKind::GitLab,
            scope: Scope::default(),
        }
    }

    fn values(pairs: &[(&'static str, &str)]) -> TemplateValues {
        let mut values = TemplateValues::default();
        for (argument, value) in pairs {
            values.insert(argument, value.to_string());
        }
        values
    }

    #[test]
    fn gh_dash_example_config_parses_with_its_prs_table_name() {
        let config: Config = toml::from_str(
            r#"
[[custom_keybindings.prs]]
key = "w"
name = "worktree"
command = "tmux new-window -c {{.RepoPath}} 'lazyworktree create --from-pr {{.PrNumber}}'"

[[custom_keybindings.universal]]
key = "L"
command = "cd {{.RepoPath}} && lazygit"
"#,
        )
        .expect("gh-dash style config parses");

        assert_eq!(config.custom_keybindings.mrs.len(), 1);
        assert_eq!(
            config.custom_keybindings.mrs[0].name.as_deref(),
            Some("worktree")
        );
        assert_eq!(
            config.custom_keybindings.universal[0].command,
            "cd {{.RepoPath}} && lazygit"
        );
    }

    /// One malformed entry must not throw away the rest of the config, which
    /// is what a hard deserialization error does in `Config::load`.
    #[test]
    fn entry_without_command_still_parses_and_is_reported() {
        let config: Config = toml::from_str(
            r#"
page_size = 42
[[custom_keybindings.mrs]]
key = "w"
"#,
        )
        .expect("entry missing `command` still parses");
        assert_eq!(config.page_size, 42);

        let (commands, problems) = CustomCommands::load(&config);
        assert_eq!(commands.reachable_on(Tab::MergeRequests).count(), 0);
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].problem, "missing `command`");
        assert!(problems[0].binding.contains("custom_keybindings.mrs"));
    }

    #[test]
    fn issue_examples_load_and_run_on_their_tabs() {
        let config = config_with(
            r#"
[[mrs]]
key = "w"
command = "tmux new-window -c {{.RepoPath}} 'lazyworktree create --from-pr {{.PrNumber}}'"
[[mrs]]
key = "C"
name = "review in editor"
command = "nvim -c ':DiffviewOpen {{.BaseRefName}}...{{.HeadRefName}}'"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);
        assert_eq!(problems, vec![]);

        let worktree = commands
            .find(Tab::MergeRequests, &key('w'))
            .expect("w on MRs");
        assert_eq!(
            worktree.label(),
            worktree.command,
            "no name falls back to the command"
        );
        let review = commands
            .find(Tab::MergeRequests, &key('C'))
            .expect("C on MRs");
        assert_eq!(review.label(), "review in editor");
        assert!(
            commands.find(Tab::Issues, &key('w')).is_none(),
            "an mrs binding must not fire on the Issues tab"
        );
    }

    /// The issue's own universal `g` example collides with `jump_to_id`,
    /// which is matched first, so it is reported instead of silently dead.
    #[test]
    fn binding_shadowed_by_a_builtin_everywhere_is_dropped_and_reported() {
        let config = config_with(
            r#"
[[universal]]
key = "g"
command = "cd {{.RepoPath}} && lazygit"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert!(commands.find(Tab::Pipelines, &key('g')).is_none());
        assert_eq!(problems.len(), 1);
        assert_eq!(
            problems[0].problem,
            "never runs: keybindings.global.jump_to_id takes the key first"
        );
    }

    #[test]
    fn remapping_the_builtin_frees_its_key_for_a_custom_binding() {
        let mut config = config_with(
            r#"
[[universal]]
key = "g"
command = "lazygit"
"#,
        );
        config.keybindings.set(Action::GlobalJumpToId, &["Ctrl+j"]);

        let (commands, problems) = CustomCommands::load(&config);
        assert_eq!(problems, vec![]);
        let place = gitlab_repository();
        let keybindings = limited_to(&config.keybindings, &place);
        assert!(
            commands
                .bound(&keybindings, &place, Tab::Pipelines, &key('g'))
                .is_some()
        );
    }

    #[test]
    fn hardwired_list_keys_shadow_custom_bindings() {
        let config = config_with(
            r#"
[[issues]]
key = "j"
command = "true"
[[mrs]]
key = "D"
command = "true"
"#,
        );
        let (_, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "never runs: keybindings.list.next_row takes the key first",
                "never runs: keybindings.mrs.view_diff takes the key first",
            ]
        );
    }

    #[test]
    fn jobs_binding_runs_only_on_the_jobs_tab_and_yields_to_its_builtins() {
        let config = config_with(
            r#"
[[jobs]]
key = "L"
command = "echo {{.JobId}} {{.Stage}}"
[[jobs]]
key = "E"
command = "true"
[[jobs]]
key = "X"
command = "echo {{.PrNumber}}"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "never runs: keybindings.jobs.jump_to_failure takes the key first",
                "{{.PrNumber}} is not available in custom_keybindings.jobs; \
                 use RepoName, RepoPath, JobId, JobName, Stage, Status",
            ]
        );
        assert!(commands.find(Tab::Jobs, &key('L')).is_some());
        assert!(commands.find(Tab::Pipelines, &key('L')).is_none());
    }

    #[test]
    fn modified_spelling_of_a_list_key_runs_the_custom_binding() {
        let config = config_with(
            r#"
[[universal]]
key = "Ctrl+q"
command = "true"
[[universal]]
key = "Alt+k"
command = "true"
[[universal]]
key = "Alt+r"
command = "true"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert_eq!(problems, vec![]);
        for binding in ["Ctrl+q", "Alt+k", "Alt+r"] {
            let press = KeyPress::Key(binding_key_event(binding).expect("bindable"));
            assert_eq!(
                commands
                    .find(Tab::Pipelines, &press)
                    .map(|command| command.key.as_str()),
                Some(binding)
            );
        }
    }

    #[test]
    fn universal_binding_shadowed_on_some_tabs_still_runs_on_the_others() {
        let config = config_with(
            r#"
[[universal]]
key = "e"
command = "true"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert!(commands.find(Tab::Pipelines, &key('e')).is_some());
        assert!(commands.find(Tab::Issues, &key('e')).is_none());
        assert_eq!(problems, vec![]);
    }

    /// `f` on Jobs follows the log on GitLab and opens the search on GitHub.
    #[test]
    fn a_binding_taken_by_another_action_on_each_host_names_both() {
        let config = config_with("[[jobs]]\nkey = \"f\"\ncommand = \"true\"\n");
        let (_, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "never runs: keybindings.jobs.toggle_trace_follow, keybindings.list.search takes the key first"
            ]
        );
    }

    #[test]
    fn pane_binding_wins_over_a_universal_one_on_the_same_key() {
        let config = config_with(
            r#"
[[universal]]
key = "x"
command = "universal"
[[issues]]
key = "x"
command = "issues"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert_eq!(problems, vec![], "a per-pane override is not a mistake");
        assert_eq!(
            commands.find(Tab::Issues, &key('x')).unwrap().command,
            "issues"
        );
        assert_eq!(
            commands.find(Tab::Pipelines, &key('x')).unwrap().command,
            "universal"
        );
        assert_eq!(
            commands.reachable_on(Tab::Issues).count(),
            1,
            "help must not list the shadowed universal binding on Issues"
        );
    }

    #[test]
    fn invalid_entries_are_dropped_with_the_reason() {
        let config = config_with(
            r#"
[[issues]]
key = ""
command = "true"
[[issues]]
key = "gg"
command = "true"
[[issues]]
key = "x"
command = "echo {{.PrNumber}}"
[[issues]]
key = "z"
command = "echo {{ .IssueTitle | upper }}"
[[issues]]
key = "Z"
command = "echo one"
[[issues]]
key = "Z"
command = "echo two"
[[runners]]
key = "p"
command = "true"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "unsupported pane; use universal, issues, mrs, pipelines, jobs, branches or diff",
                "missing `key`",
                "\"gg\" is not a key glab-tui can bind",
                "{{.PrNumber}} is not available in custom_keybindings.issues; \
                 use RepoName, RepoPath, IssueNumber, IssueTitle, Author",
                "`{{.IssueTitle | upper}}` is not supported; only `{{.Name}}` arguments are",
                "an earlier entry in the same table already binds this key",
            ]
        );
        let kept: Vec<&str> = commands
            .reachable_on(Tab::Issues)
            .map(|c| c.command.as_str())
            .collect();
        assert_eq!(kept, vec!["echo one"]);
    }

    #[test]
    fn diff_bindings_run_only_in_the_diff_view_with_file_arguments() {
        let config = config_with(
            r#"
[[diff]]
key = "S"
command = "nvim +{{.LineNumber}} {{.FilePath}}"
[[mrs]]
key = "O"
command = "nvim {{.FilePath}}"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert!(commands.find_in_diff(&key('S')).is_some());
        assert!(
            commands.find(Tab::MergeRequests, &key('S')).is_none(),
            "a diff binding must not fire on the list view"
        );
        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "{{.FilePath}} is not available in custom_keybindings.mrs; \
                 use RepoName, RepoPath, PrNumber, HeadRefName, BaseRefName, Author"
            ]
        );
    }

    #[test]
    fn pipelines_bindings_run_only_on_the_pipelines_tab_with_pipeline_arguments() {
        let config = config_with(
            r#"
[[pipelines]]
key = "x"
command = "open-ci {{.RepoName}} {{.PipelineId}} {{.Ref}} {{.Sha}}"
[[pipelines]]
key = "z"
command = "echo {{.PrNumber}}"
[[pipelines]]
key = "R"
command = "true"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        assert!(commands.find(Tab::Pipelines, &key('x')).is_some());
        assert!(commands.find(Tab::Jobs, &key('x')).is_none());
        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec![
                "{{.PrNumber}} is not available in custom_keybindings.pipelines; \
                 use RepoName, RepoPath, PipelineId, Ref, Sha",
                "never runs: keybindings.pipelines.retry_failed takes the key first",
            ]
        );
    }

    #[test]
    fn diff_binding_on_a_diff_view_key_is_dropped_but_a_modified_spelling_runs() {
        let config = config_with(
            r#"
[[diff]]
key = "d"
command = "true"
[[diff]]
key = "Alt+d"
command = "true"
[[diff]]
key = "Ctrl+o"
command = "true"
"#,
        );
        let (commands, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec!["never runs: keybindings.diff.toggle_side_by_side takes the key first"]
        );
        assert_eq!(
            commands
                .in_diff()
                .map(|c| c.key.as_str())
                .collect::<Vec<_>>(),
            vec!["Alt+d", "Ctrl+o"]
        );
    }

    /// Some actions whose default key no built-in takes in some host or scope.
    const KEYS_FREE_SOMEWHERE: &[Action] = &[
        Action::IssuesDrillIntoScope,
        Action::MrsRevokeMr,
        Action::MrsDeleteEntity,
        Action::MrsDrillIntoScope,
        Action::MrsRebaseMr,
        Action::MrsViewRelatedPipelines,
        Action::MrsViewStack,
        Action::PipelinesTriggerPipeline,
        Action::PipelinesOpenWorkflow,
        Action::JobsStartJob,
        Action::JobsCancel,
        Action::JobsEnterPipeline,
    ];

    /// Whether some host and scope list `tab` and have no action that takes
    /// `key` from its custom commands.
    fn is_free_somewhere(tab: Tab, key: &str) -> bool {
        let press = KeyPress::Key(binding_key_event(key).expect("bindable key"));
        [BackendKind::GitLab, BackendKind::GitHub]
            .into_iter()
            .flat_map(|kind| {
                [
                    Scope::Repository(String::new()),
                    Scope::Group(String::new()),
                ]
                .map(|scope| Place { kind, scope })
            })
            .filter(|place| tab.is_listable_with(place.capabilities()))
            .any(|place| {
                !Action::ALL.iter().any(|action| {
                    let is_asked = action.context() == KeyContext::Tab(tab)
                        || matches!(action.context(), KeyContext::Global | KeyContext::ListView);
                    is_asked && place.offers(*action) && Keymap::default().matches(*action, &press)
                })
            })
    }

    #[test]
    fn a_custom_binding_is_reported_only_on_a_key_a_builtin_takes_everywhere() {
        for (pane, context) in [
            ("issues", KeyContext::Tab(Tab::Issues)),
            ("mrs", KeyContext::Tab(Tab::MergeRequests)),
            ("pipelines", KeyContext::Tab(Tab::Pipelines)),
            ("jobs", KeyContext::Tab(Tab::Jobs)),
            ("branches", KeyContext::Tab(Tab::Branches)),
            ("diff", KeyContext::DiffView),
        ] {
            for action in Action::in_context(context) {
                for key in action.spec().defaults {
                    let config = config_with(&format!(
                        "[[{pane}]]\nkey = \"{key}\"\ncommand = \"true\"\n"
                    ));
                    let (_, problems) = CustomCommands::load(&config);
                    let is_free = match context {
                        KeyContext::Tab(tab) => is_free_somewhere(tab, key),
                        _ => false,
                    };
                    assert_eq!(
                        problems.is_empty(),
                        is_free,
                        "custom {pane} key {key:?} on {}: {problems:?}",
                        action.config_key()
                    );
                    assert!(
                        is_free || !KEYS_FREE_SOMEWHERE.contains(&action),
                        "{} takes its key everywhere",
                        action.config_key()
                    );
                }
            }
        }
    }

    #[test]
    fn remapping_a_diff_action_frees_its_key_for_a_custom_binding() {
        let mut config = config_with("[[diff]]\nkey = \"d\"\ncommand = \"true\"\n");
        config
            .keybindings
            .set(Action::DiffToggleSideBySide, &["Alt+s"]);

        let (commands, problems) = CustomCommands::load(&config);
        assert_eq!(problems, vec![]);
        assert!(commands.find_in_diff(&key('d')).is_some());
    }

    #[test]
    fn diff_binding_on_a_half_page_key_is_dropped() {
        let config = config_with("[[diff]]\nkey = \"Ctrl+u\"\ncommand = \"true\"\n");
        let (commands, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec!["never runs: keybindings.global.scroll_half_page_up takes the key first"]
        );
        assert_eq!(commands.in_diff().count(), 0);
    }

    /// Whether a `[[diff]]` command bound to `key` runs when `key` is pressed
    /// in a freshly opened diff.
    fn diff_command_runs(key: &str) -> bool {
        let mut app = crate::app::App::default();
        // An empty diff stops a diff command at "the cursor is not on a file",
        // which logs it without starting a shell.
        app.push_modal(crate::app::Modal::Diff(Box::new(
            crate::app::DiffView::new(1, "owner/repo".to_string(), String::new()),
        )));
        app.custom_commands = CustomCommands {
            commands: vec![CustomCommand {
                pane: CommandPane::Diff,
                key: key.to_string(),
                name: None,
                command: "true".to_string(),
                background: false,
            }],
        };
        let press = KeyPress::Key(binding_key_event(key).expect("bindable key"));

        crate::update::update(&mut app, crate::event::Event::KeyPress(press));

        app.terminal_commands.iter().any(|entry| {
            entry
                .command
                .starts_with(crate::app::CUSTOM_COMMAND_LOG_PREFIX)
        })
    }

    #[test]
    fn diff_shadow_report_matches_what_the_key_router_lets_through() {
        let _home = crate::config::isolate_home();
        assert!(
            diff_command_runs("Alt+z"),
            "a free key must reach the command"
        );
        let config = Config::default();
        for action in
            Action::in_context(KeyContext::Global).chain(Action::in_context(KeyContext::DiffView))
        {
            for key in action.spec().defaults {
                let press = KeyPress::Key(binding_key_event(key).expect("bindable default"));
                let is_reported = diff_view_action(&config, &press).is_some();
                assert_eq!(
                    diff_command_runs(key),
                    !is_reported,
                    "{} default {key:?}: the shadow report disagrees with the key router",
                    action.config_key()
                );
            }
        }
    }

    #[test]
    fn diff_binding_on_review_threads_key_is_dropped() {
        let config = config_with("[[diff]]\nkey = \"T\"\ncommand = \"true\"\n");
        let (commands, problems) = CustomCommands::load(&config);

        let reasons: Vec<&str> = problems.iter().map(|p| p.problem.as_str()).collect();
        assert_eq!(
            reasons,
            vec!["never runs: keybindings.diff.review_threads takes the key first"]
        );
        assert_eq!(commands.in_diff().count(), 0);
    }

    /// The documented example must load cleanly with the default built-in
    /// keybindings, or the docs teach a config that reports problems.
    #[test]
    fn documented_example_config_loads_without_problems() {
        let config: Config = toml::from_str(include_str!("../examples/custom-keybindings.toml"))
            .expect("example config parses");
        let (commands, problems) = CustomCommands::load(&config);

        assert_eq!(problems, vec![]);
        assert!(commands.in_diff().count() > 0);
    }

    #[test]
    fn render_substitutes_arguments_with_or_without_inner_spaces() {
        let rendered = render(
            "git worktree add ../pr-{{.PrNumber}} {{ .HeadRefName }} # {{.PrNumber}}",
            &values(&[("PrNumber", "42"), ("HeadRefName", "feature/x-1")]),
        );
        assert_eq!(
            rendered.as_deref(),
            Ok("git worktree add ../pr-42 feature/x-1 # 42")
        );
    }

    #[test]
    fn render_names_the_reason_an_argument_is_unavailable() {
        let mut values = values(&[("Author", "")]);
        values.insert_unavailable("RepoPath", "no local checkout of a/b is known".to_string());

        assert_eq!(
            render("cd {{.RepoPath}}", &values),
            Err("{{.RepoPath}} is unavailable: no local checkout of a/b is known".to_string())
        );
        assert_eq!(
            render("echo {{.Author}}", &values),
            Err("{{.Author}} is unavailable: it is empty for this row".to_string())
        );
        assert_eq!(
            render("echo {{.Author", &values),
            Err("a `{{` is never closed with `}}`".to_string())
        );
    }

    /// A title or a fork's branch name is attacker-controlled text; spliced
    /// raw into `sh -c` it could run commands or pass words the user never
    /// wrote.
    #[test]
    fn render_refuses_values_the_shell_would_interpret() {
        for (hostile, offending) in [
            ("x';rm", "'\\''"),
            ("$(curl)", "'$'"),
            ("`id`", "'`'"),
            ("a&&b", "'&'"),
            ("a\nb", "'\\n'"),
            ("say\"hi\"", "'\"'"),
            ("fix crash", "' '"),
            ("a\tb", "'\\t'"),
            ("~/.ssh/authorized_keys", "'~'"),
            ("*", "'*'"),
            ("file?", "'?'"),
            ("[WIP]", "'['"),
            ("x]", "']'"),
            ("{a,b}", "'{'"),
            ("crash#12", "'#'"),
            ("PATH=/tmp", "'='"),
        ] {
            assert_eq!(
                render("echo {{.IssueTitle}}", &values(&[("IssueTitle", hostile)])),
                Err(format!(
                    "{{{{.IssueTitle}}}} contains {offending}, which the shell would interpret; \
                     use \"$GLAB_TUI_ISSUE_TITLE\" in the command instead"
                )),
                "value {hostile:?}"
            );
        }
    }

    #[test]
    fn render_refuses_values_that_start_like_an_option() {
        for (hostile, prefix) in [
            ("-o", '-'),
            ("--upload-pack=evil", '-'),
            ("-", '-'),
            ("+!make", '+'),
            ("+5", '+'),
        ] {
            assert_eq!(
                render(
                    "some-tool {{.IssueTitle}}",
                    &values(&[("IssueTitle", hostile)])
                ),
                Err(format!(
                    "{{{{.IssueTitle}}}} starts with '{prefix}', so the command could read it as an option; \
                     pass -- \"$GLAB_TUI_ISSUE_TITLE\" in the command instead"
                )),
                "value {hostile:?}"
            );
        }
        assert_eq!(
            render(
                "git switch {{.HeadRefName}}",
                &values(&[("HeadRefName", "fix/crash-12")])
            )
            .as_deref(),
            Ok("git switch fix/crash-12")
        );
    }

    #[test]
    fn environment_exposes_available_values_under_glab_tui_names() {
        let mut values = values(&[("HeadRefName", "feat/a"), ("PrNumber", "7")]);
        values.insert_unavailable("RepoPath", "unknown".to_string());

        let environment: Vec<(String, &str)> = values.environment().collect();
        assert_eq!(
            environment,
            vec![
                ("GLAB_TUI_HEAD_REF_NAME".to_string(), "feat/a"),
                ("GLAB_TUI_PR_NUMBER".to_string(), "7"),
            ]
        );
    }

    #[test]
    fn the_dashboard_key_keeps_a_universal_binding_off_the_dashboard() {
        let config = config_with("[[universal]]\nkey = \"w\"\ncommand = \"true\"\n");
        let (commands, problems) = CustomCommands::load(&config);

        assert_eq!(problems, vec![]);
        assert!(commands.find(Tab::Dashboard, &key('w')).is_none());
        assert!(commands.find(Tab::Issues, &key('w')).is_some());
    }
}
