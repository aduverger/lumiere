//! Portable POSIX foreground-process inspection shared by process-based multiplexer hosts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{run_cli_output, CLI_TIMEOUT};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum KnownAgent {
    Pi,
    Claude,
    Agy,
    Codex,
    OpenCode,
    Vibe,
    Hermes,
    Grok,
}

// (alias, variant, match_as_package_dir)
const KNOWN_AGENTS: &[(&str, KnownAgent, bool)] = &[
    ("pi", KnownAgent::Pi, false),
    ("pi-coding-agent", KnownAgent::Pi, true),
    ("claude", KnownAgent::Claude, false),
    ("claude-code", KnownAgent::Claude, true),
    ("agy", KnownAgent::Agy, false),
    ("antigravity", KnownAgent::Agy, true),
    ("codex", KnownAgent::Codex, true),
    ("opencode", KnownAgent::OpenCode, true),
    ("vibe", KnownAgent::Vibe, false),
    ("vibe-rs", KnownAgent::Vibe, false),
    ("vibe-acp", KnownAgent::Vibe, false),
    ("vibe-app-server", KnownAgent::Vibe, false),
    ("mistral-vibe", KnownAgent::Vibe, true),
    ("hermes", KnownAgent::Hermes, true),
    ("grok", KnownAgent::Grok, false),
    ("grok-build", KnownAgent::Grok, true),
];

impl KnownAgent {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pi => "pi",
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Vibe => "vibe",
            Self::Hermes => "hermes",
            Self::Grok => "grok",
        }
    }

    pub fn parse_alias(raw: &str) -> Option<Self> {
        let lowered = raw.trim().to_ascii_lowercase();
        KNOWN_AGENTS
            .iter()
            .find_map(|(alias, agent, _)| (*alias == lowered).then_some(*agent))
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        let base = executable_basename(raw);
        KNOWN_AGENTS
            .iter()
            .find_map(|(alias, agent, _)| (*alias == base).then_some(*agent))
    }

    fn from_package_dir(component: &str) -> Option<Self> {
        let lowered = component.to_ascii_lowercase();
        KNOWN_AGENTS
            .iter()
            .find_map(|(alias, agent, as_dir)| (*as_dir && *alias == lowered).then_some(*agent))
    }
}

