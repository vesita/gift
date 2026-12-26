use super::{
    Controller, FlowKind, GiftResult, Project, TaskCheck, TaskCheckWorktree, git, is_within,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct TaskReview {
    #[serde(flatten)]
    pub check: TaskCheck,
    pub reviews: Vec<WorktreeReview>,
}

#[derive(Debug, Serialize)]
pub struct WorktreeReview {
    pub project: String,
    pub branch: String,
    #[serde(flatten)]
    pub sync: SyncStatus,
    pub integration: Vec<Integration>,
    pub removal_blockers: Vec<RemovalBlocker>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "sync", rename_all = "snake_case")]
pub enum SyncStatus {
    Unknown,
    NoUpstream,
    InSync,
    Ahead { ahead: usize },
    Behind { behind: usize },
    Diverged { ahead: usize, behind: usize },
}

impl SyncStatus {
    fn from_check(row: &TaskCheckWorktree) -> Self {
        if !row.exists || row.dirty.is_none() || row.error.is_some() {
            return Self::Unknown;
        }
        Self::tracking(row.upstream.as_deref(), row.ahead, row.behind)
    }

    pub(super) fn tracking(
        upstream: Option<&str>,
        ahead: Option<usize>,
        behind: Option<usize>,
    ) -> Self {
        match (upstream, ahead, behind) {
            (None, _, _) => Self::NoUpstream,
            (_, Some(0), Some(0)) => Self::InSync,
            (_, Some(ahead), Some(0)) => Self::Ahead { ahead },
            (_, Some(0), Some(behind)) => Self::Behind { behind },
            (_, Some(ahead), Some(behind)) => Self::Diverged { ahead, behind },
            _ => Self::Unknown,
        }
    }

