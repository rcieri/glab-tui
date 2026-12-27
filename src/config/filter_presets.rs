//! `[[filter_presets.<tab>]]`: named views of a list tab (search text, column
//! filters and exclusions, grouping and its order), switched to, saved,
//! renamed and deleted from the filter preset selector
//! (`global.filter_presets`).
//!
//! The search text is the one search bar every tab shares, so switching to a
//! preset replaces the search of every tab. Its column filters, exclusions and
//! grouping are the tab's own. A preset without exclusions clears the active
//! ones.
//!
//! A config file that sets a tab's list replaces the list of every file
//! merged before it, since arrays are not merged. The list in memory is
//! therefore exactly the list of the highest-precedence file setting it, and
//! [`FilterPresets::save`] writes it back there (the global file when no file
//! sets it), so a save never copies one file's presets into another.
//! Deleting a file's last preset leaves `<tab> = []` there when a file
//! merged before it sets the tab's list too, so that list stays hidden and
//! later saves keep going to the same file.
//!
//! A save replaces only the tab's own `[[filter_presets.<tab>]]` tables and
//! keeps the rest of the file as written, comments and key order included.
//! The comments above a preset's table stay with it while it keeps its name.

use crate::custom_commands::ConfigProblem;
use crate::tab::Tab;
use crate::utils::private_fs;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use toml_edit::{Array, ArrayOfTables, Decor, DocumentMut, Item, Table};

const SECTION: &str = "filter_presets";
const RESERVED_NAME_PREFIX: &str = "+";

/// One saved view of a tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterPreset {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub column_filters: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub column_exclusions: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_by_column: Option<String>,
    #[serde(skip_serializing_if = "is_ascending")]
    pub group_ascending: bool,
}

fn is_ascending(ascending: &bool) -> bool {
    *ascending
}

impl Default for FilterPreset {
    fn default() -> Self {
        Self {
            name: String::new(),
            search: String::new(),
            column_filters: BTreeMap::new(),
            column_exclusions: BTreeMap::new(),
            group_by_column: None,
            group_ascending: true,
        }
    }
}

/// Whether [`FilterPresets::upsert`] added a preset or replaced one of the
/// same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Upsert {
    Added,
    Replaced,
}

/// Every tab's presets, keyed by the tab's config name (`Tab::to_str`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FilterPresets(BTreeMap<String, Vec<FilterPreset>>);

impl FilterPresets {
    /// Tabs with a search and column filters to save.
    pub fn supports(tab: Tab) -> bool {
        !matches!(tab, Tab::Dashboard | Tab::Terminal)
    }

