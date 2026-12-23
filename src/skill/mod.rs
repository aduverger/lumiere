//! `lumiere skill`: install, remove, and print the built-in Lumiere agent skill.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use clap::ValueEnum;

use crate::review::agent::find_binary_in_paths;

const SKILL_MD: &str = include_str!("SKILL.md");
const SKILL_DIR_NAME: &str = "lumiere";
const SKILL_FILE_NAME: &str = "SKILL.md";

/// Coding agents supported by `lumiere skill setup` and `lumiere skill remove`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum SkillAgent {
    #[value(help = "Claude Code (~/.claude/skills/lumiere)")]
    Claude,
    #[value(help = "Codex (~/.agents/skills/lumiere)")]
    Codex,
    #[value(name = "opencode", help = "OpenCode (~/.agents/skills/lumiere)")]
    OpenCode,
    #[value(help = "Pi (~/.agents/skills/lumiere)")]
    Pi,
    #[value(help = "Antigravity CLI (~/.agents/skills/lumiere)")]
    Agy,
    #[value(help = "Mistral Vibe (~/.agents/skills/lumiere)")]
    Vibe,
}

const ALL_AGENTS: &[SkillAgent] = &[
    SkillAgent::Claude,
    SkillAgent::Codex,
    SkillAgent::OpenCode,
    SkillAgent::Pi,
    SkillAgent::Agy,
    SkillAgent::Vibe,
];

impl SkillAgent {
    const fn display_name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
            Self::Agy => "Antigravity",
            Self::Vibe => "Mistral Vibe",
        }
    }

    const fn binary_name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Pi => "pi",
            Self::Agy => "agy",
            Self::Vibe => "vibe",
        }
    }
}

struct SkillEnv {
    home: Option<PathBuf>,
    cwd: PathBuf,
    path_var: Option<OsString>,
    claude_config_dir: Option<PathBuf>,
    codex_home: Option<PathBuf>,
    xdg_config_home: Option<PathBuf>,
    pi_agent_dir: Option<PathBuf>,
    vibe_home: Option<PathBuf>,
}

impl SkillEnv {
    fn from_process(cwd: PathBuf) -> Self {
        Self {
            home: dirs::home_dir(),
            cwd,
            path_var: std::env::var_os("PATH"),
            claude_config_dir: non_empty_env_path("CLAUDE_CONFIG_DIR"),
            codex_home: non_empty_env_path("CODEX_HOME"),
            xdg_config_home: non_empty_env_path("XDG_CONFIG_HOME"),
            pi_agent_dir: non_empty_env_path("PI_CODING_AGENT_DIR"),
            vibe_home: non_empty_env_path("VIBE_HOME"),
        }
    }

    fn require_home(&self) -> Result<&Path, String> {
        self.home
            .as_deref()
            .ok_or_else(|| "could not determine home directory".to_string())
    }

    fn home_join(&self, name: &str) -> Option<PathBuf> {
        self.home.as_ref().map(|home| home.join(name))
    }

    fn resolve_env_dir(&self, raw: Option<&Path>) -> Option<PathBuf> {
        raw.map(|path| expand_tilde_path(path, self.home.as_deref()))
    }

    fn config_dir(&self, agent: SkillAgent) -> Option<PathBuf> {
        match agent {
            SkillAgent::Claude => self
                .resolve_env_dir(self.claude_config_dir.as_deref())
                .or_else(|| self.home_join(".claude")),
            SkillAgent::Codex => self
                .resolve_env_dir(self.codex_home.as_deref())
                .or_else(|| self.home_join(".codex")),
            SkillAgent::OpenCode => self
                .resolve_env_dir(self.xdg_config_home.as_deref())
                .map(|dir| dir.join("opencode"))
                .or_else(|| self.home_join(".config").map(|dir| dir.join("opencode"))),
            SkillAgent::Pi => self
                .resolve_env_dir(self.pi_agent_dir.as_deref())
                .or_else(|| self.home_join(".pi")),
            SkillAgent::Agy => self.home_join(".gemini"),
            SkillAgent::Vibe => self
                .resolve_env_dir(self.vibe_home.as_deref())
                .or_else(|| self.home_join(".vibe")),
        }
    }

