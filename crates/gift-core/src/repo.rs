//! 仓库探测：默认分支、远端与仓库形态都从 Git 现读，不假设 master/dev。

use std::path::{Path, PathBuf};

use crate::error::{GiftError, GiftResult};
use crate::git;

#[derive(Debug, Clone)]
pub struct RepoInfo {
    pub root: PathBuf,
    pub bare: bool,
    pub remote: Option<String>,
    pub default_branch: String,
}

pub fn inspect(
    path: &Path,
    requested_remote: Option<&str>,
    requested_branch: Option<&str>,
) -> GiftResult<RepoInfo> {
    let path = path.canonicalize().map_err(|e| GiftError::io(path, e))?;
    let probe = git::run_readonly(&path, &["rev-parse", "--git-dir"])?;
    if !probe.status.success() {
        return Err(GiftError::NotGitRepository(path));
    }

    let bare = git::text(&path, &["rev-parse", "--is-bare-repository"])? == "true";
    let root = if bare {
        path.clone()
    } else {
        let top = git::text(&path, &["rev-parse", "--show-toplevel"])?;
        let top_path = PathBuf::from(&top);
        top_path
            .canonicalize()
            .map_err(|e| GiftError::io(&top, e))?
    };

    let remote = select_remote(&path, requested_remote)?;
    let default_branch = match requested_branch {
        Some(branch) => {
            validate_branch(&path, branch)?;
            if has_commits(&path)?
                && !local_branch_exists(&path, branch)?
                && !remote_branch_exists(&path, remote.as_deref(), branch)?
                && current_branch(&path).as_deref() != Some(branch)
            {
                return Err(GiftError::BranchNotFound {
                    branch: branch.to_string(),
                });
            }
            branch.to_string()
        }
        None => detect_default_branch(&path, remote.as_deref())?,
    };

    Ok(RepoInfo {
        root,
        bare,
        remote,
        default_branch,
    })
}

fn select_remote(repo: &Path, requested: Option<&str>) -> GiftResult<Option<String>> {
    let raw = git::text(repo, &["remote"])?;
    let remotes: Vec<&str> = raw.lines().filter(|line| !line.is_empty()).collect();
    if let Some(name) = requested {
        if remotes.contains(&name) {
            return Ok(Some(name.to_string()));
        }
        return Err(GiftError::RemoteNotFound(name.to_string()));
    }
    if remotes.contains(&"origin") {
        return Ok(Some("origin".to_string()));
    }
    if remotes.len() == 1 {
        return Ok(Some(remotes[0].to_string()));
    }
    Ok(None)
}

fn detect_default_branch(repo: &Path, remote: Option<&str>) -> GiftResult<String> {
    if let Some(remote) = remote {
        let refname = format!("refs/remotes/{remote}/HEAD");
        let probe = git::run_readonly(repo, &["symbolic-ref", "--quiet", "--short", &refname])?;
        if probe.status.success() {
            let raw =
                String::from_utf8(probe.stdout).map_err(|e| GiftError::GitUtf8(e.to_string()))?;
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed
                    .strip_prefix(&format!("{remote}/"))
                    .unwrap_or(trimmed)
                    .to_string());
            }
        }
    }

    for candidate in ["main", "master"] {
        if local_branch_exists(repo, candidate)? {
            return Ok(candidate.to_string());
        }
    }
    if let Some(current) = current_branch(repo) {
        return Ok(current);
    }
    let first = git::text(
        repo,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )?;
    if let Some(branch) = first.lines().find(|line| !line.is_empty()) {
        return Ok(branch.to_string());
    }
    Ok("main".to_string())
}

pub fn validate_branch(repo: &Path, branch: &str) -> GiftResult<()> {
    if branch.is_empty() || branch.starts_with('-') {
        return Err(GiftError::InvalidBranch(branch.to_string()));
    }
    let probe = git::run_readonly(repo, &["check-ref-format", "--branch", branch])?;
    if !probe.status.success() {
        return Err(GiftError::InvalidBranch(branch.to_string()));
    }
    Ok(())
}

pub fn local_branch_exists(repo: &Path, branch: &str) -> GiftResult<bool> {
    let refname = format!("refs/heads/{branch}");
    Ok(
        git::run_readonly(repo, &["show-ref", "--verify", "--quiet", &refname])?
            .status
            .success(),
    )
}

pub fn remote_branch_exists(repo: &Path, remote: Option<&str>, branch: &str) -> GiftResult<bool> {
    let Some(remote) = remote else {
        return Ok(false);
    };
    let refname = format!("refs/remotes/{remote}/{branch}");
    Ok(
        git::run_readonly(repo, &["show-ref", "--verify", "--quiet", &refname])?
            .status
            .success(),
    )
}

/// 判断一个 Git revision（本地/远端分支、tag、提交）是否可解析为提交。
pub fn commit_exists(repo: &Path, revision: &str) -> GiftResult<bool> {
    if revision.is_empty() || revision.starts_with('-') {
        return Ok(false);
    }
    let spec = format!("{revision}^{{commit}}");
    Ok(
        git::run_readonly(repo, &["rev-parse", "--verify", "--quiet", &spec])?
            .status
            .success(),
    )
}

pub fn current_branch(repo: &Path) -> Option<String> {
    let output = git::run_readonly(repo, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

pub fn has_commits(repo: &Path) -> GiftResult<bool> {
    Ok(
        git::run_readonly(repo, &["rev-parse", "--verify", "--quiet", "HEAD"])?
            .status
            .success(),
    )
}
