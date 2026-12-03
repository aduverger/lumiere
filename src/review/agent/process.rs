//! Portable POSIX foreground-process inspection shared by process-based multiplexer hosts.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use super::{run_cli_output, CLI_TIMEOUT};

pub(super) fn canonical_agent_name(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim().trim_start_matches('-');
    let base = trimmed.rsplit('/').next().unwrap_or(trimmed);
    match base.to_ascii_lowercase().as_str() {
        "pi" | "pi-coding-agent" => Some("pi"),
        "claude" | "claude-code" => Some("claude-code"),
        "agy" | "antigravity" => Some("antigravity"),
        "codex" => Some("codex"),
        "opencode" => Some("opencode"),
        "hermes" => Some("hermes"),
        "grok" => Some("grok"),
        "grok-build" => Some("grok-build"),
        _ => None,
    }
}

fn canonical_package_dir_name(component: &str) -> Option<&'static str> {
    match component.to_ascii_lowercase().as_str() {
        "pi-coding-agent" => Some("pi"),
        "claude-code" => Some("claude-code"),
        "antigravity" => Some("antigravity"),
        "codex" => Some("codex"),
        "opencode" => Some("opencode"),
        "hermes" => Some("hermes"),
        "grok-build" => Some("grok-build"),
        _ => None,
    }
}

fn executable_basename(token: &str) -> String {
    let trimmed = token.trim().trim_start_matches('-');
    trimmed
        .rsplit('/')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase()
}

pub(super) fn is_interactive_shell(cmdline: &str) -> bool {
    let Some(first) = cmdline.split_whitespace().next() else {
        return false;
    };
    matches!(
        executable_basename(first).as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ksh"
            | "mksh"
            | "ash"
            | "csh"
            | "tcsh"
            | "nu"
            | "elvish"
            | "pwsh"
    )
}

fn is_runtime_wrapper(base: &str) -> bool {
    matches!(
        base,
        "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "python"
            | "python2"
            | "python3"
            | "npx"
            | "pnpm"
            | "yarn"
            | "uv"
            | "uvx"
    ) || base.starts_with("python3.")
}

fn is_generic_entrypoint(base: &str) -> bool {
    matches!(
        base,
        "cli.js"
            | "cli.mjs"
            | "cli.cjs"
            | "index.js"
            | "index.mjs"
            | "main.js"
            | "main.py"
            | "__main__.py"
    )
}

fn agent_from_script_path(token: &str) -> Option<&'static str> {
    if let Some(agent) = canonical_agent_name(token) {
        return Some(agent);
    }
    let base = executable_basename(token);
    if !is_generic_entrypoint(&base) {
        return None;
    }
    Path::new(token)
        .components()
        .rev()
        .skip(1)
        .find_map(|component| {
            component
                .as_os_str()
                .to_str()
                .and_then(canonical_package_dir_name)
        })
}

fn skip_env_prefix<'a>(argv: &'a [&'a str]) -> &'a [&'a str] {
    let mut index = 1;
    while index < argv.len() {
        let token = argv[index];
        if token == "--" {
            return &argv[index + 1..];
        }
        if matches!(token, "-u" | "-C" | "-S") {
            index += 2;
            continue;
        }
        if token.starts_with('-') || token.contains('=') {
            index += 1;
            continue;
        }
        return &argv[index..];
    }
    &[]
}

pub(super) fn agent_from_argv(argv: &[&str]) -> Option<&'static str> {
    let first = *argv.first()?;
    if let Some(agent) = canonical_agent_name(first) {
        return Some(agent);
    }

    let base = executable_basename(first);
    if base == "env" {
        return agent_from_argv(skip_env_prefix(argv));
    }
    if !is_runtime_wrapper(&base) {
        return None;
    }

    let mut index = 1;
    while index < argv.len() {
        let token = argv[index];
        if matches!(token, "-e" | "--eval" | "-p" | "--print" | "-c") {
            return None;
        }
        if token == "-m" && base.starts_with("python") {
            return argv
                .get(index + 1)
                .and_then(|module| canonical_agent_name(module));
        }
        if matches!(
            token,
            "-r" | "--require" | "--import" | "--loader" | "-C" | "--conditions" | "--package"
        ) {
            index += 2;
            continue;
        }
        if token.starts_with('-') {
            index += 1;
            continue;
        }
        if matches!(base.as_str(), "pnpm" | "yarn" | "uv" | "bun" | "deno")
            && matches!(token, "exec" | "dlx" | "run" | "x")
        {
            index += 1;
            continue;
        }
        return agent_from_script_path(token);
    }

    None
}