    fn is_agent_detected(&self, agent: SkillAgent) -> bool {
        self.config_dir(agent).is_some_and(|dir| dir.is_dir())
            || find_binary_in_paths(agent.binary_name(), self.path_var.as_deref()).is_some()
    }

    fn shared_skill_file(&self, project: bool) -> Result<PathBuf, String> {
        let base = if project {
            self.cwd.join(".agents")
        } else {
            self.require_home()?.join(".agents")
        };
        Ok(skill_file_in(&base))
    }

    fn claude_skill_file(&self, project: bool) -> Result<PathBuf, String> {
        let base = if project {
            self.cwd.join(".claude")
        } else if let Some(dir) = self.resolve_env_dir(self.claude_config_dir.as_deref()) {
            dir
        } else {
            self.require_home()?.join(".claude")
        };
        Ok(skill_file_in(&base))
    }

    fn skill_file(&self, agent: SkillAgent, project: bool) -> Result<PathBuf, String> {
        match agent {
            SkillAgent::Claude => self.claude_skill_file(project),
            _ => self.shared_skill_file(project),
        }
    }

    fn display_path(&self, path: &Path) -> String {
        if let Some(home) = &self.home {
            if let Ok(rel) = path.strip_prefix(home) {
                return format!("~/{}", rel.display());
            }
        }
        path.display().to_string()
    }
}

fn expand_tilde_path(path: &Path, home: Option<&Path>) -> PathBuf {
    let (Some(home), Some(raw)) = (home, path.to_str()) else {
        return path.to_path_buf();
    };
    if raw == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.join(rest);
    }
    path.to_path_buf()
}

