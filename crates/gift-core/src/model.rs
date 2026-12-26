//! 控制目录清单与对外展示的数据模型。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{GiftError, GiftResult};

pub const STATE_DIR: &str = ".gift";
pub const MANIFEST_NAME: &str = "projects.toml";
pub const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    /// 只登记现有仓库；工具不移动、不删除原仓库。
    Adopted,
    /// 工具 clone 到控制目录的 projects/<id>；移除登记也不自动删除仓库。
    Managed,
}

impl Ownership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Adopted => "adopted",
            Self::Managed => "managed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Workflow {
    /// 不要求特定分支模型；新分支默认从项目默认分支开始。
    Trunk,
    /// Gitflow：feature/release 从 develop 开始，hotfix 从生产分支开始。
    #[default]
    Gitflow,
}

impl Workflow {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trunk => "trunk",
            Self::Gitflow => "gitflow",
        }
    }

    pub fn is_trunk(&self) -> bool {
        *self == Self::Trunk
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectEntry {
    /// adopted 通常是绝对路径；managed 是控制目录下的相对路径。
    pub path: PathBuf,
    pub ownership: Ownership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Workflow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub develop_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotfix_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryEntry {
    /// 用户自由管理目录；始终是控制目录下的相对路径，gift 只登记不管理内容。
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskWorktree {
    pub project: String,
    pub branch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub worktrees: Vec<TaskWorktree>,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub version: u32,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
    #[serde(default)]
    pub directories: BTreeMap<String, DirectoryEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, GroupEntry>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tasks: BTreeMap<String, TaskEntry>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            version: MANIFEST_VERSION,
            projects: BTreeMap::new(),
            directories: BTreeMap::new(),
            groups: BTreeMap::new(),
            tasks: BTreeMap::new(),
        }
    }
}

impl Manifest {
    pub fn load(path: &Path) -> GiftResult<Self> {
        let text = std::fs::read_to_string(path).map_err(|e| GiftError::io(path, e))?;
        let manifest: Self =
            toml::from_str(&text).map_err(|e| GiftError::Manifest(e.to_string()))?;
        if manifest.version != MANIFEST_VERSION {
            return Err(GiftError::Manifest(format!(
                "不支持的清单版本 {}（当前支持 {}）",
                manifest.version, MANIFEST_VERSION
            )));
        }
        for id in manifest.projects.keys() {
            if !valid_project_id(id) {
                return Err(GiftError::Manifest(format!(
                    "清单中的项目名不合法：{id}；只允许字母、数字、连字符和下划线，且不能以连字符开头"
                )));
            }
        }
        for id in manifest.directories.keys() {
            if !valid_project_id(id) {
                return Err(GiftError::Manifest(format!(
                    "清单中的目录名不合法：{id}；只允许字母、数字、连字符和下划线，且不能以连字符开头"
                )));
            }
            if manifest.projects.contains_key(id) {
                return Err(GiftError::Manifest(format!(
                    "清单中的名称同时用于项目和用户目录：{id}；请改用不同的名称"
                )));
            }
        }
        for (id, group) in &manifest.groups {
            if !valid_project_id(id) {
                return Err(GiftError::Manifest(format!("清单中的项目组名不合法：{id}")));
            }
            if manifest.projects.contains_key(id)
                || manifest.directories.contains_key(id)
                || manifest.tasks.contains_key(id)
            {
                return Err(GiftError::Manifest(format!(
                    "清单中的名称 {id} 被项目、用户目录、项目组或任务重复使用"
                )));
            }
            if group.projects.is_empty() {
                return Err(GiftError::Manifest(format!("项目组 {id} 没有项目")));
            }
            for project in &group.projects {
                if !manifest.projects.contains_key(project) {
                    return Err(GiftError::Manifest(format!(
                        "项目组 {id} 引用了不存在的项目 {project}"
                    )));
                }
            }
            let mut seen = std::collections::BTreeSet::new();
            for project in &group.projects {
                if !seen.insert(project) {
                    return Err(GiftError::Manifest(format!(
                        "项目组 {id} 重复引用项目 {project}"
                    )));
                }
            }
        }
        for (id, task) in &manifest.tasks {
            if !valid_project_id(id) {
                return Err(GiftError::Manifest(format!("清单中的任务名不合法：{id}")));
            }
            if manifest.projects.contains_key(id)
                || manifest.directories.contains_key(id)
                || manifest.groups.contains_key(id)
            {
                return Err(GiftError::Manifest(format!(
                    "清单中的名称 {id} 被项目、用户目录、项目组或任务重复使用"
                )));
            }
            if task.worktrees.is_empty() {
                return Err(GiftError::Manifest(format!("任务 {id} 没有关联工作树")));
            }
            let mut seen = std::collections::BTreeSet::new();
            for row in &task.worktrees {
                if !manifest.projects.contains_key(&row.project) {
                    return Err(GiftError::Manifest(format!(
                        "任务 {id} 引用了不存在的项目 {}",
                        row.project
                    )));
                }
                if row.branch.is_empty() {
                    return Err(GiftError::Manifest(format!(
                        "任务 {id} 的项目 {} 没有分支名",
                        row.project
                    )));
                }
                if !seen.insert((row.project.as_str(), row.branch.as_str())) {
                    return Err(GiftError::Manifest(format!(
                        "任务 {id} 重复引用 {} / {}",
                        row.project, row.branch
                    )));
                }
            }
        }
        Ok(manifest)
    }

    pub fn save(&self, path: &Path) -> GiftResult<()> {
        let text = toml::to_string_pretty(self)
            .map_err(|e| GiftError::Manifest(format!("无法序列化清单：{e}")))?;
        let parent = path
            .parent()
            .ok_or_else(|| GiftError::Other(format!("清单路径没有父目录：{}", path.display())))?;
        std::fs::create_dir_all(parent).map_err(|e| GiftError::io(parent, e))?;
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).map_err(|e| GiftError::io(parent, e))?;
        std::io::Write::write_all(&mut temp, text.as_bytes())
            .map_err(|e| GiftError::io(temp.path(), e))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| GiftError::io(temp.path(), e))?;
        temp.persist(path)
            .map_err(|e| GiftError::io(path, e.error))?;
        // 目录项也要落盘，避免崩溃后清单改名丢失；失败不改变已保存的事实。
        let _ = sync_directory(parent);
        Ok(())
    }
}

