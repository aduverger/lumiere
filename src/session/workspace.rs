//! Headless session state for reviewing several repositories in a workspace folder,
//! parking each repository's [`RepoSession`] while another is active.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use crate::diff::{load_lazy_file_diffs, DiffQuery};
use crate::review::{resolve_review_target, Workspace};
use crate::vcs::VcsBackend;

use super::RepoSession;

pub struct WorkspaceSession<'a> {
    workspace: &'a Workspace,
    active: usize,
    default_query: DiffQuery,
    parked_sessions: Vec<Option<RepoSession>>,
}

impl<'a> WorkspaceSession<'a> {
    pub fn new(workspace: &'a Workspace, active: usize, default_query: DiffQuery) -> Self {
        let parked_sessions = workspace.repositories().iter().map(|_| None).collect();
        Self {
            workspace,
            active,
            default_query,
            parked_sessions,
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn active_name(&self) -> &str {
        &self.workspace.repositories()[self.active].name
    }

    fn session_of<'s>(
        &'s self,
        index: usize,
        active_session: &'s RepoSession,
    ) -> Option<&'s RepoSession> {
        if index == self.active {
            Some(active_session)
        } else {
            self.parked_sessions[index].as_ref()
        }
    }

    pub fn draft_count(&self, active_session: &RepoSession) -> usize {
        (0..self.parked_sessions.len())
            .filter_map(|index| self.session_of(index, active_session))
            .map(RepoSession::draft_count)
            .sum()
    }

    pub fn queued_count(&self, active_session: &RepoSession) -> usize {
        (0..self.parked_sessions.len())
            .filter_map(|index| self.session_of(index, active_session))
            .map(RepoSession::queued_count)
            .sum()
    }

