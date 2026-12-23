use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;
use std::thread;

use serde::Deserialize;

use crate::vcs::{CommitReference, VcsBackend};

/// Maximum `markFileAsViewed` / `unmarkFileAsViewed` aliases per GraphQL call.
const VIEWED_MUTATION_BATCH_SIZE: usize = 50;

#[derive(Clone, Debug)]
pub struct PrInfo {
    pub number: u64,
    pub node_id: String,
    pub repo_owner: String,
    pub repo_name: String,
    pub base_ref: String,
    pub head_ref: String,
    pub base_oid: String,
    pub head_oid: String,
    pub base_repo_owner: String,
    pub head_repo_owner: Option<String>,
}

impl PrInfo {
    pub fn commit_reference(&self) -> CommitReference {
        CommitReference::TripleDots {
            from: Some(self.base_oid.clone()),
            to: Some(self.head_oid.clone()),
        }
    }

    pub fn display_summary(&self) -> String {
        format!(
            "PR #{} ({}...{}, {}...{})",
            self.number,
            self.base_ref,
            self.head_ref,
            short_oid(&self.base_oid),
            short_oid(&self.head_oid),
        )
    }

    pub fn footer_label(&self) -> String {
        let is_fork = self.head_repo_owner.as_ref() != Some(&self.base_repo_owner);
        if is_fork {
            if let Some(owner) = &self.head_repo_owner {
                return format!(
                    "PR #{} · {}...{owner}:{}",
                    self.number, self.base_ref, self.head_ref
                );
            }
        }
        format!(
            "PR #{} · {}...{}",
            self.number, self.base_ref, self.head_ref
        )
    }
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(12)]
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

