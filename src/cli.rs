use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::review::agent::{AgentHostKind, HeadlessPermissions};
use crate::vcs::{CommitReference, VcsKind};

/// How much of each changed file the diff shows.
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    /// The changes, with a few lines around each
    Hunks,
    /// Every line of the file
    Full,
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

        /// Origin repository in owner/repo format (default: origin git remote)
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
    },
    /// Inspect, reply to, resolve, and reopen review threads
    Thread {
        #[command(subcommand)]
        action: ThreadAction,
    },
    /// Inspect and manage persisted review sessions
    Review {
        #[command(subcommand)]
        action: ReviewAction,
    },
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
}
