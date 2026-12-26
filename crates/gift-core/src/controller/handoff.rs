use std::path::PathBuf;

use serde::Serialize;

use super::{
    Controller, GiftError, GiftResult, TaskSummary,
    changes::{self, Changes, DiffStat},
    parallel_map,
    review::WorktreeReview,
    views::{ContextWorktree, TaskContext},
};

#[derive(Serialize)]
pub struct TaskDiff {
    pub root: PathBuf,
    pub task: TaskSummary,
    pub complete: bool,
    pub totals: Totals,
    pub worktrees: Vec<WorktreeDiff>,
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct TaskHandoff {
    #[serde(flatten)]
    pub diff: TaskDiff,
    pub worktrees_ok: bool,
    pub reviews: Vec<WorktreeReview>,
}

#[derive(Serialize)]
pub struct WorktreeDiff {
    #[serde(flatten)]
    pub context: ContextWorktree,
    pub changes: Option<Changes>,
}

#[derive(Default, Serialize)]
pub struct Totals {
    pub compared: usize,
    pub commits: usize,
    pub committed: Layer,
    pub staged: Layer,
    pub unstaged: Layer,
    pub untracked: usize,
}

#[derive(Default, Serialize)]
pub struct Layer {
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub binary: usize,
}

impl Layer {
    fn add(&mut self, stat: &DiffStat) {
        self.files += stat.files.len();
        self.additions += stat.additions;
        self.deletions += stat.deletions;
        self.binary += stat.files.iter().filter(|f| f.additions.is_none()).count();
    }
}

impl Controller {
    pub fn task_diff(&self, id: &str, bases: &[(String, String)]) -> GiftResult<TaskDiff> {
        self.compare_task(self.task_check(id)?, bases)
    }

    pub fn task_handoff(&self, id: &str, bases: &[(String, String)]) -> GiftResult<TaskHandoff> {
        let check = self.task_check(id)?;
        let worktrees_ok = check.ok;
        let reviews = self.review_rows(&check);
        let diff = self.compare_task(check, bases)?;
        Ok(TaskHandoff {
            diff,
            worktrees_ok,
            reviews,
        })
    }

    fn compare_task(
        &self,
        check: super::TaskCheck,
        bases: &[(String, String)],
    ) -> GiftResult<TaskDiff> {
        let mut overrides = std::collections::BTreeMap::new();
        for (project, branch) in bases {
            if !check.worktrees.iter().any(|r| &r.project == project) {
                return Err(GiftError::Other(format!(
                    "项目 {project} 不属于任务 {}",
                    check.task.id
                )));
            }
            if overrides
                .insert(project.as_str(), branch.as_str())
                .is_some()
            {
                return Err(GiftError::Other(format!("项目 {project} 重复指定参考分支")));
            }
        }
        let mut ctx = self.context_from_check(check, &overrides)?;
        for row in &ctx.worktrees {
            let id = &row.status.project;
            if overrides.contains_key(id.as_str()) || !row.status.managed || !row.status.exists {
                continue;
            }
            let flow = match self.flow_inspect(id) {
                Ok(flow) => flow,
                Err(error) => {
                    ctx.warnings
                        .push(format!("{id} 无法核对候选集成分支，{error}"));
                    continue;
                }
            };
            if flow.workflow == super::Workflow::Gitflow && flow.integration_branch == row.base {
                for candidate in flow.candidates {
                    if let Some(n) = candidate.ahead_of_integration.filter(|n| *n > 0) {
                        ctx.warnings.push(format!("{id} 的 {} 比参考分支 {} 领先 {n} 个提交，可用 --base {id}={} 核对范围",candidate.name,row.base,candidate.name));
                    }
                }
            }
        }
        Ok(compare(ctx))
    }
}

fn collect(row: &ContextWorktree) -> Result<Changes, String> {
    let w = &row.status;
    if let Some(error) = &w.error {
        return Err(error.clone());
    }
    if !w.exists || !w.managed {
        return Err("找不到任务的托管工作树".into());
    }
    if w.conflicted > 0 {
        return Err("索引存在未解决冲突，无法可靠统计各层差异".into());
    }
    let path = w.path.as_deref().ok_or("缺少工作树路径")?;
    if path.canonicalize().as_deref().ok() != Some(path) {
        return Err("工作树路径不可用或已重定向".into());
    }
    changes::collect(path, &w.branch, &row.base).map_err(|e| e.to_string())
}

fn compare(ctx: TaskContext) -> TaskDiff {
    let results = parallel_map(&ctx.worktrees, collect);
    let mut totals = Totals::default();
    let mut worktrees = Vec::with_capacity(results.len());
    for (mut context, result) in ctx.worktrees.into_iter().zip(results) {
        let changes = match result {
            Ok(c) => {
                totals.compared += 1;
                totals.commits += c.commit_count;
                totals.committed.add(&c.committed);
                totals.staged.add(&c.staged);
                totals.unstaged.add(&c.unstaged);
                totals.untracked += c.untracked.len();
                Some(c)
            }
            Err(error) => {
                context.status.error = Some(error);
                None
            }
        };
        worktrees.push(WorktreeDiff { context, changes });
    }
    TaskDiff {
        root: ctx.root,
        task: ctx.task,
        complete: totals.compared == worktrees.len(),
        totals,
        worktrees,
        warnings: ctx.warnings,
    }
}
