//! 控制目录与项目生命周期：清单是意图，Git 是运行态事实。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use rustix::fs::{FlockOperation, fcntl_lock};

use crate::error::{GiftError, GiftResult};
use crate::git;
use crate::model::{
    BranchCandidate, ChangeSummary, CurrentLocation, DirectoryEntry, DirectoryOptions,
    DirectorySummary, DoctorCheck, DoctorReport, DoctorStatus, EnsureResult, FlowDiagnosis,
    FlowKind, FlowResult, GroupEntry, GroupSummary, InitResult, MANIFEST_NAME, Manifest,
    MigrateResult, Ownership, ProjectEntry, ProjectOptions, ProjectStatus, ProjectSummary,
    STATE_DIR, TaskCandidate, TaskCandidateProject, TaskCheck, TaskCheckWorktree, TaskEntry,
    TaskStatus, TaskSummary, TaskWorktree, TaskWorktreeStatus, Workflow, WorkspaceContext,
    WorktreeAddOptions, WorktreeInfo, WorktreeMove, valid_project_id,
};
use crate::repo;

pub mod candidates;
pub mod changes;
pub mod handoff;
pub mod planning;
pub mod review;
pub mod views;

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
    pub workflow: Workflow,
    pub develop_branch: Option<String>,
    pub feature_prefix: Option<String>,
    pub release_prefix: Option<String>,
    pub hotfix_prefix: Option<String>,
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
            workflow: self.workflow,
            develop_branch: self.develop_branch.clone(),
            feature_prefix: self.feature_prefix.clone(),
            release_prefix: self.release_prefix.clone(),
            hotfix_prefix: self.hotfix_prefix.clone(),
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
        Manifest::load(&manifest)?;
        Ok(Self { root })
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
        validate_project_id(id)?;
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
        self.reload_manifest()?
            .projects
            .iter()
            .map(|(id, entry)| project_from_entry(&self.root, id, entry))
            .collect()
    }

    pub fn project(&self, id: &str) -> GiftResult<Project> {
        let manifest = self.reload_manifest()?;
        let entry = manifest
            .projects
            .get(id)
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        project_from_entry(&self.root, id, entry)
    }

    /// 列出用户自由管理的目录；只登记，不读取或修改目录内容。
    pub fn directories(&self) -> GiftResult<Vec<DirectorySummary>> {
        self.reload_manifest()?
            .directories
            .iter()
            .map(|(id, entry)| directory_from_entry(&self.root, id, entry))
            .collect()
    }

    pub fn directory(&self, id: &str) -> GiftResult<DirectorySummary> {
        let manifest = self.reload_manifest()?;
        let entry = manifest
            .directories
            .get(id)
            .ok_or_else(|| GiftError::DirectoryNotFound(id.to_string()))?;
        directory_from_entry(&self.root, id, entry)
    }

    /// 登记一个用户目录；gift 只记录路径，不移动、不修改、不删除其中的内容。
    pub fn add_directory(
        &mut self,
        path: &Path,
        options: DirectoryOptions,
    ) -> GiftResult<DirectorySummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let path = path.canonicalize().map_err(|e| GiftError::io(path, e))?;
        if !path.is_dir() {
            return Err(GiftError::DirectoryNotAllowed(
                path,
                "路径存在但不是目录".into(),
            ));
        }
        self.ensure_directory_location(&manifest, &path)?;
        let id = match options.name {
            Some(name) => validate_project_id(&name)?,
            None => default_project_id(&path),
        };
        ensure_unique_directory(&manifest, &id)?;
        manifest.directories.insert(
            id.clone(),
            DirectoryEntry {
                path: stored_path(&self.root, &path),
            },
        );
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.directory(&id)
    }

    /// 只移除用户目录登记；目录本身和其中内容不会被删除。
    pub fn remove_directory(&mut self, id: &str) -> GiftResult<()> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        if manifest.directories.remove(id).is_none() {
            return Err(GiftError::DirectoryNotFound(id.to_string()));
        }
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        Ok(())
    }

    pub fn groups(&self) -> GiftResult<Vec<GroupSummary>> {
        Ok(self
            .reload_manifest()?
            .groups
            .into_iter()
            .map(|(id, entry)| group_summary(id, &entry))
            .collect())
    }

    pub fn group(&self, id: &str) -> GiftResult<GroupSummary> {
        let manifest = self.reload_manifest()?;
        let entry = manifest
            .groups
            .get(id)
            .ok_or_else(|| GiftError::GroupNotFound(id.to_string()))?;
        Ok(group_summary(id.to_string(), entry))
    }

    /// 登记项目组；只保存项目关联，不移动或修改任何仓库。
    pub fn add_group(
        &mut self,
        id: &str,
        description: Option<String>,
        projects: Vec<String>,
    ) -> GiftResult<GroupSummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        validate_project_id(id)?;
        if manifest
            .groups
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(id))
        {
            return Err(GiftError::GroupExists(id.to_string()));
        }
        ensure_name_available(&manifest, id, "group")?;
        if projects.is_empty() {
            return Err(GiftError::Other("项目组至少需要一个项目".to_string()));
        }
        let mut seen = BTreeSet::new();
        for project in &projects {
            if !manifest.projects.contains_key(project) {
                return Err(GiftError::ProjectNotFound(project.clone()));
            }
            if !seen.insert(project.as_str()) {
                return Err(GiftError::Other(format!(
                    "项目组 {id} 重复引用项目 {project}"
                )));
            }
        }
        manifest.groups.insert(
            id.to_string(),
            GroupEntry {
                description: normalize_description(description),
                projects,
            },
        );
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.group(id)
    }

    pub fn remove_group(&mut self, id: &str) -> GiftResult<()> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        if manifest.groups.remove(id).is_none() {
            return Err(GiftError::GroupNotFound(id.to_string()));
        }
        manifest.save(&self.manifest_path())?;
        Ok(())
    }

    pub fn tasks(&self) -> GiftResult<Vec<TaskSummary>> {
        Ok(self
            .reload_manifest()?
            .tasks
            .into_iter()
            .map(|(id, entry)| task_summary(id, &entry))
            .collect())
    }

    pub fn task(&self, id: &str) -> GiftResult<TaskSummary> {
        let manifest = self.reload_manifest()?;
        let entry = manifest
            .tasks
            .get(id)
            .ok_or_else(|| GiftError::TaskNotFound(id.to_string()))?;
        Ok(task_summary(id.to_string(), entry))
    }

    /// 从现有 managed 工作树发现同名分支的跨仓库候选，不写清单。
    pub fn discover_tasks(&self) -> GiftResult<Vec<TaskCandidate>> {
        use crate::model::CandidateKind;
        let tasks = self.tasks()?;
        let mut registrations = BTreeMap::new();
        for task in &tasks {
            for w in &task.worktrees {
                registrations
                    .entry((&w.project, &w.branch))
                    .or_insert_with(Vec::new)
                    .push(&task.id);
            }
        }
        let mut by_branch: BTreeMap<String, Vec<TaskCandidateProject>> = BTreeMap::new();
        for project in self.projects()? {
            for row in self.worktree_topology(&project)? {
                if row.primary || row.bare || !row.managed {
                    continue;
                }
                let Some(branch) = row.branch else {
                    continue;
                };
                by_branch
                    .entry(branch)
                    .or_default()
                    .push(TaskCandidateProject {
                        project: project.id.clone(),
                        path: row.path,
                    });
            }
        }
        Ok(by_branch
            .into_iter()
            .filter(|(_, projects)| projects.len() >= 2)
            .map(|(branch, projects)| {
                let mut missing = Vec::new();
                let mut owners = BTreeSet::new();
                for row in &projects {
                    if let Some(ids) = registrations.get(&(&row.project, &branch)) {
                        owners.extend(ids.iter().copied());
                    } else {
                        missing.push(row.project.clone());
                    }
                }
                let kind = match owners.len() {
                    0 => CandidateKind::New,
                    1 if missing.is_empty() => CandidateKind::Registered,
                    1 => CandidateKind::Extend,
                    _ => CandidateKind::Conflict,
                };
                TaskCandidate {
                    branch,
                    projects,
                    kind,
                    tasks: owners.into_iter().cloned().collect(),
                    missing,
                }
            })
            .collect())
    }

    /// 把现有 managed 工作树登记为任务；不创建、移动或删除工作树。
    pub fn adopt_task(
        &mut self,
        id: &str,
        branch: &str,
        projects: Vec<String>,
        description: Option<String>,
    ) -> GiftResult<TaskSummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        validate_project_id(id)?;
        if manifest
            .tasks
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(id))
        {
            return Err(GiftError::TaskExists(id.to_string()));
        }
        ensure_name_available(&manifest, id, "task")?;
        if projects.is_empty() {
            return Err(GiftError::Other("任务至少需要关联一个项目".to_string()));
        }
        let mut seen = BTreeSet::new();
        let mut worktrees = Vec::new();
        for project_id in &projects {
            if !seen.insert(project_id.as_str()) {
                return Err(GiftError::Other(format!(
                    "任务 {id} 重复引用项目 {project_id}"
                )));
            }
            let project = self.project(project_id)?;
            let found = self
                .worktree_topology(&project)?
                .into_iter()
                .find(|row| row.branch.as_deref() == Some(branch) && row.managed && !row.primary)
                .ok_or_else(|| {
                    GiftError::WorktreeNotFound(project_id.clone(), branch.to_string())
                })?;
            if !found.managed {
                return Err(GiftError::WorktreeNotManaged(found.path));
            }
            worktrees.push(TaskWorktree {
                project: project_id.clone(),
                branch: branch.to_string(),
            });
        }
        manifest.tasks.insert(
            id.to_string(),
            TaskEntry {
                description: normalize_description(description),
                worktrees,
                archived: false,
            },
        );
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.task(id)
    }

    pub fn attach_task(
        &mut self,
        id: &str,
        project_id: &str,
        branch: &str,
    ) -> GiftResult<TaskSummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let task = manifest
            .tasks
            .get(id)
            .cloned()
            .ok_or_else(|| GiftError::TaskNotFound(id.to_string()))?;
        if task
            .worktrees
            .iter()
            .any(|row| row.project == project_id && row.branch == branch)
        {
            return Err(GiftError::Other(format!(
                "任务 {id} 已关联 {project_id} / {branch}"
            )));
        }
        let project = self.project(project_id)?;
        let found = self
            .worktree_topology(&project)?
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(branch) && row.managed && !row.primary)
            .ok_or_else(|| {
                GiftError::WorktreeNotFound(project_id.to_string(), branch.to_string())
            })?;
        if !found.managed {
            return Err(GiftError::WorktreeNotManaged(found.path));
        }
        manifest
            .tasks
            .get_mut(id)
            .expect("任务存在")
            .worktrees
            .push(TaskWorktree {
                project: project_id.to_string(),
                branch: branch.to_string(),
            });
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.task(id)
    }

    pub fn archive_task(&mut self, id: &str, archived: bool) -> GiftResult<TaskSummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let task = manifest
            .tasks
            .get_mut(id)
            .ok_or_else(|| GiftError::TaskNotFound(id.to_string()))?;
        task.archived = archived;
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.task(id)
    }

    pub fn remove_task(&mut self, id: &str) -> GiftResult<()> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        if manifest.tasks.remove(id).is_none() {
            return Err(GiftError::TaskNotFound(id.to_string()));
        }
        manifest.save(&self.manifest_path())?;
        Ok(())
    }

    /// 为一个或多个项目创建 Gitflow 分支和工作树，并登记为同一个任务。
    /// 任一项目失败时回滚本次创建的工作树和本地分支，不删除已有数据。
    pub fn create_task(
        &mut self,
        id: &str,
        description: Option<String>,
        projects: Vec<String>,
        kind: FlowKind,
    ) -> GiftResult<TaskSummary> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        self.plan_task_in(&manifest, id, &projects, kind)?;
        let mut created = Vec::new();
        for project in &projects {
            match self.flow_add(project, kind, id) {
                Ok(result) => created.push(result),
                Err(error) => {
                    let rollback = self.rollback_created_flows(&created);
                    return Err(combine_task_error(error, rollback));
                }
            }
        }
        let worktrees = created
            .iter()
            .map(|result| TaskWorktree {
                project: result.project.clone(),
                branch: result.branch.clone(),
            })
            .collect();
        manifest.tasks.insert(
            id.to_string(),
            TaskEntry {
                description: normalize_description(description),
                worktrees,
                archived: false,
            },
        );
        if let Err(error) = manifest.save(&self.manifest_path()) {
            let rollback = self.rollback_created_flows(&created);
            return Err(combine_task_error(error, rollback));
        }
        drop(_lock);
        self.task(id)
    }

    pub fn task_status(&self, id: Option<&str>) -> GiftResult<Vec<TaskStatus>> {
        let tasks = match id {
            Some(id) => vec![self.task(id)?],
            None => self.tasks()?,
        };
        Ok(tasks
            .into_iter()
            .map(|task| self.status_for_task(task))
            .collect())
    }

    /// 识别当前目录属于哪个项目、工作树和任务；目录可位于工作树内部。
    pub fn locate(&self, path: &Path) -> GiftResult<Option<CurrentLocation>> {
        let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let manifest = self.reload_manifest()?;
        let mut best: Option<(usize, CurrentLocation)> = None;
        for (id, entry) in &manifest.projects {
            let project = project_from_entry(&self.root, id, entry)?;
            let Ok(rows) = self.worktree_topology(&project) else {
                continue;
            };
            for row in rows {
                if !is_within(&row.path, &path) {
                    continue;
                }
                let depth = row.path.components().count();
                if best
                    .as_ref()
                    .is_some_and(|(best_depth, _)| *best_depth >= depth)
                {
                    continue;
                }
                let task = if row.primary {
                    None
                } else {
                    row.branch.as_ref().and_then(|branch| {
                        manifest.tasks.iter().find_map(|(task_id, task)| {
                            task.worktrees
                                .iter()
                                .any(|relation| {
                                    relation.project == *id && relation.branch == *branch
                                })
                                .then(|| task_id.clone())
                        })
                    })
                };
                let groups = manifest
                    .groups
                    .iter()
                    .filter(|(_, group)| group.projects.iter().any(|project| project == id))
                    .map(|(group_id, _)| group_id.clone())
                    .collect();
                let location = CurrentLocation {
                    project: id.clone(),
                    path: row.path.clone(),
                    branch: row.branch.clone(),
                    primary: row.primary,
                    managed: row.managed,
                    task,
                    groups,
                };
                best = Some((depth, location));
            }
        }
        Ok(best.map(|(_, location)| location))
    }

    /// 返回工作区清单和当前目录上下文，供人和自动化调用方使用。
    pub fn context(&self, cwd: &Path) -> GiftResult<WorkspaceContext> {
        let manifest = self.reload_manifest()?;
        let projects = manifest
            .projects
            .iter()
            .map(|(id, entry)| project_from_entry(&self.root, id, entry).map(|p| p.summary()))
            .collect::<GiftResult<Vec<_>>>()?;
        let groups = manifest
            .groups
            .into_iter()
            .map(|(id, entry)| group_summary(id, &entry))
            .collect();
        let tasks = manifest
            .tasks
            .into_iter()
            .map(|(id, entry)| task_summary(id, &entry))
            .collect();
        Ok(WorkspaceContext {
            root: self.root.clone(),
            current: self.locate(cwd)?,
            projects,
            groups,
            tasks,
        })
    }

    /// 返回任务中某个项目的工作树路径；未指定项目时必须只有一个关联。
    pub fn task_worktree_path(&self, task_id: &str, project: Option<&str>) -> GiftResult<PathBuf> {
        let task = self.task(task_id)?;
        let relation = match project {
            Some(project) => task
                .worktrees
                .iter()
                .find(|row| row.project == project)
                .ok_or_else(|| {
                    GiftError::WorktreeNotFound(project.to_string(), task_id.to_string())
                })?,
            None => {
                if task.worktrees.len() != 1 {
                    let projects = task
                        .worktrees
                        .iter()
                        .map(|row| row.project.as_str())
                        .collect::<Vec<_>>()
                        .join("、");
                    return Err(GiftError::Other(format!(
                        "任务 {task_id} 关联了多个项目（{projects}）；请指定项目，例如 `gift jump {task_id} <项目>`"
                    )));
                }
                &task.worktrees[0]
            }
        };
        let project = self.project(&relation.project)?;
        let row = self
            .worktree_topology(&project)?
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(relation.branch.as_str()) && !row.primary)
            .ok_or_else(|| {
                GiftError::WorktreeNotFound(relation.project.clone(), relation.branch.clone())
            })?;
        if !row.path.exists() {
            return Err(GiftError::WorktreeNotFound(
                relation.project.clone(),
                relation.branch.clone(),
            ));
        }
        Ok(row.path)
    }

    /// 检查任务是否具备收尾条件：工作树存在、受管理、干净且无进行中的 Git 操作。
    pub fn task_check(&self, id: &str) -> GiftResult<TaskCheck> {
        let task = self.task(id)?;
        let mut rows = Vec::new();
        let mut warnings = Vec::new();
        for relation in &task.worktrees {
            let mut row = TaskCheckWorktree {
                project: relation.project.clone(),
                branch: relation.branch.clone(),
                path: None,
                exists: false,
                managed: false,
                dirty: None,
                conflicted: 0,
                operation_in_progress: false,
                upstream: None,
                ahead: None,
                behind: None,
                error: None,
            };
            let topology = self
                .project(&relation.project)
                .and_then(|p| self.worktree_topology(&p));
            match topology {
                Ok(worktrees) => match worktrees.into_iter().find(|candidate| {
                    candidate.branch.as_deref() == Some(relation.branch.as_str())
                        && !candidate.primary
                }) {
                    Some(mut found) => {
                        Self::enrich_worktree(&mut found);
                        if let Some(error) = found.status_error {
                            warnings.push(format!(
                                "{} / {} 状态读取失败：{error}",
                                relation.project, relation.branch
                            ));
                            row.error = Some(error);
                        }
                        row.path = Some(found.path.clone());
                        row.exists = found.path.exists();
                        row.managed = found.managed;
                        row.dirty = found.dirty;
                        row.conflicted = found
                            .changes
                            .as_ref()
                            .map(|changes| changes.conflicted)
                            .unwrap_or(0);
                        row.operation_in_progress = found.operation_in_progress;
                        row.upstream = found.upstream.clone();
                        row.ahead = found.ahead;
                        row.behind = found.behind;
                        if !row.exists {
                            warnings.push(format!(
                                "{} / {} 的工作树不存在",
                                relation.project, relation.branch
                            ));
                        } else if !row.managed {
                            warnings.push(format!(
                                "{} / {} 的工作树不在工具管理范围内",
                                relation.project, relation.branch
                            ));
                        }
                        if row.dirty == Some(true) {
                            warnings.push(format!(
                                "{} / {} 有未提交改动",
                                relation.project, relation.branch
                            ));
                        }
                        if row.conflicted > 0 {
                            warnings.push(format!(
                                "{} / {} 有 {} 个冲突文件",
                                relation.project, relation.branch, row.conflicted
                            ));
                        }
                        if row.operation_in_progress {
                            warnings.push(format!(
                                "{} / {} 有进行中的 Git 操作",
                                relation.project, relation.branch
                            ));
                        }
                    }
                    None => {
                        row.error = Some("未找到对应工作树".to_string());
                        warnings.push(format!(
                            "{} / {} 的工作树不存在",
                            relation.project, relation.branch
                        ));
                    }
                },
                Err(error) => {
                    row.error = Some(error.to_string());
                    warnings.push(format!(
                        "{} / {} 状态读取失败：{error}",
                        relation.project, relation.branch
                    ));
                }
            }
            rows.push(row);
        }
        Ok(TaskCheck {
            task,
            ok: warnings.is_empty(),
            worktrees: rows,
            warnings,
        })
    }

    fn status_for_task(&self, task: TaskSummary) -> TaskStatus {
        let mut rows = Vec::new();
        let mut warnings = Vec::new();
        for relation in &task.worktrees {
            let mut status = TaskWorktreeStatus {
                project: relation.project.clone(),
                branch: relation.branch.clone(),
                path: None,
                exists: false,
                managed: false,
                dirty: None,
                operation_in_progress: false,
                error: None,
            };
            match self.list_worktrees(&relation.project) {
                Ok(worktrees) => match worktrees.into_iter().find(|row| {
                    row.branch.as_deref() == Some(relation.branch.as_str()) && !row.primary
                }) {
                    Some(row) => {
                        status.path = Some(row.path.clone());
                        status.exists = row.path.exists();
                        status.managed = row.managed;
                        status.dirty = row.dirty;
                        status.operation_in_progress = row.operation_in_progress;
                        if !status.exists {
                            warnings.push(format!(
                                "{} / {} 的工作树不存在",
                                relation.project, relation.branch
                            ));
                        } else if !status.managed {
                            warnings.push(format!(
                                "{} / {} 的工作树不在工具管理范围内",
                                relation.project, relation.branch
                            ));
                        }
                        if status.operation_in_progress {
                            warnings.push(format!(
                                "{} / {} 有进行中的 Git 操作",
                                relation.project, relation.branch
                            ));
                        }
                    }
                    None => {
                        status.error = Some("未找到对应工作树".to_string());
                        warnings.push(format!(
                            "{} / {} 的工作树不存在",
                            relation.project, relation.branch
                        ));
                    }
                },
                Err(error) => {
                    status.error = Some(error.to_string());
                    warnings.push(format!(
                        "{} / {} 状态读取失败：{error}",
                        relation.project, relation.branch
                    ));
                }
            }
            rows.push(status);
        }
        TaskStatus {
            task,
            worktrees: rows,
            warnings,
        }
    }

    fn rollback_created_flows(&self, created: &[FlowResult]) -> Vec<String> {
        let mut errors = Vec::new();
        for result in created.iter().rev() {
            match self.worktree_remove(&result.project, &result.branch, false) {
                Ok(_) => {
                    let project = match self.project(&result.project) {
                        Ok(project) => project,
                        Err(error) => {
                            errors.push(format!(
                                "删除回滚分支 {} / {} 前读取项目失败：{error}",
                                result.project, result.branch
                            ));
                            continue;
                        }
                    };
                    if let Err(error) =
                        git::run_ok(&project.path, &["branch", "-D", &result.branch])
                    {
                        errors.push(format!(
                            "删除回滚分支 {} / {} 失败：{error}",
                            result.project, result.branch
                        ));
                    }
                }
                Err(error) => errors.push(format!(
                    "移除回滚工作树 {} / {} 失败：{error}",
                    result.project, result.branch
                )),
            }
        }
        errors
    }

    fn ensure_project_outside_directories(
        &self,
        manifest: &Manifest,
        repo_root: &Path,
    ) -> GiftResult<()> {
        for (id, entry) in &manifest.directories {
            let directory = directory_from_entry(&self.root, id, entry)?;
            if paths_overlap(&directory.path, repo_root) {
                return Err(GiftError::ProjectOverlapsDirectory(
                    repo_root.to_path_buf(),
                    id.clone(),
                ));
            }
        }
        Ok(())
    }

    fn ensure_directory_location(&self, manifest: &Manifest, path: &Path) -> GiftResult<()> {
        if path == self.root {
            return Err(GiftError::DirectoryNotAllowed(
                path.to_path_buf(),
                "不能是控制目录本身".into(),
            ));
        }
        if !path.starts_with(&self.root) {
            return Err(GiftError::DirectoryNotAllowed(
                path.to_path_buf(),
                "必须位于控制目录内".into(),
            ));
        }
        for reserved in [STATE_DIR, PROJECTS_DIR, WORKTREES_DIR] {
            let reserved_path = self.root.join(reserved);
            if path.starts_with(&reserved_path) {
                return Err(GiftError::DirectoryNotAllowed(
                    path.to_path_buf(),
                    format!("不能位于 gift 保留目录 {reserved}/ 内"),
                ));
            }
        }
        for (id, entry) in &manifest.projects {
            let project = project_from_entry(&self.root, id, entry)?;
            if paths_overlap(path, &project.path) {
                return Err(GiftError::DirectoryNotAllowed(
                    path.to_path_buf(),
                    format!("与项目 {id} 重叠"),
                ));
            }
            if paths_overlap(path, &project.worktree_root) {
                return Err(GiftError::DirectoryNotAllowed(
                    path.to_path_buf(),
                    format!("与项目 {id} 的工作树根重叠"),
                ));
            }
            if let Ok(rows) = self.worktree_topology(&project) {
                for row in rows {
                    if paths_overlap(path, &row.path) {
                        return Err(GiftError::DirectoryNotAllowed(
                            path.to_path_buf(),
                            format!("与项目 {id} 的工作树 {} 重叠", row.path.display()),
                        ));
                    }
                }
            }
        }
        Ok(())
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
        self.ensure_project_outside_directories(&manifest, &info.root)?;
        let id = match options.name {
            Some(name) => validate_project_id(&name)?,
            None => default_project_id(&info.root),
        };
        ensure_unique(&manifest, &id)?;
        let (workflow, develop_branch) =
            normalize_workflow(options.workflow, options.develop_branch.as_deref())?;
        let (feature_prefix, release_prefix, hotfix_prefix) = normalize_prefixes(
            &info.root,
            options.feature_prefix.as_deref(),
            options.release_prefix.as_deref(),
            options.hotfix_prefix.as_deref(),
        )?;
        if let Some(develop) = &develop_branch {
            repo::validate_branch(&info.root, develop)?;
            ensure_develop_branch(
                &info.root,
                info.remote.as_deref(),
                &info.default_branch,
                develop,
                &id,
            )?;
        }
        let entry = ProjectEntry {
            path: stored_path(&self.root, &info.root),
            ownership: Ownership::Adopted,
            remote: info.remote,
            default_branch: info.default_branch,
            worktree_root: Some(default_worktree_root(&id)),
            workflow: workflow_entry(workflow),
            develop_branch,
            feature_prefix,
            release_prefix,
            hotfix_prefix,
        };
        manifest.projects.insert(id.clone(), entry);
        manifest.save(&self.manifest_path())?;
        let project = self.project(&id);
        drop(_lock);
        project
    }

    /// 把远端或本地 URL clone 到控制目录的 `projects/<id>`；不递归初始化子模块。
    ///
    /// 先 clone 到控制目录内的临时目录，校验成功后再原子移动到最终路径。
    /// 这样失败不会留下半成品，也不会误删调用前已经存在的目标目录。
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

        let temp = tempfile::Builder::new()
            .prefix(&format!(".{id}-clone-"))
            .tempdir_in(&projects_dir)
            .map_err(|e| GiftError::io(&projects_dir, e))?;
        let clone_path = temp.path().join("repo");
        let clone_path_text = clone_path.to_str().ok_or_else(|| {
            GiftError::Other(format!("克隆临时路径不是 UTF-8：{}", clone_path.display()))
        })?;
        let output = git::run(&self.root, &["clone", "--", url, clone_path_text])?;
        if !output.status.success() {
            let redacted = redact_url(url);
            let stderr = String::from_utf8_lossy(&output.stderr)
                .trim()
                .to_string()
                .replace(url, &redacted);
            return Err(GiftError::Git {
                command: format!("git clone -- {redacted} {}", clone_path.display()),
                stderr: if stderr.is_empty() {
                    format!("退出码 {}", output.status)
                } else {
                    stderr
                },
            });
        }
        let info = repo::inspect(
            &clone_path,
            options.remote.as_deref(),
            options.default_branch.as_deref(),
        )?;
        let (workflow, develop_branch) =
            normalize_workflow(options.workflow, options.develop_branch.as_deref())?;
        let (feature_prefix, release_prefix, hotfix_prefix) = normalize_prefixes(
            &clone_path,
            options.feature_prefix.as_deref(),
            options.release_prefix.as_deref(),
            options.hotfix_prefix.as_deref(),
        )?;
        if let Some(develop) = &develop_branch {
            repo::validate_branch(&clone_path, develop)?;
            ensure_develop_branch(
                &clone_path,
                info.remote.as_deref(),
                &info.default_branch,
                develop,
                &id,
            )?;
        }
        if destination.exists() {
            return Err(GiftError::DestinationExists(destination));
        }
        fs::rename(&clone_path, &destination).map_err(|e| GiftError::io(&destination, e))?;

        let entry = ProjectEntry {
            path: PathBuf::from(PROJECTS_DIR).join(&id),
            ownership: Ownership::Managed,
            remote: info.remote,
            default_branch: info.default_branch,
            worktree_root: Some(default_worktree_root(&id)),
            workflow: workflow_entry(workflow),
            develop_branch,
            feature_prefix,
            release_prefix,
            hotfix_prefix,
        };
        manifest.projects.insert(id.clone(), entry);
        if let Err(error) = manifest.save(&self.manifest_path()) {
            return Err(match fs::remove_dir_all(&destination) {
                Ok(()) => error,
                Err(rollback_error) => GiftError::Other(format!(
                    "克隆成功但写入清单失败：{error}；清理 {} 也失败：{rollback_error}",
                    destination.display()
                )),
            });
        }
        let project = self.project(&id);
        drop(_lock);
        project
    }

    /// 设置项目工作流；启用 Gitflow 时缺少 develop 会自动从生产分支或远端创建。
    pub fn set_project_workflow(
        &mut self,
        id: &str,
        workflow: Workflow,
        develop_branch: Option<&str>,
    ) -> GiftResult<Project> {
        self.set_project_workflow_with_prefixes(id, workflow, develop_branch, None, None, None)
    }

    /// 设置工作流和 Gitflow 分支前缀；前缀省略时保留项目原值。
    pub fn set_project_workflow_with_prefixes(
        &mut self,
        id: &str,
        workflow: Workflow,
        develop_branch: Option<&str>,
        feature_prefix: Option<&str>,
        release_prefix: Option<&str>,
        hotfix_prefix: Option<&str>,
    ) -> GiftResult<Project> {
        let _lock = self.lock_root()?;
        let mut manifest = self.reload_manifest()?;
        let entry = manifest
            .projects
            .get(id)
            .cloned()
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        let project = project_from_entry(&self.root, id, &entry)?;
        let requested_develop = if workflow == Workflow::Gitflow {
            develop_branch.or(entry.develop_branch.as_deref())
        } else {
            None
        };
        let (workflow, develop_branch) = normalize_workflow(Some(workflow), requested_develop)?;
        let feature_prefix = normalize_prefix(
            &project.path,
            feature_prefix.or(entry.feature_prefix.as_deref()),
        )?;
        let release_prefix = normalize_prefix(
            &project.path,
            release_prefix.or(entry.release_prefix.as_deref()),
        )?;
        let hotfix_prefix = normalize_prefix(
            &project.path,
            hotfix_prefix.or(entry.hotfix_prefix.as_deref()),
        )?;
        if let Some(develop) = &develop_branch {
            repo::validate_branch(&project.path, develop)?;
            ensure_develop_branch(
                &project.path,
                project.remote.as_deref(),
                &project.default_branch,
                develop,
                id,
            )?;
        }
        let entry = manifest
            .projects
            .get_mut(id)
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        entry.workflow = workflow_entry(workflow);
        entry.develop_branch = develop_branch;
        entry.feature_prefix = feature_prefix;
        entry.release_prefix = release_prefix;
        entry.hotfix_prefix = hotfix_prefix;
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        self.project(id)
    }

    /// 按 Gitflow 规则创建 feature/release/hotfix 分支及其工作树。
    ///
    /// feature、release 从 develop 开始，hotfix 从生产分支（default_branch）开始；
    /// 这里只创建分支和工作树，不合并、不 tag、不删除分支。
    pub fn flow_add(&self, id: &str, kind: FlowKind, name: &str) -> GiftResult<FlowResult> {
        let project = self.project(id)?;
        if project.workflow != Workflow::Gitflow {
            return Err(GiftError::WorkflowNotGitflow(id.to_string()));
        }
        let develop = project
            .develop_branch
            .clone()
            .unwrap_or_else(|| "develop".to_string());
        ensure_develop_branch(
            &project.path,
            project.remote.as_deref(),
            &project.default_branch,
            &develop,
            id,
        )?;
        let base = match kind {
            FlowKind::Feature | FlowKind::Release => develop,
            FlowKind::Hotfix => project.default_branch.clone(),
        };
        if !branch_exists(&project.path, project.remote.as_deref(), &base)? {
            return Err(GiftError::GitflowBranchMissing {
                project: id.to_string(),
                branch: base,
            });
        }
        let prefix = flow_prefix(&project, kind);
        let branch = flow_branch_name(&project.path, &prefix, name)?;
        let worktree = self.worktree_add(
            id,
            &branch,
            &WorktreeAddOptions {
                new_branch: true,
                from: Some(base.clone()),
            },
        )?;
        Ok(FlowResult {
            project: id.to_string(),
            kind,
            branch,
            base,
            worktree,
        })
    }

    /// 只读检查 Gitflow 配置和仓库中可能作为集成分支的现有分支。
    pub fn flow_inspect(&self, id: &str) -> GiftResult<FlowDiagnosis> {
        let project = self.project(id)?;
        let integration = project
            .develop_branch
            .clone()
            .unwrap_or_else(|| "develop".to_string());
        let integration_commit = local_commit(&project.path, &integration)?;
        let production_commit = local_commit(&project.path, &project.default_branch)?;
        let mut candidates = Vec::new();
        let mut warnings = Vec::new();
        if project.workflow != Workflow::Gitflow {
            warnings.push("项目未启用 Gitflow；feature/release 不会从集成分支开始".to_string());
        }
        if integration_commit.is_none() {
            warnings.push(format!(
                "集成分支 {integration} 不存在；feature/release 无法创建，先运行 gift project workflow"
            ));
        }
        if production_commit.is_none() {
            warnings.push(format!(
                "生产分支 {} 不存在；hotfix 无法创建",
                project.default_branch
            ));
        }
        for name in ["dev", "develop", "development"] {
            if name == integration {
                continue;
            }
            let local = repo::local_branch_exists(&project.path, name)?;
            let remote =
                repo::remote_branch_exists(&project.path, project.remote.as_deref(), name)?;
            if !local && !remote {
                continue;
            }
            let (ahead_of_integration, behind_integration) =
                if local && integration_commit.is_some() {
                    let range = format!("{name}...{integration}");
                    let output = git::text(
                        &project.path,
                        &["rev-list", "--left-right", "--count", &range],
                    )?;
                    let mut counts = output
                        .split_whitespace()
                        .map(|value| value.parse::<usize>().unwrap_or(0));
                    (counts.next(), counts.next())
                } else {
                    (None, None)
                };
            if ahead_of_integration.is_some_and(|ahead| ahead > 0) {
                warnings.push(format!(
                    "候选集成分支 {name} 比配置的 {integration} 领先 {} 个提交；请确认 feature/release 起点，必要时设置 develop_branch = \"{name}\"",
                    ahead_of_integration.unwrap_or(0)
                ));
            }
            candidates.push(BranchCandidate {
                name: name.to_string(),
                local,
                remote,
                ahead_of_integration,
                behind_integration,
            });
        }
        Ok(FlowDiagnosis {
            project: id.to_string(),
            workflow: project.workflow,
            production_branch: project.default_branch.clone(),
            integration_branch: integration,
            integration_exists: integration_commit.is_some(),
            production_commit,
            integration_commit,
            candidates,
            warnings,
        })
    }

    /// 只移除登记；不删除仓库、不删除分支，也不自动清理工作树。
    pub fn remove_project(&mut self, id: &str) -> GiftResult<()> {
        self.remove_project_force(id, false)
    }

    /// 移除登记；`force` 时即使仓库不可读或仍有工作树也继续，不删除任何数据。
    pub fn remove_project_force(&mut self, id: &str, force: bool) -> GiftResult<()> {
        let _lock = self.lock_root()?;
        let _project_lock = self.lock_project(id)?;
        let mut manifest = self.reload_manifest()?;
        let entry = manifest
            .projects
            .get(id)
            .cloned()
            .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
        let project = project_from_entry(&self.root, id, &entry)?;
        let references = project_references(&manifest, id);
        if !references.is_empty() {
            return Err(GiftError::ProjectReferenced {
                project: id.to_string(),
                references: references.join("、"),
            });
        }
        let managed = match self.worktree_topology(&project) {
            Ok(rows) => rows
                .into_iter()
                .filter(|row| row.managed)
                .map(|row| row.path.display().to_string())
                .collect::<Vec<_>>(),
            Err(_error) if force => Vec::new(),
            Err(error) => {
                return Err(GiftError::Other(format!(
                    "项目 {id} 的仓库不可读：{error}；用 `gift project remove {id} --force` 仅移除登记"
                )));
            }
        };
        if !managed.is_empty() && !force {
            return Err(GiftError::ProjectHasWorktrees(
                id.to_string(),
                managed.join("、"),
            ));
        }
        manifest.projects.remove(id);
        manifest.save(&self.manifest_path())?;
        drop(_lock);
        Ok(())
    }

    /// 把已登记项目的仓库移动到 `projects/<id>`，并改为 managed。
    ///
    /// 链接工作树会一并移动到项目的 `worktree_root`，并用 `git worktree repair`
    /// 修复主仓库移动后的双向 Git 元数据。迁移前拒绝：子模块检出、链接检出本身、
    /// 锁定或 prunable 的工作树、进行中的操作、脏工作树（除非 `--force`）。
    /// 目标已存在、仓库在自身子目录、跨文件系统时不移动。任何一步失败都会尝试回滚。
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
                    worktree_moves: Vec::new(),
                });
            }
            let entry = manifest
                .projects
                .get_mut(id)
                .ok_or_else(|| GiftError::ProjectNotFound(id.to_string()))?;
            entry.path = PathBuf::from(PROJECTS_DIR).join(id);
            entry.ownership = Ownership::Managed;
            manifest.save(&self.manifest_path())?;
            return Ok(MigrateResult {
                id: id.to_string(),
                source,
                destination,
                dry_run: false,
                moved: false,
                ownership_before,
                warnings,
                worktree_moves: Vec::new(),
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
        ensure_primary_checkout(&source)?;
        if operation_state(&source).is_some() {
            return Err(GiftError::WorktreeOperationInProgress(source));
        }
        let worktrees = self.worktree_topology(&project)?;
        let mut moves = plan_worktree_moves(&project, &worktrees, force)?;
        let bare = git::text(&source, &["rev-parse", "--is-bare-repository"])? == "true";
        if !bare && !force && worktree_status(&source)?.dirty {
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
                worktree_moves: moves,
            });
        }

        let projects_dir = self.root.join(PROJECTS_DIR);
        fs::create_dir_all(&projects_dir).map_err(|e| GiftError::io(&projects_dir, e))?;
        for row in &moves {
            if path_eq(&row.source, &row.destination) {
                continue;
            }
            if let Some(parent) = row.destination.parent() {
                fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
            }
        }

        for index in 0..moves.len() {
            if path_eq(&moves[index].source, &moves[index].destination) {
                continue;
            }
            if let Err(error) =
                move_worktree(&source, &moves[index].source, &moves[index].destination)
            {
                let rollback = rollback_migration(&source, &destination, &mut moves, false);
                return Err(merge_rollback(error, rollback));
            }
            moves[index].moved = true;
        }

        if let Err(error) = fs::rename(&source, &destination) {
            let mapped = if error.kind() == std::io::ErrorKind::CrossesDevices {
                GiftError::Other(format!(
                    "跨文件系统迁移不受支持：{} -> {}；请改用 `gift project clone` 重新导入",
                    source.display(),
                    destination.display()
                ))
            } else {
                GiftError::io(&source, error)
            };
            let rollback = rollback_migration(&source, &destination, &mut moves, false);
            return Err(merge_rollback(mapped, rollback));
        }

        let validation = (|| -> GiftResult<()> {
            let check = git::run_readonly(&destination, &["rev-parse", "--git-dir"]);
            if !matches!(check, Ok(ref output) if output.status.success()) {
                return Err(GiftError::Other(format!(
                    "迁移后无法在 {} 读取 Git 元数据",
                    destination.display()
                )));
            }
            git::run_ok(&destination, &["worktree", "repair"])?;
            for row in &moves {
                repair_submodule_metadata(&row.destination, &source, &destination)?;
            }
            for row in &moves {
                let check = git::run_readonly(&row.destination, &["rev-parse", "--git-dir"]);
                if !matches!(check, Ok(ref output) if output.status.success()) {
                    return Err(GiftError::Other(format!(
                        "迁移后无法读取工作树 {} 的 Git 元数据",
                        row.destination.display()
                    )));
                }
                if row.destination.join(".gitmodules").is_file() {
                    git::run_ok_readonly(
                        &row.destination,
                        &["submodule", "status", "--recursive"],
                    )?;
                }
            }
            Ok(())
        })();
        if let Err(error) = validation {
            let rollback = rollback_migration(&source, &destination, &mut moves, true);
            return Err(merge_rollback(error, rollback));
        }

        let Some(entry) = manifest.projects.get_mut(id) else {
            let error = GiftError::ProjectNotFound(id.to_string());
            let rollback = rollback_migration(&source, &destination, &mut moves, true);
            return Err(merge_rollback(error, rollback));
        };
        entry.path = PathBuf::from(PROJECTS_DIR).join(id);
        entry.ownership = Ownership::Managed;
        if let Err(error) = manifest.save(&self.manifest_path()) {
            let rollback = rollback_migration(&source, &destination, &mut moves, true);
            return Err(merge_rollback(error, rollback));
        }
        Ok(MigrateResult {
            id: id.to_string(),
            source,
            destination,
            dry_run: false,
            moved: true,
            ownership_before,
            warnings,
            worktree_moves: moves,
        })
    }

    pub fn project_status(&self, id: Option<&str>) -> GiftResult<Vec<ProjectStatus>> {
        let mut rows = self.project_topology(id)?;
        Self::probe_worktrees(rows.iter_mut().flat_map(|s| &mut s.worktrees));
        Ok(rows)
    }

    /// 仅供目录导航，dirty 等状态字段未探测。
    pub fn project_topology(&self, id: Option<&str>) -> GiftResult<Vec<ProjectStatus>> {
        let projects = match id {
            Some(id) => vec![self.project(id)?],
            None => self.projects()?,
        };
        Ok(parallel_map(&projects, |project| {
            let summary = project.summary();
            match self.worktree_topology(project) {
                Ok(worktrees) => ProjectStatus {
                    project: summary,
                    worktrees,
                    error: None,
                },
                Err(error) => ProjectStatus {
                    project: summary,
                    worktrees: Vec::new(),
                    error: Some(error.to_string()),
                },
            }
        }))
    }

    /// 只读诊断：检查控制目录、清单、项目仓库、工作树和锁文件。
    pub fn doctor(&self) -> DoctorReport {
        let mut checks = Vec::new();
        let git_version = git::text(&self.root, &["--version"]).ok();
        checks.push(DoctorCheck {
            name: "Git".into(),
            status: if git_version.is_some() {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Error
            },
            message: git_version
                .clone()
                .unwrap_or_else(|| "无法执行 git --version".into()),
        });
        let (manifest, manifest_error) = match self.reload_manifest() {
            Ok(manifest) => (manifest, None),
            Err(error) => (Manifest::default(), Some(error.to_string())),
        };
        checks.push(DoctorCheck {
            name: "清单".into(),
            status: if manifest_error.is_none() {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Error
            },
            message: match &manifest_error {
                Some(error) => {
                    format!("无法读取 {}：{error}", self.manifest_path().display())
                }
                None => format!(
                    "{}；{} 个已登记项目",
                    self.manifest_path().display(),
                    manifest.projects.len()
                ),
            },
        });
        let required_dirs = [
            STATE_DIR,
            ".gift/logs",
            ".gift/locks",
            PROJECTS_DIR,
            WORKTREES_DIR,
        ];
        let missing: Vec<&str> = required_dirs
            .iter()
            .filter(|name| !self.root.join(name).is_dir())
            .copied()
            .collect();
        checks.push(DoctorCheck {
            name: "控制目录".into(),
            status: if missing.is_empty() {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Warning
            },
            message: if missing.is_empty() {
                format!("{} 结构完整", self.root.display())
            } else {
                format!("缺少目录：{}", missing.join("、"))
            },
        });

        for (id, entry) in &manifest.projects {
            let project = match project_from_entry(&self.root, id, entry) {
                Ok(project) => project,
                Err(error) => {
                    checks.push(DoctorCheck {
                        name: format!("项目 {id}"),
                        status: DoctorStatus::Error,
                        message: format!("清单条目无法解析：{error}"),
                    });
                    continue;
                }
            };
            let repo_ok = git::run_readonly(&project.path, &["rev-parse", "--git-dir"])
                .map(|output| output.status.success())
                .unwrap_or(false);
            if !repo_ok {
                checks.push(DoctorCheck {
                    name: format!("项目 {id}"),
                    status: DoctorStatus::Error,
                    message: format!("仓库不可读：{}", project.path.display()),
                });
                continue;
            }
            match self.worktrees_for(&project) {
                Ok(rows) => {
                    let managed = rows.iter().filter(|row| row.managed).count();
                    let dirty = rows.iter().filter(|row| row.dirty == Some(true)).count();
                    let operations = rows.iter().filter(|row| row.operation_in_progress).count();
                    let prunable = rows.iter().filter(|row| row.prunable).count();
                    let status_errors =
                        rows.iter().filter(|row| row.status_error.is_some()).count();
                    let status = if dirty + operations + prunable + status_errors == 0 {
                        DoctorStatus::Ok
                    } else {
                        DoctorStatus::Warning
                    };
                    checks.push(DoctorCheck {
                        name: format!("项目 {id}"),
                        status,
                        message: format!(
                            "{}；{managed} 个工具管理工作树，{dirty} 个有改动，{operations} 个进行中操作，{prunable} 个 prunable，{status_errors} 个状态读取失败",
                            project.path.display()
                        ),
                    });
                }
                Err(error) => checks.push(DoctorCheck {
                    name: format!("项目 {id}"),
                    status: DoctorStatus::Error,
                    message: format!("无法读取工作树：{error}"),
                }),
            }
        }

        for (id, entry) in &manifest.directories {
            match directory_from_entry(&self.root, id, entry) {
                Ok(directory) if directory.path.is_dir() => checks.push(DoctorCheck {
                    name: format!("用户目录 {id}"),
                    status: DoctorStatus::Ok,
                    message: format!("{}（仅登记，gift 不修改内容）", directory.path.display()),
                }),
                Ok(directory) => checks.push(DoctorCheck {
                    name: format!("用户目录 {id}"),
                    status: DoctorStatus::Warning,
                    message: format!(
                        "目录不存在或不是目录：{}；gift 不会自动创建或删除",
                        directory.path.display()
                    ),
                }),
                Err(error) => checks.push(DoctorCheck {
                    name: format!("用户目录 {id}"),
                    status: DoctorStatus::Error,
                    message: format!("清单条目无法解析：{error}"),
                }),
            }
        }

        let locks_dir = self.root.join(STATE_DIR).join(LOCKS_DIR);
        let lock_count = fs::read_dir(&locks_dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "lock"))
                    .count()
            })
            .unwrap_or(0);
        checks.push(DoctorCheck {
            name: "锁".into(),
            status: DoctorStatus::Ok,
            message: format!("{lock_count} 个锁文件（文件存在不代表正在占用）"),
        });

        DoctorReport {
            root: self.root.clone(),
            git_version,
            checks,
        }
    }

    pub fn list_worktrees(&self, id: &str) -> GiftResult<Vec<WorktreeInfo>> {
        let project = self.project(id)?;
        self.worktrees_for(&project)
    }

    /// 返回项目内指定分支工作树的路径；只读拓扑，不运行状态探测。
    pub fn worktree_path(&self, id: &str, branch: &str) -> GiftResult<PathBuf> {
        let project = self.project(id)?;
        self.worktree_topology(&project)?
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(branch))
            .map(|row| row.path)
            .ok_or_else(|| GiftError::WorktreeNotFound(id.to_string(), branch.to_string()))
    }

    /// 清理项目里已不存在的工具管理工作树元数据；只处理工具管理范围。
    pub fn prune_worktrees(&self, id: &str, dry_run: bool) -> GiftResult<Vec<String>> {
        let _lock = self.lock_project(id)?;
        let project = self.project(id)?;
        let prunable: Vec<WorktreeInfo> = self
            .worktree_topology(&project)?
            .into_iter()
            .filter(|row| row.prunable)
            .collect();
        if !dry_run && prunable.iter().any(|row| !row.managed) {
            return Err(GiftError::Other(
                "项目里有非工具管理的 prunable 工作树；请用 `git worktree prune` 显式处理"
                    .to_string(),
            ));
        }
        let mut args: Vec<String> = vec![
            "worktree".to_string(),
            "prune".to_string(),
            "--verbose".to_string(),
        ];
        if dry_run {
            args.push("--dry-run".to_string());
        }
        let output = git::run_ok_owned(&project.path, &args)?;
        let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect();
        lines.extend(
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
        Ok(lines)
    }

    fn worktrees_for(&self, project: &Project) -> GiftResult<Vec<WorktreeInfo>> {
        let mut worktrees = self.worktree_topology(project)?;
        Self::probe_worktrees(worktrees.iter_mut());
        Ok(worktrees)
    }

    fn probe_worktrees<'a>(trees: impl Iterator<Item = &'a mut WorktreeInfo>) {
        let targets: Vec<_> = trees.filter(|row| !row.bare && row.path.exists()).collect();
        let results = parallel_map(&targets, |row| {
            (worktree_status(&row.path), operation_state(&row.path))
        });
        for (row, (status, operation)) in targets.into_iter().zip(results) {
            Self::apply_worktree_status(row, status, operation);
        }
    }

    /// 只读取工作树拓扑，不运行 `git status` 或检查操作状态。
    fn worktree_topology(&self, project: &Project) -> GiftResult<Vec<WorktreeInfo>> {
        let raw = git::raw_text(&project.path, &["worktree", "list", "--porcelain", "-z"])?;
        let mut worktrees = parse_worktrees(&raw);
        for row in &mut worktrees {
            row.primary = path_eq(&row.path, &project.path);
            row.managed = !row.primary && !row.bare && is_within(&project.worktree_root, &row.path);
        }
        Ok(worktrees)
    }

    fn enrich_worktree(row: &mut WorktreeInfo) {
        if row.bare || !row.path.exists() {
            return;
        }
        let status = worktree_status(&row.path);
        let operation = operation_state(&row.path);
        Self::apply_worktree_status(row, status, operation);
    }

    fn apply_worktree_status(
        row: &mut WorktreeInfo,
        status: GiftResult<WorktreeStatus>,
        operation: Option<&'static str>,
    ) {
        match status {
            Ok(status) => {
                row.dirty = Some(status.dirty);
                row.upstream = status.upstream;
                row.ahead = status.ahead;
                row.behind = status.behind;
                row.changes = Some(status.changes);
                row.status_error = None;
            }
            Err(error) => {
                row.dirty = None;
                row.status_error = Some(error.to_string());
            }
        }
        row.operation = operation.map(str::to_string);
        row.operation_in_progress = row.operation.is_some();
    }

    /// 为已有分支或显式 `--new` 创建的工作树；默认只创建到项目 worktree_root 下。
    pub fn worktree_add(
        &self,
        id: &str,
        branch: &str,
        options: &WorktreeAddOptions,
    ) -> GiftResult<WorktreeInfo> {
        let _lock = self.lock_project(id)?;
        self.worktree_add_locked(id, branch, options)
    }

    fn checked_destination(&self, project: &Project, branch: &str) -> GiftResult<PathBuf> {
        let worktrees = self.worktree_topology(project)?;
        if let Some(row) = worktrees
            .iter()
            .find(|row| row.branch.as_deref() == Some(branch))
        {
            return Err(GiftError::BranchAlreadyCheckedOut {
                branch: branch.to_string(),
                path: row.path.clone(),
            });
        }
        let destination = project.worktree_root.join(branch);
        if destination
            .try_exists()
            .map_err(|e| GiftError::io(&destination, e))?
            || destination.is_symlink()
        {
            return Err(GiftError::WorktreePathExists(destination));
        }
        if let Some(row) = worktrees
            .iter()
            .filter(|row| !row.primary)
            .find(|row| paths_overlap(&destination, &row.path))
        {
            return Err(GiftError::WorktreePathOverlaps(
                destination,
                row.path.clone(),
            ));
        }
        Ok(destination)
    }

    fn worktree_add_locked(
        &self,
        id: &str,
        branch: &str,
        options: &WorktreeAddOptions,
    ) -> GiftResult<WorktreeInfo> {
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
        if options.from.is_some() && !options.new_branch {
            return Err(GiftError::Other("--from 只能和 --new 一起使用".to_string()));
        }
        let start_ref = if options.new_branch {
            let requested = options.from.as_deref().unwrap_or(&project.default_branch);
            Some(resolve_start_ref(&project, requested)?)
        } else {
            None
        };

        let destination = self.checked_destination(&project, branch)?;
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
            args.push("-b".to_string());
            args.push(branch.to_string());
            args.push(destination_text);
            args.push(start_ref.expect("新建分支时必有起点"));
        } else {
            args.push(destination_text);
            args.push(branch.to_string());
        }
        git::run_ok_owned(&project.path, &args)?;

        let after = self.worktree_topology(&project)?;
        after
            .into_iter()
            .find(|row| path_eq(&row.path, &destination) || row.branch.as_deref() == Some(branch))
            .ok_or_else(|| {
                GiftError::Other(format!("Git 未报告预期的工作树：{}", destination.display()))
            })
            .map(|mut row| {
                Self::enrich_worktree(&mut row);
                row
            })
    }

    /// 幂等确保工作树存在：已有 managed 工作树直接返回，否则创建。
    ///
    /// 分支已存在但尚无工作树时只创建工作树；分支不存在时按 `--from` 或项目默认分支
    /// 新建分支。外部工作树和主检出占用分支时拒绝，不覆盖已有目录。
    pub fn ensure_worktree(
        &self,
        id: &str,
        branch: &str,
        from: Option<&str>,
    ) -> GiftResult<EnsureResult> {
        let _lock = self.lock_project(id)?;
        let project = self.project(id)?;
        repo::validate_branch(&project.path, branch)?;
        let worktrees = self.worktree_topology(&project)?;
        if let Some(mut row) = worktrees
            .iter()
            .find(|row| row.branch.as_deref() == Some(branch))
            .cloned()
        {
            if row.primary {
                return Err(GiftError::BranchAlreadyCheckedOut {
                    branch: branch.to_string(),
                    path: row.path,
                });
            }
            if !row.managed {
                return Err(GiftError::WorktreeNotManaged(row.path));
            }
            Self::enrich_worktree(&mut row);
            return Ok(EnsureResult {
                created: false,
                worktree: row,
            });
        }
        let exists = repo::local_branch_exists(&project.path, branch)?;
        let options = if exists {
            WorktreeAddOptions {
                new_branch: false,
                from: None,
            }
        } else {
            WorktreeAddOptions {
                new_branch: true,
                from: from.map(str::to_string),
            }
        };
        let worktree = self.worktree_add_locked(id, branch, &options)?;
        Ok(EnsureResult {
            created: true,
            worktree,
        })
    }

    /// 把工具管理的工作树移动到与分支名一致的路径。
    ///
    /// 旧版本用 `~` 编码分支里的 `/`；新路径保留目录层级，例如
    /// `feat/login` -> `worktrees/<项目>/feat/login`。只移动工作树，不改主仓库。
    pub fn rehome_worktrees(&self, id: &str, dry_run: bool) -> GiftResult<Vec<WorktreeMove>> {
        let _lock = self.lock_project(id)?;
        let project = self.project(id)?;
        let worktrees = self.worktree_topology(&project)?;
        let mut moves = plan_worktree_rehome(&project, &worktrees)?;
        if dry_run || moves.is_empty() {
            return Ok(moves);
        }
        for row in &moves {
            if let Some(parent) = row.destination.parent() {
                fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
            }
        }
        for index in 0..moves.len() {
            if let Err(error) = move_worktree(
                &project.path,
                &moves[index].source,
                &moves[index].destination,
            ) {
                let rollback_errors = rollback_rehome(&project.path, &mut moves);
                return Err(combine_rehome_error(error, rollback_errors));
            }
            moves[index].moved = true;
        }
        if let Err(error) = validate_rehome(&moves) {
            let rollback_errors = rollback_rehome(&project.path, &mut moves);
            return Err(combine_rehome_error(error, rollback_errors));
        }
        Ok(moves)
    }

    /// 检查工作树是否可删除，但不执行删除；供 `--dry-run` 使用。
    pub fn worktree_remove_check(
        &self,
        id: &str,
        branch: &str,
        force: bool,
    ) -> GiftResult<WorktreeInfo> {
        let _lock = self.lock_project(id)?;
        self.removable_worktree(id, branch, force)
            .map(|(_, target)| target)
    }

    /// 只删除项目 worktree_root 下、干净且不在合并/变基中的工作树；分支保留。
    pub fn worktree_remove(&self, id: &str, branch: &str, force: bool) -> GiftResult<WorktreeInfo> {
        let _lock = self.lock_project(id)?;
        let (project, target) = self.removable_worktree(id, branch, force)?;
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
        Ok(target)
    }

    fn removable_worktree(
        &self,
        id: &str,
        branch: &str,
        force: bool,
    ) -> GiftResult<(Project, WorktreeInfo)> {
        let project = self.project(id)?;
        let mut target = self
            .worktree_topology(&project)?
            .into_iter()
            .find(|row| row.branch.as_deref() == Some(branch))
            .ok_or_else(|| GiftError::WorktreeNotFound(id.to_string(), branch.to_string()))?;
        Self::enrich_worktree(&mut target);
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
        Ok((project, target))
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
    validate_relative(&relative, "worktree_root")?;
    let workflow = entry.workflow.unwrap_or_default();
    let develop_branch = match workflow {
        Workflow::Gitflow => Some(
            entry
                .develop_branch
                .clone()
                .unwrap_or_else(|| "develop".to_string()),
        ),
        Workflow::Trunk => None,
    };
    if let Some(develop) = &develop_branch
        && (develop.is_empty() || develop.starts_with('-'))
    {
        return Err(GiftError::InvalidBranch(develop.clone()));
    }
    Ok(Project {
        id: id.to_string(),
        path,
        ownership: entry.ownership,
        remote: entry.remote.clone(),
        default_branch: entry.default_branch.clone(),
        worktree_root: root.join(relative),
        workflow,
        develop_branch,
        feature_prefix: entry.feature_prefix.clone(),
        release_prefix: entry.release_prefix.clone(),
        hotfix_prefix: entry.hotfix_prefix.clone(),
    })
}