pub fn parse_github_owner_repo(url: &str) -> Option<(String, String)> {
    let slug = parse_github_origin_url(url).ok()?;
    let (owner, repo) = slug.split_once('/')?;
    Some((owner.to_string(), repo.to_string()))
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
    base_ref_oid: Option<String>,
    head_ref_oid: Option<String>,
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

    let base_oid = pr
        .base_ref_oid
        .filter(|oid| !oid.is_empty())
        .ok_or_else(|| "Pull request response is missing baseRefOid".to_string())?;
    let head_oid = pr
        .head_ref_oid
        .filter(|oid| !oid.is_empty())
        .ok_or_else(|| "Pull request response is missing headRefOid".to_string())?;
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
        base_oid,
        head_oid,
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

pub fn fetch_pr_info(
    pr_input: &str,
    repo_override: Option<&str>,
    origin_url: Option<&str>,
) -> Result<PrInfo, String> {
    const QUERY: &str = "query($owner: String!, $name: String!, $number: Int!) { \
        repository(owner: $owner, name: $name) { \
            pullRequest(number: $number) { \
                id baseRefName headRefName baseRefOid headRefOid \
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

fn select_fetch_remote(
    pr_info: &PrInfo,
    remotes: &[(String, String)],
) -> Result<Option<String>, String> {
    for (name, url) in remotes {
        if let Some((owner, repo)) = parse_github_owner_repo(url) {
            if owner.eq_ignore_ascii_case(&pr_info.repo_owner)
                && repo.eq_ignore_ascii_case(&pr_info.repo_name)
            {
                return Ok(Some(name.clone()));
            }
        }
    }

    let Some((name, url)) = remotes.first() else {
        return Ok(None);
    };
    if let Some((owner, repo)) = parse_github_owner_repo(url) {
        return Err(format!(
            "PR {}/{}#{} does not match this repository's remote '{name}' ({owner}/{repo})",
            pr_info.repo_owner, pr_info.repo_name, pr_info.number
        ));
    }
    Ok(Some(name.clone()))
}

fn git_fetch_no_refs(git_dir: &Path, remote: &str, refspecs: &[&str]) -> Result<(), String> {
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(git_dir)
        .args(["fetch", "--no-tags", "--refmap=", "--quiet", remote])
        .args(refspecs)
        .output()
        .map_err(|e| format!("Failed to run git fetch: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("git fetch failed: {}", stderr.trim()))
    }
}

/// Ensures both PR commits (`base_oid` and `head_oid`) exist in the local Git ODB without
/// writing any persistent refs. Skips the network completely when both commits are already local.
pub fn ensure_pr_commits_local(pr_info: &PrInfo, backend: &dyn VcsBackend) -> Result<(), String> {
    let remote = select_fetch_remote(pr_info, &backend.remote_urls())?;

    let missing_oids = |backend: &dyn VcsBackend| -> Vec<&str> {
        [pr_info.base_oid.as_str(), pr_info.head_oid.as_str()]
            .into_iter()
            .filter(|oid| backend.resolve_ref(oid).is_err())
            .collect()
    };

    let missing = missing_oids(backend);
    if missing.is_empty() {
        return Ok(());
    }

    let remote = remote.ok_or_else(|| {
        format!(
            "No git remote configured to fetch PR {}/{}#{}",
            pr_info.repo_owner, pr_info.repo_name, pr_info.number
        )
    })?;
    let git_dir = backend
        .git_dir()
        .ok_or_else(|| "Fetching PR commits requires a Git-backed repository".to_string())?;

    let base_refspec = format!("refs/heads/{}", pr_info.base_ref);
    let head_refspec = format!("refs/pull/{}/head", pr_info.number);
    let mut initial_specs: Vec<&str> = Vec::with_capacity(2);
    if missing.contains(&pr_info.base_oid.as_str()) {
        initial_specs.push(&base_refspec);
    }
    if missing.contains(&pr_info.head_oid.as_str()) {
        initial_specs.push(&head_refspec);
    }
    let mut last_error = git_fetch_no_refs(&git_dir, &remote, &initial_specs).err();
    backend.refresh();

    let mut still_missing = missing_oids(backend);
    if still_missing.is_empty() {
        return Ok(());
    }

    // If a combined fetch failed (e.g., deleted base branch), try PR head alone before raw OIDs.
    if initial_specs.len() > 1 && still_missing.contains(&pr_info.head_oid.as_str()) {
        if let Err(err) = git_fetch_no_refs(&git_dir, &remote, &[&head_refspec]) {
            last_error = Some(err);
        }
        backend.refresh();
        still_missing = missing_oids(backend);
        if still_missing.is_empty() {
            return Ok(());
        }
    }

    // Final fallback: fetch any remaining missing commit OIDs directly.
    if let Err(err) = git_fetch_no_refs(&git_dir, &remote, &still_missing) {
        last_error = Some(err);
    }
    backend.refresh();

    let still_missing = missing_oids(backend);
    if still_missing.is_empty() {
        return Ok(());
    }

    Err(last_error.unwrap_or_else(|| {
        format!(
            "PR #{} commit {} was not found after fetching from '{remote}'",
            pr_info.number,
            short_oid(still_missing[0])
        )
    }))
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

pub fn set_files_viewed_async(pr_info: &PrInfo, file_paths: Vec<String>, viewed: bool) {
    if file_paths.is_empty() {
        return;
    }
    let node_id = pr_info.node_id.clone();
    thread::spawn(move || {
        for chunk in file_paths.chunks(VIEWED_MUTATION_BATCH_SIZE) {
            let _ = set_files_viewed_batch_sync(&node_id, chunk, viewed);
        }
    });
}

fn build_set_files_viewed_mutation(count: usize, viewed: bool) -> String {
    let field = if viewed {
        "markFileAsViewed"
    } else {
        "unmarkFileAsViewed"
    };
    let mut query = String::from("mutation($pullRequestId: ID!");
    for idx in 0..count {
        let _ = write!(query, ", $p{idx}: String!");
    }
    query.push_str(") { ");
    for idx in 0..count {
        let _ = write!(
            query,
            "f{idx}: {field}(input: {{ pullRequestId: $pullRequestId, path: $p{idx} }}) {{ clientMutationId }} "
        );
    }
    query.push('}');
    query
}

fn set_files_viewed_batch_sync(
    node_id: &str,
    file_paths: &[String],
    viewed: bool,
) -> Result<(), String> {
    let mutation = build_set_files_viewed_mutation(file_paths.len(), viewed);
    let mut cmd = Command::new("gh");
    cmd.args([
        "api",
        "graphql",
        "-f",
        &format!("query={mutation}"),
        "-f",
        &format!("pullRequestId={node_id}"),
    ]);
    for (idx, path) in file_paths.iter().enumerate() {
        cmd.args(["-f", &format!("p{idx}={path}")]);
    }
    let output = cmd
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

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::diff::{load_file_diffs, DiffQuery};
    use crate::vcs::GitBackend;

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
        assert_eq!(
            parse_github_owner_repo("git@github.com:Org/Repo.git"),
            Some(("Org".to_string(), "Repo".to_string()))
        );
        assert!(parse_github_origin_url("https://gitlab.com/org/repo.git").is_err());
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
                        "baseRefOid": "1111111111111111111111111111111111111111",
                        "headRefOid": "2222222222222222222222222222222222222222",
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
        assert_eq!(info.base_oid, "1111111111111111111111111111111111111111");
        assert_eq!(info.head_oid, "2222222222222222222222222222222222222222");
        assert_eq!(info.base_repo_owner, "upstream-org");
        assert_eq!(info.head_repo_owner, None);
        assert_eq!(
            info.display_summary(),
            "PR #99 (main...feat/auth, 111111111111...222222222222)"
        );
        assert_eq!(info.footer_label(), "PR #99 · main...feat/auth");
        let fork_info = PrInfo {
            head_repo_owner: Some("contributor".into()),
            ..info
        };
        assert_eq!(
            fork_info.footer_label(),
            "PR #99 · main...contributor:feat/auth"
        );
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

    #[test]
    fn test_build_set_files_viewed_mutation_batches_aliases_with_variables() {
        let mark = build_set_files_viewed_mutation(2, true);
        assert!(mark.starts_with("mutation($pullRequestId: ID!, $p0: String!, $p1: String!) {"));
        assert!(mark
            .contains("f0: markFileAsViewed(input: { pullRequestId: $pullRequestId, path: $p0 })"));
        assert!(mark
            .contains("f1: markFileAsViewed(input: { pullRequestId: $pullRequestId, path: $p1 })"));

        let unmark = build_set_files_viewed_mutation(1, false);
        assert!(unmark.contains(
            "f0: unmarkFileAsViewed(input: { pullRequestId: $pullRequestId, path: $p0 })"
        ));
    }

    #[test]
    fn test_select_fetch_remote_prefers_matching_github_remote_and_rejects_wrong_repo() {
        let pr = PrInfo {
            number: 7,
            node_id: "PR_7".into(),
            repo_owner: "Upstream".into(),
            repo_name: "Lumiere".into(),
            base_ref: "main".into(),
            head_ref: "feat".into(),
            base_oid: "aaa".into(),
            head_oid: "bbb".into(),
            base_repo_owner: "Upstream".into(),
            head_repo_owner: Some("forker".into()),
        };

        // Fork checkout: origin is fork, upstream matches PR repo (case-insensitive).
        let remotes = vec![
            ("origin".into(), "git@github.com:me/lumiere.git".into()),
            (
                "upstream".into(),
                "https://github.com/upstream/lumiere.git".into(),
            ),
        ];
        assert_eq!(
            select_fetch_remote(&pr, &remotes).unwrap().as_deref(),
            Some("upstream")
        );

        // Unrelated GitHub repo is rejected.
        let wrong = vec![(
            "origin".into(),
            "https://github.com/other/project.git".into(),
        )];
        let err = select_fetch_remote(&pr, &wrong).unwrap_err();
        assert!(err.contains("does not match this repository's remote 'origin' (other/project)"));

        // Custom SSH host alias falls back to origin.
        let custom_ssh = vec![(
            "origin".into(),
            "git@github-corp:upstream/lumiere.git".into(),
        )];
        assert_eq!(
            select_fetch_remote(&pr, &custom_ssh).unwrap().as_deref(),
            Some("origin")
        );
    }

    fn git_cli(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git command runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn test_ensure_pr_commits_local_fetches_pull_head_without_creating_refs_and_computes_merge_base(
    ) {
        let remote_dir = TempDir::new().unwrap();
        git_cli(remote_dir.path(), &["init", "--bare", "-b", "main"]);

        // Seed remote via a separate publisher clone with diverged base + fork PR commit.
        let seed_dir = TempDir::new().unwrap();
        git_cli(seed_dir.path(), &["init", "-b", "main"]);
        git_cli(
            seed_dir.path(),
            &["config", "user.email", "test@example.com"],
        );
        git_cli(seed_dir.path(), &["config", "user.name", "Test"]);
        fs::write(seed_dir.path().join("shared.rs"), "base\n").unwrap();
        git_cli(seed_dir.path(), &["add", "."]);
        git_cli(seed_dir.path(), &["commit", "-m", "initial"]);
        git_cli(
            seed_dir.path(),
            &[
                "remote",
                "add",
                "origin",
                remote_dir.path().to_str().unwrap(),
            ],
        );
        git_cli(seed_dir.path(), &["push", "origin", "main"]);

        // Local reviewer clone only has the initial commit (cloned before PR & main advances).
        let local_parent = TempDir::new().unwrap();
        let local_path = local_parent.path().join("local");
        git_cli(
            local_parent.path(),
            &[
                "clone",
                remote_dir.path().to_str().unwrap(),
                local_path.to_str().unwrap(),
            ],
        );
        let local_dir = local_path.as_path();

        // PR branch from initial commit, pushed ONLY as refs/pull/42/head (like a fork PR).
        git_cli(seed_dir.path(), &["checkout", "-b", "fork-pr"]);
        fs::write(seed_dir.path().join("pr_only.rs"), "pr change\n").unwrap();
        git_cli(seed_dir.path(), &["add", "."]);
        git_cli(seed_dir.path(), &["commit", "-m", "pr commit"]);
        let head_oid = git_cli(seed_dir.path(), &["rev-parse", "HEAD"]);
        git_cli(
            seed_dir.path(),
            &["push", "origin", "HEAD:refs/pull/42/head"],
        );

        // Advance main on remote after PR branched (should be ignored by merge-base diff!).
        git_cli(seed_dir.path(), &["checkout", "main"]);
        fs::write(seed_dir.path().join("main_only.rs"), "main advance\n").unwrap();
        git_cli(seed_dir.path(), &["add", "."]);
        git_cli(seed_dir.path(), &["commit", "-m", "advance main"]);
        let base_oid = git_cli(seed_dir.path(), &["rev-parse", "HEAD"]);
        git_cli(seed_dir.path(), &["push", "origin", "main"]);

        let backend = GitBackend::new(local_dir).unwrap();
        let refs_before = git_cli(
            local_dir,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );

        let pr_info = PrInfo {
            number: 42,
            node_id: "PR_42".into(),
            repo_owner: "org".into(),
            repo_name: "repo".into(),
            base_ref: "main".into(),
            head_ref: "fork-pr".into(),
            base_oid: base_oid.clone(),
            head_oid: head_oid.clone(),
            base_repo_owner: "org".into(),
            head_repo_owner: Some("contributor".into()),
        };

        ensure_pr_commits_local(&pr_info, &backend).expect("fetches PR commits");
        assert_eq!(backend.resolve_ref(&base_oid).unwrap(), base_oid);
        assert_eq!(backend.resolve_ref(&head_oid).unwrap(), head_oid);

        // Zero persistent refs were created or moved under refs/.
        let refs_after = git_cli(
            local_dir,
            &["for-each-ref", "--format=%(objectname) %(refname)"],
        );
        assert_eq!(refs_after, refs_before);

        // Merge-base diff includes only pr_only.rs, NOT main_only.rs!
        let diffs = load_file_diffs(
            &DiffQuery {
                reference: Some(pr_info.commit_reference()),
                file_filter: None,
            },
            &backend,
        );
        let names: Vec<&str> = diffs.iter().map(|d| d.filename.as_str()).collect();
        assert_eq!(names, vec!["pr_only.rs"]);

        // Second call hits the local ODB fast path even if the remote is removed.
        git_cli(local_dir, &["remote", "remove", "origin"]);
        let backend_offline = GitBackend::new(local_dir).unwrap();
        ensure_pr_commits_local(&pr_info, &backend_offline).expect("local ODB fast path");

        assert_deleted_base_ref_fallback(remote_dir.path(), seed_dir.path(), pr_info);
    }

    fn assert_deleted_base_ref_fallback(remote_dir: &Path, seed_dir: &Path, pr_template: PrInfo) {
        // Deleted base_ref on remote with BOTH base_oid and head_oid absent locally:
        // combined fetch fails on missing base_ref and retries refs/pull/43/head alone
        // (fetching both ancestor base_oid and head_oid without allowAnySHA1InWant).
        let clone_parent = TempDir::new().unwrap();
        let clone_dir = clone_parent.path().join("clone");
        git_cli(
            clone_parent.path(),
            &[
                "clone",
                remote_dir.to_str().unwrap(),
                clone_dir.to_str().unwrap(),
            ],
        );
        git_cli(seed_dir, &["checkout", "-b", "deleted-stacked-base"]);
        fs::write(seed_dir.join("stack_base.rs"), "base\n").unwrap();
        git_cli(seed_dir, &["add", "."]);
        git_cli(seed_dir, &["commit", "-m", "stacked base"]);
        let stacked_base_oid = git_cli(seed_dir, &["rev-parse", "HEAD"]);
        fs::write(seed_dir.join("stack_head.rs"), "head\n").unwrap();
        git_cli(seed_dir, &["add", "."]);
        git_cli(seed_dir, &["commit", "-m", "stacked head"]);
        let stacked_head_oid = git_cli(seed_dir, &["rev-parse", "HEAD"]);
        git_cli(seed_dir, &["push", "origin", "HEAD:refs/pull/43/head"]);

        let stacked_pr_info = PrInfo {
            number: 43,
            base_ref: "deleted-stacked-base".into(),
            base_oid: stacked_base_oid.clone(),
            head_oid: stacked_head_oid.clone(),
            ..pr_template
        };
        let backend = GitBackend::new(&clone_dir).unwrap();
        assert!(backend.resolve_ref(&stacked_base_oid).is_err());
        assert!(backend.resolve_ref(&stacked_head_oid).is_err());
        ensure_pr_commits_local(&stacked_pr_info, &backend)
            .expect("succeeds via refs/pull/43/head alone when base_ref is deleted");
        assert_eq!(
            backend.resolve_ref(&stacked_base_oid).unwrap(),
            stacked_base_oid
        );
        assert_eq!(
            backend.resolve_ref(&stacked_head_oid).unwrap(),
            stacked_head_oid
        );
    }
}