    fn summary(&self) -> String {
        match self {
            Self::Unknown => "上游差距未知".into(),
            Self::NoUpstream => "未设置上游".into(),
            Self::InSync => "与本地记录的上游一致".into(),
            Self::Ahead { ahead } => format!("领先上游 {ahead}"),
            Self::Behind { behind } => format!("落后上游 {behind}"),
            Self::Diverged { ahead, behind } => format!("与上游分叉，领先 {ahead}，落后 {behind}"),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Integration {
    pub target: String,
    pub status: IntegrationStatus,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationStatus {
    Contained,
    Unconfirmed,
    Unknown,
}

pub(super) fn integration(project: &Project, branch: &str) -> Vec<Integration> {
    let production = &project.default_branch;
    let targets = match &project.develop_branch {
        None => vec![production],
        Some(develop) => match super::infer_flow_kind(project, branch) {
            None => return Vec::new(),
            Some(FlowKind::Release | FlowKind::Hotfix) if develop != production => {
                vec![develop, production]
            }
            Some(_) => vec![develop],
        },
    };
    targets
        .into_iter()
        .map(|target| {
            let result = git::run_readonly(
                &project.path,
                &[
                    "merge-base",
                    "--is-ancestor",
                    &format!("refs/heads/{branch}"),
                    &format!("refs/heads/{target}"),
                ],
            );
            let status = match result.map(|output| output.status.code()) {
                Ok(Some(0)) => IntegrationStatus::Contained,
                Ok(Some(1)) => IntegrationStatus::Unconfirmed,
                _ => IntegrationStatus::Unknown,
            };
            Integration {
                target: target.clone(),
                status,
            }
        })
        .collect()
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RemovalBlocker {
    Missing,
    Unmanaged,
    Dirty,
    Conflict,
    Operation,
    Locked,
    Prunable,
    CurrentDirectory,
    Unknown,
}

impl RemovalBlocker {
    fn label(&self) -> &'static str {
        match self {
            Self::Missing => "工作树缺失",
            Self::Unmanaged => "非托管工作树",
            Self::Dirty => "未提交改动",
            Self::Conflict => "文件冲突",
            Self::Operation => "Git 操作进行中",
            Self::Locked => "工作树已锁定",
            Self::Prunable => "工作树记录可修剪",
            Self::CurrentDirectory => "当前目录在工作树中",
            Self::Unknown => "状态未知",
        }
    }
}

impl WorktreeReview {
    pub fn summary(&self) -> String {
        summary(&self.sync, &self.integration, &self.removal_blockers)
    }

    fn needs_attention(&self) -> bool {
        !confirmed(&self.sync, &self.integration) || !self.removal_blockers.is_empty()
    }
}

pub(super) fn confirmed(sync: &SyncStatus, targets: &[Integration]) -> bool {
    *sync == SyncStatus::InSync
        && !targets.is_empty()
        && targets
            .iter()
            .all(|i| i.status == IntegrationStatus::Contained)
}

pub(super) fn summary(
    sync: &SyncStatus,
    targets: &[Integration],
    blockers: &[RemovalBlocker],
) -> String {
    let mut parts = vec![sync.summary()];
    if targets.is_empty() {
        parts.push("集成目标未知".into());
    }
    for item in targets {
        let status = match item.status {
            IntegrationStatus::Contained => "已包含分支提交",
            IntegrationStatus::Unconfirmed => "集成未确认（可能已压缩合并）",
            IntegrationStatus::Unknown => "集成状态未知",
        };
        parts.push(format!("{} {status}", item.target));
    }
    if !blockers.is_empty() {
        let reasons = blockers
            .iter()
            .map(RemovalBlocker::label)
            .collect::<Vec<_>>()
            .join("、");
        parts.push(format!("移除阻碍：{reasons}"));
    }
    parts.join("；")
}

impl Controller {
    pub fn review_task(&self, id: &str) -> GiftResult<TaskReview> {
        let mut check = self.task_check(id)?;
        let reviews = self.review_rows(&check);
        for review in &reviews {
            if review.needs_attention() {
                check.warnings.push(format!(
                    "{} / {} {}",
                    review.project,
                    review.branch,
                    review.summary()
                ));
            }
        }
        Ok(TaskReview { check, reviews })
    }

    pub(super) fn review_rows(&self, check: &TaskCheck) -> Vec<WorktreeReview> {
        let mut reviews = Vec::new();
        for row in &check.worktrees {
            let project = self.project(&row.project).ok();
            let review = WorktreeReview {
                project: row.project.clone(),
                branch: row.branch.clone(),
                sync: SyncStatus::from_check(row),
                integration: project
                    .as_ref()
                    .map(|p| integration(p, &row.branch))
                    .unwrap_or_default(),
                removal_blockers: self.removal_blockers(row, project.as_ref()),
            };
            reviews.push(review);
        }
        reviews
    }

    fn removal_blockers(
        &self,
        row: &TaskCheckWorktree,
        project: Option<&Project>,
    ) -> Vec<RemovalBlocker> {
        use RemovalBlocker::*;
        let Some(project) = project else {
            return vec![Unknown];
        };
        let Ok(topology) = self.worktree_topology(project) else {
            return vec![Unknown];
        };
        let Some(mut tree) = topology
            .into_iter()
            .find(|t| t.branch.as_deref() == Some(&row.branch))
        else {
            return vec![Missing];
        };
        tree.managed &= row.managed;
        blockers(
            &tree,
            row.exists,
            row.dirty,
            row.conflicted,
            row.operation_in_progress,
            row.path.as_ref() != Some(&tree.path),
        )
    }
}

pub(super) fn blockers(
    tree: &super::WorktreeInfo,
    exists: bool,
    dirty: Option<bool>,
    conflicted: usize,
    operation: bool,
    changed: bool,
) -> Vec<RemovalBlocker> {
    use RemovalBlocker::*;
    let mut blockers = Vec::new();
    if !exists {
        blockers.push(Missing);
    }
    if !tree.managed {
        blockers.push(Unmanaged);
    }
    if tree.locked {
        blockers.push(Locked);
    }
    if tree.prunable {
        blockers.push(Prunable);
    }
    if operation {
        blockers.push(Operation);
    }
    if conflicted > 0 {
        blockers.push(Conflict);
    }
    if dirty == Some(true) {
        blockers.push(Dirty);
    }
    let cwd = std::env::current_dir();
    if cwd.as_ref().is_ok_and(|path| is_within(&tree.path, path)) {
        blockers.push(CurrentDirectory);
    }
    if cwd.is_err() || dirty.is_none() || changed {
        blockers.push(Unknown);
    }
    blockers
}
