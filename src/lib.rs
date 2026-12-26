//! Lumiere: side-by-side terminal diff viewer with live coding-agent review threads.
//!
//! The crate is organized around six internal modules:
//! - `vcs`: Git and Jujutsu repository access and revision parsing.
//! - `diff`: Diff loading, side-by-side pairing, Tree-sitter highlighting, scope context, and file watching.
//! - `review`: Threaded review discussions, concurrent review persistence, workspaces, and coding-agent hosts.
//! - `search`: In-file and global fuzzy search.
//! - `session`: Headless repository and workspace review session state.
//! - `ui`: Interactive Ratatui terminal interface.

mod cli;
mod config;
mod diff;
mod error;
mod projection;
mod review;
mod search;
mod session;
mod skill;
mod ui;
mod vcs;

use std::io::Read;

use clap::Parser;

use crate::cli::{
    Cli, Commands, ProjectionKind, ReviewAction, SkillAction, ThreadAction, ThreadSide,
};
use crate::config::{CoreConfig, ProjectionDefault};
use crate::diff::{DiffQuery, DiffSide};
pub use crate::error::LumiereError;
use crate::review::{cli as thread_cli, AnnotationTarget, Workspace};
use crate::ui::{ProjectionLaunchConfig, TuiConfig, UiLaunchOptions};
use crate::vcs::VcsKind;

#[doc(hidden)]
pub mod bench_support {
    pub use crate::diff::highlight::FileHighlighter;
    pub use crate::diff::{
        compute_side_by_side, count_added_removed, hide_unchanged_rows, DiffLayout, DiffSettings,
        FileDiff, HUNK_CONTEXT_ROWS,
    };
    pub use crate::ui::state::AppState;
    pub use crate::ui::views::{render_diff, DiffRenderInput, OverlayCache, ReviewStatus};
    pub use crate::ui::UiSettings;

    pub mod theme {
        pub use crate::ui::theme::{get, init};
    }
}