    pub fn for_tab(&self, tab: Tab) -> &[FilterPreset] {
        self.0
            .get(tab.to_str())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn find(&self, tab: Tab, name: &str) -> Option<&FilterPreset> {
        self.for_tab(tab).iter().find(|preset| preset.name == name)
    }

    /// Replaces the preset of the same name in place, else appends it.
    pub fn upsert(&mut self, tab: Tab, preset: FilterPreset) -> Upsert {
        let presets = self.0.entry(tab.to_str().to_string()).or_default();
        match presets.iter_mut().find(|saved| saved.name == preset.name) {
            Some(saved) => {
                *saved = preset;
                Upsert::Replaced
            }
            None => {
                presets.push(preset);
                Upsert::Added
            }
        }
    }

    /// Removes the preset `name` of `tab`. False when `tab` has none.
    pub fn remove(&mut self, tab: Tab, name: &str) -> bool {
        let Some(presets) = self.0.get_mut(tab.to_str()) else {
            return false;
        };
        let before = presets.len();
        presets.retain(|preset| preset.name != name);
        presets.len() != before
    }

    /// Renames the preset `from` of `tab` to `to`. False when `tab` has no
    /// preset `from`.
    pub fn rename(&mut self, tab: Tab, from: &str, to: &str) -> bool {
        let preset = self
            .0
            .get_mut(tab.to_str())
            .and_then(|presets| presets.iter_mut().find(|preset| preset.name == from));
        match preset {
            Some(preset) => {
                preset.name = to.to_string();
                true
            }
            None => false,
        }
    }

    /// Whether `name` starts like the picker's own rows (`+ Save current view
    /// as…`, `+ Create "…"`), which the picker tells apart from presets by
    /// their text alone.
    pub fn is_reserved_name(name: &str) -> bool {
        name.starts_with(RESERVED_NAME_PREFIX)
    }

    /// `name` trimmed, or why it cannot name a preset.
    pub fn check_name(name: &str) -> Result<&str, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A filter preset needs a name".to_string());
        }
        if Self::is_reserved_name(name) {
            return Err(format!(
                "Filter preset \"{name}\" starts with \"{RESERVED_NAME_PREFIX}\", which the picker keeps for its own rows"
            ));
        }
        Ok(name)
    }

    /// Tables naming no tab or a tab without filters, and presets the
    /// selector cannot tell apart (a blank, reserved or repeated name).
    pub fn problems(&self) -> Vec<ConfigProblem> {
        let mut problems = Vec::new();
        for (key, presets) in &self.0 {
            let table = format!("[[{SECTION}.{key}]]");
            if !Tab::ALL
                .into_iter()
                .any(|tab| Self::supports(tab) && tab.to_str() == key)
            {
                problems.push(ConfigProblem {
                    binding: table,
                    problem: format!("unknown tab; use {}", supported_tab_names()),
                });
                continue;
            }
            let mut seen = HashSet::new();
            for (index, preset) in presets.iter().enumerate() {
                let binding = format!("{table} #{}", index + 1);
                if preset.name.trim().is_empty() {
                    problems.push(ConfigProblem {
                        binding,
                        problem: "no name; the preset cannot be picked".to_string(),
                    });
                } else if Self::is_reserved_name(&preset.name) {
                    problems.push(ConfigProblem {
                        binding,
                        problem: format!(
                            "name \"{}\" starts with \"{RESERVED_NAME_PREFIX}\", which the picker keeps for its own rows; the preset is not listed",
                            preset.name
                        ),
                    });
                } else if !seen.insert(preset.name.as_str()) {
                    problems.push(ConfigProblem {
                        binding,
                        problem: format!(
                            "name \"{}\" repeats an earlier preset, which is picked instead",
                            preset.name
                        ),
                    });
                }
            }
        }
        problems
    }

    /// Writes `tab`'s presets into the config file they were read from (see
    /// the module doc) and returns that file. A repo-local file that cannot
    /// be read or parsed stops the save instead of being skipped as
    /// `Config::load` skips it: the list may have come from that file, and
    /// the global file would then be overwritten with it. The file written to
    /// must parse, so that it is never replaced by the presets alone.
    pub fn save(&self, tab: Tab) -> anyhow::Result<PathBuf> {
        let pane = tab.to_str();
        let repo_local_paths = super::repo_local_config_paths();
        let mut repo_local = None;
        for (index, path) in repo_local_paths.iter().enumerate().rev() {
            if let Some(file) = read_document(path)?
                && sets_pane(&file, pane)
            {
                repo_local = Some((index, file));
                break;
            }
        }
        let (path, mut file, lower_files) = match repo_local {
            Some((index, file)) => (
                repo_local_paths[index].clone(),
                file,
                Some(&repo_local_paths[..index]),
            ),
            None => {
                let path = super::Config::config_path();
                let file = read_document(&path)?.unwrap_or_default();
                (path, file, None)
            }
        };

        let follows_root_values = file
            .iter()
            .any(|(key, item)| key != SECTION && item.is_value());
        let section = file.entry(SECTION).or_insert_with(|| {
            let mut tables = Table::new();
            tables.set_implicit(true);
            Item::Table(tables)
        });
        if section.is_inline_table() {
            let inline = std::mem::take(section);
            *section = inline.into_table().map_or_else(|item| item, Item::Table);
        }
        let Some(tables) = section.as_table_mut() else {
            anyhow::bail!(
                "{SECTION} in {} is not a table; fix or remove it",
                path.display()
            );
        };
        let presets = self.for_tab(tab);
        if presets.is_empty() {
            if lower_files.is_some_and(|lower| lower_file_sets_pane(lower, pane)) {
                tables.insert(pane, Item::Value(Array::new().into()));
            } else {
                tables.remove(pane);
            }
        } else {
            let mut written = render_presets(pane, presets)?;
            if let Some(Item::ArrayOfTables(saved)) = tables.get(pane) {
                keep_comments(saved, &mut written);
            }
            if let Some(first) = written.get_mut(0)
                && follows_root_values
                && first.decor().prefix().is_none()
            {
                first.decor_mut().set_prefix("\n");
            }
            tables.insert(pane, Item::ArrayOfTables(written));
        }
        if tables.is_empty() {
            file.remove(SECTION);
        }

        private_fs::write(&path, file.to_string())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }
}

