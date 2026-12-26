//! 本地普通提交。提交信息经标准输入传递，确认时重新读取完整暂存差异。
use crate::{GiftError, GiftResult, controller, git};
use std::{
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

fn reject(s: &str) -> GiftError {
    GiftError::Other(s.to_owned())
}
fn stale() -> GiftError {
    reject("分支、HEAD 或暂存区已变化，请重新打开提交预览")
}

const HOOKS: &[&str] = &[
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-index-change",
    "reference-transaction",
    "pre-auto-gc",
];
fn guard(root: &Path) -> GiftResult<()> {
    let hook_error = || reject("已配置 Git 提交钩子，请在终端使用 git commit");
    let raw = git::raw_text(
        root,
        &["rev-parse", "--path-format=absolute", "--git-path", "hooks"],
    )?;
    let dir = Path::new(raw.strip_suffix('\n').ok_or_else(stale)?);
    if dir != Path::new("/dev/null") {
        for name in HOOKS {
            let file = dir.join(name);
            match file.metadata() {
                Ok(m) if m.mode() & 0o111 != 0 => return Err(hook_error()),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(GiftError::io(&file, e)),
            }
        }
    }
    let args = ["config", "--get-regexp", "^hook\\..*\\.event$"];
    let cfg = git::run_readonly(root, &args)?;
    match cfg.status.code() {
        Some(0) => {
            if String::from_utf8_lossy(&cfg.stdout).lines().any(|s| {
                s.split_ascii_whitespace()
                    .last()
                    .is_some_and(|event| HOOKS.contains(&event))
            }) {
                return Err(hook_error());
            }
        }
        Some(1) => {}
        _ => return Err(git::git_failure(root, &args, &cfg)),
    }
    // Git 提交可能刷新工作树索引，从而触发仓库定义的转换程序。
    let args = [
        "config",
        "--show-scope",
        "--name-only",
        "--get-regexp",
        "^filter\\..*\\.(clean|process)$",
    ];
    let filters = git::run_readonly(root, &args)?;
    match filters.status.code() {
        Some(0) => {
            if String::from_utf8_lossy(&filters.stdout)
                .lines()
                .any(|line| {
                    matches!(
                        line.split_ascii_whitespace().next(),
                        Some("local" | "worktree")
                    )
                })
            {
                return Err(reject("仓库配置了外部过滤器，请在终端使用 git commit"));
            }
        }
        Some(1) => {}
        _ => return Err(git::git_failure(root, &args, &filters)),
    }
    let args = ["config", "--bool", "--get", "commit.gpgSign"];
    let sign = git::run_readonly(root, &args)?;
    match sign.status.code() {
        Some(1) => {}
        Some(0) if sign.stdout == b"false\n" => {}
        Some(0) => return Err(reject("配置了提交签名，请在终端使用 git commit 完成签名")),
        _ => return Err(git::git_failure(root, &args, &sign)),
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Preview {
    root: PathBuf,
    branch: String,
    admin: PathBuf,
    head: Option<String>,
    index: (u64, u64, i64, i64, u64),
    raw: String,
    files: Vec<(char, String)>,
}
fn head(root: &Path, branch: &str) -> GiftResult<Option<String>> {
    if git::text(root, &["symbolic-ref", "--quiet", "HEAD"])? != format!("refs/heads/{branch}") {
        return Err(stale());
    }
    let args = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
    let out = git::run_readonly(root, &args)?;
    match out.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8(out.stdout)
                .map_err(|_| stale())?
                .trim()
                .to_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(git::git_failure(root, &args, &out)),
    }
}
fn stamp(dir: &Path) -> GiftResult<(u64, u64, i64, i64, u64)> {
    let index = dir.join("index");
    let m = index
        .symlink_metadata()
        .map_err(|e| GiftError::io(&index, e))?;
    if !m.is_file() || dir.join("index.lock").try_exists().map_err(|_| stale())? {
        return Err(reject("索引不可用或被锁定，请检查 Git 状态"));
    }
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.len()))
}
impl Preview {
    pub fn read(root: &Path, branch: &str) -> GiftResult<Self> {
        if !root.is_absolute()
            || root.canonicalize().map_err(|_| stale())? != root
            || !root.join(".git").exists()
            || git::raw_text(root, &["rev-parse", "--show-toplevel"])?
                .strip_suffix('\n')
                .map(Path::new)
                != Some(root)
        {
            return Err(stale());
        }
        let admin = PathBuf::from(
            git::raw_text(root, &["rev-parse", "--absolute-git-dir"])?
                .strip_suffix('\n')
                .ok_or_else(stale)?,
        );
        let parent = head(root, branch)?;
        guard(root)?;
        if controller::operation_state(root).is_some() {
            return Err(reject("正在进行 Git 操作，请先完成或中止"));
        }
        if !git::raw_text(
            root,
            &["-c", "core.fsmonitor=false", "ls-files", "--unmerged", "-z"],
        )?
        .is_empty()
        {
            return Err(reject("存在未解决冲突，请先处理"));
        }
        if !admin.join("index").try_exists().map_err(|_| stale())? {
            return Err(reject("没有已暂存改动，请先暂存文件"));
        }
        let index = stamp(&admin)?;
        let raw = git::raw_text(
            root,
            &[
                "-c",
                "core.fsmonitor=false",
                "diff",
                "--cached",
                "--raw",
                "--no-abbrev",
                "-z",
                "--no-renames",
                "--no-ext-diff",
                "--no-textconv",
                "--ignore-submodules=none",
                "--",
            ],
        )?;
        let mut fields = raw.split_terminator('\0');
        let mut files = Vec::new();
        while let Some(record) = fields.next() {
            let path = fields.next().ok_or_else(stale)?;
            let status = record.chars().last().ok_or_else(stale)?;
            if !matches!(status, 'A' | 'D' | 'M' | 'T') {
                return Err(stale());
            }
            files.push((status, path.to_owned()));
        }
        if files.is_empty() {
            return Err(reject("没有已暂存改动，请先暂存文件"));
        }
        if parent != head(root, branch)? || stamp(&admin)? != index {
            return Err(stale());
        }
        Ok(Self {
            root: root.to_owned(),
            branch: branch.into(),
            admin,
            head: parent,
            index,
            raw,
            files,
        })
    }
    pub fn files(&self) -> &[(char, String)] {
        &self.files
    }
    pub fn submit(self, title: &str, body: &str) -> GiftResult<String> {
        let title = title.trim();
        if title.is_empty() || title.contains(char::is_control) || body.contains('\0') {
            return Err(reject("需要非空单行标题和有效正文"));
        }
        let message = if body.trim().is_empty() {
            format!("{title}\n")
        } else {
            format!("{title}\n\n{}\n", body.trim_end())
        };
        if Self::read(&self.root, &self.branch)? != self {
            return Err(stale());
        }
        git::local_input(
            &self.root,
            &[
                "-c",
                "core.fsmonitor=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "commit",
                "--quiet",
                "--cleanup=verbatim",
                "-F",
                "-",
            ],
            message.as_bytes(),
        )?;
        let verify = || -> GiftResult<String> {
            let oid = head(&self.root, &self.branch)?.ok_or_else(stale)?;
            let parents = git::text(&self.root, &["rev-list", "--parents", "-n", "1", &oid])?;
            if parents
                .split_ascii_whitespace()
                .skip(1)
                .ne(self.head.iter().map(String::as_str))
            {
                return Err(stale());
            }
            let raw = git::raw_text(
                &self.root,
                &[
                    "diff-tree",
                    "--root",
                    "--no-commit-id",
                    "-r",
                    "--raw",
                    "--no-abbrev",
                    "-z",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--ignore-submodules=none",
                    &oid,
                    "--",
                ],
            )?;
            if raw != self.raw {
                return Err(stale());
            }
            Ok(oid)
        };
        verify().map_err(|_| {
            reject("提交命令已完成，结果与预览不一致，请核对 git log 和 git status，勿重复提交")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    fn run(root: &Path, args: &[&str]) {
        git::run_ok(root, args).unwrap();
    }
    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        run(p, &["init", "-b", "main"]);
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.org"),
            ("core.hooksPath", "hooks"),
            ("commit.gpgSign", "false"),
        ] {
            run(p, &["config", k, v]);
        }
        dir
    }
    #[test]
    fn commit_exact_staged_content_and_unborn_branch() {
        let dir = setup();
        let p = dir.path().canonicalize().unwrap();
        let read = || Preview::read(&p, "main");
        assert!(read().is_err());
        for n in ["a", "b\n*字"] {
            fs::write(p.join(n), "original\n").unwrap();
        }
        run(&p, &["add", "."]);
        assert_eq!(read().unwrap().files().len(), 2);
        assert!(read().unwrap().submit("  ", "body").is_err());
        fs::write(p.join("a"), "local\n").unwrap();
        let oid = read().unwrap().submit("标题", "line 1\nline 2").unwrap();
        assert_eq!(git::text(&p, &["rev-parse", "HEAD"]).unwrap(), oid);
        assert_eq!(git::text(&p, &["show", "HEAD:a"]).unwrap(), "original");
        assert_eq!(
            git::text(&p, &["log", "-1", "--format=%B"]).unwrap(),
            "标题\n\nline 1\nline 2"
        );
        run(&p, &["add", "a"]);
        let old = read().unwrap();
        fs::write(p.join("a"), "new\n").unwrap();
        run(&p, &["add", "a"]);
        assert!(old.submit("stale", "").is_err());
        let old = read().unwrap();
        run(&p, &["switch", "-c", "other"]);
        assert!(old.submit("stale", "").is_err());
        run(&p, &["switch", "main"]);
        read().unwrap().submit("second", "").unwrap();
        assert_eq!(
            git::text(&p, &["rev-list", "--count", "HEAD"]).unwrap(),
            "2"
        );
    }
    #[test]
    fn rejects_hooks_signing_and_operations() {
        let dir = setup();
        let p = dir.path().canonicalize().unwrap();
        let read = || Preview::read(&p, "main");
        fs::write(p.join("a"), "a").unwrap();
        run(&p, &["add", "a"]);
        let old = read().unwrap();
        fs::create_dir(p.join("hooks")).unwrap();
        let hook = p.join("hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\ntouch ran\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(old.submit("no", "").is_err());
        assert!(!p.join("ran").exists());
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o644)).unwrap();
        run(&p, &["config", "commit.gpgSign", "true"]);
        assert!(read().unwrap_err().to_string().contains("签名"));
        run(&p, &["config", "commit.gpgSign", "false"]);
        run(&p, &["config", "hook.test.event", "commit-msg"]);
        assert!(read().unwrap_err().to_string().contains("钩子"));
        run(&p, &["config", "--unset", "hook.test.event"]);
        run(&p, &["config", "filter.test.clean", "touch ran"]);
        assert!(read().unwrap_err().to_string().contains("过滤器"));
        run(&p, &["config", "--unset", "filter.test.clean"]);
        fs::write(p.join(".git/MERGE_HEAD"), "x").unwrap();
        assert!(read().is_err());
        assert_eq!(head(&p, "main").unwrap(), None);
    }
}
