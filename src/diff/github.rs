use std::collections::HashSet;
use std::fmt::Write as _;
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use serde::Deserialize;

use super::{DiffSide, FileDiff};

/// Bounded concurrency for `gh api` content requests, comfortably below GitHub's
/// 100-request secondary rate limit.
const PR_FETCH_CONCURRENCY: usize = 8;

#[derive(Clone, Debug)]
pub struct PrInfo {
    pub number: u64,
    pub node_id: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub base_ref: String,
    pub head_ref: String,
    pub base_repo_owner: String,
    pub head_repo_owner: Option<String>,
}

/// Progress events emitted by `load_pr_file_diffs` so callers can render spinners or stay silent.
pub enum PrLoadProgress<'a> {
    FetchingFileList,
    FetchingFiles {
        done: usize,
        total: usize,
        current: Option<&'a str>,
    },
}

pub fn parse_pr_input(input: &str) -> Option<(Option<String>, Option<String>, u64)> {
    if input.starts_with("http://") || input.starts_with("https://") {
        let parts: Vec<&str> = input.trim_end_matches('/').split('/').collect();
        let pos = parts.iter().position(|&p| p == "pull")?;
        let num = parts.get(pos + 1)?.parse::<u64>().ok()?;
        if pos >= 2 {
            Some((
                Some(parts[pos - 2].to_string()),
                Some(parts[pos - 1].to_string()),
                num,
            ))
        } else {
            Some((None, None, num))
        }
    } else {
        input.parse::<u64>().ok().map(|num| (None, None, num))
    }
}

/// Parses a GitHub PR URL (`https://github.com/owner/repo/pull/123`), ignoring bare numbers.
pub fn is_pr_url(input: &str) -> bool {
    (input.starts_with("http://") || input.starts_with("https://"))
        && parse_pr_input(input).is_some()
}

pub fn parse_github_origin_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let path = trimmed
        .split("github.com")
        .nth(1)
        .ok_or_else(|| format!("Origin URL is not a GitHub URL: {trimmed}"))?;
    let path = path.trim_start_matches(':').trim_start_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
        Ok(format!("{}/{}", parts[0], parts[1]))
    } else {
        Err(format!(
            "Could not parse owner/repo from origin URL: {trimmed}"
        ))
    }
}

#[derive(Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
}

