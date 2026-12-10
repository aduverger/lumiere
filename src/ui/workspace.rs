//! Session state for reviewing several repositories in a workspace folder, keeping each
//! repository's `AppState` parked while another is on screen.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use crate::diff::{load_lazy_file_diffs, DiffQuery};
use crate::review::{resolve_review_target, Workspace};
use crate::ui::state::AppState;
use crate::ui::UiLaunchOptions;
use crate::vcs::{CommitReference, VcsBackend};

struct ParkedRepository {
    state: AppState,
    reference: Option<CommitReference>,
    stacked: bool,
}

pub struct WorkspaceSession<'a> {
    workspace: &'a Workspace,
    active: usize,
    default_reference: Option<CommitReference>,
    parked_states: Vec<Option<ParkedRepository>>,
}

impl<'a> WorkspaceSession<'a> {
    pub fn new(
        workspace: &'a Workspace,
        active: usize,
        default_reference: Option<CommitReference>,
    ) -> Self {
        let parked_states = workspace.repositories().iter().map(|_| None).collect();
        Self {
            workspace,
            active,
            default_reference,
            parked_states,
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn active_name(&self) -> &str {
        &self.workspace.repositories()[self.active].name
    }

    fn state_of<'s>(&'s self, index: usize, active_state: &'s AppState) -> Option<&'s AppState> {
        if index == self.active {
            Some(active_state)
        } else {
            self.parked_states[index].as_ref().map(|p| &p.state)
        }
    }

    pub fn draft_count(&self, active_state: &AppState) -> usize {
        (0..self.parked_states.len())
            .filter_map(|index| self.state_of(index, active_state))
            .map(AppState::draft_count)
            .sum()
    }

    pub fn queued_count(&self, active_state: &AppState) -> usize {
        (0..self.parked_states.len())
            .filter_map(|index| self.state_of(index, active_state))
            .map(AppState::queued_count)
            .sum()
    }

    pub fn queued_text_for_agent(
        &self,
        active_state: &AppState,
        only: Option<(&str, &str)>,
    ) -> (String, bool) {
        let mut sections = Vec::new();
        let mut has_earlier_comments = false;
        for (index, repository) in self.workspace.repositories().iter().enumerate() {
            if only.is_some() && index != self.active {
                continue;
            }
            let Some(state) = self.state_of(index, active_state) else {
                continue;
            };
            let (text, has_earlier) = state.queued_text_for_agent(only);
            if !text.is_empty() {
                has_earlier_comments |= has_earlier;
                sections.push(repository_section(
                    &repository.name,
                    &repository.path,
                    &text,
                ));
            }
        }
        (sections.join("\n\n"), has_earlier_comments)
    }

    pub fn mark_parked_sent(&mut self) -> usize {
        self.parked_states
            .iter_mut()
            .flatten()
            .map(|parked| parked.state.mark_sent(None))
            .sum()
    }

    pub fn repository_roots(&self) -> Vec<PathBuf> {
        self.workspace
            .repository_roots()
            .into_iter()
            .map(|(_, root)| root)
            .collect()
    }

    pub fn picker_items(&self, active_state: &AppState) -> Vec<String> {
        self.workspace
            .repositories()
            .iter()
            .enumerate()
            .map(|(index, repository)| {
                let mut item = repository.name.clone();
                if index == self.active {
                    item.push_str(" · current");
                }
                if repository.backend.is_err() {
                    item.push_str(" · unavailable");
                }
                let thread_count = self
                    .state_of(index, active_state)
                    .map_or(0, |state| state.threads.len());
                if thread_count > 0 {
                    let noun = if thread_count == 1 {
                        "thread"
                    } else {
                        "threads"
                    };
                    let _ = write!(item, " · {thread_count} {noun}");
                }
                item
            })
            .collect()
    }

    pub fn switch_to(
        &mut self,
        index: usize,
        options: &mut UiLaunchOptions,
        state: &mut AppState,
    ) -> Result<&'a dyn VcsBackend, String> {
        if index == self.active {
            return self.workspace.backend(index);
        }

        self.workspace.backend(index)?.refresh();

        let (backend, mut next_state, next_reference, next_stacked) =
            match self.parked_states[index].take() {
                Some(mut parked) => {
                    let backend = self.workspace.backend(index)?;
                    let check_query =
                        repo_diff_query(&options.query, parked.reference.clone(), parked.stacked);
                    let next_target = resolve_review_target(Some(&check_query), None, backend);
                    let target_changed = parked
                        .state
                        .review_target()
                        .is_some_and(|current| current != &next_target);
                    parked.state.needs_reload = state.watching || target_changed;
                    parked.state.refresh_branch(backend);
                    (backend, parked.state, parked.reference, parked.stacked)
                }
                None => {
                    let initial_query =
                        repo_diff_query(&options.query, self.default_reference.clone(), false);
                    let backend = self.workspace.reviewable_backend(index, &initial_query)?;
                    let (file_diffs, diff_source) = load_lazy_file_diffs(&initial_query, backend);
                    let mut review_state = AppState::for_repo_lazy(
                        &initial_query,
                        options.settings.clone(),
                        options.show_sidebar,
                        file_diffs,
                        diff_source,
                        backend,
                        None,
                    );
                    let review_target = resolve_review_target(Some(&initial_query), None, backend);
                    review_state.attach_review_store(review_target, backend);
                    (backend, review_state, initial_query.reference, false)
                }
            };
        next_state.watching = state.watching;
        next_state.set_hunks_only(state.settings.hunks_only, 0);
        next_state.set_unviewed_only(state.unviewed_only);

        let prev_reference = std::mem::replace(&mut options.query.reference, next_reference);
        let prev_stacked = std::mem::replace(&mut options.query.stacked, next_stacked);
        let prev_state = std::mem::replace(state, next_state);
        self.parked_states[self.active] = Some(ParkedRepository {
            state: prev_state,
            reference: prev_reference,
            stacked: prev_stacked,
        });
        self.active = index;
        Ok(backend)
    }

    pub fn format_threads_for_export(&self, active_state: &AppState, only_queued: bool) -> String {
        let sections: Vec<(&str, &Path, &AppState)> = self
            .workspace
            .repositories()
            .iter()
            .enumerate()
            .filter_map(|(index, repository)| {
                let state = self.state_of(index, active_state)?;
                Some((repository.name.as_str(), repository.path.as_path(), state))
            })
            .collect();
        format_repository_sections(&sections, only_queued)
    }
}

fn repo_diff_query(
    base: &DiffQuery,
    reference: Option<CommitReference>,
    stacked: bool,
) -> DiffQuery {
    DiffQuery {
        reference,
        stacked,
        file_filter: base.file_filter.clone(),
    }
}

fn format_repository_sections(sections: &[(&str, &Path, &AppState)], only_queued: bool) -> String {
    sections
        .iter()
        .filter(|(_, _, state)| {
            state
                .threads
                .iter()
                .any(|thread| !only_queued || thread.queued_count() > 0)
        })
        .map(|(name, path, state)| {
            repository_section(name, path, &state.format_threads_for_export(only_queued))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn repository_section(name: &str, path: &Path, content: &str) -> String {
    format!("# Repository: {name} ({})\n\n{content}", path.display())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::diff::{DiffSide, FileDiff};
    use crate::review::AnnotationTarget;
    use crate::vcs::test_utils::git;
    use crate::vcs::CommitReference;

    fn options_for(reference: Option<CommitReference>) -> UiLaunchOptions {
        UiLaunchOptions {
            query: DiffQuery {
                reference,
                ..DiffQuery::default()
            },
            ..UiLaunchOptions::default()
        }
    }

    fn create_repository(workspace_root: &Path, name: &str) -> PathBuf {
        let dir = workspace_root.join(name);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test User"]);
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "init"]);
        fs::write(dir.join(format!("{name}.txt")), "uncommitted\n").unwrap();
        dir
    }

    fn filenames(state: &AppState) -> Vec<&str> {
        state
            .file_diffs
            .iter()
            .map(|diff| diff.filename.as_str())
            .collect()
    }

    fn open_session<'a>(
        workspace: &'a Workspace,
        options: &UiLaunchOptions,
    ) -> (WorkspaceSession<'a>, AppState) {
        let backend = workspace.backend(0).expect("backend");
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
        let state = AppState::for_repo_lazy(
            &options.query,
            options.settings.clone(),
            options.show_sidebar,
            file_diffs,
            diff_source,
            backend,
            None,
        );
        (
            WorkspaceSession::new(workspace, 0, options.query.reference.clone()),
            state,
        )
    }

    fn annotate(state: &mut AppState, filename: &str, content: &str) {
        state.add_thread(
            filename.to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            content.to_string(),
        );
    }

    #[test]
    fn test_switching_repositories_keeps_each_review_state() {
        let root = TempDir::new().unwrap();
        create_repository(root.path(), "api");
        create_repository(root.path(), "web");
        let mut options = options_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut session, mut state) = open_session(&workspace, &options);
        state.set_unviewed_only(true);
        annotate(&mut state, "api.txt", "check this");
        state.add_thread_with_state(
            "api.txt".to_string(),
            AnnotationTarget::File,
            "api draft".to_string(),
            crate::review::CommentState::Draft,
        );

        let web_backend = session
            .switch_to(1, &mut options, &mut state)
            .expect("switch");
        assert!(state.unviewed_only);
        assert_eq!(session.active_name(), "web");
        assert_eq!(filenames(&state), vec!["web.txt"]);
        assert!(state.threads.is_empty());
        assert!(web_backend.working_tree_root().ends_with("web"));
        assert_eq!(session.queued_count(&state), 1);
        assert_eq!(session.draft_count(&state), 1);
        let (text_for_agent, has_earlier) = session.queued_text_for_agent(&state, None);
        assert!(!has_earlier);
        assert!(text_for_agent.starts_with("# Repository: api ("));
        assert!(text_for_agent.ends_with("you: check this"));
        assert!(!text_for_agent.contains("api draft"));

        session
            .switch_to(0, &mut options, &mut state)
            .expect("switch back");
        assert_eq!(session.active_name(), "api");
        assert_eq!(filenames(&state), vec!["api.txt"]);
        assert_eq!(state.threads.len(), 2);
        assert_eq!(state.threads[0].comments[0].body, "check this");
    }