fn directory_from_entry(
    root: &Path,
    id: &str,
    entry: &DirectoryEntry,
) -> GiftResult<DirectorySummary> {
    validate_relative(&entry.path, "目录路径")?;
    let path = root.join(&entry.path);
    Ok(DirectorySummary {
        id: id.to_string(),
        path: path.canonicalize().unwrap_or(path),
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
    let output = git::run_readonly(repo, &["rev-parse", "--show-superproject-working-tree"])?;
    if !output.status.success() {
        return Ok(false);
    }
    Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

/// 迁移的是仓库主检出；如果登记路径本身是 linked worktree，移动它并不能移动
/// 公共 Git 目录，必须从主检出登记整个仓库。
fn ensure_primary_checkout(repo: &Path) -> GiftResult<()> {
    let git_dir = git::text(repo, &["rev-parse", "--absolute-git-dir"])?;
    let common = git::text(repo, &["rev-parse", "--git-common-dir"])?;
    let common = PathBuf::from(common);
    let common = if common.is_absolute() {
        common
    } else {
        repo.join(common)
    };
    if !path_eq(Path::new(&git_dir), &common) {
        return Err(GiftError::CannotMigrateLinkedCheckout(repo.to_path_buf()));
    }
    Ok(())
}

fn plan_worktree_rehome(
    project: &Project,
    worktrees: &[WorktreeInfo],
) -> GiftResult<Vec<WorktreeMove>> {
    let all_paths: Vec<PathBuf> = worktrees.iter().map(|row| row.path.clone()).collect();
    let mut moves: Vec<WorktreeMove> = Vec::new();
    for row in worktrees.iter().filter(|row| row.managed) {
        if row.bare {
            return Err(GiftError::Other(format!(
                "bare 工作树 {} 不能调整路径",
                row.path.display()
            )));
        }
        if row.prunable || !row.path.exists() {
            return Err(GiftError::Other(format!(
                "工作树 {} 的元数据已失效（prunable）；先运行 `git worktree prune` 或 `git worktree repair`",
                row.path.display()
            )));
        }
        if row.locked {
            return Err(GiftError::Other(format!(
                "工作树 {} 已锁定；先运行 `git worktree unlock {}`",
                row.path.display(),
                row.path.display()
            )));
        }
        if operation_state(&row.path).is_some() {
            return Err(GiftError::WorktreeOperationInProgress(row.path.clone()));
        }
        let destination = project.worktree_root.join(worktree_target_name(row));
        if path_eq(&row.path, &destination) {
            continue;
        }
        if destination.exists() {
            return Err(GiftError::WorktreePathExists(destination));
        }
        for other in &all_paths {
            if !path_eq(other, &row.path) && paths_overlap(&destination, other) {
                return Err(GiftError::WorktreePathOverlaps(destination, other.clone()));
            }
        }
        for prior in &moves {
            if paths_overlap(&destination, &prior.destination) {
                return Err(GiftError::WorktreePathOverlaps(
                    destination,
                    prior.destination.clone(),
                ));
            }
        }
        moves.push(WorktreeMove {
            branch: row.branch.clone(),
            source: row.path.clone(),
            destination,
            moved: false,
        });
    }
    moves.sort_by(|left, right| {
        right
            .source
            .components()
            .count()
            .cmp(&left.source.components().count())
    });
    Ok(moves)
}

fn rollback_rehome(repo: &Path, moves: &mut [WorktreeMove]) -> Vec<String> {
    let mut errors = Vec::new();
    for row in moves.iter_mut().rev() {
        if !row.moved {
            continue;
        }
        if let Some(parent) = row.source.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            errors.push(format!(
                "创建工作树父目录 {} 失败：{error}",
                parent.display()
            ));
            continue;
        }
        match move_worktree(repo, &row.destination, &row.source) {
            Ok(()) => row.moved = false,
            Err(error) => errors.push(format!("移回工作树 {} 失败：{error}", row.source.display())),
        }
    }
    errors
}

fn validate_rehome(moves: &[WorktreeMove]) -> GiftResult<()> {
    for row in moves {
        let check = git::run_readonly(&row.destination, &["rev-parse", "--git-dir"]);
        if !matches!(check, Ok(ref output) if output.status.success()) {
            return Err(GiftError::Other(format!(
                "调整后无法读取工作树 {} 的 Git 元数据",
                row.destination.display()
            )));
        }
        if row.destination.join(".gitmodules").is_file() {
            git::run_ok_readonly(&row.destination, &["submodule", "status", "--recursive"])?;
        }
    }
    Ok(())
}

fn combine_rehome_error(error: GiftError, rollback_errors: Vec<String>) -> GiftError {
    if rollback_errors.is_empty() {
        error
    } else {
        GiftError::Other(format!(
            "{error}；回滚工作树时又出错：{}",
            rollback_errors.join("；")
        ))
    }
}

fn plan_worktree_moves(
    project: &Project,
    worktrees: &[WorktreeInfo],
    force: bool,
) -> GiftResult<Vec<WorktreeMove>> {
    let all_paths: Vec<PathBuf> = worktrees.iter().map(|row| row.path.clone()).collect();
    let mut moves: Vec<WorktreeMove> = Vec::new();
    for row in worktrees.iter().filter(|row| !row.primary) {
        if row.bare {
            return Err(GiftError::Other(format!(
                "bare 工作树 {} 不能作为链接工作树迁移",
                row.path.display()
            )));
        }
        if row.prunable || !row.path.exists() {
            return Err(GiftError::Other(format!(
                "工作树 {} 的元数据已失效（prunable）；先运行 `git worktree prune` 或 `git worktree repair`",
                row.path.display()
            )));
        }
        if row.locked {
            return Err(GiftError::Other(format!(
                "工作树 {} 已锁定；先运行 `git worktree unlock {}`",
                row.path.display(),
                row.path.display()
            )));
        }
        if operation_state(&row.path).is_some() {
            return Err(GiftError::WorktreeOperationInProgress(row.path.clone()));
        }
        if row.path.join(".gitmodules").is_file() {
            git::run_ok_readonly(&row.path, &["submodule", "status", "--recursive"])?;
        }

        let already_managed = is_within(&project.worktree_root, &row.path);
        let destination = if already_managed {
            row.path.clone()
        } else {
            project.worktree_root.join(worktree_target_name(row))
        };
        let needs_move = !path_eq(&row.path, &destination);
        if needs_move {
            if !force && worktree_status(&row.path)?.dirty {
                return Err(GiftError::WorktreeDirty(row.path.clone()));
            }
            if destination.exists() {
                return Err(GiftError::WorktreePathExists(destination));
            }
            for other in &all_paths {
                if !path_eq(other, &row.path) && paths_overlap(&destination, other) {
                    return Err(GiftError::Other(format!(
                        "工作树目标 {} 与现有工作树 {} 重叠；请先处理该工作树",
                        destination.display(),
                        other.display()
                    )));
                }
            }
            for prior in &moves {
                if paths_overlap(&destination, &prior.destination) {
                    return Err(GiftError::Other(format!(
                        "多个工作树迁移到同一目标或相互重叠：{}",
                        destination.display()
                    )));
                }
            }
        }
        moves.push(WorktreeMove {
            branch: row.branch.clone(),
            source: row.path.clone(),
            destination,
            moved: false,
        });
    }
    // 先移出嵌套在主仓库或其他工作树里的工作树，再移动外层目录。
    moves.sort_by(|left, right| {
        right
            .source
            .components()
            .count()
            .cmp(&left.source.components().count())
    });
    Ok(moves)
}

fn worktree_target_name(row: &WorktreeInfo) -> String {
    if let Some(branch) = &row.branch {
        return branch.clone();
    }
    let suffix = row
        .head
        .as_deref()
        .map(|head| head.chars().take(7).collect::<String>())
        .unwrap_or_else(|| "unknown".to_string());
    format!("detached-{suffix}")
}

fn move_worktree(repo: &Path, source: &Path, destination: &Path) -> GiftResult<()> {
    if source.join(".gitmodules").is_file() {
        return move_worktree_with_submodules(repo, source, destination);
    }
    let source = path_string(source)?;
    let destination = path_string(destination)?;
    let args = vec![
        "worktree".to_string(),
        "move".to_string(),
        source,
        destination,
    ];
    git::run_ok_owned(repo, &args).map(|_| ())
}

/// Git 的 `worktree move` 会拒绝含子模块的工作树。这里手动移动目录，并同步
/// 顶层 `.git`/`gitdir`、每个子模块的 `.git` 文件和子模块配置里的 `core.worktree`。
fn move_worktree_with_submodules(repo: &Path, source: &Path, destination: &Path) -> GiftResult<()> {
    let top_gitfile = source.join(".git");
    let metadata = read_gitfile_target(&top_gitfile)?;
    let submodules = collect_submodule_gitfiles(source)?;

    fs::rename(source, destination).map_err(|e| GiftError::io(source, e))?;
    let updated = (|| -> GiftResult<()> {
        write_text(
            &metadata.join("gitdir"),
            &format!("{}\n", destination.display()),
        )?;
        write_text(
            &destination.join(".git"),
            &format!("gitdir: {}\n", metadata.display()),
        )?;
        apply_submodule_metadata(destination, &submodules, repo, repo)
    })();
    if let Err(error) = updated {
        let rollback = (|| -> GiftResult<()> {
            fs::rename(destination, source).map_err(|e| GiftError::io(destination, e))?;
            write_text(&metadata.join("gitdir"), &format!("{}\n", source.display()))?;
            write_text(
                &source.join(".git"),
                &format!("gitdir: {}\n", metadata.display()),
            )?;
            apply_submodule_metadata(source, &submodules, repo, repo)
        })();
        return Err(match rollback {
            Ok(()) => error,
            Err(rollback_error) => GiftError::Other(format!(
                "移动含子模块的工作树失败：{error}；恢复原位置也失败：{rollback_error}"
            )),
        });
    }
    Ok(())
}

struct SubmoduleGitfile {
    relative_path: PathBuf,
    metadata: PathBuf,
}

fn collect_submodule_gitfiles(worktree: &Path) -> GiftResult<Vec<SubmoduleGitfile>> {
    let mut collected = Vec::new();
    collect_submodule_gitfiles_in(worktree, Path::new(""), &mut collected)?;
    Ok(collected)
}

fn collect_submodule_gitfiles_in(
    base: &Path,
    prefix: &Path,
    collected: &mut Vec<SubmoduleGitfile>,
) -> GiftResult<()> {
    let gitmodules = base.join(".gitmodules");
    if !gitmodules.is_file() {
        return Ok(());
    }
    for submodule in submodule_paths(&gitmodules)? {
        let relative_path = prefix.join(&submodule);
        let directory = base.join(&submodule);
        let gitfile = directory.join(".git");
        if !gitfile.is_file() {
            continue;
        }
        let metadata = read_gitfile_target(&gitfile)?;
        collected.push(SubmoduleGitfile {
            relative_path: relative_path.clone(),
            metadata,
        });
        collect_submodule_gitfiles_in(&directory, &relative_path, collected)?;
    }
    Ok(())
}

fn submodule_paths(gitmodules: &Path) -> GiftResult<Vec<PathBuf>> {
    let args = ["--get-regexp", "^submodule\\..*\\.path$"];
    let output = git::config_file(gitmodules, &args)?;
    if !output.status.success() {
        if output.status.code() == Some(1) && output.stdout.is_empty() {
            return Ok(Vec::new());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(GiftError::Git {
            command: format!(
                "git config --file {} {}",
                gitmodules.display(),
                args.join(" ")
            ),
            stderr: if stderr.is_empty() {
                format!("退出码 {}", output.status)
            } else {
                stderr
            },
        });
    }
    let text = String::from_utf8(output.stdout).map_err(|e| GiftError::GitUtf8(e.to_string()))?;
    Ok(text
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, value)| PathBuf::from(value)))
        .filter(|path| !path.as_os_str().is_empty())
        .collect())
}

