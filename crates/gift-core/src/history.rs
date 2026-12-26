//! 本地提交历史。文件和补丁始终使用日志中的对象 ID，不再解析活动分支。
use crate::{GiftError, GiftResult, git};
use std::path::{Path, PathBuf};

pub const RECENT: usize = 100;
const LIMIT: usize = 128 * 1024;

#[derive(Clone, Debug)]
pub struct Commit {
    oid: String,
    parents: String,
    followed: Option<File>,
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

#[derive(Clone, Debug)]
pub enum Scope {
    Recent(PathBuf),
    File(PathBuf),
    Commit(PathBuf, String),
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn recent(dir: &Path) -> GiftResult<(PathBuf, Vec<Commit>)> {
    Scope::Recent(dir.into()).load()
}

impl Scope {
    pub fn load(&self) -> GiftResult<(PathBuf, Vec<Commit>)> {
        let dir = match self {
            Self::Recent(dir) | Self::Commit(dir, _) => dir,
            Self::File(file) => {
                if !file.is_absolute()
                    || !file.is_file()
                    || file.canonicalize().as_ref().ok() != Some(file)
                {
                    return Err(GiftError::Other(
                        "文件已移动或路径包含符号链接，请重新选择".into(),
                    ));
                }
                file.parent().ok_or_else(invalid)?
            }
        };
        let raw = git::raw_text(dir, &["rev-parse", "--show-toplevel"])?;
        let root = PathBuf::from(raw.strip_suffix('\n').ok_or_else(invalid)?);
        let (rev, count) = if let Self::Commit(_, oid) = self {
            if !valid_oid(oid) {
                return Err(GiftError::Other("需要完整提交 ID".into()));
            }
            (oid.as_str(), 1)
        } else {
            let head = git::run_readonly(&root, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
            if head.status.code() == Some(1)
                && git::run_readonly(&root, &["symbolic-ref", "-q", "HEAD"])?
                    .status
                    .success()
            {
                return Ok((root, Vec::new()));
            }
            ("HEAD", RECENT)
        };
        let limit = format!("--max-count={count}");
        let mut args = vec![
            "--literal-pathspecs",
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "--no-show-signature",
            "--no-decorate",
            "--no-color",
            "--no-notes",
            "--format=%H%x00%P%x00%as%x00%an%x00%s",
            "-z",
            &limit,
        ];
        if let Self::File(file) = self {
            let path = file
                .strip_prefix(&root)
                .ok()
                .and_then(Path::to_str)
                .ok_or_else(invalid)?;
            args.extend([
                "--follow",
                "--find-renames",
                "--name-status",
                "--no-relative",
                rev,
                "--",
                path,
            ]);
        } else {
            args.extend([rev, "--"]);
        }
        let text = git::raw_text(&root, &args)?;
        let mut fields = text.split_terminator('\0');
        let mut commits = Vec::new();
        while let Some(oid) = fields.next() {
            if !valid_oid(oid) {
                return Err(invalid());
            }
            let mut next = || fields.next().map(str::to_owned).ok_or_else(invalid);
            let mut commit = Commit {
                oid: oid.to_owned(),
                followed: None,
                parents: next()?,
                date: next()?,
                author: next()?,
                subject: next()?,
            };
            if matches!(self, Self::File(_)) {
                let status = fields.next().ok_or_else(invalid)?.trim_start_matches('\n');
                commit.followed = Some(File::read(status, &mut fields)?);
            }
            commits.push(commit);
        }
        if matches!(self, Self::Commit(..))
            && !commits
                .first()
                .is_some_and(|c| c.oid.eq_ignore_ascii_case(rev))
        {
            return Err(GiftError::Other("无法读取指定提交".into()));
        }
        Ok((root, commits))
    }
}

impl File {
    fn read<'a>(status: &str, fields: &mut impl Iterator<Item = &'a str>) -> GiftResult<Self> {
        let mut path = fields.next().ok_or_else(invalid)?;
        let old_path = if status.starts_with(['R', 'C']) {
            let old = path.to_owned();
            path = fields.next().ok_or_else(invalid)?;
            Some(old)
        } else {
            None
        };
        Ok(Self {
            status: status.into(),
            path: path.into(),
            old_path,
        })
    }
}

impl Commit {
    pub fn followed_file(&self) -> Option<&File> {
        self.followed.as_ref()
    }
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
        if let Some(file) = &self.followed {
            return Ok(vec![file.clone()]);
        }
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
            files.push(File::read(status, &mut fields)?);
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
        let (_, followed) = Scope::File(root.join("new name")).load().unwrap();
        assert_eq!(followed.len(), 2);
        let renamed = &followed[0];
        let file = &renamed.files(&root).unwrap()[0];
        assert_eq!(file.old_path.as_deref(), Some(name));
        assert!(
            renamed
                .patch(&root, file)
                .unwrap()
                .contains("rename to new name")
        );
        let files = followed[1].files(&root).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, name);
        assert_eq!(followed[1].patch(&root, &files[0]).unwrap(), diff);
        let (_, detail) = Scope::Commit(root.clone(), initial.oid.clone())
            .load()
            .unwrap();
        assert_eq!(detail.len(), 1);
        assert_eq!(detail[0].files(&root).unwrap().len(), 2);
        for bad in ["HEAD", "--all", initial.short(), &"f".repeat(40)] {
            assert!(Scope::Commit(root.clone(), bad.into()).load().is_err());
        }
    }
    #[test]
    fn old_commit_outside_recent_and_literal_file_filter() {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let run = |a: &[&str]| git(&root, a);
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Tester"]);
        run(&["config", "user.email", "test@example.org"]);
        let path = root.join(":(glob)*.rs");
        fs::write(&path, "original\n").unwrap();
        fs::write(root.join("second.rs"), "other\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial"]);
        let old = recent(&root).unwrap().1.remove(0);
        for _ in 0..RECENT {
            run(&["commit", "--allow-empty", "-m", "later"]);
        }
        let before = fs::read(root.join(".git/index")).unwrap();
        let recent = recent(&root).unwrap().1;
        assert_eq!(recent.len(), RECENT);
        assert!(recent.iter().all(|c| c.oid != old.oid));
        let (_, detail) = Scope::Commit(root.clone(), old.oid.clone()).load().unwrap();
        assert_eq!(detail[0].oid, old.oid);
        assert_eq!(detail[0].files(&root).unwrap().len(), 2);
        let (_, files) = Scope::File(path).load().unwrap();
        assert_eq!(files.len(), 1);
        let only = files[0].files(&root).unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].path, ":(glob)*.rs");
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), before);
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