pub(super) fn agent_from_cmdline(cmdline: &str) -> Option<&'static str> {
    let tokens: Vec<&str> = cmdline.split_whitespace().collect();
    agent_from_argv(&tokens)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProcessEntry {
    pub pid: u32,
    pub ppid: u32,
    pub tty: String,
    pub stat: String,
    pub args: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ProcessSnapshot {
    entries: Vec<ProcessEntry>,
}

fn normalize_tty(tty: &str) -> Option<&str> {
    let stripped = tty.trim().strip_prefix("/dev/").unwrap_or(tty.trim());
    if stripped.is_empty() || stripped == "?" || stripped == "??" {
        None
    } else {
        Some(stripped)
    }
}

impl ProcessSnapshot {
    pub fn capture() -> Self {
        let mut command = Command::new("ps");
        command.args(["-e", "-ww", "-o", "pid=,ppid=,tty=,stat=,args="]);
        let Ok(output) = run_cli_output(&mut command, "ps", None, CLI_TIMEOUT) else {
            return Self::default();
        };
        if !output.status.success() {
            return Self::default();
        }
        Self::parse(&String::from_utf8_lossy(&output.stdout))
    }

    pub fn parse(ps_output: &str) -> Self {
        let entries = ps_output.lines().filter_map(parse_ps_line).collect();
        Self { entries }
    }

    pub fn foreground_agent(
        &self,
        pane_pid: Option<u32>,
        pane_tty: Option<&str>,
    ) -> Option<&'static str> {
        self.foreground_agent_with_pid(pane_pid, pane_tty)
            .map(|(app, _)| app)
    }

    pub fn foreground_agent_with_pid(
        &self,
        pane_pid: Option<u32>,
        pane_tty: Option<&str>,
    ) -> Option<(&'static str, u32)> {
        let target_tty = pane_tty.and_then(normalize_tty);
        let descendants = if target_tty.is_none() {
            pane_pid.map(|root| self.descendant_pids(root))
        } else {
            None
        };

        for entry in &self.entries {
            if !entry.stat.contains('+') {
                continue;
            }
            let matches_pane = match (target_tty, &descendants) {
                (Some(tty), _) => normalize_tty(&entry.tty) == Some(tty),
                (None, Some(pids)) => pids.contains(&entry.pid),
                (None, None) => false,
            };
            if !matches_pane {
                continue;
            }
            if let Some(agent) = agent_from_cmdline(&entry.args) {
                return Some((agent, entry.pid));
            }
        }
        None
    }

    fn descendant_pids(&self, root_pid: u32) -> HashSet<u32> {
        let mut pids = HashSet::from([root_pid]);
        loop {
            let before = pids.len();
            for entry in &self.entries {
                if pids.contains(&entry.ppid) {
                    pids.insert(entry.pid);
                }
            }
            if pids.len() == before {
                break;
            }
        }
        pids
    }
}

fn parse_ps_line(line: &str) -> Option<ProcessEntry> {
    let trimmed = line.trim_start();
    let (pid_str, rest) = split_next_field(trimmed)?;
    let (ppid_str, rest) = split_next_field(rest)?;
    let (tty, rest) = split_next_field(rest)?;
    let (stat, args) = split_next_field(rest)?;
    let pid = pid_str.parse().ok()?;
    let ppid = ppid_str.parse().ok()?;
    Some(ProcessEntry {
        pid,
        ppid,
        tty: tty.to_string(),
        stat: stat.to_string(),
        args: args.trim().to_string(),
    })
}