fn apply_submodule_metadata(
    worktree: &Path,
    submodules: &[SubmoduleGitfile],
    old_main: &Path,
    new_main: &Path,
) -> GiftResult<()> {
    for submodule in submodules {
        let metadata = map_main_path(&submodule.metadata, old_main, new_main);
        let directory = worktree.join(&submodule.relative_path);
        let gitfile = directory.join(".git");
        write_text(
            &gitfile,
            &format!(
                "gitdir: {}\n",
                relative_path(&directory, &metadata)?.display()
            ),
        )?;
        let worktree = relative_path(&metadata, &directory)?;
        let worktree = path_string(&worktree)?;
        git::set_config_file(&metadata.join("config"), "core.worktree", &worktree)?;
    }
    Ok(())
}

fn repair_submodule_metadata(worktree: &Path, old_main: &Path, new_main: &Path) -> GiftResult<()> {
    let submodules = collect_submodule_gitfiles(worktree)?;
    apply_submodule_metadata(worktree, &submodules, old_main, new_main)
}

fn read_gitfile_target(gitfile: &Path) -> GiftResult<PathBuf> {
    let text = fs::read_to_string(gitfile).map_err(|e| GiftError::io(gitfile, e))?;
    let raw = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("gitdir:"))
        .ok_or_else(|| GiftError::Other(format!("无法解析 Git 文件：{}", gitfile.display())))?
        .trim();
    let raw = Path::new(raw);
    let base = gitfile
        .parent()
        .ok_or_else(|| GiftError::Other(format!("Git 文件没有父目录：{}", gitfile.display())))?;
    let target = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base.join(raw)
    };
    Ok(normalize_path(&target))
}

