use std::fs;
use std::path::PathBuf;

use dirs::home_dir;
use serde::Deserialize;

use crate::cli::{Cli, LayoutMode, ViewMode};
use crate::diff::{DiffLayout, DiffSettings, DEFAULT_TAB_WIDTH, HUNK_CONTEXT_ROWS};
use crate::error::LumiereError;
use crate::projection::{CargoTargetMode, ImpactMode};
use crate::review::agent::{AgentHostKind, HeadlessPermissions};

pub const DEFAULT_SCROLL_LINES: usize = 3;
pub const DEFAULT_MAX_INLINE_THREAD_ROWS: usize = 10;
pub const DEFAULT_MAX_ANCHOR_PREVIEW_LINES: usize = 8;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DiffConfig {
    pub view: ViewMode,
    pub layout: LayoutMode,
    pub wrap: bool,
    pub tab_width: usize,
    pub hunk_context: usize,
    pub sticky_context: bool,
    pub sticky_context_max_lines: usize,
    pub scroll_lines: usize,
}

impl Default for DiffConfig {
    fn default() -> Self {
        Self {
            view: ViewMode::Hunks,
            layout: LayoutMode::Auto,
            wrap: false,
            tab_width: DEFAULT_TAB_WIDTH,
            hunk_context: HUNK_CONTEXT_ROWS,
            sticky_context: true,
            sticky_context_max_lines: 5,
            scroll_lines: DEFAULT_SCROLL_LINES,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnnotationsConfig {
    pub max_inline_rows: usize,
    pub max_anchor_preview_lines: usize,
}

impl Default for AnnotationsConfig {
    fn default() -> Self {
        Self {
            max_inline_rows: DEFAULT_MAX_INLINE_THREAD_ROWS,
            max_anchor_preview_lines: DEFAULT_MAX_ANCHOR_PREVIEW_LINES,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub headless_permissions: HeadlessPermissions,
    pub headless_agy: bool,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ImpactProjectionConfig {
    pub enabled: bool,
    pub mode: ImpactMode,
    pub cargo_target: CargoTargetMode,
    pub indexer: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectionsConfig {
    pub impact: ImpactProjectionConfig,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawConfig {
    theme: Option<String>,
    agent_host: Option<AgentHostKind>,
    watch: bool,
    sidebar: bool,
    diff: DiffConfig,
    annotations: AnnotationsConfig,
    agent: AgentConfig,
    projections: ProjectionsConfig,
    keys: toml::Table,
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
            agent: AgentConfig::default(),
            projections: ProjectionsConfig::default(),
            keys: toml::Table::new(),
        }
    }
}

/// UI-agnostic settings read from `~/.config/lumiere/config.toml` or `--config`.
/// TUI-specific sections (`theme` preset validation and `[keys]`) are parsed by `ui`.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    pub theme: Option<String>,
    pub agent_host: Option<AgentHostKind>,
    pub watch: bool,
    pub sidebar: bool,
    pub diff: DiffConfig,
    pub annotations: AnnotationsConfig,
    pub agent: AgentConfig,
    pub projections: ProjectionsConfig,
    pub raw_keys: toml::Table,
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            theme: None,
            agent_host: None,
            watch: false,
            sidebar: true,
            diff: DiffConfig::default(),
            annotations: AnnotationsConfig::default(),
            agent: AgentConfig::default(),
            projections: ProjectionsConfig::default(),
            raw_keys: toml::Table::new(),
        }
    }
}

fn default_config_path() -> Option<PathBuf> {
    let path = home_dir()?.join(".config/lumiere/config.toml");
    path.exists().then_some(path)
}

impl CoreConfig {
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
        if let Some(indexer) = &raw.projections.impact.indexer {
            if indexer.is_empty() || indexer[0].trim().is_empty() {
                return Err(LumiereError::InvalidConfiguration(
                    "projections.impact.indexer must specify a command".to_string(),
                ));
            }
        }

        Ok(Self {
            theme: raw.theme,
            agent_host: raw.agent_host,
            watch: raw.watch,
            sidebar: raw.sidebar,
            diff: raw.diff,
            annotations: raw.annotations,
            agent: raw.agent,
            projections: raw.projections,
            raw_keys: raw.keys,
        })
    }

    pub fn diff_settings(&self, view_cli: Option<ViewMode>) -> DiffSettings {
        DiffSettings {
            tab_width: self.diff.tab_width,
            hunk_context: self.diff.hunk_context,
            hunks_only: view_cli.unwrap_or(self.diff.view) != ViewMode::Full,
        }
    }

    pub fn diff_layout(&self, layout_cli: Option<LayoutMode>) -> DiffLayout {
        match layout_cli.unwrap_or(self.diff.layout) {
            LayoutMode::Auto => DiffLayout::Auto,
            LayoutMode::Split => DiffLayout::Split,
            LayoutMode::Unified => DiffLayout::Unified,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::*;

    fn build_from(config_file: &Path) -> Result<CoreConfig, LumiereError> {
        let config_file = config_file.to_str().expect("utf-8 path");
        let cli = Cli::try_parse_from(["lumiere", "--config", config_file, "diff"]).expect("cli");
        CoreConfig::build(&cli)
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

[agent]
headless_permissions = "read-only"
headless_agy = true

[projections.impact]
enabled = true
mode = "full"
cargo_target = "cache"
indexer = ["rust-analyzer", "scip", ".", "--output", "{output}"]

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
        assert!(config.diff.wrap);
        assert!(!config.diff.sticky_context);
        assert_eq!(config.diff.sticky_context_max_lines, 8);
        assert_eq!(config.diff.scroll_lines, 6);
        assert_eq!(config.annotations.max_inline_rows, 16);
        assert_eq!(config.annotations.max_anchor_preview_lines, 4);
        assert_eq!(
            config.agent.headless_permissions,
            HeadlessPermissions::ReadOnly
        );
        assert!(config.agent.headless_agy);
        assert!(config.projections.impact.enabled);
        assert_eq!(config.projections.impact.mode, ImpactMode::Full);
        assert_eq!(
            config.projections.impact.cargo_target,
            CargoTargetMode::Cache
        );
        assert_eq!(
            config.projections.impact.indexer.as_deref(),
            Some(
                [
                    "rust-analyzer".to_owned(),
                    "scip".to_owned(),
                    ".".to_owned(),
                    "--output".to_owned(),
                    "{output}".to_owned(),
                ]
                .as_slice()
            )
        );
        assert_eq!(config.raw_keys.len(), 2);

        let diff = config.diff_settings(None);
        assert!(!diff.hunks_only);
        assert_eq!(diff.tab_width, 2);
        assert_eq!(diff.hunk_context, 5);

        let cli_overridden = config.diff_settings(Some(ViewMode::Hunks));
        assert!(cli_overridden.hunks_only);

        fs::write(&settings_file, "").expect("write empty settings");
        let empty = build_from(&settings_file).expect("empty settings load");
        assert_eq!(empty.theme, None);
        assert_eq!(empty.agent_host, None);
        assert!(!empty.watch);
        assert!(empty.sidebar);
        assert_eq!(empty.agent.headless_permissions, HeadlessPermissions::Auto);
        assert!(!empty.agent.headless_agy);
        assert!(!empty.projections.impact.enabled);
        assert_eq!(empty.projections.impact.mode, ImpactMode::Fast);
        assert_eq!(empty.projections.impact.cargo_target, CargoTargetMode::Repo);
        assert_eq!(empty.projections.impact.indexer, None);
        assert_eq!(empty.diff_settings(None), DiffSettings::default());
    }

    #[test]
    fn test_toml_diff_layout_defaults_and_cli_override() {
        let default_cfg = CoreConfig::parse_toml("").expect("empty config");
        assert_eq!(default_cfg.diff.layout, LayoutMode::Auto);
        assert_eq!(default_cfg.diff_layout(None), DiffLayout::Auto);

        let unified_cfg =
            CoreConfig::parse_toml("[diff]\nlayout = \"unified\"").expect("unified config");
        assert_eq!(unified_cfg.diff.layout, LayoutMode::Unified);
        assert_eq!(unified_cfg.diff_layout(None), DiffLayout::Unified);
        assert_eq!(
            unified_cfg.diff_layout(Some(LayoutMode::Split)),
            DiffLayout::Split
        );

        let split_cfg = CoreConfig::parse_toml("[diff]\nlayout = \"split\"").expect("split config");
        assert_eq!(split_cfg.diff_layout(None), DiffLayout::Split);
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
            ("seance", AgentHostKind::Seance),
            ("rex", AgentHostKind::Rex),
            ("headless", AgentHostKind::Headless),
            ("none", AgentHostKind::None),
        ] {
            let parsed = CoreConfig::parse_toml(&format!("agent_host = \"{raw}\"")).expect(raw);
            assert_eq!(parsed.agent_host, Some(expected));
        }
    }

    #[test]
    fn test_toml_rejects_unknown_fields_and_bad_core_values() {
        for bad in [
            "wraap = true",
            "[diff]\nunknown_option = 1",
            "[annotations]\nunknown_option = 1",
            "[agent]\nunknown_option = 1",
            "[agent]\nheadless_permissions = \"yolo\"",
            "agent_host = \"invalid\"",
            "[diff]\nview = \"unified\"",
            "[diff]\nlayout = \"side-by-side\"",
            "[diff]\ntab_width = 0",
            "[diff]\nscroll_lines = 0",
            "[annotations]\nmax_inline_rows = 2",
            "[projections]\nunknown_section = 1",
            "[projections]\ndefault = \"unknown\"",
            "[projections.impact]\nunknown_option = true",
            "[projections.impact]\nmode = \"turbo\"",
            "[projections.impact]\ncargo_target = \"tmp\"",
            "[projections.impact]\nindexer = []",
            "[projections.impact]\nindexer = [\"  \"]",
            "not = [valid toml",
        ] {
            assert!(
                matches!(
                    CoreConfig::parse_toml(bad),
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
