//! 控制目录与项目生命周期：清单是意图，Git 是运行态事实。

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};

use rustix::fs::{FlockOperation, fcntl_lock};

use crate::error::{GiftError, GiftResult};
use crate::git;
use crate::model::{
    InitResult, MANIFEST_NAME, Manifest, MigrateResult, Ownership, ProjectEntry, ProjectOptions,
    ProjectStatus, ProjectSummary, STATE_DIR, WorktreeAddOptions, WorktreeInfo,
};
use crate::repo;

const PROJECTS_DIR: &str = "projects";
const WORKTREES_DIR: &str = "worktrees";
const LOGS_DIR: &str = "logs";
const LOCKS_DIR: &str = "locks";

#[derive(Debug, Clone)]
pub struct Project {
    pub id: String,
    pub path: PathBuf,
    pub ownership: Ownership,
    pub remote: Option<String>,
    pub default_branch: String,
    pub worktree_root: PathBuf,
}

impl Project {
    pub fn summary(&self) -> ProjectSummary {
        ProjectSummary {
            id: self.id.clone(),
            path: self.path.clone(),
            ownership: self.ownership,
            remote: self.remote.clone(),
            default_branch: self.default_branch.clone(),
            worktree_root: self.worktree_root.clone(),
        }
    }
}

static HELD_LOCKS: LazyLock<Mutex<BTreeSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

struct LockGuard {
    file: Option<File>,
    path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Ok(mut held) = HELD_LOCKS.lock() {
            held.remove(&self.path);
        }
    }
}

#[derive(Debug)]
pub struct Controller {
    root: PathBuf,
    manifest: Manifest,
}

impl Controller {
    /// 在 `root` 创建控制目录、`.gift/` 内部状态和空的 `.gift/projects.toml`。
    pub fn init(root: &Path) -> GiftResult<InitResult> {
        fs::create_dir_all(root).map_err(|e| GiftError::io(root, e))?;
        let root = root.canonicalize().map_err(|e| GiftError::io(root, e))?;
        let manifest_path = manifest_path(&root);
        if manifest_path.exists() {
            return Err(GiftError::AlreadyInitialized(root));
        }
        for path in [
            root.join(PROJECTS_DIR),
            root.join(WORKTREES_DIR),
            root.join(STATE_DIR),
            root.join(STATE_DIR).join(LOGS_DIR),
            root.join(STATE_DIR).join(LOCKS_DIR),
        ] {
            fs::create_dir_all(&path).map_err(|e| GiftError::io(&path, e))?;
        }
        Manifest::default().save(&manifest_path)?;
        Ok(InitResult {
            root,
            manifest_path,
        })
    }

    /// 打开已有控制目录；不会隐式创建或修改任何文件。
    pub fn open(root: &Path) -> GiftResult<Self> {
        let root = root.canonicalize().map_err(|e| GiftError::io(root, e))?;
        let manifest = manifest_path(&root);
        if !manifest.is_file() {
            return Err(GiftError::NotInitialized(root));
        }
        let manifest = Manifest::load(&manifest)?;
        Ok(Self { root, manifest })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn manifest_path(&self) -> PathBuf {
        manifest_path(&self.root)
    }

    fn reload_manifest(&self) -> GiftResult<Manifest> {
        Manifest::load(&self.manifest_path())
    }

    fn lock_root(&self) -> GiftResult<LockGuard> {
        self.lock_file("control.lock")
    }

    fn lock_project(&self, id: &str) -> GiftResult<LockGuard> {
        self.lock_file(&format!("project-{id}.lock"))
    }

    fn lock_file(&self, name: &str) -> GiftResult<LockGuard> {
        let dir = self.root.join(STATE_DIR).join(LOCKS_DIR);
        fs::create_dir_all(&dir).map_err(|e| GiftError::io(&dir, e))?;
        let path = dir.join(name);
        {
            let mut held = HELD_LOCKS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !held.insert(path.clone()) {
                return Err(GiftError::Locked(path));
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| {
                release_lock(&path);
                GiftError::io(&path, e)
            })?;
        let result = match fcntl_lock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(()),
            Err(error) => {
                let error: std::io::Error = error.into();
                if error.kind() == std::io::ErrorKind::WouldBlock {
                    Err(TryLockError::WouldBlock)
                } else {
                    Err(TryLockError::Error(error))
                }
            }
        };
        match result {
            Ok(()) => Ok(LockGuard {
                file: Some(file),
                path,
            }),
            Err(TryLockError::WouldBlock) => {
                drop(file);
                release_lock(&path);
                Err(GiftError::Locked(path))
            }
            Err(TryLockError::Error(source)) => {
                drop(file);
                release_lock(&path);
                Err(GiftError::io(&path, source))
            }
        }
    }

    pub fn projects(&self) -> GiftResult<Vec<Project>> {
        self.manifest
            .projects
            .iter()
            .map(|(id, entry)| project_from_entry(&self.root, id, entry))
            .collect()
    }

    pub fn project(&self, id: &str) -> GiftResult<Project> {
        let entry = self
            .manifest
            .projects
            .get(id)
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        project_from_entry(&self.root, id, entry)
    }

    /// 登记一个现有仓库；不移动、不修改原仓库。
    pub fn add_project(&mut self, path: &Path, options: ProjectOptions) -> GiftResult<Project> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let info = repo::inspect(
            path,
            options.remote.as_deref(),
            options.default_branch.as_deref(),
        )?;
        ensure_project_location(&self.root, &info.root)?;
        let id = match options.name {
            Some(name) => validate_project_id(&name)?,
            None => default_project_id(&info.root),
        };
        ensure_unique(&manifest, &id)?;
        let entry = ProjectEntry {
            path: stored_path(&self.root, &info.root),
            ownership: Ownership::Adopted,
            remote: info.remote,
            default_branch: info.default_branch,
            worktree_root: Some(default_worktree_root(&id)),
        };
        manifest.projects.insert(id.clone(), entry);
        manifest.save(&self.manifest_path())?;
        self.manifest = manifest;
        let project = self.project(&id);
        drop(_lock);
        project
    }