/// Whether a file `Config::load` merges before a repo-local file sets
/// `pane`: the global file or one of `lower_repo_local`. Read as leniently
/// as `Config::load` reads them, since an unreadable file sets nothing.
fn lower_file_sets_pane(lower_repo_local: &[PathBuf], pane: &str) -> bool {
    std::iter::once(&super::Config::config_path())
        .chain(lower_repo_local)
        .any(|lower| {
            read_document(lower)
                .ok()
                .flatten()
                .is_some_and(|file| sets_pane(&file, pane))
        })
}

/// `presets` as the `[[filter_presets.<pane>]]` tables of a TOML document,
/// placed wherever the document they are inserted into puts them.
fn render_presets(pane: &str, presets: &[FilterPreset]) -> anyhow::Result<ArrayOfTables> {
    let rendered = toml::to_string(&BTreeMap::from([(
        SECTION,
        BTreeMap::from([(pane, presets)]),
    )]))?;
    let mut document: DocumentMut = rendered.parse()?;
    let Some(Item::ArrayOfTables(mut tables)) = document
        .get_mut(SECTION)
        .and_then(|section| section.get_mut(pane))
        .map(std::mem::take)
    else {
        anyhow::bail!("the presets of {pane} did not render as [[{SECTION}.{pane}]] tables");
    };
    tables.iter_mut().for_each(forget_layout);
    Ok(tables)
}

/// A parsed table keeps its line and spacing in the document it came from,
/// which would sort it among unrelated tables of the document it is moved
/// into and glue it to whatever precedes it there.
fn forget_layout(table: &mut Table) {
    table.set_position(None);
    table.decor_mut().clear();
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(nested) => forget_layout(nested),
            Item::ArrayOfTables(nested) => nested.iter_mut().for_each(forget_layout),
            _ => {}
        }
    }
}

/// Gives each table of `written` the comments that preceded the saved table
/// of the same preset name.
fn keep_comments(saved: &ArrayOfTables, written: &mut ArrayOfTables) {
    let decor_by_name: HashMap<&str, &Decor> = saved
        .iter()
        .filter_map(|table| Some((table.get("name")?.as_str()?, table.decor())))
        .collect();
    for table in written.iter_mut() {
        let decor = table
            .get("name")
            .and_then(Item::as_str)
            .and_then(|name| decor_by_name.get(name));
        if let Some(decor) = decor {
            *table.decor_mut() = (*decor).clone();
        }
    }
}