pub fn run() -> Result<(), LumiereError> {
    let cli = Cli::parse();
    let config = match &cli.command {
        Commands::Skill { .. } => CoreConfig::default(),
        _ => CoreConfig::build(&cli)?,
    };

    let cwd = std::env::current_dir()?;
    let vcs_override = cli.vcs;

    match cli.command {
        Commands::Skill { action } => run_skill_action(action, &cwd)?,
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
            layout,
            agent_host,
            agent_target,
            headless_permissions,
            projection,
            scip_before,
            scip_after,
        } => {
            let mut tui_config = TuiConfig::from_core(&config, wrap)?;
            if layout.is_some() {
                tui_config.ui_settings.layout = config.diff_layout(layout);
            }
            let projections =
                build_projection_launch_config(&config, projection, scip_before, scip_after);
            let options = UiLaunchOptions {
                query: DiffQuery {
                    reference,
                    file_filter: file,
                },
                stacked,
                pr,
                detect_pr,
                watch: watch || config.watch,
                theme: theme.or(config.theme.clone()),
                focus,
                origin,
                show_sidebar: config.sidebar,
                diff_settings: config.diff_settings(view),
                ui_settings: tui_config.ui_settings,
                agent_host: agent_host.or(config.agent_host),
                agent_target,
                headless_permissions: headless_permissions
                    .unwrap_or(config.agent.headless_permissions),
                headless_agy: config.agent.headless_agy,
                projections,
            };
            match Workspace::discover(&cwd, vcs_override) {
                Some(workspace) => {
                    ui::run_workspace_diff_ui(options, tui_config.keymap, &workspace)?;
                }
                None => {
                    let backend = vcs::get_backend(&cwd, vcs_override)?;
                    ui::run_diff_ui(options, tui_config.keymap, backend.as_ref())?;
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

fn build_projection_launch_config(
    config: &CoreConfig,
    projection: Option<ProjectionKind>,
    scip_before: Option<std::path::PathBuf>,
    scip_after: Option<std::path::PathBuf>,
) -> ProjectionLaunchConfig {
    let precomputed_scip = scip_before.zip(scip_after);
    let enabled = config.projections.impact.enabled
        || projection == Some(ProjectionKind::Impact)
        || precomputed_scip.is_some();
    let start_in_impact = enabled
        && match projection {
            Some(ProjectionKind::Impact) => true,
            Some(ProjectionKind::CodeDiff) => false,
            None => {
                precomputed_scip.is_some()
                    || config.projections.default == ProjectionDefault::Impact
            }
        };
    ProjectionLaunchConfig {
        enabled,
        start_in_impact,
        indexer: config.projections.impact.indexer.clone(),
        precomputed_scip,
    }
}

fn run_skill_action(action: SkillAction, cwd: &std::path::Path) -> Result<(), LumiereError> {
    let output = match action {
        SkillAction::Setup { agents, project } => skill::setup(cwd, &agents, project),
        SkillAction::Remove { agents, project } => skill::remove(cwd, &agents, project),
        SkillAction::Show => {
            #[expect(clippy::print_stdout, reason = "CLI subcommand output")]
            {
                print!("{}", skill::show());
            }
            return Ok(());
        }
    }
    .map_err(LumiereError::CommandError)?;
    #[expect(clippy::print_stdout, reason = "CLI subcommand output")]
    {
        println!("{output}");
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
            target,
            json,
            awaiting,
            all,
        } => thread_cli::list(
            &repositories_at(cwd, repo.as_deref(), vcs_override)?,
            awaiting,
            target.as_deref(),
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
        ThreadAction::New {
            reference,
            pr,
            origin,
            file,
            line,
            side,
            body,
            repo,
            author,
            json,
            ..
        } => {
            let body = read_comment_body(body)?;
            let target = match line {
                Some(range) => AnnotationTarget::LineRange {
                    side: match side {
                        Some(ThreadSide::Old) => DiffSide::Old,
                        Some(ThreadSide::New) | None => DiffSide::New,
                    },
                    start_line: range.start,
                    end_line: range.end,
                },
                None => AnnotationTarget::File,
            };
            thread_cli::create(thread_cli::CreateThreadRequest {
                cwd,
                repo: repo.as_deref(),
                vcs_override,
                reference: reference.as_ref(),
                pr: pr.as_deref(),
                origin: origin.as_deref(),
                file: &file,
                target,
                body: &body,
                author: author.as_deref(),
                json,
            })
        }
        ThreadAction::Reply {
            thread_id,
            body,
            repo,
            author,
            json,
            ..
        } => {
            let repositories = repositories_at(cwd, repo.as_deref(), vcs_override)?;
            let body = read_comment_body(body)?;
            thread_cli::reply(&repositories, &thread_id, &body, author.as_deref(), json)
        }
        ThreadAction::Resolve {
            thread_ids,
            repo,
            json,
        } => thread_cli::set_resolved(
            &repositories_at(cwd, repo.as_deref(), vcs_override)?,
            &thread_ids,
            true,
            json,
        ),
        ThreadAction::Reopen {
            thread_ids,
            repo,
            json,
        } => thread_cli::set_resolved(
            &repositories_at(cwd, repo.as_deref(), vcs_override)?,
            &thread_ids,
            false,
            json,
        ),
    };
    output.map_err(LumiereError::CommandError)
}

fn read_comment_body(body: Option<String>) -> std::io::Result<String> {
    match body {
        Some(body) => Ok(body),
        None => {
            let mut buffer = String::new();
            std::io::stdin().read_to_string(&mut buffer)?;
            Ok(buffer)
        }
    }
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

        for (raw_author, expected, as_json) in [
            (" claude-code ", "claude", false),
            ("grok-build", "grok", true),
            (" custom-bot ", "custom-bot", false),
        ] {
            let reply = ThreadAction::Reply {
                thread_id: thread_id.clone(),
                body: Some(format!("reply from {expected}")),
                stdin: false,
                repo: Some(root.to_path_buf()),
                author: Some(raw_author.to_string()),
                json: as_json,
            };
            let output = run_thread_action(reply, root, Some(VcsKind::Git)).unwrap();
            if as_json {
                let parsed: serde_json::Value = serde_json::from_str(&output).unwrap();
                assert_eq!(parsed["id"], thread_id);
                assert_eq!(parsed["comment"]["author_name"], expected);
            }
        }

        let review = store.load().unwrap();
        let authors: Vec<&str> = review.threads[0]
            .comments
            .iter()
            .skip(1)
            .map(|c| c.author_name.as_str())
            .collect();
        assert_eq!(authors, vec!["claude", "grok", "custom-bot"]);

        run_thread_action(
            ThreadAction::Resolve {
                thread_ids: vec![thread_id.clone()],
                repo: Some(root.to_path_buf()),
                json: false,
            },
            root,
            Some(VcsKind::Git),
        )
        .unwrap();
        assert!(store.load().unwrap().threads[0].resolved);

        run_thread_action(
            ThreadAction::Reopen {
                thread_ids: vec![thread_id],
                repo: Some(root.to_path_buf()),
                json: false,
            },
            root,
            Some(VcsKind::Git),
        )
        .unwrap();
        assert!(!store.load().unwrap().threads[0].resolved);
    }

    #[test]
    fn test_thread_new_cli_dispatch_creates_anchored_agent_thread() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        test_utils::git(root, &["init"]);
        std::fs::write(root.join("a.rs"), "fn a() {}\n").unwrap();
        test_utils::git(root, &["add", "."]);
        test_utils::git(root, &["commit", "-m", "init"]);
        std::fs::write(root.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();

        let created_json: serde_json::Value = serde_json::from_str(
            &run_thread_action(
                ThreadAction::New {
                    reference: None,
                    pr: None,
                    origin: None,
                    file: "a.rs".to_string(),
                    line: Some(cli::LineRangeArg { start: 2, end: 2 }),
                    side: None,
                    body: Some("consider renaming b".to_string()),
                    stdin: false,
                    repo: Some(root.to_path_buf()),
                    author: Some("pi".to_string()),
                    json: true,
                },
                root,
                Some(VcsKind::Git),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(created_json["file"], "a.rs");
        assert_eq!(created_json["side"], "new");
        assert_eq!(created_json["start_line"], 2);
        assert_eq!(created_json["anchored_code"], "fn b() {}");
        assert_eq!(created_json["awaiting_agent"], false);
    }

    #[test]
    fn test_projection_launch_config_matrix() {
        let mut cfg = CoreConfig::default();

        // Default config: impact disabled -> P is inactive, does not start in impact.
        let off = build_projection_launch_config(&cfg, None, None, None);
        assert!(!off.enabled);
        assert!(!off.start_in_impact);

        // `default = "impact"` still stays off unless `impact.enabled = true`.
        cfg.projections.default = ProjectionDefault::Impact;
        let off_despite_default = build_projection_launch_config(&cfg, None, None, None);
        assert!(!off_despite_default.enabled);
        assert!(!off_despite_default.start_in_impact);

        // `impact.enabled = true` with default `code-diff` starts in Code Diff with P active.
        cfg.projections.default = ProjectionDefault::CodeDiff;
        cfg.projections.impact.enabled = true;
        let enabled_code_default = build_projection_launch_config(&cfg, None, None, None);
        assert!(enabled_code_default.enabled);
        assert!(!enabled_code_default.start_in_impact);

        // `impact.enabled = true` + `default = "impact"` starts in Impact.
        cfg.projections.default = ProjectionDefault::Impact;
        let enabled_impact_default = build_projection_launch_config(&cfg, None, None, None);
        assert!(enabled_impact_default.enabled);
        assert!(enabled_impact_default.start_in_impact);

        // CLI `--projection code-diff` overrides `default = "impact"`.
        let cli_code =
            build_projection_launch_config(&cfg, Some(ProjectionKind::CodeDiff), None, None);
        assert!(cli_code.enabled);
        assert!(!cli_code.start_in_impact);

        // CLI `--projection impact` or `--scip-before`/`--scip-after` enables & activates Impact.
        cfg.projections.impact.enabled = false;
        cfg.projections.default = ProjectionDefault::CodeDiff;
        let cli_impact =
            build_projection_launch_config(&cfg, Some(ProjectionKind::Impact), None, None);
        assert!(cli_impact.enabled);
        assert!(cli_impact.start_in_impact);

        let cli_scip = build_projection_launch_config(
            &cfg,
            None,
            Some(std::path::PathBuf::from("a.scip")),
            Some(std::path::PathBuf::from("b.scip")),
        );
        assert!(cli_scip.enabled);
        assert!(cli_scip.start_in_impact);
    }
}