fn split_next_field(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(char::is_whitespace) {
        Some(index) => Some((&trimmed[..index], trimmed[index..].trim_start())),
        None => Some((trimmed, "")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_agent_from_cmdline_handles_native_runtime_wrappers_and_rejects_noise() {
        assert_eq!(agent_from_cmdline("claude --resume"), Some("claude-code"));
        assert_eq!(agent_from_cmdline("/opt/homebrew/bin/codex"), Some("codex"));
        assert_eq!(
            agent_from_cmdline("node /usr/local/bin/pi --model opus"),
            Some("pi")
        );
        assert_eq!(
            agent_from_cmdline(
                "node --enable-source-maps /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
            ),
            Some("claude-code")
        );
        assert_eq!(
            agent_from_cmdline(
                "node /home/u/.local/share/mise/node_modules/@earendil-works/pi-coding-agent/dist/cli.js"
            ),
            Some("pi")
        );
        assert_eq!(
            agent_from_cmdline("env NODE_ENV=production node /usr/local/bin/claude"),
            Some("claude-code")
        );
        assert_eq!(agent_from_cmdline("python3 -m hermes"), Some("hermes"));
        assert_eq!(agent_from_cmdline("npx @foo/bar"), None);
        assert_eq!(agent_from_cmdline("npx claude"), Some("claude-code"));

        // Non-wrapper commands and bare shells must never false-positive.
        assert_eq!(agent_from_cmdline("-zsh"), None);
        assert_eq!(agent_from_cmdline("bash"), None);
        assert_eq!(agent_from_cmdline("fish"), None);
        assert_eq!(
            agent_from_cmdline("vim /home/u/claude-code/README.md"),
            None
        );
        assert_eq!(agent_from_cmdline("rg claude src/"), None);
        assert_eq!(agent_from_cmdline("node server.js --app claude"), None);
        assert_eq!(agent_from_cmdline("node /home/u/pi/index.js"), None);
        assert_eq!(
            agent_from_cmdline("node -e 'console.log(\"claude\")'"),
            None
        );

        assert!(is_interactive_shell("-zsh"));
        assert!(is_interactive_shell("/bin/bash -l"));
        assert!(!is_interactive_shell("node /usr/local/bin/pi"));
        assert!(!is_interactive_shell(""));
    }

    #[test]
    fn test_process_snapshot_resolves_linux_and_macos_foreground_agents() {
        let ps_output = "\
  100     1 pts/2    Ss   -zsh
  120   100 pts/2    Sl+  node /usr/local/bin/pi
  121   120 pts/2    S+   cargo test
  200     1 pts/3    Ss+  -bash
  205   200 pts/3    T    claude --resume
  300     1 ttys004  Ss   /bin/zsh
  310   300 ttys004  S+   /opt/homebrew/bin/codex
  400     1 ttys005  Ss+  /bin/zsh
  410   400 ??       Sl   /opt/homebrew/bin/claude
";
        let snapshot = ProcessSnapshot::parse(ps_output);

        // Linux pts/2: foreground node-wrapped pi alongside child subprocess.
        assert_eq!(
            snapshot.foreground_agent_with_pid(Some(100), Some("/dev/pts/2")),
            Some(("pi", 120))
        );
        assert_eq!(
            snapshot.foreground_agent(Some(100), Some("/dev/pts/2")),
            Some("pi")
        );
        // Linux pts/3: suspended claude (no `+`), foreground is bash -> None.
        assert_eq!(
            snapshot.foreground_agent(Some(200), Some("/dev/pts/3")),
            None
        );
        // macOS ttys004: foreground native codex.
        assert_eq!(
            snapshot.foreground_agent_with_pid(Some(300), Some("/dev/ttys004")),
            Some(("codex", 310))
        );
        assert_eq!(
            snapshot.foreground_agent(Some(300), Some("/dev/ttys004")),
            Some("codex")
        );
        // macOS ttys005: bare zsh in foreground, background claude on `??` -> None.
        assert_eq!(
            snapshot.foreground_agent(Some(400), Some("/dev/ttys005")),
            None
        );
        // Fallback by PID tree when TTY is absent.
        assert_eq!(snapshot.foreground_agent(Some(300), None), Some("codex"));
        assert_eq!(snapshot.foreground_agent(Some(200), None), None);
    }
}
