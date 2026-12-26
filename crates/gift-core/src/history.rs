//! 本地提交历史。文件和补丁始终使用日志中的对象 ID，不再解析活动分支。
use crate::{GiftError, GiftResult, git};
use std::path::{Path, PathBuf};

pub const RECENT: usize = 100;
const LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub struct Commit {
    oid: String,
    parents: String,
    pub date: String,
    pub author: String,
    pub subject: String,
}

#[derive(Clone, Debug)]
pub struct File {
    pub status: String,
    pub path: String,
    pub old_path: Option<String>,
}

fn invalid() -> GiftError {
    GiftError::Other("历史记录格式异常，请刷新".into())
}

pub fn recent(dir: &Path) -> GiftResult<(PathBuf, Vec<Commit>)> {
    let raw = git::raw_text(dir, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(raw.strip_suffix('\n').ok_or_else(invalid)?);
    let head = git::run_readonly(&root, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
    if head.status.code() == Some(1)
        && git::run_readonly(&root, &["symbolic-ref", "-q", "HEAD"])?
            .status
            .success()
    {
        return Ok((root, Vec::new()));
    }
    let text = git::raw_text(
        &root,
        &[
            "log",
            "--no-show-signature",
            "--no-decorate",
            "--no-color",
            "--no-notes",
            "--format=%H%x00%P%x00%as%x00%an%x00%s",
            "-z",
            &format!("--max-count={RECENT}"),
            "HEAD",
            "--",
        ],
    )?;
    let mut fields = text.split_terminator('\0');
    let mut commits = Vec::new();
    while let Some(oid) = fields.next() {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let mut next = || fields.next().map(str::to_owned).ok_or_else(invalid);
        commits.push(Commit {
            oid: oid.to_owned(),
            parents: next()?,
            date: next()?,
            author: next()?,
            subject: next()?,
        });
    }
    Ok((root, commits))
}

impl Commit {
    pub fn short(&self) -> &str {
        &self.oid[..10]
    }
    pub fn parent_count(&self) -> usize {
        self.parents.split_ascii_whitespace().count()
    }
    fn diff(&self) -> TreeDiff<'_> {
        TreeDiff {
            base: self.parents.split_ascii_whitespace().next(),
            target: &self.oid,
        }
    }
    pub fn files(&self, root: &Path) -> GiftResult<Vec<File>> {
        self.diff().files(root)
    }
    pub fn patch(&self, root: &Path, file: &File) -> GiftResult<String> {
        self.diff().patch(root, file)
    }
}

pub(crate) struct TreeDiff<'a> {
    pub base: Option<&'a str>,
    pub target: &'a str,
}

impl TreeDiff<'_> {
    fn args(&self) -> Vec<&str> {
        let mut args = vec![
            "--literal-pathspecs",
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--root",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-relative",
            "--find-renames",
            "--submodule=short",
        ];
        if let Some(parent) = self.base {
            args.push(parent);
        }
        args.push(self.target);
        args
    }
    pub(crate) fn files(&self, root: &Path) -> GiftResult<Vec<File>> {
        let mut args = self.args();
        args.extend(["--name-status", "-z", "--"]);
        let data = git::raw_text(root, &args)?;
        let mut fields = data.split_terminator('\0');
        let mut files = Vec::new();
        while let Some(status) = fields.next() {
            let mut path = fields.next().ok_or_else(invalid)?;
            let old_path = if status.starts_with(['R', 'C']) {
                let old = path.to_owned();
                path = fields.next().ok_or_else(invalid)?;
                Some(old)
            } else {
                None
            };
            files.push(File {
                status: status.to_owned(),
                path: path.to_owned(),
                old_path,
            });
        }
        Ok(files)
    }
    pub(crate) fn patch(&self, root: &Path, file: &File) -> GiftResult<String> {
        let mut args = self.args();
        args.extend(["--patch", "--unified=3", "--", file.path.as_str()]);
        if let Some(old) = &file.old_path {
            args.push(old);
        }
        let data = git::readonly_prefix(root, &args, LIMIT + 1)?;
        let mut patch = String::from_utf8_lossy(&data[..data.len().min(LIMIT)]).into_owned();
        if data.len() > LIMIT {
            patch.push_str("\n… 历史差异已截断（128 KiB）");
        }
        Ok(patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;
    fn git(path: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    #[test]
    fn root_rename_merge_and_literal_paths() {
        let temp = tempdir().unwrap();
        let p = temp.path();
        let run = |a: &[&str]| git(p, a);
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Tester"]);
        run(&["config", "user.email", "test@example.org"]);
        assert!(recent(p).unwrap().1.is_empty());
        let name = "a*\n\t中.rs";
        fs::write(p.join(name), "root content\n").unwrap();
        fs::write(p.join("aOTHER\n\t中.rs"), "other content\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "root"]);
        run(&["switch", "-c", "side"]);
        run(&["mv", name, "new name"]);
        run(&["commit", "-m", "rename"]);
        run(&["switch", "main"]);
        fs::write(p.join("main"), "main only\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "ours"]);
        run(&["merge", "--no-ff", "side", "-m", "merge"]);
        run(&["config", "diff.external", "false"]);
        run(&["config", "diff.demo.textconv", "false"]);
        fs::write(p.join(".gitattributes"), "* diff=demo\n").unwrap();
        fs::create_dir(p.join("nested")).unwrap();
        let (root, log) = recent(&p.join("nested")).unwrap();
        assert_eq!(log.len(), 4);
        let merge = &log[0];
        assert_eq!(merge.parent_count(), 2);
        let files = merge.files(&root).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].old_path.as_deref(), Some(name));
        assert!(
            merge
                .patch(&root, &files[0])
                .unwrap()
                .contains("rename to new name")
        );
        let initial = &log[3];
        assert_eq!(initial.parent_count(), 0);
        let files = initial.files(&root).unwrap();
        assert_eq!(files.len(), 2);
        let diff = initial
            .patch(&root, files.iter().find(|f| f.path == name).unwrap())
            .unwrap();
        assert!(diff.contains("+root content"));
        assert!(!diff.contains("other content"));
    }
    #[test]
    fn historical_patch_does_not_read_working_copy_and_is_bounded() {
        let temp = tempdir().unwrap();
        let p = temp.path();
        git(p, &["init", "-b", "main"]);
        fs::write(p.join("file"), "object\n".repeat(30000)).unwrap();
        git(p, &["add", "."]);
        git(
            p,
            &[
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.org",
                "commit",
                "-m",
                "large",
            ],
        );
        let (root, commits) = recent(p).unwrap();
        let c = &commits[0];
        fs::write(p.join("file"), "working copy").unwrap();
        let patch = c.patch(&root, &c.files(&root).unwrap()[0]).unwrap();
        assert!(!patch.contains("working copy"));
        assert!(patch.contains("+object"));
        assert!(patch.contains("已截断"));
        assert!(patch.len() < LIMIT + 100);
    }
}
