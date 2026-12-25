//! gift：任意 Git 仓库的多项目工作树控制核心。
//!
//! 首版只做项目登记与工作树生命周期；合并、清理、远端操作都不在核心自动执行。

pub mod controller;
pub mod error;
pub mod git;
pub mod model;
pub mod repo;

pub use controller::{Controller, Project, find_root};
pub use error::{GiftError, GiftResult};
pub use model::{
    BranchCandidate, ChangeSummary, DirectoryOptions, DirectorySummary, DoctorCheck, DoctorReport,
    DoctorStatus, FlowDiagnosis, FlowKind, FlowResult, GroupSummary, InitResult, MigrateResult,
    Ownership, ProjectOptions, ProjectStatus, ProjectSummary, TaskCandidate, TaskCandidateProject,
    TaskStatus, TaskSummary, TaskWorktree, TaskWorktreeStatus, Workflow, WorktreeAddOptions,
    WorktreeInfo, WorktreeMove,
};
