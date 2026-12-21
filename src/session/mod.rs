mod repo;
mod review;
mod workspace;

use std::collections::HashMap;

use tree_sitter::Tree;

use crate::diff::{DiffQuery, DiffRows, PrInfo};
use crate::review::AnnotationTarget;
use crate::vcs::{StackedCommitInfo, StackedEntry};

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

/// Source of the active review diff: either a local VCS query (optionally stepped
/// commit-by-commit) or a GitHub pull request.
#[derive(Clone, Debug)]
pub enum ReviewSource {
    Vcs {
        query: DiffQuery,
        stacked: Option<StackedState>,
    },
    GitHubPr(PrInfo),
}

impl Default for ReviewSource {
    fn default() -> Self {
        Self::Vcs {
            query: DiffQuery::default(),
            stacked: None,
        }
    }
}

impl ReviewSource {
    pub fn vcs(query: DiffQuery, stacked: Option<StackedState>) -> Self {
        Self::Vcs { query, stacked }
    }

    pub fn is_pr(&self) -> bool {
        matches!(self, Self::GitHubPr(_))
    }

    pub fn pr_info(&self) -> Option<&PrInfo> {
        match self {
            Self::GitHubPr(pr) => Some(pr),
            Self::Vcs { .. } => None,
        }
    }

    pub fn query(&self) -> Option<&DiffQuery> {
        match self {
            Self::Vcs { query, .. } => Some(query),
            Self::GitHubPr(_) => None,
        }
    }

    pub fn stacked(&self) -> Option<&StackedState> {
        match self {
            Self::Vcs { stacked, .. } => stacked.as_ref(),
            Self::GitHubPr(_) => None,
        }
    }

    pub fn is_stacked(&self) -> bool {
        self.stacked().is_some()
    }

    pub fn current_stacked_entry(&self) -> Option<&StackedEntry> {
        self.stacked().and_then(StackedState::current)
    }

    pub fn current_commit(&self) -> Option<&StackedCommitInfo> {
        self.stacked().and_then(StackedState::current_commit)
    }

    pub fn display_reference(&self) -> Option<String> {
        match self {
            Self::Vcs { query, .. } => query.reference.as_ref().map(ToString::to_string),
            Self::GitHubPr(pr) => Some(format!(
                "PR #{} ({}...{})",
                pr.number, pr.base_ref, pr.head_ref
            )),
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

#[derive(Debug, Default)]
pub struct TreeCache {
    pub old_file_trees: HashMap<String, Tree>,
    pub new_file_trees: HashMap<String, Tree>,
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
