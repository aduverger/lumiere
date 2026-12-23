//! Review threads: comments anchored to a file or line range, with agent replies.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::diff::{DiffSide, FileDiff};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AnnotationTarget {
    File,
    LineRange {
        side: DiffSide,
        start_line: usize,
        end_line: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Author {
    Human,
    Agent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentState {
    Draft,
    Queued,
    Sent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: Author,
    pub author_name: String,
    pub body: String,
    pub created_at: u64,
    pub state: CommentState,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl Comment {
    pub fn human(body: String, state: CommentState) -> Self {
        Self {
            id: new_id(),
            author: Author::Human,
            author_name: "you".to_string(),
            body,
            created_at: now_seconds(),
            state,
            unread: false,
        }
    }

    pub fn agent(body: String, author_name: String) -> Self {
        Self {
            id: new_id(),
            author: Author::Agent,
            author_name,
            body,
            created_at: now_seconds(),
            state: CommentState::Sent,
            unread: true,
        }
    }

    pub fn is_draft(&self) -> bool {
        self.state == CommentState::Draft
    }

    pub fn is_queued(&self) -> bool {
        self.state == CommentState::Queued
    }

    pub fn is_sent(&self) -> bool {
        self.state == CommentState::Sent
    }

    pub fn touch(&mut self) {
        self.created_at = now_seconds();
    }

    #[cfg(feature = "jj")]
    pub fn format_time(&self) -> String {
        let ts = jiff::Timestamp::from_second(self.created_at as i64)
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        ts.to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%H:%M")
            .to_string()
    }

    #[cfg(not(feature = "jj"))]
    pub fn format_time(&self) -> String {
        format!(
            "{:02}:{:02}",
            (self.created_at / 3600) % 24,
            (self.created_at / 60) % 60
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    #[serde(rename = "file")]
    pub filename: String,
    pub target: AnnotationTarget,
    pub anchor_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_after: Option<String>,
    #[serde(default)]
    pub resolved: bool,
    #[serde(default)]
    pub outdated: bool,
    pub created_at: u64,
    pub comments: Vec<Comment>,
}

const EARLIER_COMMENTS_LABEL: &str = "earlier comments:";
const ANCHOR_CONTEXT_LINES: usize = 2;

impl Thread {
    pub fn new(
        filename: String,
        target: AnnotationTarget,
        anchor_text: Option<String>,
        first_comment: Comment,
    ) -> Self {
        Self::with_context(filename, target, anchor_text, None, None, first_comment)
    }

    pub fn with_context(
        filename: String,
        target: AnnotationTarget,
        anchor_text: Option<String>,
        context_before: Option<String>,
        context_after: Option<String>,
        first_comment: Comment,
    ) -> Self {
        Self {
            id: new_id(),
            filename,
            target,
            anchor_text,
            context_before,
            context_after,
            resolved: false,
            outdated: false,
            created_at: first_comment.created_at,
            comments: vec![first_comment],
        }
    }

    pub fn sent_comments(&self) -> impl Iterator<Item = &Comment> {
        self.comments.iter().filter(|comment| comment.is_sent())
    }

    pub fn awaiting_agent(&self) -> bool {
        !self.resolved
            && self
                .sent_comments()
                .last()
                .is_some_and(|comment| comment.author == Author::Human)
    }

    pub fn has_unread(&self) -> bool {
        !self.resolved && self.comments.iter().any(|comment| comment.unread)
    }

    pub fn has_agent_reply(&self) -> bool {
        self.comments
            .iter()
            .any(|comment| comment.author == Author::Agent)
    }

    pub fn latest_comment(&self) -> Option<&Comment> {
        self.comments
            .iter()
            .max_by_key(|comment| comment.created_at)
    }

    pub fn last_activity_at(&self) -> u64 {
        self.latest_comment()
            .map_or(self.created_at, |comment| comment.created_at)
    }

    pub fn mark_read(&mut self) -> bool {
        let mut changed = false;
        for comment in &mut self.comments {
            if comment.unread {
                comment.unread = false;
                changed = true;
            }
        }
        changed
    }

    pub fn set_resolved(&mut self, resolved: bool) -> bool {
        let changed = self.resolved != resolved;
        self.resolved = resolved;
        if resolved {
            self.mark_read();
        }
        changed
    }

    pub fn mark_latest_agent_unread(&mut self) -> bool {
        if self.resolved {
            return false;
        }
        if let Some(comment) = self
            .comments
            .iter_mut()
            .rev()
            .find(|comment| comment.author == Author::Agent)
        {
            if !comment.unread {
                comment.unread = true;
                return true;
            }
        }
        false
    }

    pub fn editable_comment(&self) -> Option<&Comment> {
        self.comments.last().filter(|comment| !comment.is_sent())
    }

    pub fn draft_comment(&self) -> Option<&Comment> {
        self.comments.last().filter(|comment| comment.is_draft())
    }

    pub fn is_draft_only(&self) -> bool {
        !self.comments.is_empty() && self.comments.iter().all(Comment::is_draft)
    }

    pub fn draft_count(&self) -> usize {
        self.comments
            .iter()
            .filter(|comment| comment.is_draft())
            .count()
    }

    pub fn queued_count(&self) -> usize {
        self.comments
            .iter()
            .filter(|comment| comment.is_queued())
            .count()
    }

    pub fn mark_sent(&mut self, only: Option<&str>) -> usize {
        let mut sent = 0;
        for comment in &mut self.comments {
            if comment.is_queued() && only.is_none_or(|id| id == comment.id) {
                comment.state = CommentState::Sent;
                comment.touch();
                sent += 1;
            }
        }
        sent
    }

    /// Inserts an agent reply after already-sent comments so unsent drafts stay last.
    pub fn add_agent_reply(&mut self, reply: Comment) {
        let sent_count = self.sent_comments().count();
        self.comments.insert(sent_count, reply);
    }

    pub fn target_label(&self) -> &'static str {
        match &self.target {
            AnnotationTarget::File => "file",
            AnnotationTarget::LineRange { side, .. } => match side {
                DiffSide::Old => "old",
                DiffSide::New => "new",
            },
        }
    }

    pub fn line_range_display(&self) -> String {
        match &self.target {
            AnnotationTarget::File => String::new(),
            AnnotationTarget::LineRange {
                start_line,
                end_line,
                ..
            } => {
                if start_line == end_line {
                    format!("L{start_line}")
                } else {
                    format!("L{start_line}-{end_line}")
                }
            }
        }
    }

    pub fn line_reference(&self) -> Option<String> {
        let AnnotationTarget::LineRange {
            side,
            start_line,
            end_line,
        } = &self.target
        else {
            return None;
        };
        let side_label = match side {
            DiffSide::Old => "LEFT",
            DiffSide::New => "RIGHT",
        };
        Some(if start_line == end_line {
            format!("line {start_line} ({side_label})")
        } else {
            format!("lines {start_line}-{end_line} ({side_label})")
        })
    }

    /// Formats the thread for the coding agent. Omits anchored code when earlier
    /// comments were already sent so follow-up prompts stay short.
    pub fn describe<'a>(&self, comments: impl Iterator<Item = &'a Comment>) -> String {
        self.describe_for_prompt(comments).0
    }

    /// Formats the thread for the coding agent and reports whether earlier sent
    /// comments were omitted.
    pub fn describe_for_prompt<'a>(
        &self,
        comments: impl Iterator<Item = &'a Comment>,
    ) -> (String, bool) {
        const MAX_CODE_LINES: usize = 40;

        let comments: Vec<&Comment> = comments.collect();
        let earlier_comments = self
            .sent_comments()
            .filter(|sent| comments.iter().all(|comment| comment.id != sent.id))
            .count();

        let mut text = format!("## Thread {} · {}", self.id, self.filename);
        if let Some(line_reference) = self.line_reference() {
            let _ = write!(text, " {line_reference}");
        }
        let states = [
            (self.resolved, "resolved"),
            (self.outdated, "outdated: the code under it changed"),
            (self.awaiting_agent(), "awaiting your reply"),
        ];
        for (_, state) in states.iter().filter(|(applies, _)| *applies) {
            let _ = write!(text, " · {state}");
        }
        if earlier_comments > 0 {
            let _ = write!(text, " · {EARLIER_COMMENTS_LABEL} {earlier_comments}");
        }

        if let Some(anchor_text) = self.anchor_text.as_ref().filter(|_| earlier_comments == 0) {
            let code_lines: Vec<&str> = anchor_text.split('\n').collect();
            let shown_lines = code_lines.len().min(MAX_CODE_LINES);
            let shown = code_lines[..shown_lines].join("\n");
            let fence = code_fence_for(&shown);
            let _ = write!(text, "\n\n{fence}\n{shown}\n{fence}");
            if shown_lines < code_lines.len() {
                let _ = write!(text, "\n({} more lines)", code_lines.len() - shown_lines);
            }
        }
        for comment in comments {
            let _ = write!(text, "\n\n{}: {}", comment.author_name, comment.body);
        }
        (text, earlier_comments > 0)
    }

    pub fn overlaps(&self, filename: &str, target: &AnnotationTarget) -> bool {
        if self.filename != filename {
            return false;
        }
        match (&self.target, target) {
            (AnnotationTarget::File, AnnotationTarget::File) => true,
            (
                AnnotationTarget::LineRange {
                    side,
                    start_line,
                    end_line,
                },
                AnnotationTarget::LineRange {
                    side: other_side,
                    start_line: other_start,
                    end_line: other_end,
                },
            ) => side == other_side && start_line <= other_end && other_start <= end_line,
            _ => false,
        }
    }

    /// Re-anchors the thread after a diff reload: stays put if unchanged, follows a
    /// unique exact match on the same side, and marks outdated otherwise.
    fn refresh_anchor(&mut self, file_diffs: &[FileDiff]) {
        let Some(diff) = file_diffs
            .iter()
            .find(|diff| diff.filename == self.filename)
        else {
            self.outdated = true;
            return;
        };
        let (
            AnnotationTarget::LineRange {
                side,
                start_line,
                end_line,
            },
            Some(anchor_text),
        ) = (&mut self.target, &self.anchor_text)
        else {
            self.outdated = false;
            return;
        };

        let file_lines: Vec<&str> = side_content(diff, *side).lines().collect();
        let anchor_lines: Vec<&str> = anchor_text.split('\n').collect();
        let anchored_at = |first_line: usize| {
            first_line >= 1
                && file_lines.get(first_line - 1..first_line - 1 + anchor_lines.len())
                    == Some(anchor_lines.as_slice())
        };
        if anchored_at(*start_line) {
            self.outdated = false;
            return;
        }

        let candidates: Vec<usize> = (1..=file_lines.len())
            .filter(|first_line| anchored_at(*first_line))
            .collect();
        let relocated = if candidates.len() == 1 {
            Some(candidates[0])
        } else if candidates.len() > 1
            && (self.context_before.is_some() || self.context_after.is_some())
        {
            let before_lines: Option<Vec<&str>> = self
                .context_before
                .as_deref()
                .map(|ctx| ctx.split('\n').collect());
            let after_lines: Option<Vec<&str>> = self
                .context_after
                .as_deref()
                .map(|ctx| ctx.split('\n').collect());
            let matches_context = |first_line: usize| {
                let before_ok = before_lines.as_ref().is_none_or(|expected| {
                    let start = first_line - 1;
                    start >= expected.len()
                        && file_lines.get(start - expected.len()..start)
                            == Some(expected.as_slice())
                });
                let after_ok = after_lines.as_ref().is_none_or(|expected| {
                    let after_start = first_line - 1 + anchor_lines.len();
                    file_lines.get(after_start..after_start + expected.len())
                        == Some(expected.as_slice())
                });
                before_ok && after_ok
            };
            let narrowed: Vec<usize> = candidates
                .into_iter()
                .filter(|&line| matches_context(line))
                .collect();
            (narrowed.len() == 1).then(|| narrowed[0])
        } else {
            None
        };

        if let Some(first_line) = relocated {
            *start_line = first_line;
            *end_line = first_line + anchor_lines.len() - 1;
            self.outdated = false;
        } else {
            self.outdated = true;
        }
    }
}

pub fn refresh_anchors(threads: &mut [Thread], file_diffs: &[FileDiff]) {
    for thread in threads {
        thread.refresh_anchor(file_diffs);
    }
}

pub fn anchor_text_for(
    file_diffs: &[FileDiff],
    filename: &str,
    target: &AnnotationTarget,
) -> Option<String> {
    let AnnotationTarget::LineRange {
        side,
        start_line,
        end_line,
    } = target
    else {
        return None;
    };
    let diff = file_diffs.iter().find(|diff| diff.filename == filename)?;
    let file_lines: Vec<&str> = side_content(diff, *side).lines().collect();
    let anchored_lines = file_lines.get(start_line.checked_sub(1)?..*end_line)?;
    Some(anchored_lines.join("\n"))
}

pub fn anchor_context_for(
    file_diffs: &[FileDiff],
    filename: &str,
    target: &AnnotationTarget,
) -> (Option<String>, Option<String>) {
    let AnnotationTarget::LineRange {
        side,
        start_line,
        end_line,
    } = target
    else {
        return (None, None);
    };
    let Some(diff) = file_diffs.iter().find(|diff| diff.filename == filename) else {
        return (None, None);
    };
    let file_lines: Vec<&str> = side_content(diff, *side).lines().collect();
    let Some(start_idx) = start_line.checked_sub(1) else {
        return (None, None);
    };
    let before = if start_idx > 0 && start_idx <= file_lines.len() {
        let from = start_idx.saturating_sub(ANCHOR_CONTEXT_LINES);
        Some(file_lines[from..start_idx].join("\n"))
    } else {
        None
    };
    let after = if *end_line < file_lines.len() {
        let to = (*end_line + ANCHOR_CONTEXT_LINES).min(file_lines.len());
        Some(file_lines[*end_line..to].join("\n"))
    } else {
        None
    };
    (before, after)
}

fn side_content(diff: &FileDiff, side: DiffSide) -> &str {
    match side {
        DiffSide::Old => &diff.old_content,
        DiffSide::New => &diff.new_content,
    }
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn code_fence_for(code: &str) -> String {
    let mut max_run = 0usize;
    let mut current_run = 0usize;
    for ch in code.chars() {
        if ch == '`' {
            current_run += 1;
            max_run = max_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    "`".repeat(max_run.max(2) + 1)
}

fn new_id() -> String {
    static CREATED_IN_THIS_PROCESS: AtomicU64 = AtomicU64::new(0);
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let mut hasher = Sha256::new();
    hasher.update(nanoseconds.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(
        CREATED_IN_THIS_PROCESS
            .fetch_add(1, Ordering::Relaxed)
            .to_le_bytes(),
    );
    let digest = hasher.finalize();
    let mut id = String::with_capacity(8);
    for byte in &digest[..4] {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_diff(filename: &str, new_content: &str) -> FileDiff {
        FileDiff::from_contents(filename.to_string(), String::new(), new_content.to_string())
    }

    fn thread_on(content: &str, start_line: usize, end_line: usize) -> Thread {
        let target = AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line,
            end_line,
        };
        let anchor_text = anchor_text_for(&[file_diff("a.rs", content)], "a.rs", &target);
        Thread::new(
            "a.rs".to_string(),
            target,
            anchor_text,
            Comment::human("check this".to_string(), CommentState::Sent),
        )
    }

    fn lines_and_outdated(thread: &Thread) -> (usize, usize, bool) {
        match thread.target {
            AnnotationTarget::LineRange {
                start_line,
                end_line,
                ..
            } => (start_line, end_line, thread.outdated),
            AnnotationTarget::File => panic!("expected a line range"),
        }
    }

    fn after_change(mut thread: Thread, new_content: &str) -> (usize, usize, bool) {
        refresh_anchors(
            std::slice::from_mut(&mut thread),
            &[file_diff("a.rs", new_content)],
        );
        lines_and_outdated(&thread)
    }

    const ORIGINAL: &str = "fn a() {\n    one();\n    two();\n}\n";

    #[test]
    fn test_thread_anchor_tracking_and_outdated_recovery() {
        let moved = after_change(
            thread_on(ORIGINAL, 2, 3),
            "// new\n// header\nfn a() {\n    one();\n    two();\n}\n",
        );
        assert_eq!(moved, (4, 5, false));

        assert_eq!(
            after_change(
                thread_on(ORIGINAL, 2, 2),
                "fn a() {\n    uno();\n    two();\n}\n"
            ),
            (2, 2, true)
        );
        assert_eq!(
            after_change(thread_on(ORIGINAL, 2, 2), "fn a() {\n    two();\n}\n"),
            (2, 2, true)
        );
        assert_eq!(
            after_change(
                thread_on(ORIGINAL, 2, 2),
                "    one();\nfn a() {\n    two();\n    one();\n}\n"
            ),
            (2, 2, true)
        );

        let mut thread = thread_on(ORIGINAL, 2, 2);
        refresh_anchors(
            std::slice::from_mut(&mut thread),
            &[file_diff("other.rs", ORIGINAL)],
        );
        assert!(thread.outdated);
        refresh_anchors(
            std::slice::from_mut(&mut thread),
            &[file_diff("a.rs", ORIGINAL)],
        );
        assert_eq!(lines_and_outdated(&thread), (2, 2, false));
    }

    #[test]
    fn test_thread_awaiting_and_agent_reply_ordering() {
        let mut thread = thread_on(ORIGINAL, 2, 2);
        assert!(thread.awaiting_agent());

        thread.comments.push(Comment::human(
            "follow-up".to_string(),
            CommentState::Queued,
        ));
        thread.add_agent_reply(Comment::agent("reply".to_string(), "pi".to_string()));

        let bodies: Vec<&str> = thread.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, vec!["check this", "reply", "follow-up"]);
        assert_eq!(
            thread.editable_comment().map(|c| c.body.as_str()),
            Some("follow-up")
        );
        assert!(!thread.awaiting_agent());

        thread.mark_sent(None);
        assert!(thread.awaiting_agent());

        thread.resolved = true;
        assert!(!thread.awaiting_agent());
    }

    #[test]
    fn test_duplicate_line_anchor_relocates_using_surrounding_context() {
        let initial = "\
fn alpha() -> Option<i32> {
    return None;
}
fn beta() -> Option<i32> {
    return None;
}
";
        let diffs = vec![file_diff("a.rs", initial)];
        let target = AnnotationTarget::LineRange {
            side: DiffSide::New,
            start_line: 5,
            end_line: 5,
        };
        let anchor_text = anchor_text_for(&diffs, "a.rs", &target);
        let (context_before, context_after) = anchor_context_for(&diffs, "a.rs", &target);
        let mut thread = Thread::with_context(
            "a.rs".to_string(),
            target,
            anchor_text,
            context_before,
            context_after,
            Comment::human("handle beta".to_string(), CommentState::Sent),
        );

        let shifted = format!("// header 1\n// header 2\n{initial}");
        refresh_anchors(
            std::slice::from_mut(&mut thread),
            &[file_diff("a.rs", &shifted)],
        );
        assert_eq!(lines_and_outdated(&thread), (7, 7, false));

        let context_rewritten = "\
fn gamma() -> Option<i32> {
    return None;
    // gamma
}
fn delta() -> Option<i32> {
    return None;
    // delta
}
";
        refresh_anchors(
            std::slice::from_mut(&mut thread),
            &[file_diff("a.rs", context_rewritten)],
        );
        assert_eq!(lines_and_outdated(&thread), (7, 7, true));
    }

    #[test]
    fn test_comment_state_serialization_and_draft_isolation() {
        let draft = Comment::human("wip".to_string(), CommentState::Draft);
        let queued = Comment::human("ready".to_string(), CommentState::Queued);
        let sent = Comment::human("done".to_string(), CommentState::Sent);

        let draft_json = serde_json::to_string(&draft).unwrap();
        let queued_json = serde_json::to_string(&queued).unwrap();
        let sent_json = serde_json::to_string(&sent).unwrap();
        assert!(draft_json.contains("\"state\":\"draft\""));
        assert!(queued_json.contains("\"state\":\"queued\""));
        assert!(sent_json.contains("\"state\":\"sent\""));

        assert_eq!(serde_json::from_str::<Comment>(&draft_json).unwrap(), draft);
        assert_eq!(
            serde_json::from_str::<Comment>(&queued_json).unwrap(),
            queued
        );
        assert_eq!(serde_json::from_str::<Comment>(&sent_json).unwrap(), sent);

        // Drafts stay last across agent replies and are never marked sent.
        let mut thread = Thread::new("a.rs".to_string(), AnnotationTarget::File, None, sent);
        thread.comments.push(draft);
        thread.add_agent_reply(Comment::agent("reply".to_string(), "pi".to_string()));
        assert_eq!(thread.draft_count(), 1);
        assert_eq!(thread.queued_count(), 0);
        assert_eq!(thread.mark_sent(None), 0);
        assert_eq!(
            thread
                .editable_comment()
                .map(|c| (c.body.as_str(), c.state)),
            Some(("wip", CommentState::Draft))
        );
    }

    #[test]
    fn test_unread_defaults_backwards_compat_and_toggle_helpers() {
        let legacy_json = r#"{
            "id": "abc12345",
            "author": "agent",
            "author_name": "pi",
            "body": "old reply",
            "created_at": 100,
            "state": "sent"
        }"#;
        let legacy: Comment = serde_json::from_str(legacy_json).unwrap();
        assert!(!legacy.unread);

        let human = Comment::human("question".to_string(), CommentState::Sent);
        assert!(!human.unread);
        assert!(!serde_json::to_string(&human).unwrap().contains("unread"));

        let agent = Comment::agent("answer".to_string(), "agy".to_string());
        assert!(agent.unread);
        assert!(serde_json::to_string(&agent)
            .unwrap()
            .contains("\"unread\":true"));

        let mut thread = Thread::new("a.rs".to_string(), AnnotationTarget::File, None, human);
        assert!(!thread.has_unread());
        assert!(!thread.mark_latest_agent_unread());

        thread.add_agent_reply(agent);
        assert!(thread.has_unread());
        assert!(thread.mark_read());
        assert!(!thread.has_unread());
        assert!(!thread.mark_read());

        assert!(thread.mark_latest_agent_unread());
        assert!(thread.has_unread());

        assert!(thread.set_resolved(true));
        assert!(thread.resolved);
        assert!(!thread.has_unread());
        assert!(!thread.comments.iter().any(|c| c.unread));
        assert!(!thread.set_resolved(true));
        assert!(!thread.mark_latest_agent_unread());

        assert!(thread.set_resolved(false));
        assert!(!thread.resolved);
        assert!(!thread.set_resolved(false));
    }

    #[test]
    fn test_describe_for_prompt_uses_dynamic_backtick_fence() {
        let plain = thread_on("fn main() {}\n", 1, 1);
        let (plain_desc, _) = plain.describe_for_prompt(plain.comments.iter());
        assert!(plain_desc.contains("\n\n```\nfn main() {}\n```\n\n"));

        let with_fences = thread_on("/// ```rust\n/// let x = 1;\n/// ```\n", 1, 3);
        let (fenced_desc, _) = with_fences.describe_for_prompt(with_fences.comments.iter());
        assert!(fenced_desc.contains("\n\n````\n/// ```rust\n/// let x = 1;\n/// ```\n````\n\n"));
    }

    #[test]
    fn test_line_range_target_serializes_side() {
        let target = AnnotationTarget::LineRange {
            side: DiffSide::Old,
            start_line: 3,
            end_line: 7,
        };
        let json = serde_json::to_string(&target).unwrap();
        assert!(json.contains("\"side\":\"old\""));
        assert_eq!(
            serde_json::from_str::<AnnotationTarget>(&json).unwrap(),
            target
        );
    }
}