fn skill_file_in(base: &Path) -> PathBuf {
    base.join("skills")
        .join(SKILL_DIR_NAME)
        .join(SKILL_FILE_NAME)
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

struct SkillTarget {
    label: String,
    path: PathBuf,
}

fn group_targets(
    env: &SkillEnv,
    agents: &[SkillAgent],
    project: bool,
) -> Result<Vec<SkillTarget>, String> {
    let mut grouped: Vec<(Vec<&'static str>, PathBuf)> = Vec::new();
    for &agent in agents {
        let path = env.skill_file(agent, project)?;
        if let Some((names, _)) = grouped.iter_mut().find(|(_, existing)| *existing == path) {
            let name = agent.display_name();
            if !names.contains(&name) {
                names.push(name);
            }
        } else {
            grouped.push((vec![agent.display_name()], path));
        }
    }
    Ok(grouped
        .into_iter()
        .map(|(names, path)| SkillTarget {
            label: names.join(", "),
            path,
        })
        .collect())
}

fn targets_for_setup(
    env: &SkillEnv,
    requested: &[SkillAgent],
    project: bool,
) -> Result<Vec<SkillTarget>, String> {
    if !requested.is_empty() {
        return group_targets(env, requested, project);
    }
    let detected: Vec<SkillAgent> = ALL_AGENTS
        .iter()
        .copied()
        .filter(|&agent| env.is_agent_detected(agent))
        .collect();
    if detected.is_empty() {
        return Ok(vec![SkillTarget {
            label: "Shared agents".to_string(),
            path: env.shared_skill_file(project)?,
        }]);
    }
    group_targets(env, &detected, project)
}

fn targets_for_remove(
    env: &SkillEnv,
    requested: &[SkillAgent],
    project: bool,
) -> Result<Vec<SkillTarget>, String> {
    let agents = if requested.is_empty() {
        ALL_AGENTS
    } else {
        requested
    };
    group_targets(env, agents, project)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum InstallStatus {
    Created,
    Updated,
    Unchanged,
}

impl InstallStatus {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
        }
    }
}

fn write_skill_file(path: &Path) -> Result<InstallStatus, String> {
    let status = match fs::read_to_string(path) {
        Ok(existing) if existing == SKILL_MD => return Ok(InstallStatus::Unchanged),
        Ok(_) => InstallStatus::Updated,
        Err(err) if err.kind() == io::ErrorKind::NotFound => InstallStatus::Created,
        Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    }
    fs::write(path, SKILL_MD)
        .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
    Ok(status)
}

fn remove_skill_file(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => {
            if let Some(parent) = path.parent() {
                let _ = fs::remove_dir(parent);
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(format!("failed to remove {}: {err}", path.display())),
    }
}

fn format_target_entry(env: &SkillEnv, target: &SkillTarget, status: &str) -> String {
    format!(
        "{}\n  {status:<10}{}",
        target.label,
        env.display_path(&target.path)
    )
}

fn setup_in(env: &SkillEnv, agents: &[SkillAgent], project: bool) -> Result<String, String> {
    let targets = targets_for_setup(env, agents, project)?;
    let mut entries = Vec::with_capacity(targets.len());
    for target in &targets {
        let status = write_skill_file(&target.path)?;
        entries.push(format_target_entry(env, target, status.as_str()));
    }
    Ok(entries.join("\n\n"))
}

fn remove_in(env: &SkillEnv, agents: &[SkillAgent], project: bool) -> Result<String, String> {
    let targets = targets_for_remove(env, agents, project)?;
    let mut entries = Vec::new();
    for target in &targets {
        if remove_skill_file(&target.path)? {
            entries.push(format_target_entry(env, target, "removed"));
        }
    }
    if entries.is_empty() {
        return Ok("No Lumiere skill installed.".to_string());
    }
    Ok(entries.join("\n\n"))
}

pub const fn show() -> &'static str {
    SKILL_MD
}

pub fn setup(cwd: &Path, agents: &[SkillAgent], project: bool) -> Result<String, String> {
    let env = SkillEnv::from_process(cwd.to_path_buf());
    setup_in(&env, agents, project)
}

pub fn remove(cwd: &Path, agents: &[SkillAgent], project: bool) -> Result<String, String> {
    let env = SkillEnv::from_process(cwd.to_path_buf());
    remove_in(&env, agents, project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn test_env(home: &Path, cwd: &Path) -> SkillEnv {
        SkillEnv {
            home: Some(home.to_path_buf()),
            cwd: cwd.to_path_buf(),
            path_var: None,
            claude_config_dir: None,
            codex_home: None,
            xdg_config_home: None,
            pi_agent_dir: None,
            vibe_home: None,
        }
    }

    #[test]
    fn test_show_contains_frontmatter_and_core_commands_without_review_clear() {
        let content = show();
        assert!(content.starts_with("---\nname: lumiere\ndescription:"));
        for snippet in [
            "lumiere thread list",
            "lumiere thread show",
            "lumiere thread new",
            "lumiere thread reply",
            "lumiere thread resolve",
            "lumiere thread reopen",
            "lumiere review list",
        ] {
            assert!(content.contains(snippet), "missing '{snippet}' in SKILL.md");
        }
        assert!(
            !content.contains("review clear"),
            "SKILL.md should omit destructive review clear"
        );
    }

    #[test]
    fn test_setup_falls_back_to_shared_agents_dir_when_no_agent_detected() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let env = test_env(&home, &cwd);

        let output = setup_in(&env, &[], false).unwrap();
        let shared = home.join(".agents/skills/lumiere/SKILL.md");
        assert!(shared.is_file());
        assert_eq!(fs::read_to_string(&shared).unwrap(), show());
        assert!(output.contains("Shared agents"));
        assert!(output.contains("created"));
        assert!(output.contains("~/.agents/skills/lumiere/SKILL.md"));
        assert!(!home.join(".claude").exists());
    }

    #[test]
    fn test_setup_detects_agents_deduplicates_shared_path_and_is_idempotent() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".pi")).unwrap();
        fs::create_dir_all(home.join(".vibe")).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let env = test_env(&home, &cwd);

        let first = setup_in(&env, &[], false).unwrap();
        assert!(first.contains("Claude Code"));
        assert!(first.contains("Pi, Mistral Vibe"));
        assert!(first.contains("created"));

        let claude_path = home.join(".claude/skills/lumiere/SKILL.md");
        let shared_path = home.join(".agents/skills/lumiere/SKILL.md");
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), show());
        assert_eq!(fs::read_to_string(&shared_path).unwrap(), show());

        let second = setup_in(&env, &[], false).unwrap();
        assert!(second.contains("unchanged"));
        assert!(!second.contains("created"));

        fs::write(&shared_path, "stale content").unwrap();
        let third = setup_in(&env, &[], false).unwrap();
        assert!(third.contains("unchanged"));
        assert!(third.contains("updated"));
        assert_eq!(fs::read_to_string(&shared_path).unwrap(), show());
    }

    #[test]
    fn test_setup_respects_agent_env_dirs_and_path_binary_detection() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo");
        let custom_claude = tmp.path().join("custom-claude");
        let custom_vibe = tmp.path().join("custom-vibe");
        let bin_dir = tmp.path().join("bin");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&custom_claude).unwrap();
        fs::create_dir_all(&custom_vibe).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let codex_bin = bin_dir.join("codex");
        fs::write(&codex_bin, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&codex_bin, fs::Permissions::from_mode(0o755)).unwrap();
        }

        let mut env = test_env(&home, &cwd);
        env.claude_config_dir = Some(custom_claude.clone());
        env.vibe_home = Some(custom_vibe);
        env.path_var = Some(bin_dir.into_os_string());

        let output = setup_in(&env, &[], false).unwrap();
        let custom_claude_skill = custom_claude.join("skills/lumiere/SKILL.md");
        let shared_skill = home.join(".agents/skills/lumiere/SKILL.md");
        assert!(custom_claude_skill.is_file());
        assert!(shared_skill.is_file());
        assert!(output.contains("Claude Code"));
        assert!(output.contains("Codex, Mistral Vibe"));

        let removed = remove_in(&env, &[], false).unwrap();
        assert!(removed.contains("removed"));
        assert!(!custom_claude_skill.exists());
        assert!(!shared_skill.exists());
    }

    #[test]
    fn test_setup_and_remove_support_project_scope_and_explicit_agents() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo");
        let custom_claude = tmp.path().join("custom-claude");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let mut env = test_env(&home, &cwd);
        env.claude_config_dir = Some(custom_claude.clone());

        let setup_out = setup_in(&env, &[SkillAgent::Claude, SkillAgent::Vibe], true).unwrap();
        let project_claude = cwd.join(".claude/skills/lumiere/SKILL.md");
        let project_shared = cwd.join(".agents/skills/lumiere/SKILL.md");
        assert!(project_claude.is_file());
        assert!(project_shared.is_file());
        assert!(!custom_claude.exists());
        assert!(setup_out.contains("Claude Code"));
        assert!(setup_out.contains("Mistral Vibe"));

        // Leave an extra file in the shared skill dir to confirm remove does not delete it.
        let extra = cwd.join(".agents/skills/lumiere/notes.txt");
        fs::write(&extra, "keep").unwrap();

        let remove_claude = remove_in(&env, &[SkillAgent::Claude], true).unwrap();
        assert!(remove_claude.contains("removed"));
        assert!(!project_claude.exists());
        assert!(!cwd.join(".claude/skills/lumiere").exists());
        assert!(project_shared.is_file());

        let remove_all = remove_in(&env, &[], true).unwrap();
        assert!(remove_all.contains("removed"));
        assert!(!project_shared.exists());
        assert!(extra.is_file());

        let remove_again = remove_in(&env, &[], true).unwrap();
        assert_eq!(remove_again, "No Lumiere skill installed.");
    }

    #[test]
    fn test_setup_and_remove_expand_tilde_in_agent_env_dirs() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let cwd = tmp.path().join("repo");
        let expanded_claude = home.join("custom-claude");
        let expanded_vibe = home.join("custom-vibe");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&expanded_claude).unwrap();
        fs::create_dir_all(&expanded_vibe).unwrap();

        let mut env = test_env(&home, &cwd);
        env.claude_config_dir = Some(PathBuf::from("~/custom-claude"));
        env.vibe_home = Some(PathBuf::from("~/custom-vibe"));

        let output = setup_in(&env, &[], false).unwrap();
        let claude_skill = expanded_claude.join("skills/lumiere/SKILL.md");
        let shared_skill = home.join(".agents/skills/lumiere/SKILL.md");
        assert!(claude_skill.is_file());
        assert!(shared_skill.is_file());
        assert!(!cwd.join("~").exists());
        assert!(output.contains("Claude Code"));
        assert!(output.contains("Mistral Vibe"));

        let removed = remove_in(&env, &[], false).unwrap();
        assert!(removed.contains("removed"));
        assert!(!claude_skill.exists());
        assert!(!shared_skill.exists());
    }
}
