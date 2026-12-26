use super::print_json;
use gift_core::{
    Controller, GiftError, GiftResult,
    controller::{
        changes::{Changes, DiffStat},
        handoff::{Layer, TaskDiff, WorktreeDiff},
    },
};

#[derive(Debug, clap::Args)]
pub(super) struct Options {
    id: String,
    /// 仅本次比较使用的本地分支，可按项目重复指定
    #[arg(long,value_name="PROJECT=BRANCH",value_parser=parse_base)]
    base: Vec<(String, String)>,
    #[arg(long)]
    json: bool,
}

fn parse_base(input: &str) -> Result<(String, String), String> {
    let Some((project, branch)) = input
        .split_once('=')
        .filter(|(p, b)| !p.is_empty() && !b.is_empty() && !b.chars().any(char::is_control))
    else {
        return Err("请使用 项目=本地分支，例如 api=dev".into());
    };
    Ok((project.to_owned(), branch.to_owned()))
}

pub(super) fn diff(controller: &Controller, opts: Options, stat: bool) -> GiftResult<()> {
    let id = &opts.id;
    let report = controller.task_diff(id, &opts.base)?;
    if opts.json {
        print_json(&report)?;
    } else {
        println!("任务变更 · {id}");
        totals(&report);
        for row in &report.worktrees {
            let w = &row.context.status;
            println!(
                "\n{} · {}  参考分支 {}",
                w.project, w.branch, row.context.base
            );
            if let Some(changes) = details(row) {
                if !stat {
                    commits(changes, changes.commits.len());
                }
                files(changes, if stat { 0 } else { usize::MAX });
            }
        }
        for warning in &report.warnings {
            eprintln!("提示  {}", plain(warning));
        }
    }
    finish(&report)
}

pub(super) fn handoff(controller: &Controller, opts: Options) -> GiftResult<()> {
    let id = &opts.id;
    let handoff = controller.task_handoff(id, &opts.base)?;
    let report = &handoff.diff;
    if opts.json {
        print_json(&handoff)?;
    } else {
        println!(
            "# 任务交接 · {id}（{}）\n",
            if report.task.archived {
                "已归档"
            } else {
                "活动"
            }
        );
        if let Some(desc) = &report.task.description {
            println!("    {}", plain(desc));
        }
        println!("    工作区  {}", plain(&report.root.to_string_lossy()));
        println!(
            "    工作树检查{} · 同步和集成依据本地引用",
            if handoff.worktrees_ok {
                "通过"
            } else {
                "未通过"
            }
        );
        totals(report);
        for (row, review) in report.worktrees.iter().zip(&handoff.reviews) {
            let w = &row.context.status;
            println!("\n## {}\n", w.project);
            println!("    分支  {}  参考分支 {}", w.branch, row.context.base);
            if let Some(path) = &w.path {
                println!("    目录  {}", plain(&path.to_string_lossy()));
            }
            println!(
                "    上游  {}  {}",
                w.upstream.as_deref().unwrap_or("—"),
                plain(&review.summary())
            );
            if let Some(changes) = details(row) {
                commits(changes, 3);
                files(changes, 5);
            }
        }
        println!("\n## 继续核对\n");
        for warning in &report.warnings {
            println!("    {}", plain(warning));
        }
        let mut cmd = format!("gift task diff {id}");
        for (project, branch) in &opts.base {
            cmd.push_str(&format!(
                " --base '{project}={}'",
                branch.replace('\'', "'\\''")
            ));
        }
        println!("    {cmd}\n    gift task check {id} --full");
    }
    finish(report)
}

fn finish(report: &TaskDiff) -> GiftResult<()> {
    if report.complete {
        Ok(())
    } else {
        Err(GiftError::Other(format!(
            "任务 {} 的变更报告不完整，请检查各工作树错误",
            report.task.id
        )))
    }
}

fn plain(s: &str) -> String {
    let mut text = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() {
            text.extend(ch.escape_default());
        } else {
            text.push(ch);
        }
    }
    text
}

fn totals(report: &TaskDiff) {
    let t = &report.totals;
    println!(
        "    已统计 {}/{} 个工作树 · {} 个分支独有提交",
        t.compared,
        report.worktrees.len(),
        t.commits
    );
    for (label, layer) in [
        ("已提交", &t.committed),
        ("已暂存", &t.staged),
        ("未暂存", &t.unstaged),
    ] {
        layer_line(label, layer);
    }
    println!("    未跟踪  {} 个文件", t.untracked);
}

fn layer_line(label: &str, l: &Layer) {
    println!(
        "    {label}  {} 个文件  +{} -{}  二进制 {}",
        l.files, l.additions, l.deletions, l.binary
    );
}

fn details(row: &WorktreeDiff) -> Option<&Changes> {
    if let Some(error) = &row.context.status.error {
        println!("    无法统计  {}", plain(error));
    }
    let c = row.changes.as_ref()?;
    println!(
        "    共同祖先 {} → HEAD {} · {} 个提交",
        &c.merge_base[..12],
        &c.head[..12],
        c.commit_count
    );
    Some(c)
}

fn commits(changes: &Changes, limit: usize) {
    for c in changes.commits.iter().take(limit) {
        println!("      {}  {}", &c.oid[..12], plain(&c.subject));
    }
    let more = changes
        .commit_count
        .saturating_sub(limit.min(changes.commits.len()));
    if more > 0 {
        println!("      另有 {more} 个提交");
    }
}

fn files(c: &Changes, limit: usize) {
    for (label, stat) in [
        ("已提交", &c.committed),
        ("已暂存", &c.staged),
        ("未暂存", &c.unstaged),
    ] {
        print_stat(label, stat, limit);
    }
    if !c.untracked.is_empty() {
        println!("    未跟踪  {} 个文件", c.untracked.len());
        for name in c.untracked.iter().take(limit) {
            println!("      {}", plain(name));
        }
        omitted(c.untracked.len(), limit);
    }
}

fn print_stat(label: &str, stat: &DiffStat, limit: usize) {
    if stat.files.is_empty() {
        return;
    }
    println!(
        "    {label}  {} 个文件  +{} -{}",
        stat.files.len(),
        stat.additions,
        stat.deletions
    );
    for file in stat.files.iter().take(limit) {
        let count = match (file.additions, file.deletions) {
            (Some(a), Some(d)) => format!("+{a} -{d}"),
            _ => "二进制".into(),
        };
        let old = file
            .old_path
            .as_deref()
            .map(|p| format!("{} → ", plain(p)))
            .unwrap_or_default();
        println!("      {count}  {old}{}", plain(&file.path));
    }
    omitted(stat.files.len(), limit);
}

fn omitted(count: usize, limit: usize) {
    if limit > 0 && count > limit {
        println!("      另有 {} 个文件", count - limit);
    }
}
