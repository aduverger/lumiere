use std::path::PathBuf;
use std::str::FromStr;

use clap::{Parser, Subcommand, ValueEnum};

use crate::review::agent::{AgentHostKind, HeadlessPermissions};
use crate::skill::SkillAgent;
use crate::vcs::{CommitReference, VcsKind};

/// Which side of the diff a line-anchored CLI thread attaches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ThreadSide {
    /// Left / base side
    Old,
    /// Right / target side
    New,
}

/// Parsed 1-based line or inclusive line range (`N` or `N-M`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineRangeArg {
    pub start: usize,
    pub end: usize,
}

impl FromStr for LineRangeArg {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let parse_line = |part: &str| -> Result<usize, String> {
            let line = part
                .parse::<usize>()
                .map_err(|_| format!("invalid line number '{part}' (expected N or N-M)"))?;
            if line == 0 {
                return Err("line numbers start at 1".to_string());
            }
            Ok(line)
        };
        let (start, end) = match raw.split_once('-') {
            Some((start_str, end_str)) => (parse_line(start_str)?, parse_line(end_str)?),
            None => {
                let line = parse_line(raw)?;
                (line, line)
            }
        };
        if start > end {
            return Err(format!(
                "line range start ({start}) must not exceed end ({end})"
            ));
        }
        Ok(Self { start, end })
    }
}

/// How much of each changed file the diff shows.
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    /// The changes, with a few lines around each
    Hunks,
    /// Every line of the file
    Full,
}

/// Built-in diff projections offered via `--projection`.
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum, Debug, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectionKind {
    /// Standard side-by-side or unified code diff
    #[value(name = "code-diff")]
    CodeDiff,
    /// Call-graph and edit-impact priority lens
    Impact,
}

/// How changed lines are arranged in the diff viewer.
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum, Debug, Default, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutMode {
    /// Switch between split and unified based on diff pane width
    #[default]
    Auto,
    /// Side-by-side old and new panels
    Split,
    /// Single unified pane with inline `-` and `+` lines
    Unified,
}

const VERSION: &str = match option_env!("LUMIERE_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Parser)]
#[command(name = "lumiere")]
#[command(about = "Review diffs in the terminal and discuss them with your coding agent", long_about = None)]
#[command(version = VERSION)]
pub struct Cli {
    /// Path to a TOML config file (default: ~/.config/lumiere/config.toml)
    #[arg(long)]
    pub config: Option<String>,

    /// Version control system to use (auto-detected if not specified)
    #[arg(value_enum, long = "vcs")]
    pub vcs: Option<VcsKind>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Launch interactive side-by-side diff viewer
    Diff {
        /// Revision or range (e.g. HEAD~3..HEAD, main..feature, origin/main...-),
        /// or a GitHub PR URL (e.g. <https://github.com/owner/repo/pull/123>)
        #[arg(value_parser = clap::value_parser!(CommitReference))]
        reference: Option<CommitReference>,

        /// View a GitHub pull request (number or URL)
        #[arg(long)]
        pr: Option<String>,

        /// Detect the PR associated with the current branch and view it
        #[arg(long = "detect-pr", conflicts_with = "pr")]
        detect_pr: bool,

        /// Filter to specific files
        #[arg(short, long)]
        file: Option<Vec<String>>,

        /// Watch for file changes and auto-reload
        #[arg(short, long)]
        watch: bool,

        /// Color theme (e.g., dracula, nord, gruvbox-dark, catppuccin-mocha)
        #[arg(short, long)]
        theme: Option<String>,

        /// Show commits stacked (commit-by-commit navigation with ctrl+l/h)
        #[arg(long)]
        stacked: bool,

        /// Initially focus on this file path
        #[arg(long)]
        focus: Option<String>,

        /// Origin repository in owner/repo format, or workspace repo name (default: origin git remote)
        #[arg(long)]
        origin: Option<String>,

        /// Soft-wrap long diff lines instead of scrolling horizontally
        #[arg(long)]
        wrap: bool,

        /// Initial diff view mode (press `z` inside the viewer to toggle) [default: hunks]
        #[arg(value_enum, long)]
        view: Option<ViewMode>,

        /// Diff layout (press `=` inside the viewer to toggle split/unified) [default: auto]
        #[arg(value_enum, long)]
        layout: Option<LayoutMode>,

        /// Multiplexer or terminal host used to discover and talk to coding agents [default: auto]
        #[arg(value_enum, long = "agent-host")]
        agent_host: Option<AgentHostKind>,

        /// Target pane, terminal ID, or headless session (`<harness>:<id|new>`) of the coding
        /// agent that answers review comments (default: latest active live agent for this repo)
        #[arg(long = "agent-target", value_name = "TARGET")]
        agent_target: Option<String>,

        /// Tool permission policy for forked headless agent sessions [default: auto]
        #[arg(value_enum, long = "headless-permissions")]
        headless_permissions: Option<HeadlessPermissions>,

        /// Open with a built-in projection enabled (e.g. `impact`)
        #[arg(value_enum, short = 'p', long = "projection")]
        projection: Option<ProjectionKind>,

        /// Pre-computed base SCIP index for impact analysis (advanced / CI)
        #[arg(
            long = "scip-before",
            hide = true,
            value_name = "PATH",
            requires = "scip_after"
        )]
        scip_before: Option<PathBuf>,

        /// Pre-computed target SCIP index for impact analysis (advanced / CI)
        #[arg(
            long = "scip-after",
            hide = true,
            value_name = "PATH",
            requires = "scip_before"
        )]
        scip_after: Option<PathBuf>,
    },
    /// Inspect, create, reply to, resolve, and reopen review threads
    Thread {
        #[command(subcommand)]
        action: ThreadAction,
    },
    /// Inspect and manage persisted review sessions
    Review {
        #[command(subcommand)]
        action: ReviewAction,
    },
    /// Install, remove, or print the built-in coding-agent skill
    Skill {
        #[command(subcommand)]
        action: SkillAction,
    },
}