    pub fn queued_text_for_agent(
        &self,
        active_session: &RepoSession,
        only: Option<(&str, &str)>,
    ) -> (String, bool) {
        let mut sections = Vec::new();
        let mut has_earlier_comments = false;
        for (index, repository) in self.workspace.repositories().iter().enumerate() {
            if only.is_some() && index != self.active {
                continue;
            }
            let Some(session) = self.session_of(index, active_session) else {
                continue;
            };
            let (text, has_earlier) = session.queued_text_for_agent(only);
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
        self.parked_sessions
            .iter_mut()
            .flatten()
            .map(|parked| parked.mark_sent(None))
            .sum()
    }

    pub fn repository_roots(&self) -> Vec<PathBuf> {
        self.workspace
            .repository_roots()
            .into_iter()
            .map(|(_, root)| root)
            .collect()
    }

    pub fn picker_items(&self, active_session: &RepoSession) -> Vec<String> {
        self.workspace
            .repositories()
            .iter()
            .enumerate()
            .map(|(index, repository)| {
                let mut item = repository.name.clone();
                if index == self.active {
                    item.push_str(" · current");
                }
                if !repository.is_available() {
                    item.push_str(" · unavailable");
                }
                let thread_count = self
                    .session_of(index, active_session)
                    .map_or(0, |session| session.threads.len());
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
        active_session: &mut RepoSession,
    ) -> Result<&'a dyn VcsBackend, String> {
        if index == self.active {
            return self.workspace.backend(index);
        }

        self.workspace.backend(index)?.refresh();

        let (backend, mut next_session) = match self.parked_sessions[index].take() {
            Some(mut parked) => {
                let backend = self.workspace.backend(index)?;
                let next_target = resolve_review_target(parked.vcs_query(), None, backend);
                let target_changed = parked
                    .review_target()
                    .is_some_and(|current| current != &next_target);
                parked.needs_reload = active_session.watching || target_changed;
                parked.refresh_branch(backend);
                (backend, parked)
            }
            None => {
                let initial_query = DiffQuery {
                    reference: self.default_query.reference.clone(),
                    file_filter: self.default_query.file_filter.clone(),
                    stacked: false,
                };
                let backend = self.workspace.reviewable_backend(index, &initial_query)?;
                let (file_diffs, diff_source) = load_lazy_file_diffs(&initial_query, backend);
                let review_target = resolve_review_target(Some(&initial_query), None, backend);
                let mut session = RepoSession::for_repo_lazy(
                    initial_query,
                    active_session.diff_settings.clone(),
                    file_diffs,
                    diff_source,
                    backend,
                );
                session.attach_review_store(review_target, backend);
                (backend, session)
            }
        };

        next_session.watching = active_session.watching;
        if next_session.diff_settings.hunks_only != active_session.diff_settings.hunks_only {
            next_session.diff_settings.hunks_only = active_session.diff_settings.hunks_only;
            next_session.invalidate_cache();
        }

        let prev_session = std::mem::replace(active_session, next_session);
        self.parked_sessions[self.active] = Some(prev_session);
        self.active = index;
        Ok(backend)
    }

    pub fn format_threads_for_export(
        &self,
        active_session: &RepoSession,
        only_queued: bool,
    ) -> String {
        let sections: Vec<(&str, &Path, &RepoSession)> = self
            .workspace
            .repositories()
            .iter()
            .enumerate()
            .filter_map(|(index, repository)| {
                let session = self.session_of(index, active_session)?;
                Some((repository.name.as_str(), repository.path.as_path(), session))
            })
            .collect();
        format_repository_sections(&sections, only_queued)
    }
}

fn format_repository_sections(
    sections: &[(&str, &Path, &RepoSession)],
    only_queued: bool,
) -> String {
    sections
        .iter()
        .filter(|(_, _, session)| {
            session
                .threads
                .iter()
                .any(|thread| !only_queued || thread.queued_count() > 0)
        })
        .map(|(name, path, session)| {
            repository_section(name, path, &session.format_threads_for_export(only_queued))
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
    use crate::diff::{DiffSettings, DiffSide, FileDiff};
    use crate::review::{AnnotationTarget, CommentState};
    use crate::vcs::test_utils::git;
    use crate::vcs::CommitReference;

    fn query_for(reference: Option<CommitReference>) -> DiffQuery {
        DiffQuery {
            reference,
            ..DiffQuery::default()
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

    fn filenames(session: &RepoSession) -> Vec<&str> {
        session
            .file_diffs
            .iter()
            .map(|diff| diff.filename.as_str())
            .collect()
    }

    fn open_session<'a>(
        workspace: &'a Workspace,
        query: &DiffQuery,
    ) -> (WorkspaceSession<'a>, RepoSession) {
        let backend = workspace.backend(0).expect("backend");
        let (file_diffs, diff_source) = load_lazy_file_diffs(query, backend);
        let session = RepoSession::for_repo_lazy(
            query.clone(),
            DiffSettings::default(),
            file_diffs,
            diff_source,
            backend,
        );
        (WorkspaceSession::new(workspace, 0, query.clone()), session)
    }

    fn annotate(session: &mut RepoSession, filename: &str, content: &str) {
        session.add_thread(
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
        let query = query_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut ws, mut session) = open_session(&workspace, &query);
        annotate(&mut session, "api.txt", "check this");
        session.add_thread_with_state(
            "api.txt".to_string(),
            AnnotationTarget::File,
            "api draft".to_string(),
            CommentState::Draft,
        );

        let web_backend = ws.switch_to(1, &mut session).expect("switch");
        assert_eq!(ws.active_name(), "web");
        assert_eq!(filenames(&session), vec!["web.txt"]);
        assert!(session.threads.is_empty());
        assert!(web_backend.working_tree_root().ends_with("web"));
        assert_eq!(ws.queued_count(&session), 1);
        assert_eq!(ws.draft_count(&session), 1);
        let (text_for_agent, has_earlier) = ws.queued_text_for_agent(&session, None);
        assert!(!has_earlier);
        assert!(text_for_agent.starts_with("# Repository: api ("));
        assert!(text_for_agent.ends_with("you: check this"));
        assert!(!text_for_agent.contains("api draft"));

        ws.switch_to(0, &mut session).expect("switch back");
        assert_eq!(ws.active_name(), "api");
        assert_eq!(filenames(&session), vec!["api.txt"]);
        assert_eq!(session.threads.len(), 2);
        assert_eq!(session.threads[0].comments[0].body, "check this");
    }

    #[test]
    fn test_failed_switch_keeps_the_current_repository() {
        let root = TempDir::new().unwrap();
        let api = create_repository(root.path(), "api");
        git(&api, &["checkout", "-b", "only-in-api"]);
        create_repository(root.path(), "web");
        let query = query_for(Some(CommitReference::RangeToWorkingTree {
            from: Some("only-in-api".to_string()),
        }));
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut ws, mut session) = open_session(&workspace, &query);

        let error = ws
            .switch_to(1, &mut session)
            .err()
            .expect("web lacks branch");
        assert_eq!(error, "web: invalid reference: only-in-api");
        assert_eq!(ws.active_name(), "api");
        assert_eq!(filenames(&session), vec!["api.txt"]);
    }

    #[test]
    fn test_export_groups_annotations_by_repository() {
        let file_diff = |filename: &str| {
            FileDiff::from_contents(filename.to_string(), String::new(), "content\n".to_string())
        };
        let mut api_session =
            RepoSession::new(vec![file_diff("src/api.rs")], DiffSettings::default());
        api_session.set_diff_reference(Some("origin/main...-".to_string()));
        annotate(&mut api_session, "src/api.rs", "rename this");
        let untouched_session =
            RepoSession::new(vec![file_diff("notes.md")], DiffSettings::default());
        let mut web_session = RepoSession::new(vec![file_diff("app.ts")], DiffSettings::default());
        annotate(&mut web_session, "app.ts", "missing test");

        let export = format_repository_sections(
            &[
                ("api", Path::new("/work/api"), &api_session),
                ("docs", Path::new("/work/docs"), &untouched_session),
                ("web", Path::new("/work/web"), &web_session),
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
        let query = query_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");

        {
            let backend = workspace.backend(0).expect("api backend");
            let (file_diffs, diff_source) = load_lazy_file_diffs(&query, backend);
            let mut session = RepoSession::for_repo_lazy(
                query.clone(),
                DiffSettings::default(),
                file_diffs,
                diff_source,
                backend,
            );
            session
                .attach_review_store(resolve_review_target(Some(&query), None, backend), backend);
            let mut ws = WorkspaceSession::new(&workspace, 0, query.clone());

            session.set_files_viewed(&[0], true, Some(backend));
            annotate(&mut session, "api.txt", "workspace note");
            assert!(session.viewed_files.contains(&0));

            let web_backend = ws.switch_to(1, &mut session).expect("switch");
            assert!(session.viewed_files.is_empty());
            assert!(session.threads.is_empty());
            session.set_files_viewed(&[0], true, Some(web_backend));
            assert!(session.viewed_files.contains(&0));
        }

        let standalone_api = crate::vcs::GitBackend::new(&api_dir).expect("standalone api");
        let (file_diffs, diff_source) = load_lazy_file_diffs(&query, &standalone_api);
        let mut standalone = RepoSession::for_repo_lazy(
            query.clone(),
            DiffSettings::default(),
            file_diffs,
            diff_source,
            &standalone_api,
        );
        standalone.attach_review_store(
            resolve_review_target(Some(&query), None, &standalone_api),
            &standalone_api,
        );
        assert!(standalone.viewed_files.contains(&0));
        assert_eq!(standalone.threads.len(), 1);
        assert_eq!(standalone.threads[0].comments[0].body, "workspace note");

        let api_backend = workspace.backend(0).expect("api backend");
        let (file_diffs, diff_source) = load_lazy_file_diffs(&query, api_backend);
        let mut reopened = RepoSession::for_repo_lazy(
            query.clone(),
            DiffSettings::default(),
            file_diffs,
            diff_source,
            api_backend,
        );
        reopened.attach_review_store(
            resolve_review_target(Some(&query), None, api_backend),
            api_backend,
        );
        let mut ws = WorkspaceSession::new(&workspace, 0, query);
        ws.switch_to(1, &mut reopened).expect("switch to web");
        assert!(reopened.viewed_files.contains(&0));
        assert!(reopened.threads.is_empty());

        git(&api_dir, &["checkout", "-b", "feat/other"]);
        ws.switch_to(0, &mut reopened).expect("switch back to api");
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

        let query = query_for(None);
        let workspace = Workspace::discover(root.path(), None).expect("workspace");
        let (mut ws, mut session) = open_session(&workspace, &query);

        let api_ref = Some(CommitReference::RangeToWorkingTree {
            from: Some("HEAD~1".to_string()),
        });
        session.set_compare_reference(api_ref.clone());

        ws.switch_to(1, &mut session).expect("switch to web");
        assert_eq!(session.vcs_query().and_then(|q| q.reference.as_ref()), None);
        assert_eq!(session.diff_reference, None);

        ws.switch_to(0, &mut session).expect("switch back to api");
        assert_eq!(
            session.vcs_query().and_then(|q| q.reference.as_ref()),
            api_ref.as_ref()
        );
        assert_eq!(session.diff_reference.as_deref(), Some("HEAD~1..-"));
    }
}
