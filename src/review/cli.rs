//! `lumiere thread` and `lumiere review`: CLI interfaces for inspecting and replying
//! to review threads and managing persisted review sessions.

use std::fmt::Write;
use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

use super::agent::{detect_calling_agent, KnownAgent};
use super::store::{
    current_review_target, resolve_review_target, Review, ReviewStore, ReviewTarget,
};
use super::thread::{anchor_context_for, anchor_text_for, AnnotationTarget, Comment, Thread};
use super::workspace::Workspace;
use crate::diff::github::{ensure_pr_commits_local, fetch_pr_info, is_pr_url, PrInfo};
use crate::diff::{load_single_file_diff, DiffQuery, DiffSide, FileDiff, FileStatus};
use crate::vcs::{self, CommitReference, VcsBackend, VcsKind};

pub struct ReviewRepository {
    name: String,
    root: PathBuf,
    common_dir: PathBuf,
    active_target: ReviewTarget,
}

pub fn repositories_at(
    path: &Path,
    vcs_override: Option<VcsKind>,
) -> Result<Vec<ReviewRepository>, String> {
    if let Some(workspace) = Workspace::discover(path, vcs_override) {
        return Ok(workspace
            .repositories()
            .iter()
            .map(|repo| match repo.backend() {
                Ok(backend) => ReviewRepository {
                    name: repo.name.clone(),
                    root: without_trailing_slash(backend.working_tree_root()),
                    common_dir: without_trailing_slash(backend.repository_common_dir()),
                    active_target: current_review_target(backend),
                },
                Err(_) => {
                    let root = without_trailing_slash(&repo.path);
                    ReviewRepository {
                        name: repo.name.clone(),
                        common_dir: root.clone(),
                        root,
                        active_target: ReviewTarget::Detached,
                    }
                }
            })
            .collect());
    }
    let backend = vcs::get_backend(path, vcs_override).map_err(|error| error.to_string())?;
    Ok(vec![repository_from_backend(backend.as_ref())])
}

fn repository_from_backend(backend: &dyn VcsBackend) -> ReviewRepository {
    let root = without_trailing_slash(backend.working_tree_root());
    let common_dir = without_trailing_slash(backend.repository_common_dir());
    let active_target = current_review_target(backend);
    let name = root.file_name().map_or_else(
        || root.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    ReviewRepository {
        name,
        root,
        common_dir,
        active_target,
    }
}

fn without_trailing_slash(path: &Path) -> PathBuf {
    path.components().collect()
}

fn sort_reviews_active_first(reviews: &mut [Review], active_target: &ReviewTarget) {
    reviews.sort_by(|a, b| {
        let a_cur = &a.target == active_target;
        let b_cur = &b.target == active_target;
        b_cur
            .cmp(&a_cur)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.target.key().cmp(&b.target.key()))
    });
}

fn find_sent_thread<'a>(review: &'a Review, thread_id: &str) -> Option<&'a Thread> {
    review
        .threads
        .iter()
        .find(|t| t.id == thread_id && t.sent_comments().next().is_some())
}

fn visible_threads(
    repository: &ReviewRepository,
    awaiting: bool,
    target_query: Option<&str>,
    all_reviews: bool,
) -> Result<Vec<(ReviewTarget, Thread)>, String> {
    let reviews = if all_reviews || target_query.is_some() {
        let mut listed = ReviewStore::list_for_repository(&repository.common_dir)?;
        if let Some(query) = target_query.filter(|_| !all_reviews) {
            listed.retain(|review| review.target.matches_query(query));
        }
        sort_reviews_active_first(&mut listed, &repository.active_target);
        listed
    } else {
        let review =
            ReviewStore::for_repository(&repository.common_dir, repository.active_target.clone())?
                .load()?;
        if review.threads.is_empty() {
            Vec::new()
        } else {
            vec![review]
        }
    };

    Ok(reviews
        .into_iter()
        .flat_map(|review| {
            let target = review.target;
            review
                .threads
                .into_iter()
                .filter(|thread| thread.sent_comments().next().is_some())
                .filter(move |thread| !awaiting || thread.awaiting_agent())
                .map(move |thread| (target.clone(), thread))
        })
        .collect())
}

fn target_json_fields(target: &AnnotationTarget) -> (Value, Value, Value) {
    match target {
        AnnotationTarget::File => (Value::Null, Value::Null, Value::Null),
        AnnotationTarget::LineRange {
            side,
            start_line,
            end_line,
        } => (json!(side), json!(start_line), json!(end_line)),
    }
}

fn thread_json(repository: &ReviewRepository, target: &ReviewTarget, thread: &Thread) -> Value {
    let (side, start_line, end_line) = target_json_fields(&thread.target);
    json!({
        "id": thread.id,
        "repository": repository.name,
        "repository_path": repository.root,
        "review_target": target.key(),
        "file": thread.filename,
        "side": side,
        "start_line": start_line,
        "end_line": end_line,
        "anchored_code": thread.anchor_text,
        "resolved": thread.resolved,
        "outdated": thread.outdated,
        "awaiting_agent": thread.awaiting_agent(),
        "comments": thread
            .sent_comments()
            .map(|comment| json!({
                "author": comment.author,
                "author_name": comment.author_name,
                "body": comment.body,
                "created_at": comment.created_at,
            }))
            .collect::<Vec<_>>(),
    })
}

fn reply_json(
    repository: &ReviewRepository,
    target: &ReviewTarget,
    thread: &Thread,
    comment: &Comment,
) -> Value {
    let (side, start_line, end_line) = target_json_fields(&thread.target);
    json!({
        "id": thread.id,
        "repository": repository.name,
        "repository_path": repository.root,
        "review_target": target.key(),
        "file": thread.filename,
        "side": side,
        "start_line": start_line,
        "end_line": end_line,
        "comment": {
            "id": comment.id,
            "author": comment.author,
            "author_name": comment.author_name,
            "body": comment.body,
            "created_at": comment.created_at,
        },
    })
}

struct LocatedThread<'a> {
    repository: &'a ReviewRepository,
    target: ReviewTarget,
    thread: Thread,
}

fn locate_sent_thread<'a>(
    repositories: &'a [ReviewRepository],
    thread_id: &str,
) -> Result<Option<LocatedThread<'a>>, String> {
    for repository in repositories {
        let active =
            ReviewStore::for_repository(&repository.common_dir, repository.active_target.clone())?
                .load()?;
        if let Some(thread) = find_sent_thread(&active, thread_id).cloned() {
            return Ok(Some(LocatedThread {
                repository,
                target: active.target,
                thread,
            }));
        }
        for review in ReviewStore::list_for_repository(&repository.common_dir)? {
            if review.target == repository.active_target {
                continue;
            }
            if let Some(thread) = find_sent_thread(&review, thread_id).cloned() {
                return Ok(Some(LocatedThread {
                    repository,
                    target: review.target,
                    thread,
                }));
            }
        }
    }
    Ok(None)
}

fn repository_heading(repository: &ReviewRepository) -> String {
    format!(
        "# Repository: {} ({})",
        repository.name,
        repository.root.display()
    )
}

fn no_such_thread(thread_id: &str) -> String {
    format!("no thread {thread_id} here; run `lumiere thread list` to see the thread ids")
}

fn format_shown_thread(
    repository: &ReviewRepository,
    target: &ReviewTarget,
    thread: &Thread,
    json: bool,
) -> Result<String, String> {
    if json {
        return serde_json::to_string_pretty(&thread_json(repository, target, thread))
            .map_err(|error| error.to_string());
    }
    let mut text = repository_heading(repository);
    if target != &repository.active_target {
        let _ = write!(text, "\n\n[{}]", target.display_label());
    }
    let _ = write!(text, "\n\n{}", thread.describe(thread.sent_comments()));
    Ok(text)
}

pub fn show(
    repositories: &[ReviewRepository],
    thread_id: &str,
    json: bool,
) -> Result<String, String> {
    let Some(located) = locate_sent_thread(repositories, thread_id)? else {
        return Err(no_such_thread(thread_id));
    };
    format_shown_thread(located.repository, &located.target, &located.thread, json)
}

