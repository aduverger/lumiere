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

use crate::cli::{Cli, Commands, ReviewAction, ThreadAction, ViewMode};
use crate::config::LumiereConfig;
use crate::diff::DiffOptions;
use crate::error::LumiereError;
use crate::review::{cli as thread_cli, Workspace};
use crate::vcs::VcsBackendType;

pub fn run() -> Result<(), LumiereError> {
    let cli = Cli::parse();
    let config = LumiereConfig::build(&cli)?;

    let cwd = std::env::current_dir()?;
    let vcs_override = cli.vcs.map(VcsBackendType::from);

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
            let options = DiffOptions {
                reference,
                pr,
                detect_pr,
                file,
                watch,
                theme: theme.or(config.theme.clone()),
                stacked,
                focus,
                origin,
                wrap: wrap || config.wrap.unwrap_or(false),
                hunks_only: view.or(config.view) != Some(ViewMode::Full),
                agent_host: agent_host.or(config.agent_host),
                agent_target,
            };
            match Workspace::discover(&cwd, vcs_override) {
                Some(workspace) => ui::run_workspace_diff_ui(options, &workspace)?,
                None => {
                    let backend = vcs::get_backend(&cwd, vcs_override)?;
                    ui::run_diff_ui(options, backend.as_ref())?;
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
    vcs_override: Option<VcsBackendType>,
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
    vcs_override: Option<VcsBackendType>,
) -> Result<Vec<thread_cli::ReviewRepository>, LumiereError> {
    thread_cli::repositories_at(repo.unwrap_or(cwd), vcs_override)
        .map_err(LumiereError::CommandError)
}
