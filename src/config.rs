use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

use dirs::home_dir;
use serde::Deserialize;

use crate::cli::{Cli, ViewMode};
use crate::error::LumiereError;
use crate::review::agent::AgentHostKind;

/// Settings read from `~/.config/lumiere/lumiere.config.json`, or from the file
/// given with `--config`. Command-line flags take precedence.
#[derive(Debug, Deserialize, Default)]
pub struct LumiereConfig {
    #[serde(default)]
    pub theme: Option<String>,

    #[serde(default)]
    pub wrap: Option<bool>,

    #[serde(default)]
    pub view: Option<ViewMode>,

    #[serde(default)]
    pub agent_host: Option<AgentHostKind>,
}

fn default_config_path() -> Option<PathBuf> {
    let path = home_dir()?.join(".config/lumiere/lumiere.config.json");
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
                let reader = BufReader::new(File::open(path)?);
                serde_json::from_reader(reader)
                    .map_err(|error| LumiereError::InvalidConfiguration(error.to_string()))
            }
            None => Ok(LumiereConfig::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser;

    use super::*;

    fn build_from(config_file: &Path) -> Result<LumiereConfig, LumiereError> {
        let config_file = config_file.to_str().expect("utf-8 path");
        let cli = Cli::try_parse_from(["lumiere", "--config", config_file, "diff"]).expect("cli");
        LumiereConfig::build(&cli)
    }

    #[test]
    fn test_settings_come_from_the_given_file_and_a_broken_file_is_reported() {
        let directory = tempfile::tempdir().expect("temp dir");
        let settings_file = directory.path().join("lumiere.config.json");

        std::fs::write(
            &settings_file,
            r#"{"theme": "nord", "wrap": true, "view": "full", "agent_host": "herdr", "provider": "openai"}"#,
        )
        .expect("write settings");
        let config = build_from(&settings_file).expect("settings load");
        assert_eq!(config.theme.as_deref(), Some("nord"));
        assert_eq!(config.wrap, Some(true));
        assert_eq!(config.view, Some(ViewMode::Full));
        assert_eq!(config.agent_host, Some(AgentHostKind::Herdr));

        std::fs::write(&settings_file, "{}").expect("write settings");
        let config = build_from(&settings_file).expect("empty settings load");
        assert_eq!(
            (config.theme, config.wrap, config.view, config.agent_host),
            (None, None, None, None)
        );

        std::fs::write(&settings_file, r#"{"agent_host": "herdr-core"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("herdr-core").agent_host,
            Some(AgentHostKind::HerdrCore)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "hc"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("hc alias").agent_host,
            Some(AgentHostKind::HerdrCore)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "tmux"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("tmux").agent_host,
            Some(AgentHostKind::Tmux)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "zellij"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("zellij").agent_host,
            Some(AgentHostKind::Zellij)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "cmux"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("cmux").agent_host,
            Some(AgentHostKind::Cmux)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "kitty"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("kitty").agent_host,
            Some(AgentHostKind::Kitty)
        );
        std::fs::write(&settings_file, r#"{"agent_host": "iterm2"}"#).expect("write settings");
        assert_eq!(
            build_from(&settings_file).expect("iterm2").agent_host,
            Some(AgentHostKind::Iterm2)
        );

        std::fs::write(&settings_file, r#"{"agent_host": "invalid"}"#).expect("write settings");
        assert!(matches!(
            build_from(&settings_file),
            Err(LumiereError::InvalidConfiguration(_))
        ));

        std::fs::write(&settings_file, r#"{"view": "unified"}"#).expect("write settings");
        assert!(matches!(
            build_from(&settings_file),
            Err(LumiereError::InvalidConfiguration(_))
        ));

        std::fs::write(&settings_file, "{not json").expect("write settings");
        assert!(matches!(
            build_from(&settings_file),
            Err(LumiereError::InvalidConfiguration(_))
        ));

        assert!(matches!(
            build_from(&directory.path().join("missing.json")),
            Err(LumiereError::IoError(_))
        ));
    }
}
