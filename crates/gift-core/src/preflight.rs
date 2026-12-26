//! 单个任务成员的只读提交前检查。仅检查当前索引，不执行提交或项目检查命令。
use crate::{
    GiftError, GiftResult, controller, git,
    scm::{self, Layer},
};
use std::path::Path;

#[derive(Debug, Eq, PartialEq)]
pub enum State {
    Clean,
    Unstaged,
    Staged,
    Blocked(Vec<String>),
}

#[derive(Debug)]
pub struct Report {
    pub state: State,
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicts: usize,
}

fn verify_root(root: &Path) -> GiftResult<()> {
    if !root.is_absolute()
        || root.canonicalize().map_err(|e| GiftError::io(root, e))? != root
        || !root.join(".git").exists()
    {
        return Err(GiftError::Other("工作树缺失或根目录不匹配".into()));
    }
    Ok(())
}

fn check_index(root: &Path) -> GiftResult<Option<String>> {
    let args = [
        "-c",
        "core.fsmonitor=false",
        "diff",
        "--cached",
        "--check",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--",
    ];
    let out = git::run_readonly(root, &args)?;
    if out.status.success() {
        return Ok(None);
    }
    if out.status.code() != Some(2) || out.stdout.is_empty() {
        return Err(git::git_failure(root, &args, &out));
    }
    // Git 的下一行可能含有原始源码，只保留首个位置和诊断。
    let line = out.stdout.split(|&c| c == b'\n').next().unwrap_or_default();
    Ok(Some(format!(
        "索引检查失败 · {}",
        String::from_utf8_lossy(line)
            .chars()
            .take(240)
            .collect::<String>()
    )))
}

pub fn inspect(root: &Path, expected: &str) -> GiftResult<Report> {
    verify_root(root)?;
    let snapshot = scm::scan(root)?;
    if snapshot.root != root {
        return Err(GiftError::Other("工作树根目录不匹配".into()));
    }
    let operation = controller::operation_state(root);
    if snapshot.branch != expected {
        let suffix = operation.map_or_else(String::new, |op| format!(" · {op} 进行中"));
        return Err(GiftError::Other(format!(
            "分支不匹配，当前为 {}{suffix}",
            snapshot.branch
        )));
    }
    let mut report = Report {
        state: State::Clean,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicts: 0,
    };
    for change in snapshot.changes {
        match change.layer {
            Layer::Conflict => report.conflicts += 1,
            Layer::Staged => report.staged += 1,
            Layer::Unstaged => report.unstaged += 1,
            Layer::Untracked => report.untracked += 1,
        }
    }
    let mut blockers = Vec::new();
    if report.conflicts > 0 {
        blockers.push(format!("{} 个未解决冲突", report.conflicts));
    }
    if let Some(op) = operation {
        blockers.push(format!("{op} 进行中"));
    }
    let raw = git::raw_text(root, &["rev-parse", "--absolute-git-dir"])?;
    let dir = Path::new(
        raw.strip_suffix('\n')
            .ok_or_else(|| GiftError::Other("无法定位 Git 目录".into()))?,
    );
    let lock = dir.join("index.lock");
    if lock.try_exists().map_err(|e| GiftError::io(&lock, e))? {
        blockers.push("索引锁存在".into());
    }
    if report.staged > 0
        && let Some(problem) = check_index(root)?
    {
        blockers.push(problem);
    }
    verify_root(root)?;
    if git::text(root, &["symbolic-ref", "--quiet", "HEAD"])? != format!("refs/heads/{expected}") {
        return Err(GiftError::Other("检查期间分支变化，请刷新".into()));
    }
    report.state = if !blockers.is_empty() {
        State::Blocked(blockers)
    } else if report.staged > 0 {
        State::Staged
    } else if report.unstaged + report.untracked > 0 {
        State::Unstaged
    } else {
        State::Clean
    };
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};
    fn git(p: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(p)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    #[test]
    fn counts_layers_checks_only_index_and_leaves_it_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let p = root.as_path();
        git(p, &["init", "-b", "main"]);
        assert_eq!(inspect(p, "main").unwrap().state, State::Clean);
        fs::write(p.join("a"), "staged\n").unwrap();
        assert_eq!(inspect(p, "main").unwrap().state, State::Unstaged);
        git(p, &["add", "a"]);
        fs::write(p.join("a"), "worktree  \n").unwrap();
        fs::write(p.join("b"), "new").unwrap();
        let index = p.join(".git/index");
        let before = fs::read(&index).unwrap();
        let r = inspect(p, "main").unwrap();
        assert_eq!(r.state, State::Staged);
        assert_eq!(
            (r.staged, r.unstaged, r.untracked, r.conflicts),
            (1, 1, 1, 0)
        );
        assert_eq!(before, fs::read(index).unwrap());
        git(p, &["add", "a"]);
        fs::write(p.join("a"), "fixed\n").unwrap();
        let State::Blocked(issues) = inspect(p, "main").unwrap().state else {
            panic!()
        };
        assert!(issues[0].contains("a:1:"));
        assert!(!issues[0].contains("worktree"));
        assert!(inspect(p, "other").is_err());
        fs::create_dir(p.join("nested")).unwrap();
        assert!(inspect(&p.join("nested"), "main").is_err());
    }
    #[test]
    fn linked_worktree_conflict_and_merge_after_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let p = root.join("main");
        let t = root.join("tree");
        fs::create_dir(&p).unwrap();
        git(&p, &["init", "-b", "main"]);
        fs::write(p.join("a"), "base\n").unwrap();
        git(&p, &["add", "a"]);
        git(&p, &["commit", "-m", "base"]);
        git(&p, &["worktree", "add", "-b", "side", "../tree"]);
        for (path, txt) in [(&p, "main\n"), (&t, "side\n")] {
            fs::write(path.join("a"), txt).unwrap();
            git(path, &["commit", "-am", "edit"]);
        }
        let out = Command::new("git")
            .current_dir(&t)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
                "merge",
                "main",
            ])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let r = inspect(&t, "side").unwrap();
        assert_eq!(r.conflicts, 1);
        assert!(matches!(r.state, State::Blocked(_)));
        fs::write(t.join("a"), "resolved\n").unwrap();
        git(&t, &["add", "a"]);
        let State::Blocked(issues) = inspect(&t, "side").unwrap().state else {
            panic!()
        };
        assert!(issues.iter().any(|s| s.contains("merge")));
        assert_eq!(inspect(&p, "main").unwrap().state, State::Clean);
    }
}