pub fn list(
    repositories: &[ReviewRepository],
    awaiting: bool,
    target_query: Option<&str>,
    all_reviews: bool,
    json: bool,
) -> Result<String, String> {
    if target_query.is_some_and(|query| query.trim().is_empty()) {
        return Err("--target cannot be empty".to_string());
    }
    let mut json_threads = Vec::new();
    let mut sections = Vec::new();
    for repository in repositories {
        let threads = visible_threads(repository, awaiting, target_query, all_reviews)?;
        if threads.is_empty() {
            continue;
        }
        json_threads.extend(
            threads
                .iter()
                .map(|(target, thread)| thread_json(repository, target, thread)),
        );
        let mut section = repository_heading(repository);
        for (target, thread) in &threads {
            if all_reviews && target != &repository.active_target {
                let _ = write!(section, "\n\n[{}]", target.display_label());
            }
            let _ = write!(section, "\n\n{}", thread.describe(thread.sent_comments()));
        }
        sections.push(section);
    }

    if json {
        return serde_json::to_string_pretty(&json_threads).map_err(|error| error.to_string());
    }
    if sections.is_empty() {
        return Ok(if awaiting {
            "No thread is awaiting a reply.".to_string()
        } else {
            "No threads.".to_string()
        });
    }
    Ok(sections.join("\n\n"))
}

fn resolve_agent_author(author: Option<&str>) -> String {
    author
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(
            || {
                detect_calling_agent()
                    .map_or("agent", KnownAgent::as_str)
                    .to_string()
            },
            |name| {
                KnownAgent::from_name(name)
                    .map_or(name, |agent| agent.as_str())
                    .to_string()
            },
        )
}

pub struct CreateThreadRequest<'a> {
    pub cwd: &'a Path,
    pub repo: Option<&'a Path>,
    pub vcs_override: Option<VcsKind>,
    pub reference: Option<&'a CommitReference>,
    pub pr: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub file: &'a str,
    pub target: AnnotationTarget,
    pub body: &'a str,
    pub author: Option<&'a str>,
    pub json: bool,
}

fn clean_relative_path(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn canonicalize_with_missing_tail(path: &Path) -> Option<PathBuf> {
    let mut existing = path;
    let mut tail = Vec::new();
    while !existing.exists() {
        tail.push(existing.file_name()?.to_os_string());
        existing = existing.parent()?;
    }
    let mut resolved = existing.canonicalize().ok()?;
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    Some(resolved)
}

fn strip_repo_prefix(abs_path: &Path, repo_root: &Path) -> Option<String> {
    if let Ok(rel) = abs_path.strip_prefix(repo_root) {
        return clean_relative_path(rel);
    }
    let canonical_root = repo_root.canonicalize().ok()?;
    if let Ok(rel) = abs_path.strip_prefix(&canonical_root) {
        return clean_relative_path(rel);
    }
    let resolved = canonicalize_with_missing_tail(abs_path)?;
    let rel = resolved.strip_prefix(&canonical_root).ok()?;
    clean_relative_path(rel)
}

fn is_within_repo(path: &Path, repo_root: &Path) -> bool {
    if path.starts_with(repo_root) {
        return true;
    }
    matches!(
        (path.canonicalize(), repo_root.canonicalize()),
        (Ok(left), Ok(right)) if left.starts_with(&right)
    )
}

fn resolve_file_candidates(raw: &str, repo_root: &Path, cwd: &Path) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Err("--file cannot be empty".to_string());
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return strip_repo_prefix(path, repo_root)
            .map(|rel| vec![rel])
            .ok_or_else(|| format!("file '{raw}' is outside repository {}", repo_root.display()));
    }

    let mut candidates = Vec::new();
    if let Some(repo_rel) = clean_relative_path(path) {
        candidates.push(repo_rel);
    }
    if is_within_repo(cwd, repo_root) {
        if let Some(cwd_rel) = strip_repo_prefix(&cwd.join(path), repo_root) {
            if !candidates.contains(&cwd_rel) {
                candidates.push(cwd_rel);
            }
        }
    }
    if candidates.is_empty() {
        return Err(format!("invalid file path '{raw}'"));
    }
    Ok(candidates)
}

fn validate_thread_target(diff: &FileDiff, target: &AnnotationTarget) -> Result<(), String> {
    let AnnotationTarget::LineRange {
        side,
        start_line,
        end_line,
    } = *target
    else {
        return Ok(());
    };
    if diff.is_binary {
        return Err(format!(
            "file '{}' is binary; omit --line to create a file-level thread",
            diff.filename
        ));
    }
    if start_line == 0 || start_line > end_line {
        return Err(format!("invalid line range {start_line}-{end_line}"));
    }
    let (content, side_name) = match side {
        DiffSide::Old => (&diff.old_content, "old"),
        DiffSide::New => (&diff.new_content, "new"),
    };
    let line_count = content.lines().count();
    if line_count == 0 {
        let hint = match (diff.status, side) {
            (FileStatus::Deleted, DiffSide::New) => " (file was deleted; try --side old)",
            (FileStatus::Added, DiffSide::Old) => " (file was added; try --side new)",
            _ => "",
        };
        return Err(format!(
            "file '{}' has no lines on the {side_name} side{hint}",
            diff.filename
        ));
    }
    if end_line > line_count {
        return Err(format!(
            "line {end_line} is out of range for '{}' on the {side_name} side (1..={line_count})",
            diff.filename
        ));
    }
    Ok(())
}

fn extract_pr_input<'a>(
    pr: Option<&'a str>,
    reference: Option<&'a CommitReference>,
) -> Result<Option<&'a str>, String> {
    if pr.is_some() && reference.is_some() {
        return Err("--pr cannot be combined with a positional reference".to_string());
    }
    if let Some(raw) = pr {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("--pr cannot be empty".to_string());
        }
        return Ok(Some(trimmed));
    }
    if let Some(CommitReference::Single(raw)) = reference {
        if is_pr_url(raw) {
            return Ok(Some(raw.as_str()));
        }
    }
    Ok(None)
}

enum ResolvedRepo {
    Single(Box<dyn VcsBackend>),
    Workspace { workspace: Workspace, index: usize },
}

impl ResolvedRepo {
    fn backend(&self) -> Result<&dyn VcsBackend, String> {
        match self {
            Self::Single(backend) => Ok(backend.as_ref()),
            Self::Workspace { workspace, index } => workspace.backend(*index),
        }
    }
}

fn resolve_create_repo(
    repo_path: &Path,
    vcs_override: Option<VcsKind>,
    pr_input: Option<&str>,
    origin: Option<&str>,
) -> Result<(ResolvedRepo, Option<String>), String> {
    if let Some(workspace) = Workspace::discover(repo_path, vcs_override) {
        let Some(pr_input) = pr_input else {
            return Err("thread new needs a single repository; pass --repo <path>".to_string());
        };
        let (index, passthrough_origin) = workspace.resolve_pr_repository(pr_input, origin)?;
        return Ok((
            ResolvedRepo::Workspace { workspace, index },
            passthrough_origin,
        ));
    }
    let backend = vcs::get_backend(repo_path, vcs_override).map_err(|error| error.to_string())?;
    Ok((ResolvedRepo::Single(backend), origin.map(str::to_string)))
}

fn missing_file_error(
    file: &str,
    pr_info: Option<&PrInfo>,
    reference: Option<&CommitReference>,
) -> String {
    if let Some(pr) = pr_info {
        format!(
            "file '{file}' is not in the diff for {}",
            pr.display_summary()
        )
    } else if let Some(reference) = reference {
        format!("file '{file}' is not in the diff for {reference}")
    } else {
        format!("file '{file}' is not in the working tree diff")
    }
}

pub fn create(request: CreateThreadRequest<'_>) -> Result<String, String> {
    create_with_pr_fetcher(request, fetch_pr_info)
}