#[derive(Deserialize)]
struct RepoPullRequestData<T> {
    repository: Option<PullRequestHolder<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullRequestHolder<T> {
    pull_request: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrMetadataNode {
    id: String,
    base_ref_name: Option<String>,
    head_ref_name: Option<String>,
    base_repository: Option<RepoOwnerHolder>,
    head_repository: Option<RepoOwnerHolder>,
}

#[derive(Deserialize)]
struct RepoOwnerHolder {
    owner: OwnerLogin,
}

#[derive(Deserialize)]
struct OwnerLogin {
    login: String,
}

#[derive(Deserialize)]
struct PrFilesNode {
    files: Option<PrFileNodes>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrFileNodes {
    nodes: Option<Vec<Option<PrFileEntry>>>,
    page_info: Option<PageInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrFileEntry {
    path: String,
    viewer_viewed_state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct PrChangedFile {
    filename: String,
    status: String,
    previous_filename: Option<String>,
}

fn parse_pr_info_response(
    json_bytes: &[u8],
    repo_owner: String,
    repo_name: String,
    number: u64,
) -> Result<PrInfo, String> {
    let envelope: GraphQlEnvelope<RepoPullRequestData<PrMetadataNode>> =
        serde_json::from_slice(json_bytes)
            .map_err(|e| format!("Could not parse PR GraphQL response: {e}"))?;
    let pr = envelope
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_request)
        .ok_or_else(|| "Pull request not found in GraphQL response".to_string())?;

    let base_repo_owner = pr
        .base_repository
        .map_or_else(|| repo_owner.clone(), |r| r.owner.login);
    let head_repo_owner = pr.head_repository.map(|r| r.owner.login);

    Ok(PrInfo {
        number,
        node_id: pr.id,
        repo_owner,
        repo_name,
        base_ref: pr.base_ref_name.unwrap_or_else(|| "base".to_string()),
        head_ref: pr.head_ref_name.unwrap_or_else(|| "head".to_string()),
        base_repo_owner,
        head_repo_owner,
    })
}

fn parse_viewed_files_page(json_bytes: &[u8]) -> Result<(HashSet<String>, Option<String>), String> {
    let envelope: GraphQlEnvelope<RepoPullRequestData<PrFilesNode>> =
        serde_json::from_slice(json_bytes)
            .map_err(|e| format!("Could not parse viewed files GraphQL response: {e}"))?;
    let files = envelope
        .data
        .and_then(|d| d.repository)
        .and_then(|r| r.pull_request)
        .and_then(|pr| pr.files);
    let next_cursor = files
        .as_ref()
        .and_then(|f| f.page_info.as_ref())
        .filter(|p| p.has_next_page)
        .and_then(|p| p.end_cursor.clone());
    let nodes = files.and_then(|f| f.nodes).unwrap_or_default();

    let viewed = nodes
        .into_iter()
        .flatten()
        .filter(|entry| entry.viewer_viewed_state == "VIEWED")
        .map(|entry| entry.path)
        .collect();
    Ok((viewed, next_cursor))
}

fn parse_pr_changed_files_response(json_bytes: &[u8]) -> Result<Vec<PrChangedFile>, String> {
    if let Ok(pages) = serde_json::from_slice::<Vec<Vec<PrChangedFile>>>(json_bytes) {
        return Ok(pages.into_iter().flatten().collect());
    }
    serde_json::from_slice::<Vec<PrChangedFile>>(json_bytes)
        .map_err(|e| format!("Could not parse PR files response: {e}"))
}

pub fn fetch_pr_info(
    pr_input: &str,
    repo_override: Option<&str>,
    origin_url: Option<&str>,
) -> Result<PrInfo, String> {
    const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
        repository(owner: $owner, name: $name) { \
            pullRequest(number: $number) { \
                id baseRefName headRefName \
                baseRepository { owner { login } } \
                headRepository { owner { login } } \
            } \
        } \
    }";

    let (owner, repo, number) = parse_pr_input(pr_input)
        .ok_or_else(|| format!("Invalid PR reference: {pr_input}. Use a PR number or URL."))?;

    let repo_full = match (&owner, &repo, repo_override) {
        (Some(o), Some(r), _) => format!("{o}/{r}"),
        (_, _, Some(r)) => r.to_string(),
        _ => {
            let url = origin_url.ok_or_else(|| {
                "Could not determine repository. Set origin remote or use --origin owner/repo"
                    .to_string()
            })?;
            parse_github_origin_url(url)?
        }
    };

    let (repo_owner, repo_name) = {
        let parts: Vec<&str> = repo_full.split('/').collect();
        if parts.len() != 2 {
            return Err(format!("Invalid repo format: {repo_full}"));
        }
        (
            owner.unwrap_or_else(|| parts[0].to_string()),
            repo.unwrap_or_else(|| parts[1].to_string()),
        )
    };

    let output = Command::new("gh")
        .args([
            "api",
            "graphql",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={repo_owner}"),
            "-f",
            &format!("name={repo_name}"),
            "-F",
            &format!("number={number}"),
        ])
        .output()
        .map_err(|e| format!("Failed to run gh api graphql: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gh api graphql failed: {}", stderr.trim()));
    }

    parse_pr_info_response(&output.stdout, repo_owner, repo_name, number)
}

pub fn fetch_viewed_files(pr_info: &PrInfo) -> Result<HashSet<String>, String> {
    const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!, $cursor: String) { \
        repository(owner: $owner, name: $name) { \
            pullRequest(number: $number) { \
                files(first: 100, after: $cursor) { \
                    pageInfo { hasNextPage endCursor } \
                    nodes { path viewerViewedState } \
                } \
            } \
        } \
    }";

    let mut viewed = HashSet::new();
    let mut cursor: Option<String> = None;

    loop {
        let mut cmd = Command::new("gh");
        cmd.args([
            "api",
            "graphql",
            "-f",
            &format!("query={QUERY}"),
            "-f",
            &format!("owner={}", pr_info.repo_owner),
            "-f",
            &format!("name={}", pr_info.repo_name),
            "-F",
            &format!("number={}", pr_info.number),
        ]);
        if let Some(ref c) = cursor {
            cmd.args(["-f", &format!("cursor={c}")]);
        }

        let output = cmd
            .output()
            .map_err(|e| format!("Failed to run gh api graphql: {e}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("gh api graphql failed: {}", stderr.trim()));
        }

        let (page_viewed, next_cursor) = parse_viewed_files_page(&output.stdout)?;
        viewed.extend(page_viewed);
        match next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }

    Ok(viewed)
}

pub fn mark_file_as_viewed_async(pr_info: &PrInfo, file_path: &str) {
    set_file_viewed_async(&pr_info.node_id, file_path, true);
}

pub fn unmark_file_as_viewed_async(pr_info: &PrInfo, file_path: &str) {
    set_file_viewed_async(&pr_info.node_id, file_path, false);
}

fn set_file_viewed_async(node_id: &str, file_path: &str, viewed: bool) {
    let node_id = node_id.to_string();
    let path = file_path.to_string();
    thread::spawn(move || {
        let _ = set_file_viewed_sync(&node_id, &path, viewed);
    });
}

fn set_file_viewed_sync(node_id: &str, file_path: &str, viewed: bool) -> Result<(), String> {
    let mutation = if viewed {
        "mutation($pullRequestId: ID!, $path: String!) { \
            markFileAsViewed(input: { pullRequestId: $pullRequestId, path: $path }) { \
                clientMutationId \
            } \
        }"
    } else {
        "mutation($pullRequestId: ID!, $path: String!) { \
            unmarkFileAsViewed(input: { pullRequestId: $pullRequestId, path: $path }) { \
                clientMutationId \
            } \
        }"
    };

    let output = Command::new("gh")
        .args([
            "api",
            "graphql",
            "-f",
            &format!("query={mutation}"),
            "-f",
            &format!("pullRequestId={node_id}"),
            "-f",
            &format!("path={file_path}"),
        ])
        .output()
        .map_err(|e| format!("Failed to run gh api graphql: {e}"))?;

    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(())
}

pub fn detect_current_branch_pr() -> Result<String, String> {
    let output = Command::new("gh")
        .args(["pr", "view", "--json", "number", "-q", ".number"])
        .output()
        .map_err(|e| format!("Failed to run gh: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        return Err(if msg.is_empty() {
            "No PR found for the current branch".to_string()
        } else {
            msg.to_string()
        });
    }
    let number = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if number.is_empty() {
        return Err("No PR found for the current branch".to_string());
    }
    Ok(number)
}

fn fetch_pr_changed_files(pr_info: &PrInfo) -> Result<Vec<PrChangedFile>, String> {
    let endpoint = format!(
        "repos/{}/{}/pulls/{}/files?per_page=100",
        pr_info.repo_owner, pr_info.repo_name, pr_info.number
    );
    let output = Command::new("gh")
        .args(["api", "--paginate", "--slurp", &endpoint])
        .output()
        .map_err(|e| format!("Failed to run gh api: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("gh api pulls/files failed: {}", stderr.trim()));
    }
    parse_pr_changed_files_response(&output.stdout)
}

pub fn load_pr_file_diffs(
    pr_info: &PrInfo,
    mut on_progress: impl FnMut(PrLoadProgress<'_>),
) -> Result<Vec<FileDiff>, String> {
    on_progress(PrLoadProgress::FetchingFileList);
    let changed_files = fetch_pr_changed_files(pr_info)?;
    if changed_files.is_empty() {
        return Ok(Vec::new());
    }

    let base_repo = format!("{}/{}", pr_info.base_repo_owner, pr_info.repo_name);
    let head_repo = pr_info.head_repo_owner.as_ref().map_or_else(
        || base_repo.clone(),
        |owner| format!("{owner}/{}", pr_info.repo_name),
    );

    let contents = fetch_pr_file_contents_parallel(
        &changed_files,
        &base_repo,
        &pr_info.base_ref,
        &head_repo,
        &pr_info.head_ref,
        &mut on_progress,
    )?;

    Ok(changed_files
        .into_iter()
        .zip(contents)
        .map(|(file, (old_content, new_content))| {
            FileDiff::from_contents(file.filename, old_content, new_content)
        })
        .collect())
}

struct FetchTask {
    idx: usize,
    display_name: String,
    fetch_path: String,
    repo: String,
    git_ref: String,
    side: DiffSide,
}

enum FetchEvent {
    Started(String),
    Finished {
        idx: usize,
        side: DiffSide,
        filename: String,
        content: Result<String, String>,
    },
}

fn build_fetch_tasks(
    files: &[PrChangedFile],
    base_repo: &str,
    base_ref: &str,
    head_repo: &str,
    head_ref: &str,
) -> Vec<FetchTask> {
    let mut tasks = Vec::with_capacity(2 * files.len());
    for (idx, file) in files.iter().enumerate() {
        if file.status != "added" {
            let old_path = file
                .previous_filename
                .as_deref()
                .unwrap_or(file.filename.as_str());
            tasks.push(FetchTask {
                idx,
                display_name: file.filename.clone(),
                fetch_path: old_path.to_string(),
                repo: base_repo.to_string(),
                git_ref: base_ref.to_string(),
                side: DiffSide::Old,
            });
        }
        if file.status != "removed" {
            tasks.push(FetchTask {
                idx,
                display_name: file.filename.clone(),
                fetch_path: file.filename.clone(),
                repo: head_repo.to_string(),
                git_ref: head_ref.to_string(),
                side: DiffSide::New,
            });
        }
    }
    tasks.reverse();
    tasks
}

fn fetch_pr_file_contents_parallel(
    files: &[PrChangedFile],
    base_repo: &str,
    base_ref: &str,
    head_repo: &str,
    head_ref: &str,
    on_progress: &mut impl FnMut(PrLoadProgress<'_>),
) -> Result<Vec<(String, String)>, String> {
    let tasks = build_fetch_tasks(files, base_repo, base_ref, head_repo, head_ref);
    let total = tasks.len();
    let mut contents: Vec<(String, String)> = vec![(String::new(), String::new()); files.len()];
    if total == 0 {
        return Ok(contents);
    }

    let queue = Arc::new(Mutex::new(tasks));
    let (tx, rx) = mpsc::channel::<FetchEvent>();

    let worker_count = PR_FETCH_CONCURRENCY.min(total);
    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let queue = Arc::clone(&queue);
        let tx = tx.clone();
        handles.push(thread::spawn(move || loop {
            let task = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop();
            let Some(task) = task else { break };
            let _ = tx.send(FetchEvent::Started(task.display_name.clone()));
            let content =
                fetch_file_content_from_github(&task.repo, &task.git_ref, &task.fetch_path);
            let _ = tx.send(FetchEvent::Finished {
                idx: task.idx,
                side: task.side,
                filename: task.display_name,
                content,
            });
        }));
    }
    drop(tx);

    let mut done = 0usize;
    let mut in_flight: Vec<String> = Vec::new();
    let mut last_finished: Option<String> = None;
    let mut first_error: Option<String> = None;

    while let Ok(ev) = rx.recv() {
        match ev {
            FetchEvent::Started(name) => in_flight.push(name),
            FetchEvent::Finished {
                idx,
                side,
                filename,
                content,
            } => {
                if let Some(pos) = in_flight.iter().position(|f| f == &filename) {
                    in_flight.swap_remove(pos);
                }
                match content {
                    Ok(text) => match side {
                        DiffSide::Old => contents[idx].0 = text,
                        DiffSide::New => contents[idx].1 = text,
                    },
                    Err(err) => {
                        first_error.get_or_insert(err);
                        queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clear();
                    }
                }
                done += 1;
                last_finished = Some(filename);
            }
        }
        let current = in_flight
            .last()
            .map(String::as_str)
            .or(last_finished.as_deref());
        on_progress(PrLoadProgress::FetchingFiles {
            done,
            total,
            current,
        });
    }

    for handle in handles {
        let _ = handle.join();
    }

    if let Some(err) = first_error {
        return Err(err);
    }
    Ok(contents)
}

fn percent_encode_component(raw: &str, preserve_slash: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        let unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (preserve_slash && byte == b'/');
        if unreserved {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn fetch_file_content_from_github(repo: &str, git_ref: &str, path: &str) -> Result<String, String> {
    let encoded_path = percent_encode_component(path, true);
    let encoded_ref = percent_encode_component(git_ref, false);
    let api_path = format!("repos/{repo}/contents/{encoded_path}?ref={encoded_ref}");
    let output = Command::new("gh")
        .args([
            "api",
            &api_path,
            "-H",
            "Accept: application/vnd.github.raw+json",
        ])
        .output()
        .map_err(|e| format!("Failed to fetch {path}@{git_ref}: {e}"))?;

    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("HTTP 404") || stderr.contains("404 Not Found") {
        return Ok(String::new());
    }
    Err(format!(
        "Failed to fetch {path}@{git_ref}: {}",
        stderr.trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_pr_input_and_pr_url_distinction() {
        assert_eq!(parse_pr_input("123"), Some((None, None, 123)));
        assert!(!is_pr_url("123"));
        assert!(!is_pr_url("1234567"));
        assert!(is_pr_url("https://github.com/octocat/hello/pull/42/"));
        assert_eq!(
            parse_pr_input("https://github.com/octocat/hello/pull/42/"),
            Some((Some("octocat".to_string()), Some("hello".to_string()), 42))
        );
        assert_eq!(parse_pr_input("not-a-pr"), None);
    }

    #[test]
    fn test_parse_github_origin_url_variants() {
        assert_eq!(
            parse_github_origin_url("git@github.com:aduverger/lumiere.git").unwrap(),
            "aduverger/lumiere"
        );
        assert_eq!(
            parse_github_origin_url("https://github.com/aduverger/lumiere.git").unwrap(),
            "aduverger/lumiere"
        );
        assert!(parse_github_origin_url("https://gitlab.com/org/repo.git").is_err());
    }

    #[test]
    fn test_parse_pr_changed_files_handles_slurped_pages_and_spaces() {
        let json = br#"[
            [
                { "filename": "docs/my file.md", "status": "modified", "previous_filename": null },
                { "filename": "src/new name.rs", "status": "renamed", "previous_filename": "src/old name.rs" }
            ],
            [
                { "filename": "src/added.rs", "status": "added", "previous_filename": null },
                { "filename": "src/removed.rs", "status": "removed", "previous_filename": null }
            ]
        ]"#;
        let files = parse_pr_changed_files_response(json).expect("parsed");
        assert_eq!(files.len(), 4);
        assert_eq!(files[0].filename, "docs/my file.md");
        assert_eq!(
            files[1].previous_filename.as_deref(),
            Some("src/old name.rs")
        );
        assert_eq!(
            percent_encode_component("docs/my file #1.md", true),
            "docs/my%20file%20%231.md"
        );

        let tasks = build_fetch_tasks(&files, "base/repo", "main", "fork/repo", "feat");
        let planned: Vec<(DiffSide, &str, &str)> = tasks
            .iter()
            .rev()
            .map(|t| (t.side, t.repo.as_str(), t.fetch_path.as_str()))
            .collect();
        assert_eq!(
            planned,
            vec![
                (DiffSide::Old, "base/repo", "docs/my file.md"),
                (DiffSide::New, "fork/repo", "docs/my file.md"),
                (DiffSide::Old, "base/repo", "src/old name.rs"),
                (DiffSide::New, "fork/repo", "src/new name.rs"),
                (DiffSide::New, "fork/repo", "src/added.rs"),
                (DiffSide::Old, "base/repo", "src/removed.rs"),
            ]
        );
    }

    #[test]
    fn test_parse_pr_info_response_handles_forks_and_deleted_head() {
        let json = br#"{
            "data": {
                "repository": {
                    "pullRequest": {
                        "id": "PR_kwDO123",
                        "baseRefName": "main",
                        "headRefName": "feat/auth",
                        "baseRepository": { "owner": { "login": "upstream-org" } },
                        "headRepository": null
                    }
                }
            }
        }"#;

        let info =
            parse_pr_info_response(json, "upstream-org".into(), "repo".into(), 99).expect("parsed");
        assert_eq!(info.node_id, "PR_kwDO123");
        assert_eq!(info.base_ref, "main");
        assert_eq!(info.head_ref, "feat/auth");
        assert_eq!(info.base_repo_owner, "upstream-org");
        assert_eq!(info.head_repo_owner, None);
    }

    #[test]
    fn test_parse_viewed_files_page_filters_viewed_and_reads_cursor() {
        let json = br#"{
            "data": {
                "repository": {
                    "pullRequest": {
                        "files": {
                            "pageInfo": { "hasNextPage": true, "endCursor": "cursor-2" },
                            "nodes": [
                                { "path": "src/a.rs", "viewerViewedState": "VIEWED" },
                                { "path": "src/b.rs", "viewerViewedState": "UNVIEWED" },
                                { "path": "docs/\"quoted\".md", "viewerViewedState": "VIEWED" }
                            ]
                        }
                    }
                }
            }
        }"#;

        let (viewed, next) = parse_viewed_files_page(json).expect("parsed");
        assert_eq!(
            viewed,
            HashSet::from(["src/a.rs".to_string(), "docs/\"quoted\".md".to_string()])
        );
        assert_eq!(next.as_deref(), Some("cursor-2"));
    }
}
