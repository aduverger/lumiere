//! Lumiere: side-by-side terminal diff viewer with live coding-agent review threads.
//!
//! The crate is organized around five core modules:
//! - [`vcs`]: Git and Jujutsu repository access and revision parsing.
//! - [`diff`]: Diff loading, side-by-side pairing, Tree-sitter highlighting, scope context, and file watching.
//! - [`review`]: Threaded review discussions, concurrent review persistence, workspaces, and coding-agent hosts.
//! - [`search`]: In-file and global fuzzy search.
//! - [`ui`]: Interactive Ratatui terminal interface.

pub mod cli;
pub mod config;
pub mod diff;
pub mod error;
pub mod review;
pub mod search;
pub mod ui;
pub mod vcs;

use std::io::Read;

use clap::Parser;

use crate::cli::{Cli, Commands, ReviewAction, ThreadAction};
use crate::config::LumiereConfig;
use crate::diff::DiffQuery;
use crate::error::LumiereError;
use crate::review::{cli as thread_cli, Workspace};
use crate::ui::UiLaunchOptions;
use crate::vcs::VcsKind;

pub fn run() -> Result<(), LumiereError> {
    let cli = Cli::parse();
    let config = LumiereConfig::build(&cli)?;

    let cwd = std::env::current_dir()?;
    let vcs_override = cli.vcs;

    match cli.command {
        Commands::Diff {
            reference,
            pr,
            detect_pr,
            file,
            watch,
            theme,
            stacked,
            focus,
            origin,
            wrap,
            view,
            agent_host,
            agent_target,
        } => {
            let options = UiLaunchOptions {
                query: DiffQuery {
                    reference,
                    file_filter: file,
                    stacked,
                },
                pr,
                detect_pr,
                watch: watch || config.watch,
                theme: theme.or(config.theme.clone()),
                focus,
                origin,
                show_sidebar: config.sidebar,
                settings: config.diff_view_settings(wrap, view),
                agent_host: agent_host.or(config.agent_host),
                agent_target,
            };
            match Workspace::discover(&cwd, vcs_override) {
                Some(workspace) => ui::run_workspace_diff_ui(options, config.keymap, &workspace)?,
                None => {
                    let backend = vcs::get_backend(&cwd, vcs_override)?;
                    ui::run_diff_ui(options, config.keymap, backend.as_ref())?;
                }
            }
        }
        Commands::Thread { action } => {
            let output = run_thread_action(action, &cwd, vcs_override)?;
            #[expect(clippy::print_stdout, reason = "CLI subcommand output")]
            {
                println!("{output}");
            }
        }
        Commands::Review { action } => {
            let output = match action {
                ReviewAction::List { repo, json } => thread_cli::list_reviews(
                    &repositories_at(&cwd, repo.as_deref(), vcs_override)?,
                    json,
                ),
                ReviewAction::Clear { repo, target, all } => thread_cli::clear_reviews(
                    &repositories_at(&cwd, repo.as_deref(), vcs_override)?,
                    target.as_deref(),
                    all,
                ),
            };
            #[expect(clippy::print_stdout, reason = "CLI subcommand output")]
            {
                println!("{}", output.map_err(LumiereError::CommandError)?);
            }
        }
    }

    Ok(())
}

fn run_thread_action(
    action: ThreadAction,
    cwd: &std::path::Path,
    vcs_override: Option<VcsKind>,
) -> Result<String, LumiereError> {
    let output = match action {
        ThreadAction::List {
            repo,
            json,
            awaiting,
            all,
        } => thread_cli::list(
            &repositories_at(cwd, repo.as_deref(), vcs_override)?,
            awaiting,
            all,
            json,
        ),
        ThreadAction::Show {
            thread_id,
            repo,
            json,
        } => thread_cli::show(
            &repositories_at(cwd, repo.as_deref(), vcs_override)?,
            &thread_id,
            json,
        ),
        ThreadAction::Reply {
            thread_id,
            body,
            repo,
            author,
            ..
        } => {
            let repositories = repositories_at(cwd, repo.as_deref(), vcs_override)?;
            let body = match body {
                Some(body) => body,
                None => {
                    let mut buffer = String::new();
                    std::io::stdin().read_to_string(&mut buffer)?;
                    buffer
                }
            };
            let author = author
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map_or_else(
                    || {
                        review::agent::detect_calling_agent()
                            .unwrap_or("agent")
                            .to_string()
                    },
                    |name| {
                        review::agent::canonical_agent_name(name)
                            .unwrap_or(name)
                            .to_string()
                    },
                );
            thread_cli::reply(&repositories, &thread_id, &body, &author)
        }
    };
    output.map_err(LumiereError::CommandError)
}

fn repositories_at(
    cwd: &std::path::Path,
    repo: Option<&std::path::Path>,
    vcs_override: Option<VcsKind>,
) -> Result<Vec<thread_cli::ReviewRepository>, LumiereError> {
    thread_cli::repositories_at(repo.unwrap_or(cwd), vcs_override)
        .map_err(LumiereError::CommandError)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::DiffSide;
    use crate::review::{
        current_review_target, AnnotationTarget, Comment, CommentState, ReviewStore, Thread,
    };
    use crate::vcs::{test_utils, GitBackend, VcsBackend};

    #[test]
    fn test_thread_reply_normalizes_known_author_aliases_and_preserves_custom_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        test_utils::git(root, &["init"]);
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        test_utils::git(root, &["add", "."]);
        test_utils::git(root, &["commit", "-m", "init"]);

        let backend = GitBackend::new(root).unwrap();
        let store = ReviewStore::for_repository(
            backend.repository_common_dir(),
            current_review_target(&backend),
        )
        .unwrap();
        let thread = Thread::new(
            "a.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            Some("fn a() {}".to_string()),
            Comment::human("question".to_string(), CommentState::Sent),
        );
        let thread_id = thread.id.clone();
        store
            .update(None, |review| review.threads.push(thread))
            .unwrap();

        for (raw_author, expected) in [
            (" claude-code ", "claude"),
            ("grok-build", "grok"),
            (" custom-bot ", "custom-bot"),
        ] {
            let reply = ThreadAction::Reply {
                thread_id: thread_id.clone(),
                body: Some(format!("reply from {expected}")),
                stdin: false,
                repo: Some(root.to_path_buf()),
                author: Some(raw_author.to_string()),
            };
            run_thread_action(reply, root, Some(VcsKind::Git)).unwrap();
        }

        let review = store.load().unwrap();
        let authors: Vec<&str> = review.threads[0]
            .comments
            .iter()
            .skip(1)
            .map(|c| c.author_name.as_str())
            .collect();
        assert_eq!(authors, vec!["claude", "grok", "custom-bot"]);
    }
}