fn create_with_pr_fetcher<F>(
    request: CreateThreadRequest<'_>,
    fetch_pr: F,
) -> Result<String, String>
where
    F: FnOnce(&str, Option<&str>, Option<&str>) -> Result<PrInfo, String>,
{
    let body = request.body.trim();
    if body.is_empty() {
        return Err("the comment is empty".to_string());
    }
    if request.file.trim().is_empty() {
        return Err("--file cannot be empty".to_string());
    }

    let pr_input = extract_pr_input(request.pr, request.reference)?;
    let repo_path = request.repo.unwrap_or(request.cwd);
    let (resolved_repo, origin_override) =
        resolve_create_repo(repo_path, request.vcs_override, pr_input, request.origin)?;
    let backend = resolved_repo.backend()?;
    let repository = repository_from_backend(backend);

    let pr_info = match pr_input {
        Some(pr_input) => {
            let origin_url = backend.origin_remote_url();
            let pr_info = fetch_pr(pr_input, origin_override.as_deref(), origin_url.as_deref())?;
            ensure_pr_commits_local(&pr_info, backend)?;
            Some(pr_info)
        }
        None => None,
    };
    let pr_reference = pr_info.as_ref().map(PrInfo::commit_reference);
    let diff_reference = pr_reference.as_ref().or(request.reference);

    let candidates = resolve_file_candidates(request.file, &repository.root, request.cwd)?;
    let Some(diff) = load_single_file_diff(diff_reference, &candidates, backend)? else {
        return Err(missing_file_error(
            request.file,
            pr_info.as_ref(),
            request.reference,
        ));
    };
    validate_thread_target(&diff, &request.target)?;

    let query = DiffQuery {
        reference: diff_reference.cloned(),
        file_filter: None,
    };
    let review_target = resolve_review_target(Some(&query), pr_info.as_ref(), backend);
    let single = std::slice::from_ref(&diff);
    let anchor_text = anchor_text_for(single, &diff.filename, &request.target);
    let (context_before, context_after) =
        anchor_context_for(single, &diff.filename, &request.target);
    let author_name = resolve_agent_author(request.author);
    let thread = Thread::with_context(
        diff.filename,
        request.target,
        anchor_text,
        context_before,
        context_after,
        Comment::agent(body.to_string(), author_name),
    );

    let store = ReviewStore::for_repository(&repository.common_dir, review_target.clone())?;
    let head = backend.working_copy_review_id();
    store.update(head.as_deref(), |review| {
        review.threads.push(thread.clone());
    })?;

    if request.json {
        return serde_json::to_string_pretty(&thread_json(&repository, &review_target, &thread))
            .map_err(|error| error.to_string());
    }
    Ok(format!(
        "Created thread {} on {}.",
        thread.id, thread.filename
    ))
}

fn reply_in_target(
    repository: &ReviewRepository,
    target: &ReviewTarget,
    thread_id: &str,
    body: &str,
    author_name: String,
    json: bool,
) -> Result<String, String> {
    let store = ReviewStore::for_repository(&repository.common_dir, target.clone())?;
    let (_, outcome) = store.update(None, |review| {
        let Some(thread) = review
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id && t.sent_comments().next().is_some())
        else {
            return Err(no_such_thread(thread_id));
        };
        if thread.resolved {
            return Err(format!("thread {thread_id} is resolved"));
        }
        let comment = Comment::agent(body.to_string(), author_name);
        let reply_payload = json.then(|| reply_json(repository, target, thread, &comment));
        thread.add_agent_reply(comment);
        match reply_payload {
            Some(payload) => serde_json::to_string_pretty(&payload).map_err(|e| e.to_string()),
            None => Ok(format!(
                "Replied to thread {thread_id} on {}.",
                thread.filename
            )),
        }
    })?;
    outcome
}

pub fn reply(
    repositories: &[ReviewRepository],
    thread_id: &str,
    body: &str,
    author: Option<&str>,
    json: bool,
) -> Result<String, String> {
    let body = body.trim();
    if body.is_empty() {
        return Err("the reply is empty".to_string());
    }

    let Some(located) = locate_sent_thread(repositories, thread_id)? else {
        return Err(no_such_thread(thread_id));
    };
    let author_name = resolve_agent_author(author);
    reply_in_target(
        located.repository,
        &located.target,
        thread_id,
        body,
        author_name,
        json,
    )
}

fn resolution_json(
    repository: &ReviewRepository,
    target: &ReviewTarget,
    thread: &Thread,
    changed: bool,
) -> Value {
    let (side, start_line, end_line) = target_json_fields(&thread.target);
    json!({
        "id": thread.id,
        "repository": repository.name,
        "repository_path": repository.root,
        "review_target": target.key(),
        "file": thread.filename,
        "side": side,
        "start_line": start_line,
        "end_line": end_line,
        "resolved": thread.resolved,
        "changed": changed,
    })
}

fn format_resolution_line(thread: &Thread, changed: bool) -> String {
    match (thread.resolved, changed) {
        (true, true) => format!("Resolved thread {} on {}.", thread.id, thread.filename),
        (true, false) => format!(
            "Thread {} on {} is already resolved.",
            thread.id, thread.filename
        ),
        (false, true) => format!("Reopened thread {} on {}.", thread.id, thread.filename),
        (false, false) => format!(
            "Thread {} on {} is already open.",
            thread.id, thread.filename
        ),
    }
}

