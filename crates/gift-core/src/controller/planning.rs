use super::*;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct TaskPlan {
    pub entries: Vec<TaskPlanEntry>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct TaskPlanEntry {
    pub project: String,
    pub branch: String,
    pub base: String,
    pub path: PathBuf,
}

impl Controller {
    pub fn plan_task(&self, id: &str, projects: &[String], kind: FlowKind) -> GiftResult<TaskPlan> {
        self.plan_task_in(&self.reload_manifest()?, id, projects, kind)
    }

    pub(super) fn plan_task_in(
        &self,
        manifest: &Manifest,
        id: &str,
        projects: &[String],
        kind: FlowKind,
    ) -> GiftResult<TaskPlan> {
        validate_project_id(id)?;
        if manifest
            .tasks
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(id))
        {
            return Err(GiftError::TaskExists(id.to_string()));
        }
        ensure_name_available(manifest, id, "task")?;
        if projects.is_empty() {
            return Err(GiftError::Other("任务至少需要关联一个项目".to_string()));
        }
        let mut seen = BTreeSet::new();
        for project in projects {
            if !manifest.projects.contains_key(project) {
                return Err(GiftError::ProjectNotFound(project.clone()));
            }
            if !seen.insert(project) {
                return Err(GiftError::Other(format!(
                    "任务 {id} 重复引用项目 {project}"
                )));
            }
        }
        let mut warnings = Vec::new();
        let mut entries = Vec::with_capacity(projects.len());
        for name in projects {
            let project = project_from_entry(self.root(), name, &manifest.projects[name])?;
            if project.workflow != Workflow::Gitflow {
                return Err(GiftError::WorkflowNotGitflow(name.clone()));
            }
            let branch = flow_branch_name(&project.path, &flow_prefix(&project, kind), id)?;
            let develop = project.develop_branch.as_deref().unwrap_or("develop");
            let heads = git::text(
                &project.path,
                &["for-each-ref", "--format=%(refname:strip=2)", "refs/heads"],
            )?;
            check_branch_available(name, &branch, heads.lines().chain([develop]))?;
            let path = self.checked_destination(&project, &branch)?;
            let remote = project.remote.as_deref();
            if !heads.lines().any(|head| head == develop) {
                check_branch_available(name, develop, heads.lines())?;
                let source = if repo::remote_branch_exists(&project.path, remote, develop)? {
                    resolve_start_ref(&project, develop)?
                } else {
                    resolve_start_ref(&project, &project.default_branch)?
                };
                warnings.push(format!("{name} 将从 {source} 补齐集成分支 {develop}"));
            } else if kind != FlowKind::Hotfix {
                for candidate in self.flow_inspect(name)?.candidates {
                    if let Some(ahead) = candidate.ahead_of_integration.filter(|n| *n > 0) {
                        warnings.push(format!("{name} 候选集成分支 {} 比配置的 {develop} 领先 {ahead} 个提交，请确认起点", candidate.name));
                    }
                }
            }
            let base = match kind {
                FlowKind::Feature | FlowKind::Release => develop.to_owned(),
                FlowKind::Hotfix => {
                    if !branch_exists(&project.path, remote, &project.default_branch)? {
                        return Err(GiftError::GitflowBranchMissing {
                            project: name.clone(),
                            branch: project.default_branch,
                        });
                    }
                    project.default_branch
                }
            };
            entries.push(TaskPlanEntry {
                project: name.clone(),
                branch,
                base,
                path,
            });
        }
        Ok(TaskPlan { entries, warnings })
    }
}

fn check_branch_available<'a>(
    project: &str,
    branch: &str,
    heads: impl Iterator<Item = &'a str>,
) -> GiftResult<()> {
    for head in heads {
        if head == branch {
            return Err(GiftError::BranchExists {
                branch: branch.to_owned(),
            });
        }
        if Path::new(head).starts_with(branch) || Path::new(branch).starts_with(head) {
            return Err(GiftError::Other(format!(
                "项目 {project} 的分支 {branch} 与 {head} 存在前缀冲突"
            )));
        }
    }
    Ok(())
}