    #[test]
    fn test_failed_switch_keeps_the_current_repository() {
        let root = TempDir::new().unwrap();
        let api = create_repository(root.path(), "api");
        git(&api, &["checkout", "-b", "only-in-api"]);
        create_repository(root.path(), "web");
        let mut options = options_for(Some(CommitReference::RangeToWorkingTree {
            from: Some("only-in-api".to_string()),
        }));
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut session, mut state) = open_session(&workspace, &options);

        let error = session
            .switch_to(1, &mut options, &mut state)
            .err()
            .expect("web lacks branch");
        assert_eq!(error, "web: invalid reference: only-in-api");
        assert_eq!(session.active_name(), "api");
        assert_eq!(filenames(&state), vec!["api.txt"]);
    }

    #[test]
    fn test_export_groups_annotations_by_repository() {
        let file_diff = |filename: &str| {
            FileDiff::from_contents(filename.to_string(), String::new(), "content\n".to_string())
        };
        let mut api_state = AppState::new(vec![file_diff("src/api.rs")], None);
        api_state.set_diff_reference(Some("origin/main...-".to_string()));
        annotate(&mut api_state, "src/api.rs", "rename this");
        let untouched_state = AppState::new(vec![file_diff("notes.md")], None);
        let mut web_state = AppState::new(vec![file_diff("app.ts")], None);
        annotate(&mut web_state, "app.ts", "missing test");

        let export = format_repository_sections(
            &[
                ("api", Path::new("/work/api"), &api_state),
                ("docs", Path::new("/work/docs"), &untouched_state),
                ("web", Path::new("/work/web"), &web_state),
            ],
            true,
        );

        assert_eq!(
            export,
            "# Repository: api (/work/api)\n\n\
             # origin/main...-\n\n\
             **src/api.rs** line 1 (RIGHT)\n\n\
             rename this\n\n\
             # Repository: web (/work/web)\n\n\
             **app.ts** line 1 (RIGHT)\n\n\
             missing test"
        );
    }

    #[test]
    fn test_workspace_persists_review_state_per_repository_and_shares_with_single_repo() {
        let root = TempDir::new().unwrap();
        let api_dir = create_repository(root.path(), "api");
        create_repository(root.path(), "web");
        let mut options = options_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");

        {
            let backend = workspace.backend(0).expect("api backend");
            let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, backend);
            let mut state = AppState::for_repo_lazy(
                &options.query,
                options.settings.clone(),
                options.show_sidebar,
                file_diffs,
                diff_source,
                backend,
                None,
            );
            state.attach_review_store(
                resolve_review_target(Some(&options.query), None, backend),
                backend,
            );
            let mut session = WorkspaceSession::new(&workspace, 0, options.query.reference.clone());

            state.set_files_viewed(&[0], true, Some(backend));
            annotate(&mut state, "api.txt", "workspace note");
            assert!(state.viewed_files.contains(&0));

            let web_backend = session
                .switch_to(1, &mut options, &mut state)
                .expect("switch");
            assert!(state.viewed_files.is_empty());
            assert!(state.threads.is_empty());
            state.set_files_viewed(&[0], true, Some(web_backend));
            assert!(state.viewed_files.contains(&0));
        }

        // Opening `api/` standalone later sees the exact same review created in workspace mode.
        let standalone_api = crate::vcs::GitBackend::new(&api_dir).expect("standalone api");
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, &standalone_api);
        let mut standalone = AppState::for_repo_lazy(
            &options.query,
            options.settings.clone(),
            options.show_sidebar,
            file_diffs,
            diff_source,
            &standalone_api,
            None,
        );
        standalone.attach_review_store(
            resolve_review_target(Some(&options.query), None, &standalone_api),
            &standalone_api,
        );
        assert!(standalone.viewed_files.contains(&0));
        assert_eq!(standalone.threads.len(), 1);
        assert_eq!(standalone.threads[0].comments[0].body, "workspace note");

        // Reopening workspace also restores `web/`.
        let api_backend = workspace.backend(0).expect("api backend");
        let (file_diffs, diff_source) = load_lazy_file_diffs(&options.query, api_backend);
        let mut reopened = AppState::for_repo_lazy(
            &options.query,
            options.settings.clone(),
            options.show_sidebar,
            file_diffs,
            diff_source,
            api_backend,
            None,
        );
        reopened.attach_review_store(
            resolve_review_target(Some(&options.query), None, api_backend),
            api_backend,
        );
        let mut session = WorkspaceSession::new(&workspace, 0, options.query.reference.clone());
        session
            .switch_to(1, &mut options, &mut reopened)
            .expect("switch to web");
        assert!(reopened.viewed_files.contains(&0));
        assert!(reopened.threads.is_empty());

        // Switching the parked `api` repository to another branch marks it for reload on return
        // so `poll_background_updates` reloads diffs and switches `review_store` to the new branch.
        git(&api_dir, &["checkout", "-b", "feat/other"]);
        session
            .switch_to(0, &mut options, &mut reopened)
            .expect("switch back to api");
        assert!(reopened.needs_reload);
        assert_eq!(reopened.current_branch, "feat/other");
    }

    #[test]
    fn test_workspace_keeps_live_compare_reference_per_repository() {
        let root = TempDir::new().unwrap();
        let api_dir = create_repository(root.path(), "api");
        fs::write(api_dir.join("extra.txt"), "v1\n").unwrap();
        git(&api_dir, &["add", "."]);
        git(&api_dir, &["commit", "-m", "second"]);
        create_repository(root.path(), "web");

        let mut options = options_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut session, mut state) = open_session(&workspace, &options);

        let api_ref = Some(CommitReference::RangeToWorkingTree {
            from: Some("HEAD~1".to_string()),
        });
        options.query.reference = api_ref.clone();
        state.set_diff_reference(api_ref.as_ref().map(ToString::to_string));

        session
            .switch_to(1, &mut options, &mut state)
            .expect("switch to web");
        assert_eq!(options.query.reference, None);
        assert_eq!(state.diff_reference, None);

        session
            .switch_to(0, &mut options, &mut state)
            .expect("switch back to api");
        assert_eq!(options.query.reference, api_ref);
        assert_eq!(state.diff_reference.as_deref(), Some("HEAD~1..-"));
    }
}