fn supported_tab_names() -> String {
    Tab::ALL
        .into_iter()
        .filter(|tab| FilterPresets::supports(*tab))
        .map(Tab::to_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// `None` when the file does not exist.
fn read_document(path: &Path) -> anyhow::Result<Option<DocumentMut>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let document = contents.parse().with_context(|| {
        format!(
            "{} does not parse; fix it before saving a filter preset",
            path.display()
        )
    })?;
    Ok(Some(document))
}

fn sets_pane(file: &DocumentMut, pane: &str) -> bool {
    file.get(SECTION)
        .and_then(Item::as_table_like)
        .is_some_and(|tables| tables.contains_key(pane))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, isolate_config};

    fn parse(toml: &str) -> FilterPresets {
        toml::from_str::<Config>(toml).unwrap().filter_presets
    }

    fn preset(name: &str) -> FilterPreset {
        FilterPreset {
            name: name.to_string(),
            ..FilterPreset::default()
        }
    }

    #[test]
    fn presets_are_read_per_tab_with_omitted_fields_defaulted() {
        let presets = parse(
            r#"
[[filter_presets.issues]]
name = "my bugs"
search = "crash"
group_by_column = "State"
group_ascending = false
[filter_presets.issues.column_filters]
Labels = ["bug"]

[[filter_presets.mrs]]
name = "all"
"#,
        );

        assert_eq!(
            presets.for_tab(Tab::Issues),
            [FilterPreset {
                name: "my bugs".to_string(),
                search: "crash".to_string(),
                column_filters: BTreeMap::from([("Labels".to_string(), vec!["bug".to_string()])]),
                column_exclusions: BTreeMap::new(),
                group_by_column: Some("State".to_string()),
                group_ascending: false,
            }]
        );
        assert_eq!(presets.for_tab(Tab::MergeRequests), [preset("all")]);
        assert_eq!(presets.for_tab(Tab::Pipelines), []);
    }

    #[test]
    fn upsert_replaces_a_preset_of_the_same_name_in_place() {
        let mut presets = FilterPresets::default();
        presets.upsert(Tab::Issues, preset("a"));
        presets.upsert(Tab::Issues, preset("b"));
        let replacement = FilterPreset {
            search: "new".to_string(),
            ..preset("a")
        };

        assert_eq!(
            presets.upsert(Tab::Issues, replacement.clone()),
            Upsert::Replaced
        );
        assert_eq!(presets.for_tab(Tab::Issues), [replacement, preset("b")]);
    }

    #[test]
    fn unknown_tabs_blank_reserved_and_repeated_names_are_reported() {
        let presets = parse(
            r#"
[[filter_presets.issue]]
name = "typo"

[[filter_presets.terminal]]
name = "no filters there"

[[filter_presets.mrs]]
name = "mine"
[[filter_presets.mrs]]
name = " "
[[filter_presets.mrs]]
name = "mine"
[[filter_presets.mrs]]
name = "+ Save current view as…"
"#,
        );
        let tabs = "issues, mrs, pipelines, jobs, runners, releases, todos, milestones, \
                    branches, environments, variables";

        assert_eq!(
            presets.problems(),
            vec![
                ConfigProblem {
                    binding: "[[filter_presets.issue]]".to_string(),
                    problem: format!("unknown tab; use {tabs}"),
                },
                ConfigProblem {
                    binding: "[[filter_presets.mrs]] #2".to_string(),
                    problem: "no name; the preset cannot be picked".to_string(),
                },
                ConfigProblem {
                    binding: "[[filter_presets.mrs]] #3".to_string(),
                    problem: "name \"mine\" repeats an earlier preset, which is picked instead"
                        .to_string(),
                },
                ConfigProblem {
                    binding: "[[filter_presets.mrs]] #4".to_string(),
                    problem:
                        "name \"+ Save current view as…\" starts with \"+\", which the picker \
                              keeps for its own rows; the preset is not listed"
                            .to_string(),
                },
                ConfigProblem {
                    binding: "[[filter_presets.terminal]]".to_string(),
                    problem: format!("unknown tab; use {tabs}"),
                },
            ]
        );
    }

    #[test]
    fn saved_presets_survive_a_reload_and_keep_the_rest_of_the_global_file() {
        let _config = isolate_config();
        let path = Config::config_path();
        private_fs::write(&path, "page_size = 42\n").unwrap();
        let mut config = Config::load();
        config.filter_presets.upsert(
            Tab::Issues,
            FilterPreset {
                name: "open bugs".to_string(),
                search: "crash".to_string(),
                column_filters: BTreeMap::from([("State".to_string(), vec!["OPEN".to_string()])]),
                column_exclusions: BTreeMap::from([(
                    "Labels".to_string(),
                    vec!["wontfix".to_string()],
                )]),
                group_by_column: Some("Labels".to_string()),
                group_ascending: false,
            },
        );

        assert_eq!(config.filter_presets.save(Tab::Issues).unwrap(), path);

        let reloaded = Config::load();
        assert_eq!(reloaded.page_size, 42);
        assert_eq!(reloaded.filter_presets, config.filter_presets);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"page_size = 42

[[filter_presets.issues]]
name = "open bugs"
search = "crash"
group_by_column = "Labels"
group_ascending = false

[filter_presets.issues.column_filters]
State = ["OPEN"]

[filter_presets.issues.column_exclusions]
Labels = ["wontfix"]
"#
        );
    }

    #[test]
    fn a_tab_whose_presets_come_from_the_repo_local_file_is_saved_there() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".glab-tui")).unwrap();
        let repo_local = repo.join(".glab-tui").join("config.toml");
        private_fs::write(&repo_local, "[[filter_presets.mrs]]\nname = \"repo\"\n").unwrap();
        let global = Config::config_path();
        private_fs::write(
            &global,
            "[[filter_presets.mrs]]\nname = \"global\"\n\n[[filter_presets.issues]]\nname = \"g\"\n",
        )
        .unwrap();
        let mut config = Config::load();
        config
            .filter_presets
            .upsert(Tab::MergeRequests, preset("new"));
        config.filter_presets.upsert(Tab::Issues, preset("g2"));

        assert_eq!(
            config.filter_presets.save(Tab::MergeRequests).unwrap(),
            repo_local
        );
        assert_eq!(config.filter_presets.save(Tab::Issues).unwrap(), global);

        assert_eq!(
            std::fs::read_to_string(&repo_local).unwrap(),
            "[[filter_presets.mrs]]\nname = \"repo\"\n\n[[filter_presets.mrs]]\nname = \"new\"\n"
        );
        assert_eq!(
            std::fs::read_to_string(&global).unwrap(),
            "[[filter_presets.mrs]]\nname = \"global\"\n\n[[filter_presets.issues]]\nname = \"g\"\n\n[[filter_presets.issues]]\nname = \"g2\"\n"
        );
    }

    #[test]
    fn a_save_keeps_the_comments_and_order_of_the_rest_of_the_file() {
        let _config = isolate_config();
        let path = Config::config_path();
        private_fs::write(
            &path,
            r#"# my settings
theme_preset = "nord" # dark
page_size = 42

# the bugs I triage
[[filter_presets.issues]]
name = "bugs"
search = "crash"

[layout]
nav_position = "top"
"#,
        )
        .unwrap();
        let mut config = Config::load();
        config.filter_presets.upsert(Tab::Issues, preset("new"));

        config.filter_presets.save(Tab::Issues).unwrap();

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"# my settings
theme_preset = "nord" # dark
page_size = 42

# the bugs I triage
[[filter_presets.issues]]
name = "bugs"
search = "crash"

[[filter_presets.issues]]
name = "new"

[layout]
nav_position = "top"
"#
        );
    }

    #[test]
    fn a_global_file_that_does_not_parse_is_left_alone() {
        let _config = isolate_config();
        let path = Config::config_path();
        private_fs::write(&path, "page_size = [\n").unwrap();
        let mut presets = FilterPresets::default();
        presets.upsert(Tab::Issues, preset("a"));

        let error = presets.save(Tab::Issues).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "{} does not parse; fix it before saving a filter preset",
                path.display()
            )
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "page_size = [\n");
    }

    #[test]
    fn a_repo_local_file_that_stops_parsing_keeps_the_save_out_of_the_global_file() {
        let _config = isolate_config();
        let repo = std::env::current_dir().unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".glab-tui")).unwrap();
        let repo_local = repo.join(".glab-tui").join("config.toml");
        private_fs::write(&repo_local, "[[filter_presets.issues]]\nname = \"l\"\n").unwrap();
        let global = Config::config_path();
        private_fs::write(&global, "[[filter_presets.issues]]\nname = \"g\"\n").unwrap();
        let mut config = Config::load();
        private_fs::write(&repo_local, "[[filter_presets.issues]\n").unwrap();
        config.filter_presets.upsert(Tab::Issues, preset("new"));

        let error = config.filter_presets.save(Tab::Issues).unwrap_err();

        assert_eq!(
            error.to_string(),
            format!(
                "{} does not parse; fix it before saving a filter preset",
                repo_local.display()
            )
        );
        assert_eq!(
            std::fs::read_to_string(&global).unwrap(),
            "[[filter_presets.issues]]\nname = \"g\"\n"
        );
    }

    fn repo_local_config(contents: &str) -> PathBuf {
        let repo = std::env::current_dir().unwrap();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join(".glab-tui")).unwrap();
        let path = repo.join(".glab-tui").join("config.toml");
        private_fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn deleting_the_last_preset_of_a_list_shadowing_another_keeps_an_empty_list() {
        let _config = isolate_config();
        let repo_local = repo_local_config("[[filter_presets.issues]]\nname = \"l\"\n");
        let global = Config::config_path();
        private_fs::write(&global, "[[filter_presets.issues]]\nname = \"g\"\n").unwrap();
        let mut config = Config::load();
        config.filter_presets.remove(Tab::Issues, "l");

        assert_eq!(config.filter_presets.save(Tab::Issues).unwrap(), repo_local);
        assert_eq!(
            std::fs::read_to_string(&repo_local).unwrap(),
            "[filter_presets]\nissues = []\n"
        );
        assert_eq!(Config::load().filter_presets.for_tab(Tab::Issues), []);

        config.filter_presets.upsert(Tab::Issues, preset("new"));

        assert_eq!(config.filter_presets.save(Tab::Issues).unwrap(), repo_local);
        assert_eq!(
            std::fs::read_to_string(&global).unwrap(),
            "[[filter_presets.issues]]\nname = \"g\"\n"
        );
    }

    #[test]
    fn deleting_the_last_preset_of_a_list_shadowing_none_drops_its_table() {
        let _config = isolate_config();
        let repo_local =
            repo_local_config("page_size = 42\n\n[[filter_presets.issues]]\nname = \"l\"\n");
        let mut config = Config::load();
        config.filter_presets.remove(Tab::Issues, "l");

        assert_eq!(config.filter_presets.save(Tab::Issues).unwrap(), repo_local);
        assert_eq!(
            std::fs::read_to_string(&repo_local).unwrap(),
            "page_size = 42\n"
        );
    }
}
