//! 核心错误类型：所有失败都带可定位的路径或 Git 输出，调用方只负责展示与退出码。

use std::path::{Path, PathBuf};

use thiserror::Error;

pub type GiftResult<T> = Result<T, GiftError>;

#[derive(Debug, Error)]
pub enum GiftError {
    #[error("未找到控制目录：{0} 下没有 .gift/projects.toml；先运行 `gift init` 初始化")]
    NotInitialized(PathBuf),

    #[error("当前目录不在任何已登记项目或工作树内：{0}")]
    NotInsideProject(PathBuf),

    #[error("控制目录已初始化：{0}")]
    AlreadyInitialized(PathBuf),

    #[error("项目 {0} 已存在；换一个名称或先移除登记")]
    ProjectExists(String),

    #[error("名称 {0} 已被另一个项目或用户目录使用；请换一个名称")]
    NameInUse(String),

    #[error("项目 {0} 不存在；用 `gift project list` 查看已登记项目")]
    ProjectNotFound(String),

    #[error("项目组 {0} 已存在；换一个名称或先移除登记")]
    GroupExists(String),

    #[error("项目组 {0} 不存在；用 `gift group list` 查看已登记项目组")]
    GroupNotFound(String),

    #[error("任务 {0} 已存在；换一个名称或先移除登记")]
    TaskExists(String),

    #[error("任务 {0} 不存在；用 `gift task list` 查看已登记任务")]
    TaskNotFound(String),

    #[error("项目 {project} 仍被引用：{references}；先移除相关项目组或任务登记")]
    ProjectReferenced { project: String, references: String },

    #[error("用户目录 {0} 已登记；换一个名称或先移除登记")]
    DirectoryExists(String),

    #[error("用户目录 {0} 不存在；用 `gift dir list` 查看已登记目录")]
    DirectoryNotFound(String),

    #[error("目录 {0} 不能登记为用户目录：{1}")]
    DirectoryNotAllowed(PathBuf, String),

    #[error("仓库 {0} 与用户目录 {1} 重叠；项目不能位于用户目录内，用户目录也不能包含项目")]
    ProjectOverlapsDirectory(PathBuf, String),

    #[error("项目名不合法：{0}；只允许字母、数字、连字符和下划线，且不能以连字符开头")]
    InvalidProjectId(String),

    #[error("目标路径已存在：{0}")]
    DestinationExists(PathBuf),

    #[error("不是 Git 仓库：{0}")]
    NotGitRepository(PathBuf),

    #[error("Git 仓库没有远端 {0}")]
    RemoteNotFound(String),

    #[error("分支名不合法：{0}")]
    InvalidBranch(String),

    #[error("分支 {branch} 不存在；要新建请显式使用 --new")]
    BranchNotFound { branch: String },

    #[error(
        "项目 {0} 未启用 Gitflow 工作流；先运行 `gift project workflow {0} gitflow --develop-branch develop`"
    )]
    WorkflowNotGitflow(String),

    #[error("项目 {project} 的 Gitflow 分支 {branch} 不存在；先创建或拉取该分支")]
    GitflowBranchMissing { project: String, branch: String },

    #[error("分支 {branch} 已存在；去掉 --new 以使用已有分支")]
    BranchExists { branch: String },

    #[error("分支 {branch} 已在工作树 {path} 中检出")]
    BranchAlreadyCheckedOut { branch: String, path: PathBuf },

    #[error("工作树目标路径已存在：{0}")]
    WorktreePathExists(PathBuf),

    #[error("工作树目标 {0} 与现有工作树 {1} 重叠；分支名不能与现有工作树目录互为前缀")]
    WorktreePathOverlaps(PathBuf, PathBuf),

    #[error("工作树 {0} 不是由本工具管理的（不在项目的工作树根下）")]
    WorktreeNotManaged(PathBuf),

    #[error("工作树 {0} 有未提交改动；先提交或清理，或显式使用 --force")]
    WorktreeDirty(PathBuf),

    #[error("工作树 {0} 正在合并、变基或拣选；先完成或中止操作")]
    WorktreeOperationInProgress(PathBuf),

    #[error("当前目录位于工作树 {0} 内；先退出该目录再删除")]
    CwdInsideWorktree(PathBuf),

    #[error("项目 {0} 还有工具管理的工作树：{1}；先删除工作树，或显式使用 --force 仅移除登记")]
    ProjectHasWorktrees(String, String),

    #[error("不能迁移子模块检出：{0}；子模块的 Git 元数据属于父仓库")]
    CannotMigrateSubmodule(PathBuf),

    #[error("不能迁移链接工作树 {0}；请从它的主检出登记并迁移整个仓库")]
    CannotMigrateLinkedCheckout(PathBuf),

    #[error("不能把仓库移动到自身内部：{0} -> {1}")]
    MigrateIntoOwnSubdir(PathBuf, PathBuf),

    #[error("项目 {0} 找不到工作树 {1}")]
    WorktreeNotFound(String, String),

    #[error("控制目录不能位于项目仓库内：{0}")]
    ControlInsideProject(PathBuf),

    #[error("项目仓库不能是控制目录本身：{0}")]
    ProjectIsControlRoot(PathBuf),

    #[error("无法获取锁 {0}：另一个 gift 操作正在进行")]
    Locked(PathBuf),

    #[error("读取或写入 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("清单格式错误：{0}")]
    Manifest(String),

    #[error("Git 命令失败（{command}）：{stderr}")]
    Git { command: String, stderr: String },

    #[error("Git 输出不是有效的 UTF-8：{0}")]
    GitUtf8(String),

    #[error("{0}")]
    Other(String),
}

impl GiftError {
    pub fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.as_ref().to_path_buf(),
            source,
        }
    }
}
