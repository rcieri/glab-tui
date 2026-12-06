//! `[[filter_presets.<tab>]]`: named views of a list tab (search text, column
//! filters, grouping and its order), switched to or saved from the filter
//! preset selector (`global.filter_presets`).
//!
//! The search text is the one search bar every tab shares, so switching to a
//! preset replaces the search of every tab. Its column filters and grouping
//! are the tab's own.
//!
//! A config file that sets a tab's list replaces the list of every file
//! merged before it, since arrays are not merged. The list in memory is
//! therefore exactly the list of the highest-precedence file setting it, and
//! [`FilterPresets::save`] writes it back there (the global file when no file
//! sets it), so a save never copies one file's presets into another.

use crate::app::Tab;
use crate::custom_commands::ConfigProblem;
use crate::utils::private_fs;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

const SECTION: &str = "filter_presets";

/// One saved view of a tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterPreset {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub search: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub column_filters: BTreeMap<String, Vec<String>>,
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

    /// Tables naming no tab or a tab without filters, and presets the
    /// selector cannot tell apart (a blank or repeated name).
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
    /// the module doc) and returns that file. Repo-local files that do not
    /// parse are skipped, as `Config::load` skips them. The file written to
    /// must parse, so that it is never replaced by the presets alone.
    pub fn save(&self, tab: Tab) -> anyhow::Result<PathBuf> {
        let pane = tab.to_str();
        let repo_local = super::repo_local_config_paths()
            .into_iter()
            .rev()
            .find_map(|path| {
                let file = read_table(&path).ok().flatten()?;
                sets_pane(&file, pane).then_some((path, file))
            });
        let (path, mut file) = match repo_local {
            Some(found) => found,
            None => {
                let path = super::Config::config_path();
                let file = read_table(&path)?.unwrap_or_default();
                (path, file)
            }
        };

        let presets = self.for_tab(tab);
        let section = file
            .entry(SECTION)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let toml::Value::Table(tables) = section else {
            anyhow::bail!(
                "{SECTION} in {} is not a table; fix or remove it",
                path.display()
            );
        };
        if presets.is_empty() {
            tables.remove(pane);
        } else {
            tables.insert(pane.to_string(), toml::Value::try_from(presets)?);
        }
        if tables.is_empty() {
            file.remove(SECTION);
        }

        private_fs::write(&path, toml::to_string_pretty(&file)?)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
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
fn read_table(path: &Path) -> anyhow::Result<Option<toml::Table>> {
    if !path.exists() {
        return Ok(None);
    }
    let contents =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let table = toml::from_str(&contents).with_context(|| {
        format!(
            "{} does not parse; fix it before saving a filter preset",
            path.display()
        )
    })?;
    Ok(Some(table))
}

fn sets_pane(file: &toml::Table, pane: &str) -> bool {
    file.get(SECTION)
        .and_then(toml::Value::as_table)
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
    fn unknown_tabs_blank_and_repeated_names_are_reported() {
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
"#,
        );
        let tabs = "issues, mrs, pipelines, jobs, runners, releases, todos, milestones, \
                    branches, environments";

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
group_ascending = false
group_by_column = "Labels"
name = "open bugs"
search = "crash"

[filter_presets.issues.column_filters]
State = ["OPEN"]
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
            "[[filter_presets.issues]]\nname = \"g\"\n\n[[filter_presets.issues]]\nname = \"g2\"\n\n[[filter_presets.mrs]]\nname = \"global\"\n"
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
}