fn map_main_path(path: &Path, old_main: &Path, new_main: &Path) -> PathBuf {
    let path = normalize_path(path);
    let old_main = normalize_path(old_main);
    match path.strip_prefix(&old_main) {
        Ok(relative) => normalize_path(&new_main.join(relative)),
        Err(_) => path,
    }
}

fn relative_path(from: &Path, to: &Path) -> GiftResult<PathBuf> {
    let from = normalize_path(from);
    let to = normalize_path(to);
    let from_components: Vec<Component<'_>> = from.components().collect();
    let to_components: Vec<Component<'_>> = to.components().collect();
    let common = from_components
        .iter()
        .zip(&to_components)
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..from_components.len() {
        relative.push("..");
    }
    for component in &to_components[common..] {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    Ok(relative)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn write_text(path: &Path, text: &str) -> GiftResult<()> {
    fs::write(path, text).map_err(|e| GiftError::io(path, e))
}

fn path_string(path: &Path) -> GiftResult<String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| GiftError::Other(format!("工作树路径不是 UTF-8：{}", path.display())))
}

fn rollback_migration(
    source: &Path,
    destination: &Path,
    moves: &mut [WorktreeMove],
    main_moved: bool,
) -> Result<(), String> {
    let mut errors = Vec::new();
    if main_moved {
        if destination.exists() {
            if source.exists() {
                errors.push(format!(
                    "无法移回主仓库：{} 和 {} 同时存在",
                    source.display(),
                    destination.display()
                ));
            } else if let Err(error) = fs::rename(destination, source) {
                errors.push(format!("移回主仓库失败：{error}"));
            }
        } else if !source.exists() {
            errors.push(format!(
                "无法移回主仓库：{} 和 {} 都不存在",
                source.display(),
                destination.display()
            ));
        }
    }
    if source.exists() {
        if let Err(error) = git::run_ok(source, &["worktree", "repair"]) {
            errors.push(format!("修复主仓库的工作树元数据失败：{error}"));
        }
        if main_moved {
            for row in moves.iter() {
                if row.destination.exists()
                    && let Err(error) =
                        repair_submodule_metadata(&row.destination, destination, source)
                {
                    errors.push(format!(
                        "修复工作树 {} 的子模块元数据失败：{error}",
                        row.destination.display()
                    ));
                }
            }
        }
        for row in moves.iter_mut().rev() {
            if !row.moved {
                continue;
            }
            if let Some(parent) = row.source.parent()
                && let Err(error) = fs::create_dir_all(parent)
            {
                errors.push(format!(
                    "创建工作树父目录 {} 失败：{error}",
                    parent.display()
                ));
                continue;
            }
            match move_worktree(source, &row.destination, &row.source) {
                Ok(()) => row.moved = false,
                Err(error) => {
                    errors.push(format!("移回工作树 {} 失败：{error}", row.source.display()));
                }
            }
        }
        if let Err(error) = git::run_ok(source, &["worktree", "repair"]) {
            errors.push(format!("再次修复工作树元数据失败：{error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

fn merge_rollback(error: GiftError, rollback: Result<(), String>) -> GiftError {
    match rollback {
        Ok(()) => error,
        Err(reason) => GiftError::Other(format!("{error}；回滚迁移时又出错：{reason}")),
    }
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = left.canonicalize().unwrap_or_else(|_| left.to_path_buf());
    let right = right.canonicalize().unwrap_or_else(|_| right.to_path_buf());
    left.starts_with(&right) || right.starts_with(&left)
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
    if let Ok(output) = git::run_readonly(repo, &["config", "--get", "core.worktree"])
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

fn stored_path(root: &Path, repo_root: &Path) -> PathBuf {
    match repo_root.strip_prefix(root) {
        Ok(relative) if !relative.as_os_str().is_empty() => relative.to_path_buf(),
        _ => repo_root.to_path_buf(),
    }
}

fn validate_relative(path: &Path, field: &str) -> GiftResult<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(GiftError::Manifest(format!(
            "{field} 必须是控制目录下的相对路径：{}",
            path.display()
        )));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(GiftError::Manifest(format!(
                    "{field} 不能包含 .. 或根前缀：{}",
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

fn normalize_workflow(
    workflow: Option<Workflow>,
    develop_branch: Option<&str>,
) -> GiftResult<(Workflow, Option<String>)> {
    let workflow = workflow.unwrap_or_default();
    match workflow {
        Workflow::Trunk => {
            if develop_branch.is_some() {
                return Err(GiftError::Other(
                    "develop_branch 只能和 gitflow 工作流一起使用".to_string(),
                ));
            }
            Ok((Workflow::Trunk, None))
        }
        Workflow::Gitflow => {
            let develop = develop_branch.unwrap_or("develop").trim();
            if develop.is_empty() || develop.starts_with('-') {
                return Err(GiftError::InvalidBranch(develop.to_string()));
            }
            Ok((Workflow::Gitflow, Some(develop.to_string())))
        }
    }
}

fn workflow_entry(workflow: Workflow) -> Option<Workflow> {
    Some(workflow)
}

fn branch_exists(repo: &Path, remote: Option<&str>, branch: &str) -> GiftResult<bool> {
    if repo::local_branch_exists(repo, branch)? {
        return Ok(true);
    }
    if let Some(remote) = remote
        && repo::remote_branch_exists(repo, Some(remote), branch)?
    {
        return Ok(true);
    }
    Ok(false)
}

fn local_commit(repo: &Path, branch: &str) -> GiftResult<Option<String>> {
    if !repo::local_branch_exists(repo, branch)? {
        return Ok(None);
    }
    let output = git::run_readonly(
        repo,
        &["rev-parse", "--verify", &format!("{branch}^{{commit}}")],
    )?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

fn resolve_start_ref(project: &Project, requested: &str) -> GiftResult<String> {
    resolve_ref(&project.path, project.remote.as_deref(), requested)
}

fn resolve_ref(repo: &Path, remote: Option<&str>, requested: &str) -> GiftResult<String> {
    if requested.is_empty() || requested.starts_with('-') {
        return Err(GiftError::InvalidBranch(requested.to_string()));
    }
    if repo::local_branch_exists(repo, requested)? {
        return Ok(requested.to_string());
    }
    if let Some(remote) = remote
        && repo::remote_branch_exists(repo, Some(remote), requested)?
    {
        return Ok(format!("{remote}/{requested}"));
    }
    if repo::commit_exists(repo, requested)? {
        return Ok(requested.to_string());
    }
    Err(GiftError::BranchNotFound {
        branch: requested.to_string(),
    })
}

fn ensure_develop_branch(
    repo: &Path,
    remote: Option<&str>,
    production: &str,
    develop: &str,
    project: &str,
) -> GiftResult<()> {
    if repo::local_branch_exists(repo, develop)? {
        return Ok(());
    }
    if let Some(remote) = remote
        && repo::remote_branch_exists(repo, Some(remote), develop)?
    {
        let args = vec![
            "branch".to_string(),
            "--track".to_string(),
            develop.to_string(),
            format!("{remote}/{develop}"),
        ];
        git::run_ok_owned(repo, &args)?;
        return Ok(());
    }
    let start = resolve_ref(repo, remote, production).map_err(|error| match error {
        GiftError::BranchNotFound { .. } => GiftError::GitflowBranchMissing {
            project: project.to_string(),
            branch: production.to_string(),
        },
        other => other,
    })?;
    let args = vec!["branch".to_string(), develop.to_string(), start];
    git::run_ok_owned(repo, &args)?;
    Ok(())
}

fn infer_flow_kind(project: &Project, branch: &str) -> Option<FlowKind> {
    let mut matches = [FlowKind::Feature, FlowKind::Release, FlowKind::Hotfix]
        .into_iter()
        .filter(|kind| branch.starts_with(&flow_prefix(project, *kind)));
    let kind = matches.next()?;
    matches.next().is_none().then_some(kind)
}

fn flow_prefix(project: &Project, kind: FlowKind) -> String {
    let configured = match kind {
        FlowKind::Feature => project.feature_prefix.as_deref(),
        FlowKind::Release => project.release_prefix.as_deref(),
        FlowKind::Hotfix => project.hotfix_prefix.as_deref(),
    };
    configured
        .map(str::to_string)
        .unwrap_or_else(|| format!("{}/", kind.prefix()))
}

fn normalize_prefix(repo: &Path, prefix: Option<&str>) -> GiftResult<Option<String>> {
    let Some(prefix) = prefix else {
        return Ok(None);
    };
    let prefix = prefix.trim();
    if prefix.is_empty()
        || !prefix.ends_with('/')
        || prefix.starts_with('/')
        || prefix.contains("//")
        || prefix
            .trim_end_matches('/')
            .split('/')
            .any(|part| part.is_empty())
    {
        return Err(GiftError::Other(format!(
            "Gitflow 分支前缀不合法：{prefix:?}；前缀必须以 / 结尾且不能包含空路径段，例如 feat/"
        )));
    }
    repo::validate_branch(repo, &format!("{prefix}probe"))?;
    Ok(Some(prefix.to_string()))
}

fn normalize_prefixes(
    repo: &Path,
    feature: Option<&str>,
    release: Option<&str>,
    hotfix: Option<&str>,
) -> GiftResult<(Option<String>, Option<String>, Option<String>)> {
    Ok((
        normalize_prefix(repo, feature)?,
        normalize_prefix(repo, release)?,
        normalize_prefix(repo, hotfix)?,
    ))
}

fn flow_branch_name(repo: &Path, prefix: &str, name: &str) -> GiftResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(GiftError::InvalidBranch(name.to_string()));
    }
    let branch = if name.starts_with(prefix) {
        name.to_string()
    } else {
        format!("{prefix}{name}")
    };
    repo::validate_branch(repo, &branch)?;
    Ok(branch)
}

fn validate_project_id(id: &str) -> GiftResult<String> {
    if valid_project_id(id) {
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
    if manifest
        .directories
        .keys()
        .any(|existing| existing.eq_ignore_ascii_case(id))
    {
        return Err(GiftError::NameInUse(id.to_string()));
    }
    Ok(())
}

fn ensure_name_available(manifest: &Manifest, id: &str, kind: &str) -> GiftResult<()> {
    let used = manifest
        .projects
        .keys()
        .chain(manifest.directories.keys())
        .chain(manifest.groups.keys())
        .chain(manifest.tasks.keys())
        .any(|existing| existing.eq_ignore_ascii_case(id));
    if used {
        return Err(GiftError::NameInUse(format!("{id}（{kind}）")));
    }
    Ok(())
}

fn group_summary(id: String, entry: &GroupEntry) -> GroupSummary {
    GroupSummary {
        id,
        description: entry.description.clone(),
        projects: entry.projects.clone(),
    }
}

fn task_summary(id: String, entry: &TaskEntry) -> TaskSummary {
    TaskSummary {
        id,
        description: entry.description.clone(),
        archived: entry.archived,
        worktrees: entry.worktrees.clone(),
    }
}

fn normalize_description(description: Option<String>) -> Option<String> {
    description.and_then(|text| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn combine_task_error(error: GiftError, rollback_errors: Vec<String>) -> GiftError {
    if rollback_errors.is_empty() {
        error
    } else {
        GiftError::Other(format!(
            "{error}；回滚任务创建时又出错：{}",
            rollback_errors.join("；")
        ))
    }
}

fn project_references(manifest: &Manifest, id: &str) -> Vec<String> {
    let mut references = Vec::new();
    for (group_id, group) in &manifest.groups {
        if group.projects.iter().any(|project| project == id) {
            references.push(format!("项目组 {group_id}"));
        }
    }
    for (task_id, task) in &manifest.tasks {
        if task.worktrees.iter().any(|row| row.project == id) {
            references.push(format!("任务 {task_id}"));
        }
    }
    references
}

fn ensure_unique_directory(manifest: &Manifest, id: &str) -> GiftResult<()> {
    if manifest
        .directories
        .keys()
        .any(|existing| existing.eq_ignore_ascii_case(id))
    {
        return Err(GiftError::DirectoryExists(id.to_string()));
    }
    if manifest
        .projects
        .keys()
        .any(|existing| existing.eq_ignore_ascii_case(id))
    {
        return Err(GiftError::NameInUse(id.to_string()));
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
    let mut lock_reason = None;
    let mut prunable_reason = None;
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
        } else if *field == "locked" {
            locked = true;
        } else if let Some(value) = field.strip_prefix("locked ") {
            locked = true;
            lock_reason = Some(value.to_string());
        } else if *field == "prunable" {
            prunable = true;
        } else if let Some(value) = field.strip_prefix("prunable ") {
            prunable = true;
            prunable_reason = Some(value.to_string());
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
        primary: false,
        managed: false,
        dirty: None,
        status_error: None,
        upstream: None,
        ahead: None,
        behind: None,
        changes: None,
        operation_in_progress: false,
        operation: None,
        lock_reason,
        prunable_reason,
    })
}

struct WorktreeStatus {
    dirty: bool,
    changes: ChangeSummary,
    upstream: Option<String>,
    ahead: Option<usize>,
    behind: Option<usize>,
}

fn worktree_status(repo: &Path) -> GiftResult<WorktreeStatus> {
    let output = git::run_ok_readonly(repo, &["status", "--porcelain=v2", "--branch", "-z"])?;
    let text = String::from_utf8(output.stdout).map_err(|e| GiftError::GitUtf8(e.to_string()))?;
    Ok(parse_status(&text))
}

fn parse_status(text: &str) -> WorktreeStatus {
    let mut changes = ChangeSummary::default();
    let mut upstream = None;
    let mut ahead = None;
    let mut behind = None;
    let mut dirty = false;
    let mut fields = text.split('\0');
    while let Some(field) = fields.next() {
        if field.is_empty() {
            continue;
        }
        if let Some(rest) = field.strip_prefix("# branch.upstream ") {
            upstream = Some(rest.to_string());
            continue;
        }
        if let Some(rest) = field.strip_prefix("# branch.ab ") {
            for token in rest.split_whitespace() {
                if let Some(value) = token.strip_prefix('+') {
                    ahead = value.parse().ok();
                } else if let Some(value) = token.strip_prefix('-') {
                    behind = value.parse().ok();
                }
            }
            continue;
        }
        if field.starts_with('#') {
            continue;
        }
        if field.starts_with('?') {
            changes.untracked += 1;
            dirty = true;
        } else if field.starts_with("1 ") || field.starts_with("2 ") {
            let xy = field.split_whitespace().nth(1).unwrap_or("..");
            let mut chars = xy.chars();
            let staged = chars.next().unwrap_or('.');
            let unstaged = chars.next().unwrap_or('.');
            if staged != '.' {
                changes.staged += 1;
                dirty = true;
            }
            if unstaged != '.' {
                changes.unstaged += 1;
                dirty = true;
            }
            if field.starts_with("2 ") {
                // -z 模式下重命名/复制记录后紧跟原始路径，不能把它当成下一条记录。
                fields.next();
            }
        } else if field.starts_with("u ") {
            changes.conflicted += 1;
            dirty = true;
        } else if field.starts_with('!') {
            // 忽略的文件不影响 dirty 判断。
        } else {
            dirty = true;
        }
    }
    WorktreeStatus {
        dirty,
        changes,
        upstream,
        ahead,
        behind,
    }
}

pub(crate) fn operation_state(repo: &Path) -> Option<&'static str> {
    let git_dir = git::text(repo, &["rev-parse", "--absolute-git-dir"]).ok()?;
    let git_dir = PathBuf::from(git_dir);
    // REBASE_HEAD 可能在 rebase 结束后残留；真正进行中的 rebase 一定带 rebase-merge 或 rebase-apply。
    [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("sequencer", "sequencer"),
    ]
    .iter()
    .find_map(|(name, kind)| git_dir.join(name).exists().then_some(*kind))
}

fn redact_url(url: &str) -> String {
    let mut redacted = url.to_string();
    if let Some(scheme_end) = redacted.find("://") {
        let authority_start = scheme_end + 3;
        if let Some(offset) = redacted[authority_start..].find('@') {
            let at = authority_start + offset;
            if !redacted[authority_start..at].contains('/') {
                redacted.replace_range(authority_start..at, "***");
            }
        }
    } else if let Some(at) = redacted.find('@') {
        let prefix = &redacted[..at];
        if !prefix.contains('/') && !prefix.contains(':') {
            redacted.replace_range(..at, "***");
        }
    }
    if let Some(query) = redacted.find('?') {
        redacted.truncate(query);
        redacted.push_str("?***");
    }
    redacted
}

fn parallel_map<T, R, F>(items: &[T], function: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> R + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .clamp(1, 8)
        .min(items.len());
    let chunk_size = items.len().div_ceil(workers);
    let function = &function;
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || chunk.iter().map(function).collect::<Vec<R>>()))
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("状态探测线程不应 panic"))
            .collect()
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

#[cfg(test)]
mod tests {
    use super::{parse_status, redact_url};

    #[test]
    fn parse_status_reads_upstream_and_change_counts() {
        let text = concat!(
            "# branch.oid abc\0",
            "# branch.head feature\0",
            "# branch.upstream origin/feature\0",
            "# branch.ab +2 -3\0",
            "1 M. N... 100644 100644 100644 abc abc README.md\0",
            "? new.txt\0",
            "u UU N... 100644 100644 100644 100644 abc abc abc conflict.txt\0",
        );
        let status = parse_status(text);
        assert!(status.dirty);
        assert_eq!(status.upstream.as_deref(), Some("origin/feature"));
        assert_eq!(status.ahead, Some(2));
        assert_eq!(status.behind, Some(3));
        assert_eq!(status.changes.staged, 1);
        assert_eq!(status.changes.unstaged, 0);
        assert_eq!(status.changes.untracked, 1);
        assert_eq!(status.changes.conflicted, 1);
    }

    #[test]
    fn parse_status_skips_rename_original_path() {
        let text = concat!(
            "2 R. N... 100644 100644 100644 abc abc R100 new.txt\0",
            "old.txt\0",
            "? untracked.txt\0",
        );
        let status = parse_status(text);
        assert_eq!(status.changes.staged, 1);
        assert_eq!(status.changes.untracked, 1);
        assert_eq!(status.changes.unstaged, 0);
    }

    #[test]
    fn redact_url_hides_userinfo_and_query() {
        assert_eq!(
            redact_url("https://user:x@example.test/owner/repo.git?q=1"),
            "https://***@example.test/owner/repo.git?***"
        );
        assert_eq!(
            redact_url("git@example.test:owner/repo.git"),
            "***@example.test:owner/repo.git"
        );
        assert_eq!(redact_url("/tmp/local/repo"), "/tmp/local/repo");
    }
}