fn set_resolved_in_store(
    repository: &ReviewRepository,
    target: ReviewTarget,
    located: &[LocatedThread<'_>],
    positions: &[usize],
    resolved: bool,
) -> Result<Vec<(usize, Thread, bool)>, String> {
    let store = ReviewStore::for_repository(&repository.common_dir, target)?;
    let (_, outcome) = store.update(None, |review| {
        let mut matches = Vec::with_capacity(positions.len());
        for &pos in positions {
            let thread_id = located[pos].thread.id.as_str();
            let Some(index) = review
                .threads
                .iter()
                .position(|t| t.id == thread_id && t.sent_comments().next().is_some())
            else {
                return Err(no_such_thread(thread_id));
            };
            matches.push((pos, index));
        }
        let updated = matches
            .into_iter()
            .map(|(pos, index)| {
                let thread = &mut review.threads[index];
                let changed = thread.set_resolved(resolved);
                (pos, thread.clone(), changed)
            })
            .collect();
        Ok(updated)
    })?;
    outcome
}

pub fn set_resolved(
    repositories: &[ReviewRepository],
    thread_ids: &[String],
    resolved: bool,
    json: bool,
) -> Result<String, String> {
    if thread_ids.is_empty() {
        return Err("at least one thread id is required".to_string());
    }

    let mut unique_ids = Vec::with_capacity(thread_ids.len());
    for id in thread_ids {
        if !unique_ids.contains(&id.as_str()) {
            unique_ids.push(id.as_str());
        }
    }

    let mut located = Vec::with_capacity(unique_ids.len());
    for id in unique_ids {
        let Some(found) = locate_sent_thread(repositories, id)? else {
            return Err(no_such_thread(id));
        };
        located.push(found);
    }

    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (pos, found) in located.iter().enumerate() {
        if let Some(positions) = groups.iter_mut().find(|positions| {
            let head = &located[positions[0]];
            head.repository.common_dir == found.repository.common_dir && head.target == found.target
        }) {
            positions.push(pos);
        } else {
            groups.push(vec![pos]);
        }
    }

    let mut changed = vec![false; located.len()];
    for positions in groups {
        let head = &located[positions[0]];
        let updated = set_resolved_in_store(
            head.repository,
            head.target.clone(),
            &located,
            &positions,
            resolved,
        )?;
        for (pos, thread, did_change) in updated {
            located[pos].thread = thread;
            changed[pos] = did_change;
        }
    }

    if json {
        let payload: Vec<Value> = located
            .iter()
            .zip(&changed)
            .map(|(found, &did_change)| {
                resolution_json(found.repository, &found.target, &found.thread, did_change)
            })
            .collect();
        return serde_json::to_string_pretty(&payload).map_err(|error| error.to_string());
    }

    Ok(located
        .iter()
        .zip(&changed)
        .map(|(found, &did_change)| format_resolution_line(&found.thread, did_change))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn review_json(repository: &ReviewRepository, review: &Review) -> Value {
    let open_threads = review.threads.iter().filter(|t| !t.resolved).count();
    let awaiting_agent = review.threads.iter().filter(|t| t.awaiting_agent()).count();
    json!({
        "repository": repository.name,
        "repository_path": repository.root,
        "target": review.target.key(),
        "current": review.target == repository.active_target,
        "threads": review.threads.len(),
        "open_threads": open_threads,
        "awaiting_agent": awaiting_agent,
        "viewed_files": review.viewed.viewed_file_count(),
        "last_seen_head": review.last_seen_head,
        "updated_at": review.updated_at,
    })
}

fn count_noun(count: usize, singular: &str) -> String {
    format!("{count} {singular}{}", if count == 1 { "" } else { "s" })
}

fn format_review_line(review: &Review, is_current: bool) -> String {
    let mut line = review.target.display_label();
    if is_current {
        line.push_str(" (current)");
    }
    let thread_count = review.threads.len();
    let awaiting = review.threads.iter().filter(|t| t.awaiting_agent()).count();
    let mut thread_part = count_noun(thread_count, "thread");
    if awaiting > 0 {
        let _ = write!(thread_part, " ({awaiting} awaiting)");
    }
    let viewed_part = count_noun(review.viewed.viewed_file_count(), "viewed file");
    format!("{line} · {thread_part} · {viewed_part}")
}

pub fn list_reviews(repositories: &[ReviewRepository], json: bool) -> Result<String, String> {
    let mut json_reviews = Vec::new();
    let mut sections = Vec::new();
    for repository in repositories {
        let mut reviews = ReviewStore::list_for_repository(&repository.common_dir)?;
        if reviews.is_empty() {
            continue;
        }
        sort_reviews_active_first(&mut reviews, &repository.active_target);
        json_reviews.extend(reviews.iter().map(|review| review_json(repository, review)));
        let mut section = repository_heading(repository);
        for review in &reviews {
            let is_current = review.target == repository.active_target;
            let _ = write!(section, "\n{}", format_review_line(review, is_current));
        }
        sections.push(section);
    }

    if json {
        return serde_json::to_string_pretty(&json_reviews).map_err(|error| error.to_string());
    }
    if sections.is_empty() {
        return Ok("No stored reviews.".to_string());
    }
    Ok(sections.join("\n\n"))
}

pub fn clear_reviews(
    repositories: &[ReviewRepository],
    target_query: Option<&str>,
    all: bool,
) -> Result<String, String> {
    if all {
        let mut cleared = 0usize;
        for repository in repositories {
            cleared += ReviewStore::clear_all_for_repository(&repository.common_dir)?;
        }
        return Ok(if cleared == 0 {
            "No stored reviews to clear.".to_string()
        } else {
            format!("Cleared {}.", count_noun(cleared, "review"))
        });
    }

    if let Some(query) = target_query {
        let mut cleared_labels = Vec::new();
        for repository in repositories {
            for review in ReviewStore::list_for_repository(&repository.common_dir)? {
                if review.target.matches_query(query)
                    && ReviewStore::for_repository(&repository.common_dir, review.target.clone())?
                        .clear()?
                {
                    cleared_labels.push(review.target.display_label());
                }
            }
        }
        if cleared_labels.is_empty() {
            return Err(format!(
                "no stored review matches '{query}'; run `lumiere review list` to see stored reviews"
            ));
        }
        return Ok(format!("Cleared review {}.", cleared_labels.join(", ")));
    }

    let mut cleared_labels = Vec::new();
    for repository in repositories {
        if ReviewStore::for_repository(&repository.common_dir, repository.active_target.clone())?
            .clear()?
        {
            cleared_labels.push(repository.active_target.display_label());
        }
    }
    if cleared_labels.is_empty() {
        if let [single] = repositories {
            return Ok(format!(
                "No stored review for {}.",
                single.active_target.display_label()
            ));
        }
        return Ok("No stored review for the current branch.".to_string());
    }
    Ok(format!("Cleared review {}.", cleared_labels.join(", ")))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::diff::DiffSide;
    use crate::review::{diff_fingerprint, CommentState, ViewedFileState, ViewedScope};
    use crate::vcs::test_utils::git;
    use crate::vcs::{GitBackend, VcsBackend};

    fn create_repository(parent: &Path, name: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init"]);
        git(&dir, &["config", "user.email", "test@example.com"]);
        git(&dir, &["config", "user.name", "Test User"]);
        fs::write(dir.join("README.md"), "init\n").unwrap();
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-m", "init"]);
        dir
    }

    fn store_for(repository_root: &Path) -> ReviewStore {
        let backend = GitBackend::new(repository_root).unwrap();
        let target = current_review_target(&backend);
        ReviewStore::for_repository(backend.repository_common_dir(), target).unwrap()
    }

    fn store_thread(repository_root: &Path, body: &str, state: CommentState) -> String {
        let thread = Thread::new(
            "src/api.rs".to_string(),
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 2,
                end_line: 2,
            },
            Some("    run();".to_string()),
            Comment::human(body.to_string(), state),
        );
        let thread_id = thread.id.clone();
        store_for(repository_root)
            .update(None, |review| review.threads.push(thread.clone()))
            .unwrap();
        thread_id
    }

    fn stored_threads(repository_root: &Path) -> Vec<Thread> {
        store_for(repository_root).load().unwrap().threads
    }

    #[test]
    fn test_list_shows_what_the_agent_needs_and_hides_unsent_comments() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        let thread_id = store_thread(&root, "why not async?", CommentState::Sent);
        store_thread(&root, "not sent yet", CommentState::Queued);
        store_thread(&root, "wip draft", CommentState::Draft);
        let repositories = repositories_at(&root, None).unwrap();

        let text = list(&repositories, true, None, false, false).unwrap();
        let json: Value =
            serde_json::from_str(&list(&repositories, false, None, false, true).unwrap()).unwrap();

        assert_eq!(
            text,
            format!(
                "# Repository: api ({})\n\n\
                 ## Thread {} · src/api.rs line 2 (RIGHT) · awaiting your reply\n\n\
                 ```\n    run();\n```\n\n\
                 you: why not async?",
                repositories[0].root.display(),
                thread_id
            )
        );
        assert_eq!(json.as_array().map(Vec::len), Some(1));
        assert_eq!(json[0]["id"], thread_id.as_str());
        assert_eq!(json[0]["side"], "new");
        assert_eq!(json[0]["start_line"], 2);
        assert_eq!(json[0]["anchored_code"], "    run();");
        assert_eq!(json[0]["awaiting_agent"], true);
        assert_eq!(json[0]["comments"][0]["body"], "why not async?");
        assert!(json[0]["review_target"]
            .as_str()
            .unwrap()
            .starts_with("branch:"));
    }

    #[test]
    fn test_show_and_reply_across_workspace_repositories() {
        let parent = TempDir::new().unwrap();
        let api = create_repository(parent.path(), "api");
        let web = create_repository(parent.path(), "web");
        store_thread(&api, "api comment", CommentState::Sent);
        let thread_id = store_thread(&web, "why not async?", CommentState::Sent);
        let unsent_id = store_thread(&web, "not sent yet", CommentState::Queued);
        let repositories = repositories_at(parent.path(), None).unwrap();

        let message = reply(
            &repositories,
            &thread_id,
            "  It blocks nothing here.\n",
            Some("pi"),
            false,
        )
        .unwrap();
        assert_eq!(
            message,
            format!("Replied to thread {thread_id} on src/api.rs.")
        );

        let json_reply: Value = serde_json::from_str(
            &reply(
                &repositories,
                &thread_id,
                "Second note",
                Some(" claude-code "),
                true,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(json_reply["id"], thread_id.as_str());
        assert_eq!(json_reply["repository"], "web");
        assert_eq!(json_reply["file"], "src/api.rs");
        assert_eq!(json_reply["side"], "new");
        assert_eq!(json_reply["start_line"], 2);
        assert_eq!(json_reply["end_line"], 2);
        assert_eq!(json_reply["comment"]["author"], "agent");
        assert_eq!(json_reply["comment"]["author_name"], "claude");
        assert_eq!(json_reply["comment"]["body"], "Second note");
        assert!(json_reply["comment"]["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));

        let text = show(&repositories, &thread_id, false).unwrap();
        let json: Value =
            serde_json::from_str(&show(&repositories, &thread_id, true).unwrap()).unwrap();
        assert!(text.contains("you: why not async?\n\npi: It blocks nothing here."));
        assert_eq!(json["repository"], "web");
        assert_eq!(json["comments"].as_array().map(Vec::len), Some(3));
        assert_eq!(stored_threads(&api)[0].comments.len(), 1);
        assert_eq!(stored_threads(&web)[0].comments.len(), 3);

        assert!(show(&repositories, "nope", false)
            .unwrap_err()
            .starts_with("no thread nope here"));
        assert!(show(&repositories, &unsent_id, false).is_err());

        let list_text = list(&repositories, true, None, false, false).unwrap();
        assert!(!list_text.contains("/)"));
        assert!(list_text.contains("# Repository: api ("));
        assert!(!list_text.contains("# Repository: web ("));
    }

    #[test]
    fn test_reply_does_not_create_lockfiles_on_unrelated_workspace_repositories() {
        let parent = TempDir::new().unwrap();
        let untouched = create_repository(parent.path(), "a-untouched");
        let web = create_repository(parent.path(), "z-web");
        let thread_id = store_thread(&web, "fix this?", CommentState::Sent);
        let repositories = repositories_at(parent.path(), None).unwrap();
        let untouched_store = store_for(&untouched);
        assert!(!untouched_store.has_lock_file());

        reply(&repositories, &thread_id, "will do", Some("pi"), false).unwrap();
        assert!(
            !untouched_store.has_lock_file(),
            "replying to a thread in z-web must not create a lockfile for a-untouched"
        );
        assert!(reply(&repositories, "missing", "hi", Some("pi"), false).is_err());
        assert!(!untouched_store.has_lock_file());
    }

    #[test]
    fn test_reply_refused_for_unknown_unsent_resolved_and_empty() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        let unsent_id = store_thread(&root, "not sent yet", CommentState::Queued);
        let resolved_id = store_thread(&root, "done", CommentState::Sent);
        store_for(&root)
            .update(None, |review| review.threads[1].resolved = true)
            .unwrap();
        let repositories = repositories_at(&root, None).unwrap();

        assert!(reply(&repositories, "nope", "text", Some("pi"), false).is_err());
        assert!(reply(&repositories, &unsent_id, "text", Some("pi"), false).is_err());
        assert_eq!(
            reply(&repositories, &resolved_id, "text", Some("pi"), false).unwrap_err(),
            format!("thread {resolved_id} is resolved")
        );
        assert_eq!(
            reply(&repositories, &resolved_id, " \n", Some("pi"), false).unwrap_err(),
            "the reply is empty"
        );
        assert!(stored_threads(&root).iter().all(|t| t.comments.len() == 1));
    }

    #[test]
    fn test_review_list_clear_and_branch_isolated_thread_listing() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");

        // Create a thread and viewed file on branch `feat/alpha`.
        git(&root, &["checkout", "-b", "feat/alpha"]);
        let alpha_thread = store_thread(&root, "alpha note", CommentState::Sent);
        store_for(&root)
            .update(None, |review| {
                review.viewed.set_file_state(
                    ViewedScope::Files,
                    "src/api.rs".to_string(),
                    ViewedFileState {
                        fingerprint: diff_fingerprint("a", "b"),
                        viewed: true,
                        hunks: BTreeSet::new(),
                    },
                );
            })
            .unwrap();

        // Switch to `feat/beta` and create a separate thread.
        git(&root, &["checkout", "-b", "feat/beta"]);
        let beta_thread = store_thread(&root, "beta note", CommentState::Sent);

        let repos = repositories_at(&root, None).unwrap();

        // Default `thread list` shows only current branch (`feat/beta`).
        let active_only = list(&repos, false, None, false, false).unwrap();
        assert!(active_only.contains("beta note"));
        assert!(!active_only.contains("alpha note"));

        // `thread list --all` shows both branches.
        let all_threads = list(&repos, false, None, true, false).unwrap();
        assert!(all_threads.contains("beta note"));
        assert!(all_threads.contains("alpha note"));

        // `thread show` / `reply` still find `alpha_thread` by explicit ID; plain-text
        // `show` tags non-active targets and omits the tag for the active branch.
        let alpha_shown = show(&repos, &alpha_thread, false).unwrap();
        assert!(alpha_shown.contains("\n\n[branch:feat/alpha]\n\n## Thread "));
        assert!(alpha_shown.contains("alpha note"));

        let beta_shown = show(&repos, &beta_thread, false).unwrap();
        assert!(!beta_shown.contains("[branch:feat/beta]"));
        assert!(beta_shown.contains("beta note"));

        // `review list` reports both reviews with `(current)` on `feat/beta`.
        let reviews_text = list_reviews(&repos, false).unwrap();
        assert!(reviews_text
            .contains("branch:feat/beta (current) · 1 thread (1 awaiting) · 0 viewed files"));
        assert!(reviews_text.contains("branch:feat/alpha · 1 thread (1 awaiting) · 1 viewed file"));

        let reviews_json: Value =
            serde_json::from_str(&list_reviews(&repos, true).unwrap()).unwrap();
        assert_eq!(reviews_json.as_array().map(Vec::len), Some(2));
        assert_eq!(reviews_json[0]["target"], "branch:feat/beta");
        assert_eq!(reviews_json[0]["current"], true);

        // `review clear --target feat/alpha` clears only alpha.
        let cleared_alpha = clear_reviews(&repos, Some("feat/alpha"), false).unwrap();
        assert_eq!(cleared_alpha, "Cleared review branch:feat/alpha.");
        let remaining = list_reviews(&repos, false).unwrap();
        assert!(remaining.contains("branch:feat/beta"));
        assert!(!remaining.contains("branch:feat/alpha"));

        // Default `review clear` clears current branch (`feat/beta`).
        let cleared_beta = clear_reviews(&repos, None, false).unwrap();
        assert_eq!(cleared_beta, "Cleared review branch:feat/beta.");
        assert_eq!(list_reviews(&repos, false).unwrap(), "No stored reviews.");
        assert!(clear_reviews(&repos, Some("missing"), false).is_err());
    }

    #[test]
    fn test_resolve_and_reopen_support_batch_dedup_idempotency_and_unread_clear() {
        let parent = TempDir::new().unwrap();
        let untouched = create_repository(parent.path(), "a-untouched");
        let api = create_repository(parent.path(), "api");
        let web = create_repository(parent.path(), "web");

        git(&api, &["checkout", "-b", "feat/old"]);
        let old_branch_id = store_thread(&api, "old branch note", CommentState::Sent);
        git(&api, &["checkout", "-b", "feat/cur"]);
        let cur_branch_id = store_thread(&api, "current branch note", CommentState::Sent);
        let web_id = store_thread(&web, "web note", CommentState::Sent);

        let repos = repositories_at(parent.path(), None).unwrap();
        reply(&repos, &web_id, "agent answer", Some("claude"), false).unwrap();
        assert!(stored_threads(&web)[0].has_unread());

        let ids = vec![
            web_id.clone(),
            old_branch_id.clone(),
            web_id.clone(),
            cur_branch_id.clone(),
        ];
        let text = set_resolved(&repos, &ids, true, false).unwrap();
        assert_eq!(
            text,
            format!(
                "Resolved thread {web_id} on src/api.rs.\n\
                 Resolved thread {old_branch_id} on src/api.rs.\n\
                 Resolved thread {cur_branch_id} on src/api.rs."
            )
        );
        assert!(stored_threads(&web)[0].resolved);
        assert!(!stored_threads(&web)[0].has_unread());
        assert!(stored_threads(&api)[0].resolved);
        let old_branch_shown: Value =
            serde_json::from_str(&show(&repos, &old_branch_id, true).unwrap()).unwrap();
        assert_eq!(old_branch_shown["resolved"], true);
        assert!(!store_for(&untouched).has_lock_file());

        // Idempotent resolve reports already resolved and returns a JSON array even for one ID.
        assert_eq!(
            set_resolved(&repos, std::slice::from_ref(&web_id), true, false).unwrap(),
            format!("Thread {web_id} on src/api.rs is already resolved.")
        );
        let again_json: Value = serde_json::from_str(
            &set_resolved(&repos, std::slice::from_ref(&web_id), true, true).unwrap(),
        )
        .unwrap();
        let web_repo = repos.iter().find(|r| r.name == "web").unwrap();
        assert_eq!(
            again_json,
            json!([{
                "id": web_id,
                "repository": "web",
                "repository_path": web_repo.root,
                "review_target": web_repo.active_target.key(),
                "file": "src/api.rs",
                "side": "new",
                "start_line": 2,
                "end_line": 2,
                "resolved": true,
                "changed": false,
            }])
        );

        // Batch reopen restores open state and is idempotent on subsequent calls.
        let reopened_json: Value = serde_json::from_str(
            &set_resolved(
                &repos,
                &[cur_branch_id.clone(), web_id.clone()],
                false,
                true,
            )
            .unwrap(),
        )
        .unwrap();
        let reopened_summary: Vec<(&str, bool, bool)> = reopened_json
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                (
                    entry["id"].as_str().unwrap(),
                    entry["resolved"].as_bool().unwrap(),
                    entry["changed"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            reopened_summary,
            vec![
                (cur_branch_id.as_str(), false, true),
                (web_id.as_str(), false, true),
            ]
        );
        assert!(!stored_threads(&web)[0].resolved);
        assert!(!stored_threads(&api)[0].resolved);

        assert_eq!(
            set_resolved(&repos, std::slice::from_ref(&web_id), false, false).unwrap(),
            format!("Thread {web_id} on src/api.rs is already open.")
        );
    }

    #[test]
    fn test_resolve_and_reopen_reject_unknown_or_unsent_without_partial_writes() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        let sent_id = store_thread(&root, "real thread", CommentState::Sent);
        let draft_id = store_thread(&root, "unsent draft", CommentState::Draft);
        let queued_id = store_thread(&root, "unsent queued", CommentState::Queued);
        let repos = repositories_at(&root, None).unwrap();

        assert!(set_resolved(&repos, &[], true, false).is_err());
        assert!(set_resolved(
            &repos,
            &[sent_id.clone(), "missing".to_string()],
            true,
            false
        )
        .unwrap_err()
        .starts_with("no thread missing here"));
        assert!(set_resolved(&repos, &[sent_id.clone(), draft_id], true, false).is_err());
        assert!(set_resolved(&repos, &[sent_id, queued_id], true, false).is_err());

        // All-or-nothing validation leaves the valid thread untouched.
        assert!(!stored_threads(&root)[0].resolved);
    }

    #[test]
    fn test_list_with_target_finds_branch_threads_from_detached_worktree() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");

        git(&root, &["checkout", "-b", "pr-123"]);
        let awaiting_id = store_thread(&root, "pr question", CommentState::Sent);
        let replied_id = store_thread(&root, "already answered", CommentState::Sent);
        let main_repos = repositories_at(&root, None).unwrap();
        reply(&main_repos, &replied_id, "done", Some("claude"), false).unwrap();

        git(&root, &["checkout", "-b", "feat/other"]);
        store_thread(&root, "other branch note", CommentState::Sent);

        let worktree = parent.path().join("detached-wt");
        let main_git = git2::Repository::open(&root).unwrap();
        main_git.worktree("detached-wt", &worktree, None).unwrap();
        let wt_git = git2::Repository::open(&worktree).unwrap();
        let head_oid = wt_git.head().unwrap().peel_to_commit().unwrap().id();
        wt_git.set_head_detached(head_oid).unwrap();
        let wt_repos = repositories_at(&worktree, None).unwrap();

        // Without --target, detached HEAD has no threads of its own.
        assert_eq!(
            list(&wt_repos, false, None, false, false).unwrap(),
            "No threads."
        );

        // `--target pr-123` and `--target branch:pr-123` return only pr-123 threads without `[branch:...]`.
        for query in ["pr-123", "branch:pr-123"] {
            let text = list(&wt_repos, false, Some(query), false, false).unwrap();
            assert!(!text.contains("[branch:pr-123]"));
            assert!(text.contains("pr question"));
            assert!(text.contains("already answered"));
            assert!(!text.contains("other branch note"));
        }

        // `--target` composes with `--awaiting` and `--json`.
        let awaiting_json: Value =
            serde_json::from_str(&list(&wt_repos, true, Some("pr-123"), false, true).unwrap())
                .unwrap();
        let items = awaiting_json.as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], awaiting_id.as_str());
        assert_eq!(items[0]["review_target"], "branch:pr-123");

        // Blank `--target` fails fast instead of silently returning no threads.
        for blank in ["", "   "] {
            assert_eq!(
                list(&wt_repos, false, Some(blank), false, false).unwrap_err(),
                "--target cannot be empty"
            );
        }

        // Non-existent target returns an empty result rather than failing.
        assert_eq!(
            list(&wt_repos, false, Some("missing"), false, false).unwrap(),
            "No threads."
        );
        assert_eq!(
            list(&wt_repos, true, Some("missing"), false, false).unwrap(),
            "No thread is awaiting a reply."
        );
        assert_eq!(
            list(&wt_repos, false, Some("missing"), false, true).unwrap(),
            "[]"
        );
    }

    fn new_thread_request<'a>(
        cwd: &'a Path,
        file: &'a str,
        target: AnnotationTarget,
        body: &'a str,
    ) -> CreateThreadRequest<'a> {
        CreateThreadRequest {
            cwd,
            repo: None,
            vcs_override: Some(VcsKind::Git),
            reference: None,
            pr: None,
            origin: None,
            file,
            target,
            body,
            author: Some("pi"),
            json: false,
        }
    }

    #[test]
    fn test_create_thread_anchors_lines_and_relocates_on_working_tree() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(
            root.join("src/api.rs"),
            "fn alpha() {\n    return None;\n}\nfn beta() {\n    return None;\n}\n",
        )
        .unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "add src/api.rs"]);

        fs::write(
            root.join("src/api.rs"),
            "fn alpha() {\n    return None;\n}\nfn beta() {\n    return None;\n    // touched\n}\n",
        )
        .unwrap();

        let created_json: Value = serde_json::from_str(
            &create(CreateThreadRequest {
                author: Some(" claude-code "),
                json: true,
                ..new_thread_request(
                    &root,
                    "./src/api.rs",
                    AnnotationTarget::LineRange {
                        side: DiffSide::New,
                        start_line: 5,
                        end_line: 6,
                    },
                    "  check beta handling\n",
                )
            })
            .unwrap(),
        )
        .unwrap();
        let thread_id = created_json["id"].as_str().unwrap().to_string();
        assert_eq!(created_json["file"], "src/api.rs");
        assert_eq!(created_json["side"], "new");
        assert_eq!(created_json["start_line"], 5);
        assert_eq!(created_json["end_line"], 6);
        assert_eq!(
            created_json["anchored_code"],
            "    return None;\n    // touched"
        );
        assert_eq!(created_json["awaiting_agent"], false);
        assert_eq!(created_json["resolved"], false);
        assert_eq!(created_json["comments"][0]["author"], "agent");
        assert_eq!(created_json["comments"][0]["author_name"], "claude");
        assert_eq!(created_json["comments"][0]["body"], "check beta handling");

        let repos = repositories_at(&root, Some(VcsKind::Git)).unwrap();
        assert_eq!(
            list(&repos, true, None, false, false).unwrap(),
            "No thread is awaiting a reply."
        );
        assert!(list(&repos, false, None, false, false)
            .unwrap()
            .contains(&thread_id));

        let mut stored = stored_threads(&root);
        assert!(stored[0].has_unread());
        assert!(stored[0].context_before.is_some());
        assert!(stored[0].context_after.is_some());

        let shifted = FileDiff::from_contents(
            "src/api.rs".to_string(),
            String::new(),
            "// header\nfn alpha() {\n    return None;\n}\nfn beta() {\n    return None;\n    // touched\n}\n".to_string(),
        );
        crate::review::refresh_anchors(&mut stored, &[shifted]);
        assert!(!stored[0].outdated);
        assert_eq!(
            stored[0].target,
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 6,
                end_line: 7,
            }
        );
    }

    #[test]
    fn test_create_thread_supports_old_side_file_level_and_path_normalization() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/api.rs"), "fn alpha() {}\n").unwrap();
        fs::write(root.join("deleted.rs"), "old line 1\nold line 2\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "add files"]);

        fs::write(root.join("src/api.rs"), "fn alpha() { /* edit */ }\n").unwrap();
        fs::remove_file(root.join("deleted.rs")).unwrap();
        fs::write(root.join("bin.dat"), b"abc\0def").unwrap();

        let deleted_abs = root.join("deleted.rs").to_string_lossy().into_owned();
        let deleted_msg = create(CreateThreadRequest {
            cwd: parent.path(),
            repo: Some(&root),
            ..new_thread_request(
                parent.path(),
                &deleted_abs,
                AnnotationTarget::LineRange {
                    side: DiffSide::Old,
                    start_line: 2,
                    end_line: 2,
                },
                "why remove this?",
            )
        })
        .unwrap();
        assert!(deleted_msg.starts_with("Created thread "));
        assert!(deleted_msg.ends_with(" on deleted.rs."));
        let deleted_thread = stored_threads(&root)
            .into_iter()
            .find(|t| t.filename == "deleted.rs")
            .unwrap();
        assert_eq!(deleted_thread.anchor_text.as_deref(), Some("old line 2"));

        let subdir_msg = create(new_thread_request(
            &root.join("src"),
            "api.rs",
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            "signature note",
        ))
        .unwrap();
        assert!(subdir_msg.ends_with(" on src/api.rs."));

        let bin_json: Value = serde_json::from_str(
            &create(CreateThreadRequest {
                json: true,
                ..new_thread_request(
                    &root,
                    "bin.dat",
                    AnnotationTarget::File,
                    "should this binary be tracked?",
                )
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(bin_json["file"], "bin.dat");
        assert!(bin_json["side"].is_null());
        assert!(bin_json["start_line"].is_null());
        assert!(bin_json["anchored_code"].is_null());
    }

    #[test]
    fn test_create_thread_with_reference_targets_branch_from_detached_worktree() {
        let parent = TempDir::new().unwrap();
        let root = create_repository(parent.path(), "api");
        git(&root, &["checkout", "-b", "base"]);
        fs::write(root.join("app.rs"), "line 1\nline 2\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "base commit"]);

        git(&root, &["checkout", "-b", "pr-123"]);
        fs::write(root.join("app.rs"), "line 1\nline 2 changed\nline 3\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "pr change"]);

        git(&root, &["checkout", "base"]);

        let worktree = parent.path().join("detached-wt");
        let main_git = git2::Repository::open(&root).unwrap();
        main_git.worktree("detached-wt", &worktree, None).unwrap();
        let wt_git = git2::Repository::open(&worktree).unwrap();
        let head_oid = wt_git.head().unwrap().peel_to_commit().unwrap().id();
        wt_git.set_head_detached(head_oid).unwrap();

        let reference: CommitReference = "base...pr-123".parse().unwrap();
        let created_json: Value = serde_json::from_str(
            &create(CreateThreadRequest {
                reference: Some(&reference),
                author: Some("codex"),
                json: true,
                ..new_thread_request(
                    &worktree,
                    "app.rs",
                    AnnotationTarget::LineRange {
                        side: DiffSide::New,
                        start_line: 2,
                        end_line: 2,
                    },
                    "nice refactor",
                )
            })
            .unwrap(),
        )
        .unwrap();
        let thread_id = created_json["id"].as_str().unwrap();
        assert_eq!(created_json["review_target"], "branch:pr-123");
        assert_eq!(created_json["anchored_code"], "line 2 changed");

        let wt_repos = repositories_at(&worktree, Some(VcsKind::Git)).unwrap();
        assert_eq!(
            list(&wt_repos, false, None, false, false).unwrap(),
            "No threads."
        );
        let listed = list(&wt_repos, false, Some("pr-123"), false, false).unwrap();
        assert!(listed.contains(thread_id));
        assert!(listed.contains("codex: nice refactor"));
    }

    #[test]
    fn test_create_thread_rejects_invalid_repo_ref_and_file_inputs() {
        let parent = TempDir::new().unwrap();
        let api = create_repository(parent.path(), "api");
        create_repository(parent.path(), "web");
        fs::write(api.join("added.rs"), "one\ntwo\n").unwrap();

        assert_eq!(
            create(new_thread_request(
                &api,
                "added.rs",
                AnnotationTarget::File,
                "  \n"
            ))
            .unwrap_err(),
            "the comment is empty"
        );
        assert_eq!(
            create(new_thread_request(
                &api,
                " ",
                AnnotationTarget::File,
                "note"
            ))
            .unwrap_err(),
            "--file cannot be empty"
        );
        assert_eq!(
            create(CreateThreadRequest {
                pr: Some("   "),
                ..new_thread_request(&api, "added.rs", AnnotationTarget::File, "note")
            })
            .unwrap_err(),
            "--pr cannot be empty"
        );
        let head_ref_conflict: CommitReference = "HEAD".parse().unwrap();
        assert_eq!(
            create(CreateThreadRequest {
                reference: Some(&head_ref_conflict),
                pr: Some("42"),
                ..new_thread_request(&api, "added.rs", AnnotationTarget::File, "note")
            })
            .unwrap_err(),
            "--pr cannot be combined with a positional reference"
        );

        assert_eq!(
            create(new_thread_request(
                parent.path(),
                "added.rs",
                AnnotationTarget::File,
                "note"
            ))
            .unwrap_err(),
            "thread new needs a single repository; pass --repo <path>"
        );

        let bad_ref: CommitReference = "does-not-exist".parse().unwrap();
        assert!(create(CreateThreadRequest {
            reference: Some(&bad_ref),
            ..new_thread_request(&api, "added.rs", AnnotationTarget::File, "note")
        })
        .unwrap_err()
        .contains("invalid reference"));

        assert_eq!(
            create(new_thread_request(
                &api,
                "README.md",
                AnnotationTarget::File,
                "note"
            ))
            .unwrap_err(),
            "file 'README.md' is not in the working tree diff"
        );
        let head_ref: CommitReference = "HEAD".parse().unwrap();
        assert_eq!(
            create(CreateThreadRequest {
                reference: Some(&head_ref),
                ..new_thread_request(&api, "added.rs", AnnotationTarget::File, "note")
            })
            .unwrap_err(),
            "file 'added.rs' is not in the diff for HEAD"
        );

        let outside = parent.path().join("web/README.md");
        let outside_str = outside.to_string_lossy();
        assert!(create(new_thread_request(
            &api,
            &outside_str,
            AnnotationTarget::File,
            "note"
        ))
        .unwrap_err()
        .contains("is outside repository"));
    }

    #[test]
    fn test_create_thread_rejects_invalid_sides_lines_and_binary_line_targets() {
        let parent = TempDir::new().unwrap();
        let api = create_repository(parent.path(), "api");
        fs::write(api.join("deleted.rs"), "gone\n").unwrap();
        git(&api, &["add", "."]);
        git(&api, &["commit", "-m", "add deleted"]);

        fs::remove_file(api.join("deleted.rs")).unwrap();
        fs::write(api.join("added.rs"), "one\ntwo\n").unwrap();
        fs::write(api.join("bin.dat"), b"a\0b").unwrap();

        assert!(create(new_thread_request(
            &api,
            "deleted.rs",
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            "note",
        ))
        .unwrap_err()
        .contains("try --side old"));

        assert!(create(new_thread_request(
            &api,
            "added.rs",
            AnnotationTarget::LineRange {
                side: DiffSide::Old,
                start_line: 1,
                end_line: 1,
            },
            "note",
        ))
        .unwrap_err()
        .contains("try --side new"));

        assert_eq!(
            create(new_thread_request(
                &api,
                "added.rs",
                AnnotationTarget::LineRange {
                    side: DiffSide::New,
                    start_line: 2,
                    end_line: 5,
                },
                "note",
            ))
            .unwrap_err(),
            "line 5 is out of range for 'added.rs' on the new side (1..=2)"
        );

        assert!(create(new_thread_request(
            &api,
            "bin.dat",
            AnnotationTarget::LineRange {
                side: DiffSide::New,
                start_line: 1,
                end_line: 1,
            },
            "note",
        ))
        .unwrap_err()
        .contains("is binary; omit --line"));
    }

    fn git_cli(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn seed_pr_remote_fixture() -> (TempDir, PathBuf, PrInfo) {
        let root = TempDir::new().unwrap();
        let remote = root.path().join("remote.git");
        let seed = root.path().join("seed");
        let local = root.path().join("local");
        fs::create_dir_all(&remote).unwrap();
        fs::create_dir_all(&seed).unwrap();

        git_cli(&remote, &["init", "--bare", "-b", "main"]);
        git_cli(&seed, &["init", "-b", "main"]);
        git_cli(&seed, &["config", "user.email", "test@example.com"]);
        git_cli(&seed, &["config", "user.name", "Test"]);
        fs::write(seed.join("shared.rs"), "base\n").unwrap();
        git_cli(&seed, &["add", "."]);
        git_cli(&seed, &["commit", "-m", "initial"]);
        git_cli(
            &seed,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        git_cli(&seed, &["push", "origin", "main"]);

        git_cli(
            root.path(),
            &["clone", remote.to_str().unwrap(), local.to_str().unwrap()],
        );

        // PR commit pushed only to refs/pull/42/head.
        git_cli(&seed, &["checkout", "-b", "fork-pr"]);
        fs::write(seed.join("pr_only.rs"), "pr line 1\npr line 2\n").unwrap();
        git_cli(&seed, &["add", "."]);
        git_cli(&seed, &["commit", "-m", "pr commit"]);
        let head_oid = git_cli(&seed, &["rev-parse", "HEAD"]);
        git_cli(&seed, &["push", "origin", "HEAD:refs/pull/42/head"]);

        // Advance base `main` with a change not in the PR.
        git_cli(&seed, &["checkout", "main"]);
        fs::write(seed.join("shared.rs"), "base moved forward\n").unwrap();
        git_cli(&seed, &["add", "."]);
        git_cli(&seed, &["commit", "-m", "advance main"]);
        let base_oid = git_cli(&seed, &["rev-parse", "HEAD"]);
        git_cli(&seed, &["push", "origin", "main"]);

        let pr_info = PrInfo {
            number: 42,
            node_id: "PR_42".into(),
            repo_owner: "org".into(),
            repo_name: "api".into(),
            base_ref: "main".into(),
            head_ref: "fork-pr".into(),
            base_oid,
            head_oid,
            base_repo_owner: "org".into(),
            head_repo_owner: Some("contributor".into()),
        };
        (root, local, pr_info)
    }

    #[test]
    fn test_create_thread_with_pr_fetches_without_refs_and_stores_under_pr_target() {
        let (_tmp, local, pr_info) = seed_pr_remote_fixture();
        let refs_before = git_cli(
            &local,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );

        let created_json: Value = serde_json::from_str(
            &create_with_pr_fetcher(
                CreateThreadRequest {
                    pr: Some("42"),
                    author: Some("codex"),
                    json: true,
                    ..new_thread_request(
                        &local,
                        "pr_only.rs",
                        AnnotationTarget::LineRange {
                            side: DiffSide::New,
                            start_line: 2,
                            end_line: 2,
                        },
                        "check PR logic",
                    )
                },
                |input, origin, origin_url| {
                    assert_eq!(input, "42");
                    assert_eq!(origin, None);
                    assert!(origin_url.is_some());
                    Ok(pr_info.clone())
                },
            )
            .unwrap(),
        )
        .unwrap();

        let refs_after = git_cli(
            &local,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );
        assert_eq!(refs_after, refs_before);
        assert_eq!(created_json["review_target"], "pr:org/api#42");
        assert_eq!(created_json["file"], "pr_only.rs");
        assert_eq!(created_json["anchored_code"], "pr line 2");
        assert_eq!(created_json["awaiting_agent"], false);

        let repos = repositories_at(&local, Some(VcsKind::Git)).unwrap();
        assert_eq!(
            list(&repos, false, None, false, false).unwrap(),
            "No threads."
        );
        let listed = list(&repos, false, Some("#42"), false, false).unwrap();
        assert!(listed.contains(created_json["id"].as_str().unwrap()));
        assert!(listed.contains("codex: check PR logic"));

        // Positional PR URL uses merge-base diff, so base-only `shared.rs` is reported missing with PR summary.
        let pr_url: CommitReference = "https://github.com/org/api/pull/42".parse().unwrap();
        let err = create_with_pr_fetcher(
            CreateThreadRequest {
                reference: Some(&pr_url),
                ..new_thread_request(&local, "shared.rs", AnnotationTarget::File, "note")
            },
            |input, _, _| {
                assert_eq!(input, "https://github.com/org/api/pull/42");
                Ok(pr_info.clone())
            },
        )
        .unwrap_err();
        assert!(err.starts_with("file 'shared.rs' is not in the diff for PR #42 (main...fork-pr, "));
    }

    #[test]
    fn test_create_thread_with_pr_resolves_workspace_repository() {
        let workspace = TempDir::new().unwrap();
        let api = create_repository(workspace.path(), "api");
        let web = create_repository(workspace.path(), "web");
        git(
            &api,
            &["remote", "add", "origin", "git@github.com:org/api.git"],
        );
        git(
            &web,
            &["remote", "add", "origin", "git@github.com:org/web.git"],
        );

        let base_branch = git_cli(&api, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let base_oid = git_cli(&api, &["rev-parse", "HEAD"]);
        git(&api, &["checkout", "-b", "feat/pr"]);
        fs::write(api.join("lib.rs"), "pub fn api() {}\n").unwrap();
        git(&api, &["add", "."]);
        git(&api, &["commit", "-m", "add lib"]);
        let head_oid = git_cli(&api, &["rev-parse", "HEAD"]);
        git(&api, &["checkout", &base_branch]);

        let pr_info = PrInfo {
            number: 7,
            node_id: "PR_7".into(),
            repo_owner: "org".into(),
            repo_name: "api".into(),
            base_ref: "main".into(),
            head_ref: "feat/pr".into(),
            base_oid,
            head_oid,
            base_repo_owner: "org".into(),
            head_repo_owner: Some("org".into()),
        };

        // Positional PR URL matches `api` inside the workspace folder.
        let pr_url: CommitReference = "https://github.com/org/api/pull/7".parse().unwrap();
        let url_json: Value = serde_json::from_str(
            &create_with_pr_fetcher(
                CreateThreadRequest {
                    reference: Some(&pr_url),
                    json: true,
                    ..new_thread_request(
                        workspace.path(),
                        "lib.rs",
                        AnnotationTarget::File,
                        "url note",
                    )
                },
                |input, origin, _| {
                    assert_eq!(input, "https://github.com/org/api/pull/7");
                    assert_eq!(origin, None);
                    Ok(pr_info.clone())
                },
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(url_json["repository"], "api");
        assert_eq!(url_json["review_target"], "pr:org/api#7");

        // `--pr 7 --origin api` matches `api` and clears short `--origin` before calling `fetch_pr`.
        let origin_msg = create_with_pr_fetcher(
            CreateThreadRequest {
                pr: Some("7"),
                origin: Some("api"),
                ..new_thread_request(
                    workspace.path(),
                    "lib.rs",
                    AnnotationTarget::LineRange {
                        side: DiffSide::New,
                        start_line: 1,
                        end_line: 1,
                    },
                    "origin note",
                )
            },
            |input, origin, origin_url| {
                assert_eq!(input, "7");
                assert_eq!(origin, None);
                assert_eq!(origin_url, Some("git@github.com:org/api.git"));
                Ok(pr_info.clone())
            },
        )
        .unwrap();
        assert!(origin_msg.ends_with(" on lib.rs."));

        // Bare `--pr 7` in a multi-repo workspace asks for a repo selector.
        let err = create_with_pr_fetcher(
            CreateThreadRequest {
                pr: Some("7"),
                ..new_thread_request(workspace.path(), "lib.rs", AnnotationTarget::File, "note")
            },
            |_, _, _| unreachable!("should fail before fetching PR"),
        )
        .unwrap_err();
        assert!(err.contains("--pr 7 needs a repository"));
    }
}