    /// 把远端或本地 URL clone 到控制目录的 `projects/<id>`；不递归初始化子模块。
    pub fn clone_project(&mut self, url: &str, options: ProjectOptions) -> GiftResult<Project> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let id = match options.name {
            Some(name) => validate_project_id(&name)?,
            None => default_project_id_from_url(url),
        };
        ensure_unique(&manifest, &id)?;
        let projects_dir = self.root.join(PROJECTS_DIR);
        fs::create_dir_all(&projects_dir).map_err(|e| GiftError::io(&projects_dir, e))?;
        let destination = projects_dir.join(&id);
        if destination.exists() {
            return Err(GiftError::DestinationExists(destination));
        }
        let output = Command::new("git")
            .arg("clone")
            .arg(url)
            .arg(&destination)
            .output()
            .map_err(|e| GiftError::io(&self.root, e))?;
        if !output.status.success() {
            let _ = fs::remove_dir_all(&destination);
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(GiftError::Git {
                command: format!("git clone {url} {}", destination.display()),
                stderr: if stderr.is_empty() {
                    format!("退出码 {}", output.status)
                } else {
                    stderr
                },
            });
        }
        let info = repo::inspect(
            &destination,
            options.remote.as_deref(),
            options.default_branch.as_deref(),
        )?;
        let entry = ProjectEntry {
            path: PathBuf::from(PROJECTS_DIR).join(&id),
            ownership: Ownership::Managed,
            remote: info.remote,
            default_branch: info.default_branch,
            worktree_root: Some(default_worktree_root(&id)),
        };
        manifest.projects.insert(id.clone(), entry);
        manifest.save(&self.manifest_path())?;
        self.manifest = manifest;
        let project = self.project(&id);
        drop(_lock);
        project
    }

    /// 只移除登记；不删除仓库、不删除分支，也不自动清理工作树。
    pub fn remove_project(&mut self, id: &str) -> GiftResult<()> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let entry = manifest
            .projects
            .get(id)
            .cloned()
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        let project = project_from_entry(&self.root, id, &entry)?;
        let managed: Vec<String> = self
            .worktrees_for(&project)?
            .into_iter()
            .filter(|row| row.managed)
            .map(|row| row.path.display().to_string())
            .collect();
        if !managed.is_empty() {
            return Err(GiftError::ProjectHasWorktrees(
                id.to_string(),
                managed.join("、"),
            ));
        }
        manifest.projects.remove(id);
        manifest.save(&self.manifest_path())?;
        self.manifest = manifest;
        drop(_lock);
        Ok(())
    }

    /// 把已登记项目的仓库移动到 `projects/<id>`，并改为 managed。
    ///
    /// 迁移前拒绝：子模块检出、链接工作树、合并/变基中、脏工作树（除非 `--force`）。
    /// 目标已存在、仓库在自身子目录、跨文件系统时不移动。移动后清单写入失败会尝试移回。
    pub fn migrate_project(
        &mut self,
        id: &str,
        force: bool,
        dry_run: bool,
    ) -> GiftResult<MigrateResult> {
        let _root_lock = self.lock_root()?;
        let _project_lock = self.lock_project(id)?;
        let mut manifest = self.reload_manifest()?;
        let entry = manifest
            .projects
            .get(id)
            .cloned()
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        let project = project_from_entry(&self.root, id, &entry)?;
        let source = project.path.clone();
        let destination = self.root.join(PROJECTS_DIR).join(id);
        let ownership_before = project.ownership;
        let already_there = path_eq(&source, &destination);

        if already_there {
            let warnings = migration_warnings(&source);
            if dry_run || ownership_before == Ownership::Managed {
                return Ok(MigrateResult {
                    id: id.to_string(),
                    source,
                    destination,
                    dry_run,
                    moved: false,
                    ownership_before,
                    warnings,
                });
            }
            let entry = manifest
                .projects
                .get_mut(id)
                .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
            entry.path = PathBuf::from(PROJECTS_DIR).join(id);
            entry.ownership = Ownership::Managed;
            manifest.save(&self.manifest_path())?;
            self.manifest = manifest;
            return Ok(MigrateResult {
                id: id.to_string(),
                source,
                destination,
                dry_run: false,
                moved: false,
                ownership_before,
                warnings,
            });
        }

        if destination.exists() {
            return Err(GiftError::DestinationExists(destination));
        }
        if destination.starts_with(&source) {
            return Err(GiftError::MigrateIntoOwnSubdir(source, destination));
        }
        if is_submodule_checkout(&source)? {
            return Err(GiftError::CannotMigrateSubmodule(source));
        }
        let worktrees = self.worktrees_for(&project)?;
        let linked: Vec<String> = worktrees
            .iter()
            .filter(|row| !path_eq(&row.path, &source))
            .map(|row| row.path.display().to_string())
            .collect();
        if !linked.is_empty() {
            return Err(GiftError::ProjectHasLinkedWorktrees(
                id.to_string(),
                linked.join("、"),
            ));
        }
        if operation_in_progress(&source) {
            return Err(GiftError::WorktreeOperationInProgress(source));
        }
        let bare = git::text(&source, &["rev-parse", "--is-bare-repository"])? == "true";
        if !bare && !force && worktree_dirty(&source)? {
            return Err(GiftError::WorktreeDirty(source));
        }
        let warnings = migration_warnings(&source);
        if dry_run {
            return Ok(MigrateResult {
                id: id.to_string(),
                source,
                destination,
                dry_run: true,
                moved: true,
                ownership_before,
                warnings,
            });
        }

        let projects_dir = self.root.join(PROJECTS_DIR);
        fs::create_dir_all(&projects_dir).map_err(|e| GiftError::io(&projects_dir, e))?;
        fs::rename(&source, &destination).map_err(|e| {
            if e.kind() == std::io::ErrorKind::CrossesDevices {
                GiftError::Other(format!(
                    "跨文件系统迁移不受支持：{} -> {}；请改用 `gift project clone` 重新导入",
                    source.display(),
                    destination.display()
                ))
            } else {
                GiftError::io(&source, e)
            }
        })?;
        let check = git::run(&destination, &["rev-parse", "--git-dir"]);
        let readable = matches!(check, Ok(ref output) if output.status.success());
        if !readable {
            let _ = fs::rename(&destination, &source);
            return Err(GiftError::Other(format!(
                "迁移后无法在 {} 读取 Git 元数据；已尝试移回 {}",
                destination.display(),
                source.display()
            )));
        }
        let Some(entry) = manifest.projects.get_mut(id) else {
            let _ = fs::rename(&destination, &source);
            return Err(GiftError::ProjectNotFound(id.to_string()));
        };
        entry.path = PathBuf::from(PROJECTS_DIR).join(id);
        entry.ownership = Ownership::Managed;
        if let Err(error) = manifest.save(&self.manifest_path()) {
            let rollback = fs::rename(&destination, &source);
            if let Err(rollback_error) = rollback {
                return Err(GiftError::Other(format!(
                    "迁移后写入清单失败：{error}；回滚移动也失败：{rollback_error}（仓库当前在 {}）",
                    destination.display()
                )));
            }
            return Err(error);
        }
        self.manifest = manifest;
        Ok(MigrateResult {
            id: id.to_string(),
            source,
            destination,
            dry_run: false,
            moved: true,
            ownership_before,
            warnings,
        })
    }

    pub fn project_status(&self, id: Option<&str>) -> GiftResult<Vec<ProjectStatus>> {
        let projects = match id {
            Some(id) => vec![self.project(id)?],
            None => self.projects()?,
        };
        projects
            .into_iter()
            .map(|project| {
                let worktrees = self.worktrees_for(&project)?;
                Ok(ProjectStatus {
                    project: project.summary(),
                    worktrees,
                })
            })
            .collect()
    }

    pub fn list_worktrees(&self, id: &str) -> GiftResult<Vec<WorktreeInfo>> {
        let project = self.project(id)?;
        self.worktrees_for(&project)
    }

    fn worktrees_for(&self, project: &Project) -> GiftResult<Vec<WorktreeInfo>> {
        let raw = git::raw_text(&project.path, &["worktree", "list", "--porcelain", "-z"])?;
        let mut worktrees = parse_worktrees(&raw);
        for row in &mut worktrees {
            row.managed = is_within(&project.worktree_root, &row.path);
            if !row.bare && row.path.exists() {
                row.dirty = worktree_dirty(&row.path).ok();
                row.operation_in_progress = operation_in_progress(&row.path);
            }
        }
        Ok(worktrees)
    }

    /// 为已有分支或显式 `--new` 创建的工作树；默认只创建到项目 worktree_root 下。
    pub fn worktree_add(
        &self,
        id: &str,
        branch: &str,
        options: &WorktreeAddOptions,
    ) -> GiftResult<WorktreeInfo> {
        let _lock = self.lock_project(id)?;
        let project = self.project(id)?;
        repo::validate_branch(&project.path, branch)?;
        let exists = repo::local_branch_exists(&project.path, branch)?;
        if exists && options.new_branch {
            return Err(GiftError::BranchExists {
                branch: branch.to_string(),
            });
        }
        if !exists && !options.new_branch {
            return Err(GiftError::BranchNotFound {
                branch: branch.to_string(),
            });
        }
        if let Some(from) = &options.from {
            if exists {
                return Err(GiftError::Other("--from 只能和 --new 一起使用".to_string()));
            }
            repo::validate_branch(&project.path, from)?;
            if !repo::local_branch_exists(&project.path, from)?
                && !repo::remote_branch_exists(&project.path, project.remote.as_deref(), from)?
            {
                return Err(GiftError::BranchNotFound {
                    branch: from.clone(),
                });
            }
        }

        let worktrees = self.worktrees_for(&project)?;
        if let Some(row) = worktrees
            .iter()
            .find(|row| row.branch.as_deref() == Some(branch))
        {
            return Err(GiftError::BranchAlreadyCheckedOut {
                branch: branch.to_string(),
                path: row.path.clone(),
            });
        }

        let destination = project.worktree_root.join(worktree_dir_name(branch));
        if destination.exists() {
            return Err(GiftError::WorktreePathExists(destination));
        }
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
        }
        let destination_text = destination
            .to_str()
            .ok_or_else(|| {
                GiftError::Other(format!("工作树路径不是 UTF-8：{}", destination.display()))
            })?
            .to_string();
        let mut args: Vec<String> = vec!["worktree".to_string(), "add".to_string()];
        if options.new_branch {
            let from = options
                .from
                .clone()
                .unwrap_or_else(|| project.default_branch.clone());
            args.push("-b".to_string());
            args.push(branch.to_string());
            args.push(destination_text);
            args.push(from);
        } else {
            args.push(destination_text);
            args.push(branch.to_string());
        }
        git::run_ok_owned(&project.path, &args)?;

        let after = self.worktrees_for(&project)?;
        let result = after
            .into_iter()
            .find(|row| path_eq(&row.path, &destination) || row.branch.as_deref() == Some(branch))
            .ok_or_else(|| {
                GiftError::Other(format!("Git 未报告预期的工作树：{}", destination.display()))
            });
        drop(_lock);
        result
    }

    /// 只删除项目 worktree_root 下、干净且不在合并/变基中的工作树；分支保留。
    pub fn worktree_remove(&self, id: &str, branch: &str, force: bool) -> GiftResult<WorktreeInfo> {
        let _lock = self.lock_project(id)?;
        let project = self.project(id)?;
        let target = self
            .worktrees_for(&project)?
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(branch))
            .ok_or_else(|| GiftError::WorktreeNotFound(id.to_string(), branch.to_string()))?;
        if !target.managed {
            return Err(GiftError::WorktreeNotManaged(target.path));
        }
        if let Ok(cwd) = std::env::current_dir()
            && is_within(&target.path, &cwd)
        {
            return Err(GiftError::CwdInsideWorktree(target.path));
        }
        if target.operation_in_progress {
            return Err(GiftError::WorktreeOperationInProgress(target.path));
        }
        match target.dirty {
            Some(true) if !force => return Err(GiftError::WorktreeDirty(target.path)),
            None if !force => {
                return Err(GiftError::Other(format!(
                    "无法确认工作树 {} 的状态；先用 git status 检查，或显式使用 --force",
                    target.path.display()
                )));
            }
            _ => {}
        }
        let path = target
            .path
            .to_str()
            .ok_or_else(|| {
                GiftError::Other(format!("工作树路径不是 UTF-8：{}", target.path.display()))
            })?
            .to_string();
        let mut args: Vec<String> = vec!["worktree".to_string(), "remove".to_string()];
        if force {
            args.push("--force".to_string());
        }
        args.push(path);
        git::run_ok_owned(&project.path, &args)?;
        drop(_lock);
        Ok(target)
    }
}

