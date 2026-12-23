mod cache;
mod repo;
mod review;
mod workspace;

use crate::diff::{DiffQuery, DiffRows, PrInfo};
use crate::review::AnnotationTarget;
use crate::vcs::{CommitReference, StackedCommitInfo, StackedEntry};

pub use repo::RepoSession;
pub use workspace::WorkspaceSession;

/// Active commit-by-commit review state for stacked ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StackedState {
    pub entries: Vec<StackedEntry>,
    pub index: usize,
}

impl StackedState {
    pub fn new(entries: Vec<StackedEntry>, index: usize) -> Option<Self> {
        (!entries.is_empty()).then(|| Self {
            index: index.min(entries.len() - 1),
            entries,
        })
    }

    pub fn current(&self) -> Option<&StackedEntry> {
        self.entries.get(self.index)
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.current().and_then(StackedEntry::commit)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Source of the active review diff: a local VCS query, optionally stepped
/// commit-by-commit and/or backed by GitHub PR metadata.
#[derive(Clone, Debug, Default)]
pub struct ReviewSource {
    pub query: DiffQuery,
    pub stacked: Option<StackedState>,
    pub pr: Option<PrInfo>,
}

impl ReviewSource {
    pub fn vcs(query: DiffQuery, stacked: Option<StackedState>) -> Self {
        Self {
            query,
            stacked,
            pr: None,
        }
    }

    pub fn pr(query: DiffQuery, stacked: Option<StackedState>, pr: PrInfo) -> Self {
        Self {
            query,
            stacked,
            pr: Some(pr),
        }
    }

    pub fn is_pr(&self) -> bool {
        self.pr.is_some()
    }

    pub fn pr_info(&self) -> Option<&PrInfo> {
        self.pr.as_ref()
    }

    pub fn query(&self) -> &DiffQuery {
        &self.query
    }

    pub fn stacked(&self) -> Option<&StackedState> {
        self.stacked.as_ref()
    }

    pub fn is_stacked(&self) -> bool {
        self.stacked.is_some()
    }

    pub fn current_stacked_entry(&self) -> Option<&StackedEntry> {
        self.stacked.as_ref().and_then(StackedState::current)
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.stacked.as_ref().and_then(StackedState::current_commit)
    }

    pub fn display_reference(&self) -> Option<String> {
        if let Some(pr) = &self.pr {
            Some(pr.display_summary())
        } else {
            self.query.reference.as_ref().map(ToString::to_string)
        }
    }

    /// Reference label for diffs that do not target the local working tree.
    pub fn non_working_tree_diff_label(&self) -> Option<String> {
        if let Some(stacked) = &self.stacked {
            return match stacked.current()? {
                StackedEntry::Commit(commit) => Some(match self.display_reference() {
                    Some(reference) => format!("commit {} ({reference})", commit.short_id),
                    None => format!("commit {}", commit.short_id),
                }),
                StackedEntry::WorkingTree => None,
            };
        }
        if let Some(pr) = &self.pr {
            return Some(pr.display_summary());
        }
        match self.query.reference.as_ref()? {
            CommitReference::RangeToWorkingTree { .. }
            | CommitReference::MergeBaseToWorkingTree { .. } => None,
            reference => Some(reference.to_string()),
        }
    }
}

/// Outcome returned by [`RepoSession::reload_from_source`].
#[derive(Debug, Default)]
pub struct ReloadOutcome {
    pub active_file: usize,
    pub warning: Option<String>,
    pub should_start_stats: bool,
    pub files_reloaded: bool,
}

pub fn find_thread_anchor_row(rows: DiffRows<'_>, target: &AnnotationTarget) -> Option<usize> {
    let AnnotationTarget::LineRange { side, end_line, .. } = target else {
        return None;
    };
    rows.iter()
        .position(|dl| dl.line_number(*side) == Some(*end_line))
}

pub fn thread_row_span(rows: DiffRows<'_>, target: &AnnotationTarget) -> Option<(usize, usize)> {
    let AnnotationTarget::LineRange {
        side,
        start_line,
        end_line,
    } = target
    else {
        return None;
    };
    let end_row = find_thread_anchor_row(rows, target)?;
    let start_row = rows
        .iter()
        .take(end_row + 1)
        .position(|dl| {
            dl.line_number(*side)
                .is_some_and(|n| n >= *start_line && n <= *end_line)
        })
        .unwrap_or(end_row);
    Some((start_row, end_row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::{DiffSettings, DiffSide, DiffSource, FileDiff};

    fn session_for(source: ReviewSource) -> RepoSession {
        let diff =
            FileDiff::from_contents("a.rs".to_string(), String::new(), "fn a() {}\n".to_string());
        RepoSession::build(
            vec![diff],
            DiffSettings::default(),
            DiffSource::Eager,
            source,
        )
    }

    #[test]
    fn test_queued_text_includes_diff_line_only_for_non_working_tree_sources() {
        let range: CommitReference = "origin/main...pr-123".parse().unwrap();
        let mut session = session_for(ReviewSource::vcs(
            DiffQuery {
                reference: Some(range),
                file_filter: None,
            },
            None,
        ));
        // No queued comments -> stays empty (no dangling `Diff:` line).
        assert_eq!(session.queued_text_for_agent(None), (String::new(), false));

        session.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            "check this".to_string(),
        );
        let (text, _) = session.queued_text_for_agent(None);
        assert!(text.starts_with("Diff: origin/main...pr-123\n\n## Thread "));

        // Stacked commit includes commit short id + range; trailing working-tree step omits `Diff:`.
        let entries = vec![
            StackedEntry::Commit(StackedCommitInfo {
                commit_id: "a1b2c3d4e5f6".to_string(),
                short_id: "a1b2c3d".to_string(),
                change_id: None,
                summary: "commit".to_string(),
            }),
            StackedEntry::WorkingTree,
        ];
        session.enter_stacked_mode(entries, 0);
        assert!(session
            .queued_text_for_agent(None)
            .0
            .starts_with("Diff: commit a1b2c3d (origin/main...pr-123)\n\n## Thread "));
        session.set_stacked_index(1);
        assert!(session
            .queued_text_for_agent(None)
            .0
            .starts_with("## Thread "));

        // Working-tree references omit `Diff:`.
        session.set_compare_reference(Some("origin/main...-".parse().unwrap()));
        assert!(session
            .queued_text_for_agent(None)
            .0
            .starts_with("## Thread "));

        // GitHub PR includes PR summary with commit SHAs so agents can read any PR file via git.
        let pr_info = PrInfo {
            number: 123,
            node_id: "PR_kwDO123".to_string(),
            repo_owner: "aduverger".to_string(),
            repo_name: "lumiere".to_string(),
            base_ref: "main".to_string(),
            head_ref: "feat".to_string(),
            base_oid: "1111111111111111111111111111111111111111".to_string(),
            head_oid: "2222222222222222222222222222222222222222".to_string(),
            base_repo_owner: "aduverger".to_string(),
            head_repo_owner: Some("aduverger".to_string()),
        };
        let pr_query = DiffQuery {
            reference: Some(pr_info.commit_reference()),
            file_filter: None,
        };
        let mut pr_session = session_for(ReviewSource::pr(pr_query, None, pr_info));
        pr_session.add_thread(
            "a.rs".to_string(),
            AnnotationTarget::File,
            "lgtm?".to_string(),
        );
        assert!(pr_session
            .queued_text_for_agent(None)
            .0
            .starts_with("Diff: PR #123 (main...feat, 111111111111...222222222222)\n\n## Thread "));

        // Stacked commit in a PR includes commit short ID + PR summary.
        pr_session.enter_stacked_mode(
            vec![StackedEntry::Commit(StackedCommitInfo {
                commit_id: "2222222222222222222222222222222222222222".to_string(),
                short_id: "2222222".to_string(),
                change_id: None,
                summary: "pr commit".to_string(),
            })],
            0,
        );
        assert!(pr_session.queued_text_for_agent(None).0.starts_with(
            "Diff: commit 2222222 (PR #123 (main...feat, 111111111111...222222222222))\n\n## Thread "
        ));
    }
}