#[derive(Subcommand)]
pub enum SkillAction {
    /// Install or update the Lumiere skill for detected coding agents
    Setup {
        /// Install only for the named agent(s) (repeatable)
        #[arg(value_enum, long = "agent", value_name = "AGENT")]
        agents: Vec<SkillAgent>,

        /// Install into the current directory instead of your home directory
        #[arg(long)]
        project: bool,
    },
    /// Remove the Lumiere skill from coding agents
    Remove {
        /// Remove only from the named agent(s) (repeatable)
        #[arg(value_enum, long = "agent", value_name = "AGENT")]
        agents: Vec<SkillAgent>,

        /// Remove from the current directory instead of your home directory
        #[arg(long)]
        project: bool,
    },
    /// Print the built-in Lumiere agent skill (SKILL.md)
    Show,
}

#[derive(Subcommand)]
pub enum ReviewAction {
    /// List persisted reviews for this repository or workspace
    List {
        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Clear persisted review state (threads and viewed marks)
    Clear {
        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Review target to clear (e.g. branch name, `branch:<name>`, `pr:owner/repo#1`, or commit SHA)
        #[arg(long, value_name = "TARGET", conflicts_with = "all")]
        target: Option<String>,

        /// Clear all persisted reviews in the repository or workspace
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
pub enum ThreadAction {
    /// Show review threads with their comments
    List {
        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Review target to list (e.g. branch name, `branch:<name>`, `pr:owner/repo#1`, or commit SHA)
        #[arg(long, value_name = "TARGET", conflicts_with = "all")]
        target: Option<String>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,

        /// Only threads whose last comment is the reviewer's and that are not resolved
        #[arg(long)]
        awaiting: bool,

        /// Include threads from all stored reviews (not just the current branch)
        #[arg(long)]
        all: bool,
    },
    /// Show one review thread with its code and comments
    Show {
        /// Thread ID shown by `lumiere thread list`
        thread_id: String,

        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Start a new review thread on a file or line range in a diff
    New {
        /// Revision or range (e.g. HEAD~3..HEAD, origin/main...pr-123, origin/main...-),
        /// or a GitHub PR URL (e.g. <https://github.com/owner/repo/pull/123>)
        #[arg(value_parser = clap::value_parser!(CommitReference))]
        reference: Option<CommitReference>,

        /// Review a GitHub pull request (number or URL)
        #[arg(long, conflicts_with = "reference")]
        pr: Option<String>,

        /// Origin repository in owner/repo format, or workspace repo name (default: origin git remote)
        #[arg(long, requires = "pr")]
        origin: Option<String>,

        /// Path of the file in the diff
        #[arg(long, value_name = "PATH")]
        file: String,

        /// 1-based line or inclusive line range (`N` or `N-M`); omit for a file-level thread
        #[arg(long, value_name = "N[-M]")]
        line: Option<LineRangeArg>,

        /// Diff side for `--line` (`new` = right/target, `old` = left/base) [default: new]
        #[arg(value_enum, long, requires = "line")]
        side: Option<ThreadSide>,

        /// Text of the comment
        #[arg(
            long,
            value_name = "TEXT",
            conflicts_with = "stdin",
            required_unless_present = "stdin"
        )]
        body: Option<String>,

        /// Read the comment from standard input
        #[arg(long)]
        stdin: bool,

        /// Repository path, or workspace folder for `--pr` / PR URL (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Name shown as the author of the comment (auto-detected from the calling agent if omitted)
        #[arg(long, value_name = "NAME")]
        author: Option<String>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Add a reply to a thread
    Reply {
        /// Thread ID shown by `lumiere thread list`
        thread_id: String,

        /// Text of the reply
        #[arg(
            long,
            value_name = "TEXT",
            conflicts_with = "stdin",
            required_unless_present = "stdin"
        )]
        body: Option<String>,

        /// Read the reply from standard input
        #[arg(long)]
        stdin: bool,

        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Name shown as the author of the reply (auto-detected from the calling agent if omitted)
        #[arg(long, value_name = "NAME")]
        author: Option<String>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Mark one or more threads as resolved
    Resolve {
        /// Thread IDs shown by `lumiere thread list`
        #[arg(required = true)]
        thread_ids: Vec<String>,

        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Reopen one or more resolved threads
    Reopen {
        /// Thread IDs shown by `lumiere thread list`
        #[arg(required = true)]
        thread_ids: Vec<String>,

        /// Repository, or folder of repositories (default: current directory)
        #[arg(long, value_name = "PATH")]
        repo: Option<PathBuf>,

        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_vcs_override_parsing() {
        assert_eq!(
            Cli::try_parse_from(["lumiere", "--vcs", "git", "diff"])
                .unwrap()
                .vcs,
            Some(VcsKind::Git)
        );
        assert_eq!(
            Cli::try_parse_from(["lumiere", "--vcs", "jj", "diff"])
                .unwrap()
                .vcs,
            Some(VcsKind::Jj)
        );
        assert_eq!(Cli::try_parse_from(["lumiere", "diff"]).unwrap().vcs, None);
    }

    #[test]
    fn test_thread_reply_needs_a_body_or_stdin_but_not_both() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from([&["lumiere", "thread", "reply", "1a2b"], args].concat())
        };

        assert!(parse(&[]).is_err());
        assert!(parse(&["--body", "text", "--stdin"]).is_err());
        assert!(parse(&["--stdin"]).is_ok());
        assert!(parse(&["--body", "text"]).is_ok());

        let omitted = parse(&["--body", "text"]).unwrap();
        assert!(matches!(
            omitted.command,
            Commands::Thread {
                action: ThreadAction::Reply {
                    author: None,
                    json: false,
                    ..
                }
            }
        ));
        let explicit = parse(&["--body", "text", "--author", "pi", "--json"]).unwrap();
        assert!(matches!(
            explicit.command,
            Commands::Thread {
                action: ThreadAction::Reply {
                    author: Some(ref name),
                    json: true,
                    ..
                }
            } if name == "pi"
        ));
    }

    #[test]
    fn test_diff_view_takes_hunks_or_full() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["lumiere", "diff"], args].concat());
        let view_of = |args: &[&str]| match parse(args).expect("arguments parse").command {
            Commands::Diff { view, .. } => view,
            _ => panic!("expected diff command"),
        };