pub fn detect_calling_agent() -> Option<KnownAgent> {
    ProcessSnapshot::capture().ancestor_agent(std::process::id())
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

fn agent_from_script_path(token: &str) -> Option<KnownAgent> {
    if let Some(agent) = KnownAgent::from_name(token) {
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
                .and_then(KnownAgent::from_package_dir)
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

pub(super) fn agent_from_argv(argv: &[&str]) -> Option<KnownAgent> {
    let first = *argv.first()?;
    if let Some(agent) = KnownAgent::from_name(first) {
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
                .and_then(|module| KnownAgent::from_name(module));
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

pub(super) fn agent_from_cmdline(cmdline: &str) -> Option<KnownAgent> {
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
    ) -> Option<KnownAgent> {
        self.foreground_agent_with_pid(pane_pid, pane_tty)
            .map(|(app, _)| app)
    }

    pub fn foreground_agent_with_pid(
        &self,
        pane_pid: Option<u32>,
        pane_tty: Option<&str>,
    ) -> Option<(KnownAgent, u32)> {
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

    pub fn ancestor_agent(&self, start_pid: u32) -> Option<KnownAgent> {
        let by_pid: HashMap<u32, &ProcessEntry> = self
            .entries
            .iter()
            .map(|entry| (entry.pid, entry))
            .collect();
        let mut visited = HashSet::from([start_pid]);
        let mut current = by_pid.get(&start_pid).map(|entry| entry.ppid)?;

        while current > 0 && visited.insert(current) {
            let entry = by_pid.get(&current)?;
            if let Some(agent) = agent_from_cmdline(&entry.args) {
                return Some(agent);
            }
            current = entry.ppid;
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

pub(super) fn capture_process_cwds(pids: &[u32]) -> HashMap<u32, PathBuf> {
    if pids.is_empty() {
        return HashMap::new();
    }
    let pid_list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let mut command = Command::new("lsof");
    command.args(["-a", "-d", "cwd", "-Ffn", "-p", &pid_list]);
    let Ok(output) = run_cli_output(&mut command, "lsof", None, CLI_TIMEOUT) else {
        return HashMap::new();
    };
    if output.stdout.is_empty() {
        return HashMap::new();
    }
    parse_lsof_cwds(&String::from_utf8_lossy(&output.stdout))
}

pub(super) fn parse_lsof_cwds(output: &str) -> HashMap<u32, PathBuf> {
    let mut cwds = HashMap::new();
    let mut current_pid: Option<u32> = None;
    let mut in_cwd = false;

    for line in output.lines() {
        if let Some(pid_str) = line.strip_prefix('p') {
            current_pid = pid_str.trim().parse::<u32>().ok();
            in_cwd = false;
        } else if let Some(fd) = line.strip_prefix('f') {
            in_cwd = fd.trim() == "cwd";
        } else if let Some(path) = line.strip_prefix('n') {
            if in_cwd && !path.is_empty() {
                if let Some(pid) = current_pid {
                    cwds.insert(pid, PathBuf::from(path));
                }
            }
            in_cwd = false;
        }
    }
    cwds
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
        for (cmdline, expected) in [
            ("claude --resume", Some(KnownAgent::Claude)),
            ("/opt/homebrew/bin/codex", Some(KnownAgent::Codex)),
            ("node /usr/local/bin/pi --model opus", Some(KnownAgent::Pi)),
            (
                "node --enable-source-maps /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js",
                Some(KnownAgent::Claude),
            ),
            (
                "node /home/u/.local/share/mise/node_modules/@earendil-works/pi-coding-agent/dist/cli.js",
                Some(KnownAgent::Pi),
            ),
            (
                "env NODE_ENV=production node /usr/local/bin/claude",
                Some(KnownAgent::Claude),
            ),
            ("python3 -m hermes", Some(KnownAgent::Hermes)),
            ("grok-build --resume", Some(KnownAgent::Grok)),
            ("vibe --resume", Some(KnownAgent::Vibe)),
            ("/home/u/.local/bin/vibe-rs", Some(KnownAgent::Vibe)),
            ("vibe-acp", Some(KnownAgent::Vibe)),
            ("vibe-app-server", Some(KnownAgent::Vibe)),
            ("uv run vibe", Some(KnownAgent::Vibe)),
            (
                "python3 /home/u/.local/share/uv/tools/mistral-vibe/lib/main.py",
                Some(KnownAgent::Vibe),
            ),
            ("npx claude", Some(KnownAgent::Claude)),
            // Non-wrapper commands and bare shells must never false-positive.
            ("node /home/u/vibe/index.js", None),
            ("npx @foo/bar", None),
            ("-zsh", None),
            ("bash", None),
            ("fish", None),
            ("vim /home/u/claude-code/README.md", None),
            ("rg claude src/", None),
            ("node server.js --app claude", None),
            ("node /home/u/pi/index.js", None),
            ("node -e 'console.log(\"claude\")'", None),
        ] {
            assert_eq!(agent_from_cmdline(cmdline), expected, "{cmdline}");
        }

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
            Some((KnownAgent::Pi, 120))
        );
        assert_eq!(
            snapshot.foreground_agent(Some(100), Some("/dev/pts/2")),
            Some(KnownAgent::Pi)
        );
        // Linux pts/3: suspended claude (no `+`), foreground is bash -> None.
        assert_eq!(
            snapshot.foreground_agent(Some(200), Some("/dev/pts/3")),
            None
        );
        // macOS ttys004: foreground native codex.
        assert_eq!(
            snapshot.foreground_agent_with_pid(Some(300), Some("/dev/ttys004")),
            Some((KnownAgent::Codex, 310))
        );
        assert_eq!(
            snapshot.foreground_agent(Some(300), Some("/dev/ttys004")),
            Some(KnownAgent::Codex)
        );
        // macOS ttys005: bare zsh in foreground, background claude on `??` -> None.
        assert_eq!(
            snapshot.foreground_agent(Some(400), Some("/dev/ttys005")),
            None
        );
        // Fallback by PID tree when TTY is absent.
        assert_eq!(
            snapshot.foreground_agent(Some(300), None),
            Some(KnownAgent::Codex)
        );
        assert_eq!(snapshot.foreground_agent(Some(200), None), None);

        // Ancestor walk detects the calling harness through intermediate shells.
        assert_eq!(snapshot.ancestor_agent(121), Some(KnownAgent::Pi));
        assert_eq!(snapshot.ancestor_agent(410), None);
        assert_eq!(snapshot.ancestor_agent(999), None);

        let nested = ProcessSnapshot::parse(
            "\
   1      0 pts/0    Ss+  claude --resume
  10      1 pts/0    S+   /bin/bash -c lumiere thread reply
  11     10 pts/0    R+   lumiere thread reply 1a2b --body ok
  20     10 pts/0    Sl+  agy --session test
  30     20 pts/0    S+   /bin/bash -c lumiere thread reply
  40     30 pts/0    R+   lumiere thread reply 1a2b --body ok
  50     50 pts/1    S    self-cycle
",
        );
        assert_eq!(nested.ancestor_agent(11), Some(KnownAgent::Claude));
        assert_eq!(nested.ancestor_agent(40), Some(KnownAgent::Agy));
        assert_eq!(nested.ancestor_agent(50), None);
    }

    #[test]
    fn test_known_agent_registry_and_lsof_cwd_parsing() {
        assert_eq!(KnownAgent::parse_alias("pi"), Some(KnownAgent::Pi));
        assert_eq!(
            KnownAgent::parse_alias(" Pi-Coding-Agent "),
            Some(KnownAgent::Pi)
        );
        assert_eq!(
            KnownAgent::parse_alias("claude-code"),
            Some(KnownAgent::Claude)
        );
        assert_eq!(KnownAgent::parse_alias("vibe"), Some(KnownAgent::Vibe));
        assert_eq!(KnownAgent::from_name("vibe-rs"), Some(KnownAgent::Vibe));
        assert_eq!(KnownAgent::Vibe.as_str(), "vibe");
        assert_eq!(KnownAgent::parse_alias("/usr/bin/pi"), None);
        assert_eq!(KnownAgent::parse_alias("cargo"), None);
        assert_eq!(KnownAgent::from_name("/usr/bin/pi"), Some(KnownAgent::Pi));

        let lsof_output = "\
p210
fcwd
n/Users/alice/my repo/work
p410
ftxt
n/usr/bin/codex
fcwd
n/Users/alice/my repo/work/api
";
        let cwds = parse_lsof_cwds(lsof_output);
        assert_eq!(
            cwds.get(&210),
            Some(&PathBuf::from("/Users/alice/my repo/work"))
        );
        assert_eq!(
            cwds.get(&410),
            Some(&PathBuf::from("/Users/alice/my repo/work/api"))
        );
    }
}
