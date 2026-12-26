use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Serialize;

use super::{
    Controller, FlowKind, GiftResult, ProjectStatus, TaskCheckWorktree, TaskSummary,
    infer_flow_kind,
};

#[derive(Debug, Default, Serialize)]
pub struct Overview {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub projects: usize,
    pub worktrees: usize,
    pub dirty: usize,
    pub ahead: usize,
    pub behind: usize,
    pub conflicted: usize,
    pub in_progress: usize,
    pub active_tasks: Vec<TaskSummary>,
    pub attention: Vec<ProjectStatus>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TaskContext {
    pub root: PathBuf,
    pub task: TaskSummary,
    pub worktrees: Vec<ContextWorktree>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ContextWorktree {
    pub base: String,
    #[serde(flatten)]
    pub status: TaskCheckWorktree,
}

impl Controller {
    pub fn overview(&self, group: Option<&str>) -> GiftResult<Overview> {
        let statuses = match group {
            Some(id) => {
                let mut statuses = Vec::new();
                for project in self.group(id)?.projects {
                    statuses.extend(self.project_status(Some(&project))?);
                }
                statuses
            }
            None => self.project_status(None)?,
        };
        self.summarize(statuses, group)
    }

    /// 同一轮 Git 查询供终端的三个视图共享。
    pub fn workspace_snapshot(&self) -> GiftResult<(Vec<ProjectStatus>, Overview)> {
        let statuses = self.project_status(None)?;
        let overview = self.summarize(statuses.clone(), None)?;
        Ok((statuses, overview))
    }

    fn summarize(&self, statuses: Vec<ProjectStatus>, group: Option<&str>) -> GiftResult<Overview> {
        let selected: BTreeMap<_, _> = statuses.iter().map(|s| (&s.project.id, s)).collect();
        let mut result = Overview {
            group: group.map(str::to_owned),
            projects: statuses.len(),
            ..Overview::default()
        };
        for mut task in self.tasks()?.into_iter().filter(|task| !task.archived) {
            task.worktrees.retain(|relation| {
                let Some(status) = selected.get(&relation.project) else {
                    return false;
                };
                if status.error.is_none()
                    && !status.worktrees.iter().any(|w| {
                        w.managed && w.branch.as_ref() == Some(&relation.branch) && w.path.exists()
                    })
                {
                    result.warnings.push(format!(
                        "任务 {} 在 {} 缺少受管理的工作树 {}",
                        task.id, relation.project, relation.branch
                    ));
                }
                true
            });
            if !task.worktrees.is_empty() {
                result.active_tasks.push(task);
            }
        }
        for status in statuses {
            result.record(status);
        }
        Ok(result)
    }

    pub fn task_context(&self, id: &str) -> GiftResult<TaskContext> {
        self.context_from_check(self.task_check(id)?, &BTreeMap::new())
    }

    pub(super) fn context_from_check(
        &self,
        check: super::TaskCheck,
        bases: &BTreeMap<&str, &str>,
    ) -> GiftResult<TaskContext> {
        let mut warnings = check.warnings;
        let mut worktrees = Vec::with_capacity(check.worktrees.len());
        for status in check.worktrees {
            let project = self.project(&status.project)?;
            let base = match (
                bases.get(status.project.as_str()),
                project.develop_branch.as_ref(),
            ) {
                (Some(&base), _) => base.to_owned(),
                (None, None) => project.default_branch,
                (None, Some(develop)) => match infer_flow_kind(&project, &status.branch) {
                    Some(FlowKind::Hotfix) => project.default_branch,
                    Some(FlowKind::Feature | FlowKind::Release) => develop.clone(),
                    None => {
                        warnings.push(format!(
                            "{} / {} 无法按前缀确定起点，暂用集成分支 {develop} 作参考",
                            status.project, status.branch
                        ));
                        develop.clone()
                    }
                },
            };
            if status.exists && status.dirty.is_none() && status.error.is_none() {
                warnings.push(format!(
                    "{} / {} 无法读取工作树状态",
                    status.project, status.branch
                ));
            }
            worktrees.push(ContextWorktree { base, status });
        }
        Ok(TaskContext {
            root: self.root.clone(),
            task: check.task,
            worktrees,
            warnings,
        })
    }
}

impl Overview {
    fn record(&mut self, mut status: ProjectStatus) {
        self.worktrees += status.worktrees.len();
        status.worktrees.retain(|w| {
            let dirty = w.dirty == Some(true);
            let ahead = w.ahead.is_some_and(|n| n > 0);
            let behind = w.behind.is_some_and(|n| n > 0);
            let conflicted = w.changes.as_ref().is_some_and(|c| c.conflicted > 0);
            self.dirty += usize::from(dirty);
            self.ahead += usize::from(ahead);
            self.behind += usize::from(behind);
            self.conflicted += usize::from(conflicted);
            self.in_progress += usize::from(w.operation_in_progress);
            dirty
                || ahead
                || behind
                || conflicted
                || w.operation_in_progress
                || w.prunable
                || w.locked
                || w.status_error.is_some()
                || (!w.bare && w.dirty.is_none())
        });
        if status.error.is_some() || !status.worktrees.is_empty() {
            self.attention.push(status);
        }
    }
}
