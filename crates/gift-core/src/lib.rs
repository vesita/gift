//! gift：任意 Git 仓库的多项目工作树控制核心。
//!
//! 首版只做项目登记与工作树生命周期；合并、清理、远端操作都不在核心自动执行。

pub mod blame;
pub mod commit;
pub mod compare;
pub mod controller;
pub mod error;
pub mod git;
pub mod history;
pub mod model;
pub mod preflight;
pub mod repo;
pub mod scm;
pub mod search;
pub mod stage;

pub use controller::{Controller, Project, find_root};
pub use error::{GiftError, GiftResult};
pub use model::{
    BranchCandidate, ChangeSummary, CurrentLocation, DirectoryOptions, DirectorySummary,
    DoctorCheck, DoctorReport, DoctorStatus, EnsureResult, FlowDiagnosis, FlowKind, FlowResult,
    GroupSummary, InitResult, MigrateResult, Ownership, ProjectOptions, ProjectStatus,
    ProjectSummary, TaskCandidate, TaskCandidateProject, TaskCheck, TaskCheckWorktree, TaskStatus,
    TaskSummary, TaskWorktree, TaskWorktreeStatus, Workflow, WorkspaceContext, WorktreeAddOptions,
    WorktreeInfo, WorktreeMove,
};