        assert_eq!(view_of(&[]), None);
        assert_eq!(view_of(&["--view", "full"]), Some(ViewMode::Full));
        assert_eq!(view_of(&["--view", "hunks"]), Some(ViewMode::Hunks));
        assert!(parse(&["--view", "unified"]).is_err());

        let layout_of = |args: &[&str]| match parse(args).expect("arguments parse").command {
            Commands::Diff { layout, .. } => layout,
            _ => panic!("expected diff command"),
        };
        assert_eq!(layout_of(&[]), None);
        assert_eq!(layout_of(&["--layout", "auto"]), Some(LayoutMode::Auto));
        assert_eq!(layout_of(&["--layout", "split"]), Some(LayoutMode::Split));
        assert_eq!(
            layout_of(&["--layout", "unified"]),
            Some(LayoutMode::Unified)
        );
        assert!(parse(&["--layout", "side-by-side"]).is_err());
    }

    #[test]
    fn test_diff_wrap_flag_parses() {
        let cli = Cli::try_parse_from(["lumiere", "diff", "--wrap"]).unwrap();
        match cli.command {
            Commands::Diff { wrap, .. } => assert!(wrap),
            _ => panic!("expected diff command"),
        }
    }

    #[test]
    fn test_diff_agent_target_and_hosts_parse() {
        let target_of = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Commands::Diff { agent_target, .. } => agent_target,
            _ => panic!("expected diff command"),
        };

        assert_eq!(
            target_of(&["lumiere", "diff", "--agent-target", "pane-1"]),
            Some("pane-1".to_string())
        );
        assert!(Cli::try_parse_from(["lumiere", "diff", "--agent-block", "block:1"]).is_err());

        let host_of = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Commands::Diff { agent_host, .. } => agent_host,
            _ => panic!("expected diff command"),
        };
        assert_eq!(host_of(&["lumiere", "diff"]), None);
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "auto"]),
            Some(AgentHostKind::Auto)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "rex"]),
            Some(AgentHostKind::Rex)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "herdr"]),
            Some(AgentHostKind::Herdr)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "herdr-core"]),
            Some(AgentHostKind::HerdrCore)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "hc"]),
            Some(AgentHostKind::HerdrCore)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "tmux"]),
            Some(AgentHostKind::Tmux)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "zellij"]),
            Some(AgentHostKind::Zellij)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "cmux"]),
            Some(AgentHostKind::Cmux)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "kitty"]),
            Some(AgentHostKind::Kitty)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "iterm2"]),
            Some(AgentHostKind::Iterm2)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "seance"]),
            Some(AgentHostKind::Seance)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "headless"]),
            Some(AgentHostKind::Headless)
        );
        assert_eq!(
            host_of(&["lumiere", "diff", "--agent-host", "none"]),
            Some(AgentHostKind::None)
        );
        assert!(Cli::try_parse_from(["lumiere", "diff", "--agent-host", "unknown"]).is_err());

        let perms_of = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Commands::Diff {
                headless_permissions,
                ..
            } => headless_permissions,
            _ => panic!("expected diff command"),
        };
        assert_eq!(perms_of(&["lumiere", "diff"]), None);
        assert_eq!(
            perms_of(&["lumiere", "diff", "--headless-permissions", "auto"]),
            Some(HeadlessPermissions::Auto)
        );
        assert_eq!(
            perms_of(&["lumiere", "diff", "--headless-permissions", "read-only"]),
            Some(HeadlessPermissions::ReadOnly)
        );
        assert!(
            Cli::try_parse_from(["lumiere", "diff", "--headless-permissions", "invalid"]).is_err()
        );
    }

    #[test]
    fn test_cli_version_matches_resolved_version() {
        use clap::CommandFactory;
        assert_eq!(Cli::command().get_version(), Some(VERSION));
        assert!(!VERSION.is_empty());
    }

    #[test]
    fn test_review_and_thread_all_subcommands_parse() {
        let list = Cli::try_parse_from(["lumiere", "review", "list", "--json"]).unwrap();
        assert!(matches!(
            list.command,
            Commands::Review {
                action: ReviewAction::List { json: true, .. }
            }
        ));

        let clear =
            Cli::try_parse_from(["lumiere", "review", "clear", "--target", "feat/auth"]).unwrap();
        assert!(matches!(
            clear.command,
            Commands::Review {
                action: ReviewAction::Clear {
                    target: Some(ref t),
                    all: false,
                    ..
                }
            } if t == "feat/auth"
        ));

        assert!(Cli::try_parse_from([
            "lumiere",
            "review",
            "clear",
            "--target",
            "feat/auth",
            "--all"
        ])
        .is_err());

        let thread_all = Cli::try_parse_from(["lumiere", "thread", "list", "--all"]).unwrap();
        assert!(matches!(
            thread_all.command,
            Commands::Thread {
                action: ThreadAction::List {
                    target: None,
                    all: true,
                    ..
                }
            }
        ));

        let thread_target =
            Cli::try_parse_from(["lumiere", "thread", "list", "--target", "pr-123"]).unwrap();
        assert!(matches!(
            thread_target.command,
            Commands::Thread {
                action: ThreadAction::List {
                    target: Some(ref t),
                    all: false,
                    ..
                }
            } if t == "pr-123"
        ));

        assert!(
            Cli::try_parse_from(["lumiere", "thread", "list", "--target", "pr-123", "--all"])
                .is_err()
        );

        assert!(Cli::try_parse_from(["lumiere", "thread", "resolve"]).is_err());
        assert!(Cli::try_parse_from(["lumiere", "thread", "reopen"]).is_err());

        let resolve = Cli::try_parse_from([
            "lumiere",
            "thread",
            "resolve",
            "a1b2",
            "c3d4",
            "--repo",
            "/tmp/repo",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            resolve.command,
            Commands::Thread {
                action: ThreadAction::Resolve {
                    ref thread_ids,
                    repo: Some(ref repo),
                    json: true,
                }
            } if thread_ids == &["a1b2", "c3d4"] && repo == &PathBuf::from("/tmp/repo")
        ));

        let reopen = Cli::try_parse_from(["lumiere", "thread", "reopen", "a1b2"]).unwrap();
        assert!(matches!(
            reopen.command,
            Commands::Thread {
                action: ThreadAction::Reopen {
                    ref thread_ids,
                    repo: None,
                    json: false,
                }
            } if thread_ids == &["a1b2"]
        ));
    }

    #[test]
    fn test_thread_new_parsing_and_line_range_validation() {
        let parse =
            |args: &[&str]| Cli::try_parse_from([&["lumiere", "thread", "new"], args].concat());

        // File-level thread on working tree.
        let file_level = parse(&["--file", "src/a.rs", "--body", "overview"]).unwrap();
        assert!(matches!(
            file_level.command,
            Commands::Thread {
                action: ThreadAction::New {
                    reference: None,
                    pr: None,
                    origin: None,
                    ref file,
                    line: None,
                    side: None,
                    body: Some(ref body),
                    stdin: false,
                    repo: None,
                    author: None,
                    json: false,
                }
            } if file == "src/a.rs" && body == "overview"
        ));

        // Reference + line range + old side + stdin + author + json + repo.
        let full = parse(&[
            "origin/main...pr-123",
            "--file",
            "src/a.rs",
            "--line",
            "10-14",
            "--side",
            "old",
            "--stdin",
            "--author",
            "pi",
            "--json",
            "--repo",
            "/tmp/repo",
        ])
        .unwrap();
        assert!(matches!(
            full.command,
            Commands::Thread {
                action: ThreadAction::New {
                    reference: Some(CommitReference::TripleDots {
                        from: Some(ref from),
                        to: Some(ref to),
                    }),
                    pr: None,
                    origin: None,
                    ref file,
                    line: Some(LineRangeArg { start: 10, end: 14 }),
                    side: Some(ThreadSide::Old),
                    body: None,
                    stdin: true,
                    repo: Some(ref repo),
                    author: Some(ref author),
                    json: true,
                }
            } if from == "origin/main"
                && to == "pr-123"
                && file == "src/a.rs"
                && repo == &PathBuf::from("/tmp/repo")
                && author == "pi"
        ));

        // Single line parses as start == end.
        let single = parse(&["--file", "a.rs", "--line", "7", "--body", "hi"]).unwrap();
        assert!(matches!(
            single.command,
            Commands::Thread {
                action: ThreadAction::New {
                    line: Some(LineRangeArg { start: 7, end: 7 }),
                    side: None,
                    ..
                }
            }
        ));

        // Invalid combinations and malformed line ranges.
        for bad in [
            &["--body", "missing file"][..],
            &["--file", "a.rs"][..],
            &["--file", "a.rs", "--body", "x", "--stdin"][..],
            &["--file", "a.rs", "--side", "old", "--body", "x"][..],
            &["--file", "a.rs", "--line", "0", "--body", "x"][..],
            &["--file", "a.rs", "--line", "0-2", "--body", "x"][..],
            &["--file", "a.rs", "--line", "5-3", "--body", "x"][..],
            &["--file", "a.rs", "--line", "abc", "--body", "x"][..],
            &["--file", "a.rs", "--line", "1-2-3", "--body", "x"][..],
        ] {
            assert!(parse(bad).is_err(), "expected parse error for {bad:?}");
        }
    }

    #[test]
    fn test_skill_subcommands_parse() {
        let setup_default = Cli::try_parse_from(["lumiere", "skill", "setup"]).unwrap();
        assert!(matches!(
            setup_default.command,
            Commands::Skill {
                action: SkillAction::Setup {
                    ref agents,
                    project: false,
                }
            } if agents.is_empty()
        ));

        let setup_explicit = Cli::try_parse_from([
            "lumiere",
            "skill",
            "setup",
            "--agent",
            "claude",
            "--agent",
            "opencode",
            "--agent",
            "vibe",
            "--project",
        ])
        .unwrap();
        assert!(matches!(
            setup_explicit.command,
            Commands::Skill {
                action: SkillAction::Setup {
                    ref agents,
                    project: true,
                }
            } if agents == &[SkillAgent::Claude, SkillAgent::OpenCode, SkillAgent::Vibe]
        ));

        let remove =
            Cli::try_parse_from(["lumiere", "skill", "remove", "--agent", "pi", "--project"])
                .unwrap();
        assert!(matches!(
            remove.command,
            Commands::Skill {
                action: SkillAction::Remove {
                    ref agents,
                    project: true,
                }
            } if agents == &[SkillAgent::Pi]
        ));

        let show = Cli::try_parse_from(["lumiere", "skill", "show"]).unwrap();
        assert!(matches!(
            show.command,
            Commands::Skill {
                action: SkillAction::Show
            }
        ));

        assert!(Cli::try_parse_from(["lumiere", "skill", "setup", "--agent", "unknown"]).is_err());
    }

    #[test]
    fn test_thread_new_pr_and_origin_parsing() {
        let parse =
            |args: &[&str]| Cli::try_parse_from([&["lumiere", "thread", "new"], args].concat());

        let pr_flag = parse(&[
            "--pr",
            "230",
            "--origin",
            "aduverger/lumiere",
            "--file",
            "src/a.rs",
            "--body",
            "looks good",
        ])
        .unwrap();
        assert!(matches!(
            pr_flag.command,
            Commands::Thread {
                action: ThreadAction::New {
                    reference: None,
                    pr: Some(ref pr),
                    origin: Some(ref origin),
                    ..
                }
            } if pr == "230" && origin == "aduverger/lumiere"
        ));

        let pr_url = parse(&[
            "https://github.com/aduverger/lumiere/pull/230",
            "--file",
            "src/a.rs",
            "--body",
            "looks good",
        ])
        .unwrap();
        assert!(matches!(
            pr_url.command,
            Commands::Thread {
                action: ThreadAction::New {
                    reference: Some(CommitReference::Single(ref url)),
                    pr: None,
                    origin: None,
                    ..
                }
            } if url == "https://github.com/aduverger/lumiere/pull/230"
        ));

        for bad in [
            &["--file", "a.rs", "--origin", "org/repo", "--body", "x"][..],
            &["HEAD", "--pr", "12", "--file", "a.rs", "--body", "x"][..],
            &[
                "https://github.com/org/repo/pull/12",
                "--pr",
                "12",
                "--file",
                "a.rs",
                "--body",
                "x",
            ][..],
        ] {
            assert!(parse(bad).is_err(), "expected parse error for {bad:?}");
        }
    }

    #[test]
    fn test_diff_projection_and_scip_override_flags_parse() {
        let code_diff =
            Cli::try_parse_from(["lumiere", "diff", "--projection", "code-diff"]).unwrap();
        assert!(matches!(
            code_diff.command,
            Commands::Diff {
                projection: Some(ProjectionKind::CodeDiff),
                ..
            }
        ));

        let impact = Cli::try_parse_from(["lumiere", "diff", "--projection", "impact"]).unwrap();
        assert!(matches!(
            impact.command,
            Commands::Diff {
                projection: Some(ProjectionKind::Impact),
                scip_before: None,
                scip_after: None,
                ..
            }
        ));

        let short = Cli::try_parse_from([
            "lumiere",
            "diff",
            "-p",
            "impact",
            "--scip-before",
            "a.scip",
            "--scip-after",
            "b.scip",
        ])
        .unwrap();
        assert!(matches!(
            short.command,
            Commands::Diff {
                projection: Some(ProjectionKind::Impact),
                scip_before: Some(ref before),
                scip_after: Some(ref after),
                ..
            } if before == &PathBuf::from("a.scip") && after == &PathBuf::from("b.scip")
        ));

        // Half-specified SCIP overrides are rejected at parse time.
        assert!(Cli::try_parse_from(["lumiere", "diff", "--scip-before", "a.scip"]).is_err());
        assert!(Cli::try_parse_from(["lumiere", "diff", "--scip-after", "b.scip"]).is_err());
        assert!(Cli::try_parse_from(["lumiere", "diff", "--projection", "unknown"]).is_err());
    }
}