pub fn valid_project_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> std::io::Result<()> {
    std::fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectSummary {
    pub id: String,
    pub path: PathBuf,
    pub ownership: Ownership,
    pub remote: Option<String>,
    pub default_branch: String,
    pub worktree_root: PathBuf,
    #[serde(skip_serializing_if = "Workflow::is_trunk")]
    pub workflow: Workflow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub develop_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feature_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotfix_prefix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowKind {
    Feature,
    Release,
    Hotfix,
}

impl FlowKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feature => "feature",
            Self::Release => "release",
            Self::Hotfix => "hotfix",
        }
    }

    pub fn prefix(self) -> &'static str {
        self.as_str()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FlowResult {
    pub project: String,
    pub kind: FlowKind,
    pub branch: String,
    pub base: String,
    pub worktree: WorktreeInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct BranchCandidate {
    pub name: String,
    pub local: bool,
    pub remote: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead_of_integration: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind_integration: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FlowDiagnosis {
    pub project: String,
    pub workflow: Workflow,
    pub production_branch: String,
    pub integration_branch: String,
    pub integration_exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub production_commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_commit: Option<String>,
    pub candidates: Vec<BranchCandidate>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DirectorySummary {
    pub id: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupSummary {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub projects: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskSummary {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub archived: bool,
    pub worktrees: Vec<TaskWorktree>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskCandidate {
    pub branch: String,
    pub projects: Vec<TaskCandidateProject>,
    pub kind: CandidateKind,
    pub tasks: Vec<String>,
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    New,
    Registered,
    Extend,
    Conflict,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskCandidateProject {
    pub project: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskWorktreeStatus {
    pub project: String,
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub exists: bool,
    pub managed: bool,
    pub dirty: Option<bool>,
    pub operation_in_progress: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskStatus {
    pub task: TaskSummary,
    pub worktrees: Vec<TaskWorktreeStatus>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CurrentLocation {
    pub project: String,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub primary: bool,
    pub managed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    pub groups: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceContext {
    pub root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<CurrentLocation>,
    pub projects: Vec<ProjectSummary>,
    pub groups: Vec<GroupSummary>,
    pub tasks: Vec<TaskSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnsureResult {
    /// true 表示本次新建了工作树；已有 managed 工作树时为 false。
    pub created: bool,
    pub worktree: WorktreeInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskCheckWorktree {
    pub project: String,
    pub branch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    pub exists: bool,
    pub managed: bool,
    pub dirty: Option<bool>,
    pub conflicted: usize,
    pub operation_in_progress: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskCheck {
    pub task: TaskSummary,
    pub ok: bool,
    pub worktrees: Vec<TaskCheckWorktree>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeInfo {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub detached: bool,
    pub bare: bool,
    pub locked: bool,
    pub prunable: bool,
    /// 项目的主检出（通常是 projects/<id> 或 adopted 的仓库根）。
    pub primary: bool,
    /// 只有位于项目 worktree_root 下的工作树才由本工具管理。
    pub managed: bool,
    /// None 表示无法取得状态（例如 bare 或 prunable 工作树）。
    pub dirty: Option<bool>,
    /// 无法取得状态时的错误信息。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_error: Option<String>,
    /// 当前分支的上游，例如 origin/main。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes: Option<ChangeSummary>,
    pub operation_in_progress: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lock_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prunable_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ChangeSummary {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicted: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectStatus {
    pub project: ProjectSummary,
    pub worktrees: Vec<WorktreeInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DoctorStatus {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: DoctorStatus,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DoctorReport {
    pub root: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_version: Option<String>,
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    pub fn has_errors(&self) -> bool {
        self.checks
            .iter()
            .any(|check| check.status == DoctorStatus::Error)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InitResult {
    pub root: PathBuf,
    pub manifest_path: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrateResult {
    pub id: String,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub dry_run: bool,
    pub moved: bool,
    pub ownership_before: Ownership,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub worktree_moves: Vec<WorktreeMove>,
}

#[derive(Debug, Clone, Serialize)]
pub struct WorktreeMove {
    /// None 表示 detached 工作树。
    pub branch: Option<String>,
    pub source: PathBuf,
    pub destination: PathBuf,
    /// dry-run 时为 false；目标原本就在 worktree_root 下时也为 false。
    pub moved: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectOptions {
    pub name: Option<String>,
    pub remote: Option<String>,
    pub default_branch: Option<String>,
    pub workflow: Option<Workflow>,
    pub develop_branch: Option<String>,
    pub feature_prefix: Option<String>,
    pub release_prefix: Option<String>,
    pub hotfix_prefix: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DirectoryOptions {
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct WorktreeAddOptions {
    pub new_branch: bool,
    pub from: Option<String>,
}