pub fn find_root(start: &Path) -> Option<PathBuf> {
    let mut current = start.canonicalize().ok()?;
    if current.is_file() {
        current = current.parent()?.to_path_buf();
    }
    loop {
        if manifest_path(&current).is_file() {
            return Some(current);
        }
        if !current.pop() {
            return None;
        }
    }
}

fn project_from_entry(root: &Path, id: &str, entry: &ProjectEntry) -> GiftResult<Project> {
    let path = if entry.path.is_absolute() {
        entry.path.clone()
    } else {
        root.join(&entry.path)
    };
    let path = path.canonicalize().unwrap_or(path);
    let relative = entry
        .worktree_root
        .clone()
        .unwrap_or_else(|| default_worktree_root(id));
    validate_relative(&relative)?;
    Ok(Project {
        id: id.to_string(),
        path,
        ownership: entry.ownership,
        remote: entry.remote.clone(),
        default_branch: entry.default_branch.clone(),
        worktree_root: root.join(relative),
    })
}

fn manifest_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join(MANIFEST_NAME)
}

fn release_lock(path: &Path) {
    if let Ok(mut held) = HELD_LOCKS.lock() {
        held.remove(path);
    }
}

fn is_submodule_checkout(repo: &Path) -> GiftResult<bool> {
    let output = git::run(repo, &["rev-parse", "--show-superproject-working-tree"])?;
    if !output.status.success() {
        return Ok(false);
    }
    Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

fn migration_warnings(repo: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    let remotes = git::text(repo, &["remote"]).unwrap_or_default();
    for name in remotes.lines().filter(|line| !line.is_empty()) {
        let url = git::text(repo, &["remote", "get-url", name]).unwrap_or_default();
        if is_relative_local_url(&url) {
            warnings.push(format!(
                "远端 {name} 使用相对路径 {url}；迁移后可能需要更新"
            ));
        }
    }
    if let Ok(output) = git::run(repo, &["config", "--get", "core.worktree"])
        && output.status.success()
        && !String::from_utf8_lossy(&output.stdout).trim().is_empty()
    {
        warnings.push("仓库设置了 core.worktree；迁移后请检查".into());
    }
    warnings
}

fn is_relative_local_url(url: &str) -> bool {
    !url.is_empty()
        && !url.contains("://")
        && !url.contains(':')
        && !url.starts_with('/')
        && !url.starts_with('~')
}

fn default_worktree_root(id: &str) -> PathBuf {
    PathBuf::from(WORKTREES_DIR).join(id)
}

/// 分支名里的 `/` 不能直接做目录层级：`foo` 与 `foo/bar` 会互相占位。
/// Git 分支名不允许 `~`，所以把 `/` 换成 `~` 是单射，也不会和真实分支名碰撞。
fn worktree_dir_name(branch: &str) -> String {
    branch.replace('/', "~")
}

fn stored_path(root: &Path, repo_root: &Path) -> PathBuf {
    match repo_root.strip_prefix(root) {
        Ok(relative) if !relative.as_os_str().is_empty() => relative.to_path_buf(),
        _ => repo_root.to_path_buf(),
    }
}

fn validate_relative(path: &Path) -> GiftResult<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(GiftError::Manifest(format!(
            "worktree_root 必须是控制目录下的相对路径：{}",
            path.display()
        )));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(GiftError::Manifest(format!(
                    "worktree_root 不能包含 .. 或根前缀：{}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn ensure_project_location(control_root: &Path, repo_root: &Path) -> GiftResult<()> {
    if repo_root == control_root {
        return Err(GiftError::ProjectIsControlRoot(repo_root.to_path_buf()));
    }
    if control_root.starts_with(repo_root) {
        return Err(GiftError::ControlInsideProject(repo_root.to_path_buf()));
    }
    Ok(())
}

fn validate_project_id(id: &str) -> GiftResult<String> {
    let valid = !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    if valid {
        Ok(id.to_string())
    } else {
        Err(GiftError::InvalidProjectId(id.to_string()))
    }
}

fn default_project_id(path: &Path) -> String {
    let raw = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    sanitize_id(&raw)
}

fn default_project_id_from_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    let last = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or(trimmed)
        .trim_end_matches(".git");
    sanitize_id(last)
}

fn sanitize_id(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    while out.starts_with('-') {
        out.replace_range(0..1, "_");
    }
    if out.is_empty() {
        "project".to_string()
    } else {
        out
    }
}

fn ensure_unique(manifest: &Manifest, id: &str) -> GiftResult<()> {
    if manifest
        .projects
        .keys()
        .any(|existing| existing.eq_ignore_ascii_case(id))
    {
        return Err(GiftError::ProjectExists(id.to_string()));
    }
    Ok(())
}

fn parse_worktrees(raw: &str) -> Vec<WorktreeInfo> {
    let mut rows = Vec::new();
    let mut fields: Vec<&str> = Vec::new();
    for field in raw.split('\0') {
        if field.is_empty() {
            if !fields.is_empty() {
                if let Some(row) = parse_worktree_record(&fields) {
                    rows.push(row);
                }
                fields.clear();
            }
        } else {
            fields.push(field);
        }
    }
    if !fields.is_empty()
        && let Some(row) = parse_worktree_record(&fields)
    {
        rows.push(row);
    }
    rows
}

fn parse_worktree_record(fields: &[&str]) -> Option<WorktreeInfo> {
    let mut path = None;
    let mut head = None;
    let mut branch = None;
    let mut detached = false;
    let mut bare = false;
    let mut locked = false;
    let mut prunable = false;
    for field in fields {
        if let Some(value) = field.strip_prefix("worktree ") {
            path = Some(PathBuf::from(value));
        } else if let Some(value) = field.strip_prefix("HEAD ") {
            head = Some(value.to_string());
        } else if let Some(value) = field.strip_prefix("branch ") {
            branch = Some(
                value
                    .strip_prefix("refs/heads/")
                    .unwrap_or(value)
                    .to_string(),
            );
        } else if *field == "detached" {
            detached = true;
        } else if *field == "bare" {
            bare = true;
        } else if field.starts_with("locked") {
            locked = true;
        } else if field.starts_with("prunable") {
            prunable = true;
        }
    }
    path.map(|path| WorktreeInfo {
        path,
        branch,
        head,
        detached,
        bare,
        locked,
        prunable,
        managed: false,
        dirty: None,
        operation_in_progress: false,
    })
}

fn worktree_dirty(repo: &Path) -> GiftResult<bool> {
    let output = git::run_ok(repo, &["status", "--porcelain=v2", "--branch", "-z"])?;
    let text = String::from_utf8(output.stdout).map_err(|e| GiftError::GitUtf8(e.to_string()))?;
    Ok(text
        .split('\0')
        .any(|field| !field.is_empty() && !field.starts_with('#')))
}

fn operation_in_progress(repo: &Path) -> bool {
    let direct = ["MERGE_HEAD", "CHERRY_PICK_HEAD", "BISECT_LOG"]
        .iter()
        .any(|name| git_path(repo, name).is_some_and(|path| path.exists()));
    // REBASE_HEAD 可能在 rebase 结束后残留；真正进行中的 rebase 一定带 rebase-merge 或 rebase-apply。
    let rebase = ["rebase-merge", "rebase-apply"]
        .iter()
        .any(|name| git_path(repo, name).is_some_and(|path| path.exists()));
    direct || rebase
}

fn git_path(repo: &Path, name: &str) -> Option<PathBuf> {
    let output = git::run(repo, &["rev-parse", "--git-path", name]).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    Some(if path.is_absolute() {
        path
    } else {
        repo.join(path)
    })
}

fn is_within(root: &Path, path: &Path) -> bool {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    path.starts_with(&root)
}

fn path_eq(left: &Path, right: &Path) -> bool {
    let left = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    left == right
}
