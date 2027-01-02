//! The glab-tui library. The `glab-tui` binary and the fuzz targets link it, so
//! whatever they call is `pub`.

#![allow(clippy::should_implement_trait, clippy::new_without_default)]

pub mod app;
pub mod backend;
pub mod cli;
pub mod column_order;
pub mod command_log;
pub mod config;
pub mod configure_view;
pub mod custom_commands;
pub mod dashboard;
pub mod desktop_notification;
pub mod domain;
pub mod editor;
pub mod effect;
pub mod entity_editor;
pub mod event;
pub mod fetch;
pub mod form;
pub mod git_helpers;
pub mod handlers;
pub mod keybinding;
pub mod keymap;
pub mod local_checkout;
pub mod notice;
pub mod path_glob;
pub mod people_picker;
pub mod pipeline_descent;
pub mod pipeline_jobs;
pub mod pipeline_watch;
pub mod review_submit;
pub mod scope;
pub mod snippet_drafts;
pub mod snippet_viewer;
pub mod syntax;
pub mod tab;
pub mod tab_fetches;
pub mod templates;
pub mod terminal_appearance;
pub mod ui;
pub mod update;
pub mod utils;
pub mod word_diff;

pub type AppTerminal = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;

pub use editor::*;
pub use entity_editor::*;
pub use fetch::spawn_fetch_repo_attributes;
pub use fetch::{spawn_refresh_active_tab, spawn_refresh_all_tabs};
pub use git_helpers::*;
pub use keybinding::keybinding_matches;
pub use templates::*;
