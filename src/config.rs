use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use dirs::home_dir;
use serde::Deserialize;

use crate::cli::{Cli, ViewMode};
use crate::diff::{
    ContextConfig, DiffViewSettings, DEFAULT_MAX_ANCHOR_PREVIEW_LINES,
    DEFAULT_MAX_INLINE_THREAD_ROWS, DEFAULT_SCROLL_LINES, DEFAULT_TAB_WIDTH, HUNK_CONTEXT_ROWS,
};
use crate::error::LumiereError;
use crate::review::agent::AgentHostKind;
use crate::ui::keybindings::{Action, KeyBindingSpec, KeyMap};

const fn default_true() -> bool {
    true
}

const fn default_tab_width() -> usize {
    DEFAULT_TAB_WIDTH
}

const fn default_hunk_context() -> usize {
    HUNK_CONTEXT_ROWS
}

const fn default_sticky_context_max_lines() -> usize {
    5
}

const fn default_scroll_lines() -> usize {
    DEFAULT_SCROLL_LINES
}

const fn default_max_inline_rows() -> usize {
    DEFAULT_MAX_INLINE_THREAD_ROWS
}

const fn default_max_anchor_preview_lines() -> usize {
    DEFAULT_MAX_ANCHOR_PREVIEW_LINES
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    pub view: ViewMode,
    pub wrap: bool,
    #[serde(default = "default_tab_width")]
    pub tab_width: usize,
    #[serde(default = "default_hunk_context")]
    pub hunk_context: usize,
    #[serde(default = "default_true")]
    pub sticky_context: bool,
    #[serde(default = "default_sticky_context_max_lines")]
    pub sticky_context_max_lines: usize,
    #[serde(default = "default_scroll_lines")]
    pub scroll_lines: usize,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            view: ViewMode::Hunks,
            wrap: false,
            tab_width: default_tab_width(),
            hunk_context: default_hunk_context(),
            sticky_context: true,
            sticky_context_max_lines: default_sticky_context_max_lines(),
            scroll_lines: default_scroll_lines(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnnotationsConfig {
    #[serde(default = "default_max_inline_rows")]
    pub max_inline_rows: usize,
    #[serde(default = "default_max_anchor_preview_lines")]
    pub max_anchor_preview_lines: usize,
}

impl Default for AnnotationsConfig {
    fn default() -> Self {
        Self {
            max_inline_rows: default_max_inline_rows(),
            max_anchor_preview_lines: default_max_anchor_preview_lines(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    theme: Option<String>,
    agent_host: Option<AgentHostKind>,
    watch: bool,
    #[serde(default = "default_true")]
    sidebar: bool,
    diff: DiffConfig,
    annotations: AnnotationsConfig,
    keys: BTreeMap<Action, KeyBindingSpec>,
}

impl Default for RawConfig {
    fn default() -> Self {
        Self {
            theme: None,
            agent_host: None,
            watch: false,
            sidebar: true,
            diff: DiffConfig::default(),
            annotations: AnnotationsConfig::default(),
            keys: BTreeMap::new(),
        }
    }
}

/// Settings read from `~/.config/lumiere/config.toml`, or from the file
/// given with `--config`. Command-line flags take precedence.
#[derive(Debug, Clone)]
pub struct LumiereConfig {
    pub theme: Option<String>,
    pub agent_host: Option<AgentHostKind>,
    pub watch: bool,
    pub sidebar: bool,
    pub diff: DiffConfig,
    pub annotations: AnnotationsConfig,
    pub keymap: KeyMap,
}

impl Default for LumiereConfig {
    fn default() -> Self {
        Self {
            theme: None,
            agent_host: None,
            watch: false,
            sidebar: true,
            diff: DiffConfig::default(),
            annotations: AnnotationsConfig::default(),
            keymap: KeyMap::default(),
        }
    }
}

fn default_config_path() -> Option<PathBuf> {
    let path = home_dir()?.join(".config/lumiere/config.toml");
    path.exists().then_some(path)
}

impl LumiereConfig {
    pub fn build(cli: &Cli) -> Result<Self, LumiereError> {
        match cli
            .config
            .as_ref()
            .map(PathBuf::from)
            .or_else(default_config_path)
        {
            Some(path) => {
                let contents = fs::read_to_string(path)?;
                Self::parse_toml(&contents)
            }
            None => Ok(Self::default()),
        }
    }

    pub fn parse_toml(contents: &str) -> Result<Self, LumiereError> {
        let raw: RawConfig = toml::from_str(contents)
            .map_err(|error| LumiereError::InvalidConfiguration(error.to_string()))?;

        if raw.diff.tab_width == 0 {
            return Err(LumiereError::InvalidConfiguration(
                "diff.tab_width must be at least 1".to_string(),
            ));
        }
        if raw.diff.scroll_lines == 0 {
            return Err(LumiereError::InvalidConfiguration(
                "diff.scroll_lines must be at least 1".to_string(),
            ));
        }
        if raw.annotations.max_inline_rows < 3 {
            return Err(LumiereError::InvalidConfiguration(
                "annotations.max_inline_rows must be at least 3".to_string(),
            ));
        }

        let keymap =
            KeyMap::with_overrides(&raw.keys).map_err(LumiereError::InvalidConfiguration)?;

        Ok(Self {
            theme: raw.theme,
            agent_host: raw.agent_host,
            watch: raw.watch,
            sidebar: raw.sidebar,
            diff: raw.diff,
            annotations: raw.annotations,
            keymap,
        })
    }

    pub fn diff_view_settings(
        &self,
        wrap_cli: bool,
        view_cli: Option<ViewMode>,
    ) -> DiffViewSettings {
        DiffViewSettings {
            context: ContextConfig {
                enabled: self.diff.sticky_context,
                max_lines: self.diff.sticky_context_max_lines,
            },
            tab_width: self.diff.tab_width,
            hunk_context: self.diff.hunk_context,
            wrap: wrap_cli || self.diff.wrap,
            hunks_only: view_cli.unwrap_or(self.diff.view) != ViewMode::Full,
            scroll_lines: self.diff.scroll_lines,
            max_inline_thread_rows: self.annotations.max_inline_rows,
            max_anchor_preview_lines: self.annotations.max_anchor_preview_lines,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use super::*;

    fn build_from(config_file: &Path) -> Result<LumiereConfig, LumiereError> {
        let config_file = config_file.to_str().expect("utf-8 path");
        let cli = Cli::try_parse_from(["lumiere", "--config", config_file, "diff"]).expect("cli");
        LumiereConfig::build(&cli)
    }

    #[test]
    fn test_toml_settings_load_all_sections_and_defaults() {
        let directory = tempfile::tempdir().expect("temp dir");
        let settings_file = directory.path().join("config.toml");

        fs::write(
            &settings_file,
            r#"
theme = "nord"
agent_host = "herdr"
watch = true
sidebar = false

[diff]
view = "full"
wrap = true
tab_width = 2
hunk_context = 5
sticky_context = false
sticky_context_max_lines = 8
scroll_lines = 6

[annotations]
max_inline_rows = 16
max_anchor_preview_lines = 4

[keys]
compare = "B"
next_file = ["}", "alt+down"]
"#,
        )
        .expect("write settings");

        let config = build_from(&settings_file).expect("settings load");
        assert_eq!(config.theme.as_deref(), Some("nord"));
        assert_eq!(config.agent_host, Some(AgentHostKind::Herdr));
        assert!(config.watch);
        assert!(!config.sidebar);

        let view = config.diff_view_settings(false, None);
        assert!(!view.hunks_only);
        assert!(view.wrap);
        assert_eq!(view.tab_width, 2);
        assert_eq!(view.hunk_context, 5);
        assert!(!view.context.enabled);
        assert_eq!(view.context.max_lines, 8);
        assert_eq!(view.scroll_lines, 6);
        assert_eq!(view.max_inline_thread_rows, 16);
        assert_eq!(view.max_anchor_preview_lines, 4);

        let mut pending = None;
        assert_eq!(
            config.keymap.resolve(
                &mut pending,
                KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT)
            ),
            Some(Action::Compare)
        );

        fs::write(&settings_file, "").expect("write empty settings");
        let empty = build_from(&settings_file).expect("empty settings load");
        assert_eq!(empty.theme, None);
        assert_eq!(empty.agent_host, None);
        assert!(!empty.watch);
        assert!(empty.sidebar);
        assert_eq!(
            empty.diff_view_settings(false, None),
            DiffViewSettings::default()
        );
    }

    #[test]
    fn test_toml_supports_agent_host_aliases() {
        for (raw, expected) in [
            ("herdr-core", AgentHostKind::HerdrCore),
            ("hc", AgentHostKind::HerdrCore),
            ("tmux", AgentHostKind::Tmux),
            ("zellij", AgentHostKind::Zellij),
            ("cmux", AgentHostKind::Cmux),
            ("kitty", AgentHostKind::Kitty),
            ("iterm2", AgentHostKind::Iterm2),
            ("rex", AgentHostKind::Rex),
            ("none", AgentHostKind::None),
        ] {
            let parsed = LumiereConfig::parse_toml(&format!("agent_host = \"{raw}\"")).expect(raw);
            assert_eq!(parsed.agent_host, Some(expected));
        }
    }

    #[test]
    fn test_toml_rejects_unknown_fields_bad_values_and_invalid_keys() {
        for bad in [
            "wraap = true",
            "[diff]\nunknown_option = 1",
            "[annotations]\nunknown_option = 1",
            "[keys]\nnonexistent_action = \"x\"",
            "[keys]\ncompare = \"not-a-key\"",
            "[keys]\ncompare = \"b\"\nrefresh = \"b\"",
            "agent_host = \"invalid\"",
            "[diff]\nview = \"unified\"",
            "[diff]\ntab_width = 0",
            "[diff]\nscroll_lines = 0",
            "[annotations]\nmax_inline_rows = 2",
            "not = [valid toml",
        ] {
            assert!(
                matches!(
                    LumiereConfig::parse_toml(bad),
                    Err(LumiereError::InvalidConfiguration(_))
                ),
                "expected InvalidConfiguration for:\n{bad}"
            );
        }

        let directory = tempfile::tempdir().expect("temp dir");
        assert!(matches!(
            build_from(&directory.path().join("missing.toml")),
            Err(LumiereError::IoError(_))
        ));
    }
}
