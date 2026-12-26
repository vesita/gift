use super::review::{self, Integration, RemovalBlocker, SyncStatus};
use super::{Controller, GiftResult, Project, TaskSummary, WorktreeInfo, git, paths_overlap};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, open, openat, statat};
use serde::Serialize;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Blocked,
    Review,
    Candidate,
}

#[derive(Debug, Serialize)]
pub struct WorktreeCandidate {
    pub project: String,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub active_tasks: Vec<String>,
    pub archived_tasks: Vec<String>,
    pub last_commit_unix: Option<i64>,
    pub last_commit_iso: Option<String>,
    pub decision: Decision,
    #[serde(flatten)]
    pub sync: SyncStatus,
    pub integration: Vec<Integration>,
    pub removal_blockers: Vec<RemovalBlocker>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_error: Option<String>,
}

impl WorktreeCandidate {
    pub fn summary(&self) -> String {
        review::summary(&self.sync, &self.integration, &self.removal_blockers)
    }

    fn inspect(project: &Project, tree: WorktreeInfo, tasks: &[TaskSummary]) -> Self {
        let mut active_tasks = Vec::new();
        let mut archived_tasks = Vec::new();
        for task in tasks {
            if task
                .worktrees
                .iter()
                .any(|w| w.project == project.id && Some(&w.branch) == tree.branch.as_ref())
            {
                if task.archived {
                    archived_tasks.push(task.id.clone());
                } else {
                    active_tasks.push(task.id.clone());
                }
            }
        }
        let removal_blockers = review::blockers(
            &tree,
            tree.path.exists(),
            tree.dirty,
            tree.changes.as_ref().map_or(0, |c| c.conflicted),
            tree.operation_in_progress,
            false,
        );
        let sync = if tree.dirty.is_none() || tree.detached {
            SyncStatus::Unknown
        } else {
            SyncStatus::tracking(tree.upstream.as_deref(), tree.ahead, tree.behind)
        };
        let integration = tree
            .branch
            .as_deref()
            .filter(|b| {
                *b != project.default_branch && Some(*b) != project.develop_branch.as_deref()
            })
            .map(|b| review::integration(project, b))
            .unwrap_or_default();
        let (last_commit_unix, last_commit_iso) = tree
            .head
            .as_deref()
            .and_then(|head| {
                let output = git::run_ok_readonly(
                    &project.path,
                    &["show", "-s", "--format=%ct%x00%cI", head, "--"],
                )
                .ok()?;
                let (seconds, iso) = std::str::from_utf8(&output.stdout)
                    .ok()?
                    .trim()
                    .split_once('\0')?;
                Some((seconds.parse().ok()?, iso.to_owned()))
            })
            .unzip();
        let decision = if !active_tasks.is_empty() || !removal_blockers.is_empty() {
            Decision::Blocked
        } else if last_commit_unix.is_some() && review::confirmed(&sync, &integration) {
            Decision::Candidate
        } else {
            Decision::Review
        };
        Self {
            project: project.id.clone(),
            path: tree.path,
            branch: tree.branch,
            active_tasks,
            archived_tasks,
            last_commit_unix,
            last_commit_iso,
            decision,
            sync,
            integration,
            removal_blockers,
            size_bytes: None,
            size_error: None,
        }
    }
}

impl Controller {
    pub fn worktree_candidates(
        &self,
        project: Option<&str>,
        size: bool,
    ) -> GiftResult<Vec<WorktreeCandidate>> {
        let projects = match project {
            Some(id) => vec![self.project(id)?],
            None => self.projects()?,
        };
        let tasks = self.tasks()?;
        let directories = self.directories()?;
        let mut results = Vec::new();
        for project in projects {
            for mut tree in self
                .worktree_topology(&project)?
                .into_iter()
                .filter(|t| t.managed)
            {
                if !tree.path.starts_with(&project.worktree_root)
                    || tree.path.canonicalize().is_ok_and(|p| p != tree.path)
                    || directories
                        .iter()
                        .any(|d| paths_overlap(&tree.path, &d.path))
                {
                    continue;
                }
                Self::enrich_worktree(&mut tree);
                let mut row = WorktreeCandidate::inspect(&project, tree, &tasks);
                if size {
                    match disk_usage(self.root(), &row.path) {
                        Ok(bytes) => row.size_bytes = Some(bytes),
                        Err(e) => row.size_error = Some(e.to_string()),
                    }
                }
                results.push(row);
            }
        }
        Ok(results)
    }
}

// 从控制目录逐级打开，避免目录被替换为符号链接后越界。每棵树按 inode 去重。
fn disk_usage(root: &Path, path: &Path) -> io::Result<u64> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut fd = open(root, flags, Mode::empty())?;
    for part in path
        .strip_prefix(root)
        .map_err(io::Error::other)?
        .components()
    {
        let std::path::Component::Normal(name) = part else {
            return Err(io::Error::other("工作树路径越界"));
        };
        fd = openat(&fd, name, flags, Mode::empty())?;
    }
    let mut stack = vec![Dir::new(fd)?];
    let device = stack[0].stat()?.st_dev;
    let mut seen = HashSet::new();
    let mut bytes = 0u64;
    while let Some(dir) = stack.last_mut() {
        let Some(entry) = dir.next() else {
            stack.pop();
            continue;
        };
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let stat = statat(dir.fd()?, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if stat.st_dev != device {
            return Err(io::Error::other("工作树包含其他文件系统"));
        }
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Directory if seen.insert(stat.st_ino) => {
                let child = openat(dir.fd()?, name, flags, Mode::empty())?;
                stack.push(Dir::new(child)?);
            }
            FileType::RegularFile if stat.st_nlink == 1 || seen.insert(stat.st_ino) => {
                bytes = u64::try_from(i128::from(stat.st_blocks) * 512 + i128::from(bytes))
                    .map_err(io::Error::other)?;
            }
            _ => {}
        }
    }
    Ok(bytes)
}
