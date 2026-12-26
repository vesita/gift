use std::path::Path;

use serde::Serialize;

use crate::{GiftError, GiftResult, git};

#[derive(Debug, Serialize)]
pub struct Changes {
    pub head: String,
    pub merge_base: String,
    pub commit_count: usize,
    pub commits: Vec<Commit>,
    pub committed: DiffStat,
    pub staged: DiffStat,
    pub unstaged: DiffStat,
    pub untracked: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Commit {
    pub oid: String,
    pub subject: String,
}

#[derive(Debug, Default, Serialize)]
pub struct DiffStat {
    pub additions: usize,
    pub deletions: usize,
    pub files: Vec<FileChange>,
}

#[derive(Debug, Serialize)]
pub struct FileChange {
    pub path: String,
    pub old_path: Option<String>,
    pub additions: Option<usize>,
    pub deletions: Option<usize>,
}

pub(super) fn collect(path: &Path, branch: &str, base: &str) -> GiftResult<Changes> {
    let head = checked_head(path, branch)?;
    let base_oid = git::text(
        path,
        &[
            "show-ref",
            "--verify",
            "--hash",
            &format!("refs/heads/{base}"),
        ],
    )?;
    let merge_base = git::text(path, &["merge-base", "--all", &base_oid, &head])?;
    if merge_base.lines().count() != 1 {
        return Err(GiftError::Other(format!(
            "{base} 与 {branch} 没有唯一的共同基点"
        )));
    }
    let range = format!("{merge_base}..{head}");
    let commit_count = number(&git::text(path, &["rev-list", "--count", &range, "--"])?)?;
    let log = git::raw_text(
        path,
        &[
            "log",
            "-10",
            "-z",
            "--no-patch",
            "--no-show-signature",
            "--no-notes",
            "--no-decorate",
            "--encoding=UTF-8",
            "--format=%H%x00%s",
            &range,
            "--",
        ],
    )?;
    let mut fields = log.split_terminator('\0');
    let mut commits = Vec::new();
    while let Some(oid) = fields.next() {
        let subject = fields
            .next()
            .ok_or_else(|| GiftError::Other("Git 提交记录不完整".into()))?;
        commits.push(Commit {
            oid: oid.to_owned(),
            subject: subject.to_owned(),
        });
    }
    let committed = diff(path, &[&merge_base, &head])?;
    let staged = diff(path, &["--cached", &head])?;
    let unstaged = diff(path, &[])?;
    let untracked = git::raw_text(
        path,
        &[
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ],
    )?
    .split_terminator('\0')
    .map(str::to_owned)
    .collect();
    if checked_head(path, branch)? != head {
        return Err(GiftError::Other(format!(
            "读取期间 {branch} 的 HEAD 已变化，请重试"
        )));
    }
    Ok(Changes {
        head,
        merge_base,
        commit_count,
        commits,
        committed,
        staged,
        unstaged,
        untracked,
    })
}

fn checked_head(path: &Path, branch: &str) -> GiftResult<String> {
    let current = git::text(path, &["symbolic-ref", "HEAD"])?;
    if current != format!("refs/heads/{branch}") {
        return Err(GiftError::Other(format!(
            "当前检出 {current} 与任务分支 {branch} 不一致"
        )));
    }
    git::text(path, &["rev-parse", "--verify", "HEAD^{commit}"])
}

fn diff(path: &Path, revisions: &[&str]) -> GiftResult<DiffStat> {
    let mut args = vec![
        "-c",
        "core.fsmonitor=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--find-renames",
        "--numstat",
        "-z",
    ];
    args.extend_from_slice(revisions);
    args.push("--");
    parse_numstat(&git::raw_text(path, &args)?)
}

fn number(value: &str) -> GiftResult<usize> {
    value
        .parse()
        .map_err(|_| GiftError::Other(format!("无法解析 Git 统计数字 {value:?}")))
}

fn parse_numstat(text: &str) -> GiftResult<DiffStat> {
    let invalid = || GiftError::Other("Git numstat 记录不完整".into());
    if !text.is_empty() && !text.ends_with('\0') {
        return Err(invalid());
    }
    let mut stats = DiffStat::default();
    let mut records = text.split_terminator('\0');
    while let Some(record) = records.next() {
        let (added, rest) = record.split_once('\t').ok_or_else(invalid)?;
        let (deleted, path) = rest.split_once('\t').ok_or_else(invalid)?;
        // -z 模式下重命名的第三列为空，随后是独立的原路径和新路径。
        let (old_path, path) = if path.is_empty() {
            let mut next_path = || records.next().filter(|s| !s.is_empty()).ok_or_else(invalid);
            (Some(next_path()?.to_owned()), next_path()?)
        } else {
            (None, path)
        };
        let (additions, deletions) = if (added, deleted) == ("-", "-") {
            (None, None)
        } else {
            let (a, d) = (number(added)?, number(deleted)?);
            stats.additions = stats.additions.checked_add(a).ok_or_else(invalid)?;
            stats.deletions = stats.deletions.checked_add(d).ok_or_else(invalid)?;
            (Some(a), Some(d))
        };
        stats.files.push(FileChange {
            path: path.to_owned(),
            old_path,
            additions,
            deletions,
        });
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        git::run_ok(path, &["init", "-b", "main"]).unwrap();
        git::run_ok(path, &["config", "user.name", "Gift Test"]).unwrap();
        git::run_ok(path, &["config", "user.email", "gift@example.test"]).unwrap();
        fs::write(path.join("old\tname"), "original\n").unwrap();
        git::run_ok(path, &["add", "."]).unwrap();
        git::run_ok(path, &["commit", "-m", "initial"]).unwrap();
        git::run_ok(path, &["switch", "-c", "feature/login"]).unwrap();
        dir
    }

    #[test]
    fn collects_each_layer_and_preserves_special_paths() {
        let dir = repo();
        let p = dir.path();
        let run = |args: &[&str]| git::run_ok(p, args).unwrap();
        run(&["mv", "old\tname", "new\nname"]);
        fs::write(p.join("binary"), [0, 1, 2]).unwrap();
        run(&["add", "binary"]);
        for i in 1..=11 {
            run(&["commit", "--allow-empty", "-m", &format!("commit {i}")]);
        }
        fs::write(p.join("new\nname"), "original\nsecond\n").unwrap();
        run(&["add", "new\nname"]);
        fs::write(p.join("new\nname"), "second\n").unwrap();
        fs::write(p.join("other\npath\t"), "").unwrap();
        fs::write(p.join(".git/info/attributes"), "binary diff=probe\n").unwrap();
        run(&["config", "diff.probe.textconv", "false"]);
        run(&["config", "diff.external", "false"]);
        let index = fs::read(p.join(".git/index")).unwrap();
        let data = collect(p, "feature/login", "main").unwrap();
        assert_eq!(data.commit_count, 11);
        assert_eq!(data.commits.len(), 10);
        assert_eq!(data.commits[0].subject, "commit 11");
        assert_eq!(data.commits[0].oid, data.head);
        assert_eq!(data.committed.files.len(), 2);
        let renamed = data
            .committed
            .files
            .iter()
            .find(|f| f.old_path.is_some())
            .unwrap();
        assert_eq!(renamed.old_path.as_deref(), Some("old\tname"));
        assert_eq!(renamed.path, "new\nname");
        let binary = data
            .committed
            .files
            .iter()
            .find(|f| f.path == "binary")
            .unwrap();
        assert_eq!((binary.additions, binary.deletions), (None, None));
        assert_eq!((data.staged.additions, data.staged.deletions), (1, 0));
        assert_eq!((data.unstaged.additions, data.unstaged.deletions), (0, 1));
        assert_eq!(data.untracked, ["other\npath\t"]);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
    }

    #[test]
    fn rejects_wrong_branch_nonlocal_base_and_ambiguous_ancestry() {
        let dir = repo();
        let p = dir.path();
        assert!(collect(p, "main", "main").is_err());
        git::run_ok(p, &["tag", "tag-only"]).unwrap();
        assert!(collect(p, "feature/login", "tag-only").is_err());
        let commit = |parents: &[&str], message: &str| {
            let mut args = vec!["commit-tree", "HEAD^{tree}", "-m", message];
            for parent in parents {
                args.extend(["-p", *parent]);
            }
            String::from_utf8(git::run_ok(p, &args).unwrap().stdout)
                .unwrap()
                .trim()
                .to_owned()
        };
        let a = commit(&["HEAD"], "a");
        let b = commit(&["HEAD"], "b");
        let left = commit(&[&a, &b], "left");
        let right = commit(&[&b, &a], "right");
        git::run_ok(p, &["update-ref", "refs/heads/main", &left]).unwrap();
        git::run_ok(p, &["update-ref", "HEAD", &right]).unwrap();
        assert!(
            collect(p, "feature/login", "main")
                .unwrap_err()
                .to_string()
                .contains("唯一")
        );
    }
}
