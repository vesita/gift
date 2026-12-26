//! 单文件索引变更。选择补丁时取证，确认后重新核验，不写工作目录。
use crate::{
    GiftError, GiftResult, git,
    scm::{self, Change, Layer},
};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};
mod hunk;

fn reject(message: &str) -> GiftError {
    GiftError::Other(message.into())
}
fn stale() -> GiftError {
    reject("工作树或文件已变化，请刷新并重新确认")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp(u64, u64, i64, i64, u64);
impl Stamp {
    fn file(path: &Path) -> GiftResult<Option<Self>> {
        match path.symlink_metadata() {
            Ok(m) if m.is_file() => Ok(Some(Self(
                m.dev(),
                m.ino(),
                m.ctime(),
                m.ctime_nsec(),
                m.len(),
            ))),
            Ok(_) => Err(reject("仅支持普通文件")),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(GiftError::io(path, e)),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct State {
    root_id: (u64, u64),
    admin: PathBuf,
    head: Option<String>,
    index: Option<Stamp>,
    file: Option<Stamp>,
}
impl State {
    fn read(root: &Path, change: &Change) -> GiftResult<Self> {
        if !root.is_absolute()
            || root.canonicalize().map_err(|_| stale())? != root
            || !root.join(".git").exists()
        {
            return Err(stale());
        }
        let m = fs::metadata(root).map_err(|_| stale())?;
        let raw = git::raw_text(root, &["rev-parse", "--absolute-git-dir"])?;
        let admin = PathBuf::from(raw.strip_suffix('\n').ok_or_else(stale)?);
        let index = Stamp::file(&admin.join("index"))?;
        let result = git::run_readonly(root, &["rev-parse", "--verify", "--quiet", "HEAD"])?;
        let head = match result.status.code() {
            Some(0) => Some(String::from_utf8(result.stdout).map_err(|_| stale())?),
            Some(1) => None,
            _ => return Err(stale()),
        };
        let mut path = root.to_owned();
        for component in change.path.components() {
            let Component::Normal(name) = component else {
                return Err(stale());
            };
            if name == ".git" {
                return Err(stale());
            }
            path.push(name);
            if path != root.join(&change.path) {
                match path.symlink_metadata() {
                    Ok(m) if m.is_dir() && !path.join(".git").exists() => {}
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    _ => return Err(stale()),
                }
            }
        }
        let file = Stamp::file(&path)?;
        if file.is_none() != (change.status == 'D') {
            return Err(stale());
        }
        Ok(Self {
            root_id: (m.dev(), m.ino()),
            admin,
            head,
            index,
            file,
        })
    }
}

#[derive(Debug)]
pub struct Selection {
    root: PathBuf,
    branch: String,
    change: Change,
    state: State,
    preview: Option<String>,
}
impl Selection {
    pub fn capture(root: &Path, branch: &str, change: &Change) -> GiftResult<Self> {
        if !matches!(
            (change.layer, change.status),
            (Layer::Staged, 'M' | 'A' | 'D')
                | (Layer::Unstaged, 'M' | 'D')
                | (Layer::Untracked, '?')
        ) || change.old_path.is_some()
        {
            return Err(reject("冲突、重命名或特殊变更请用 Git 处理"));
        }
        let state = State::read(root, change)?;
        Ok(Self {
            root: root.to_owned(),
            branch: branch.to_owned(),
            change: change.clone(),
            state,
            preview: None,
        })
    }
    fn check(&self, after: bool, hunk: bool) -> GiftResult<()> {
        if crate::controller::operation_state(&self.root).is_some() {
            return Err(reject("Git 操作进行中，请先完成或中止该操作"));
        }
        let snapshot = scm::scan(&self.root)?;
        if snapshot.root != self.root
            || snapshot.branch != self.branch
            || snapshot.branch == "(detached)"
        {
            return Err(stale());
        }
        if snapshot.changes.iter().any(|c| c.layer == Layer::Conflict) {
            return Err(reject("存在冲突，请先用 Git 处理"));
        }
        let p = &self.change.path;
        let mut related = snapshot.changes.iter().filter(|c| {
            c.path.starts_with(p)
                || p.starts_with(&c.path)
                || c.old_path
                    .as_ref()
                    .is_some_and(|old| old.starts_with(p) || p.starts_with(old))
        });
        if hunk {
            let mut found = false;
            for c in related {
                if c.path != *p
                    || c.old_path.is_some()
                    || c.status != 'M'
                    || !matches!(c.layer, Layer::Staged | Layer::Unstaged)
                {
                    return Err(reject("变更块仅支持普通文本文件的修改"));
                }
                found |= c == &self.change;
            }
            if !after && !found {
                return Err(stale());
            }
        } else {
            let one = related.next().ok_or_else(stale)?;
            if related.next().is_some() || one.old_path.is_some() {
                return Err(reject("部分暂存、重命名或路径重叠，请用 Git 处理"));
            }
            if after {
                let expected = match (self.change.layer, self.change.status) {
                    (Layer::Staged, 'A') => (Layer::Untracked, '?'),
                    (Layer::Staged, s) => (Layer::Unstaged, s),
                    (Layer::Untracked, _) => (Layer::Staged, 'A'),
                    (_, s) => (Layer::Staged, s),
                };
                if one.path != *p || (one.layer, one.status) != expected {
                    return Err(stale());
                }
            } else if one != &self.change {
                return Err(stale());
            }
        }
        let mut state = State::read(&self.root, &self.change)?;
        if after {
            state.index = self.state.index.clone();
        }
        if self.state != state {
            return Err(stale());
        }
        Ok(())
    }
    fn check_filter(&self, path: &str) -> GiftResult<()> {
        let attrs = git::raw_text(&self.root, &["check-attr", "-z", "filter", "--", path])?;
        let mut fields = attrs.split_terminator('\0');
        if fields.next() != Some(path)
            || fields.next() != Some("filter")
            || !matches!(fields.next(), Some("unset" | "unspecified"))
            || fields.next().is_some()
        {
            return Err(reject("文件配置了 Git 过滤器，请用 Git 处理"));
        }
        Ok(())
    }
    pub fn apply(self) -> GiftResult<()> {
        let path = self.change.path.to_str().ok_or_else(stale)?;
        if self.change.status == 'D' {
            let source = if self.change.layer == Layer::Staged {
                git::raw_text(
                    &self.root,
                    &["--literal-pathspecs", "ls-tree", "-z", "HEAD", "--", path],
                )?
            } else {
                git::raw_text(
                    &self.root,
                    &["--literal-pathspecs", "ls-files", "-s", "-z", "--", path],
                )?
            };
            if !(source.starts_with("100644 ") || source.starts_with("100755 "))
                || !source.ends_with(&format!("\t{path}\0"))
                || source.split_terminator('\0').count() != 1
            {
                return Err(reject("仅支持删除普通文件"));
            }
        }
        self.check_filter(path)?;
        let mut args = vec![
            "--literal-pathspecs",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
        ];
        match (self.change.layer, self.change.status) {
            (Layer::Staged, 'A') => args.extend(["rm", "--cached", "--", path]),
            (Layer::Staged, _) => args.extend([
                "restore",
                "--staged",
                "--source",
                self.state.head.as_ref().ok_or_else(stale)?.trim(),
                "--",
                path,
            ]),
            (_, 'D') => args.extend(["update-index", "--remove", "--", path]),
            _ => args.extend(["update-index", "--add", "--", path]),
        }
        self.check(false, false)?;
        git::run_ok_local(&self.root, &args)?;
        self.check(true, false)
            .map_err(|e| reject(&format!("索引命令已执行，请核对结果 · {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::{TempDir, tempdir};
    fn git(root: &Path, args: &[&str]) {
        let mut cmd = vec![
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "core.hooksPath=/dev/null",
        ];
        cmd.extend(args);
        git::run_ok(root, &cmd).unwrap();
    }
    fn repo() -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-b", "main"]);
        fs::write(root.join("file"), "initial").unwrap();
        git(&root, &["add", "file"]);
        git(&root, &["commit", "-m", "initial"]);
        (tmp, root)
    }
    fn select(root: &Path, file: &str) -> Selection {
        let s = scm::scan(root).unwrap();
        Selection::capture(
            &s.root,
            &s.branch,
            s.changes
                .iter()
                .find(|c| c.path == Path::new(file))
                .unwrap(),
        )
        .unwrap()
    }
    #[test]
    fn only_literal_path_changed_and_worktree_preserved() {
        let (_tmp, p) = repo();
        let special = ":(glob)*\n.rs";
        for name in [special, "other.rs", "file"] {
            fs::write(p.join(name), "current").unwrap();
        }
        for path in [special, "file"] {
            select(&p, path).apply().unwrap();
            assert_eq!(
                git::raw_text(&p, &["diff", "--cached", "--name-only", "-z"]).unwrap(),
                format!("{path}\0")
            );
            select(&p, path).apply().unwrap();
            assert_eq!(fs::read_to_string(p.join(path)).unwrap(), "current");
            assert!(
                git::raw_text(&p, &["diff", "--cached", "--name-only"])
                    .unwrap()
                    .is_empty()
            );
        }
        fs::remove_file(p.join("file")).unwrap();
        for _ in 0..2 {
            select(&p, "file").apply().unwrap();
            assert!(!p.join("file").exists());
        }
    }
    #[test]
    fn reject_stale_partial_renamed_and_filtered_files() {
        let (_tmp, p) = repo();
        let file = p.join("file");
        fs::write(&file, "changed").unwrap();
        let before = select(&p, "file");
        fs::write(&file, "changed again").unwrap();
        assert!(before.apply().is_err());
        let before = select(&p, "file");
        git(&p, &["switch", "-c", "other"]);
        assert!(before.apply().is_err());
        let before = select(&p, "file");
        fs::rename(&file, p.join("copy")).unwrap();
        fs::create_dir(&file).unwrap();
        fs::write(file.join("child"), "new").unwrap();
        assert!(before.apply().is_err());
        assert!(
            git::raw_text(&p, &["diff", "--cached", "--name-only"])
                .unwrap()
                .is_empty()
        );
        fs::write(p.join(".gitattributes"), "copy filter=abc\n").unwrap();
        assert!(
            select(&p, "copy")
                .apply()
                .unwrap_err()
                .to_string()
                .contains("过滤器")
        );
    }
    #[test]
    fn merge_in_progress_and_unmerged_entries_block_unrelated_file() {
        let (_tmp, p) = repo();
        for branch in ["other", "main"] {
            if branch == "other" {
                git(&p, &["switch", "-c", branch]);
            } else {
                git(&p, &["switch", branch]);
            }
            fs::write(p.join("file"), branch).unwrap();
            git(&p, &["commit", "-am", branch]);
        }
        let result = git::run(
            &p,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "-c",
                "core.hooksPath=/dev/null",
                "merge",
                "other",
            ],
        )
        .unwrap();
        assert!(!result.status.success());
        assert!(p.join(".git/MERGE_HEAD").is_file());
        fs::write(p.join("unrelated"), "new").unwrap();
        let attempt = select(&p, "unrelated");
        let before = fs::read(p.join(".git/index")).unwrap();
        assert!(attempt.apply().unwrap_err().to_string().contains("进行中"));
        git(&p, &["merge", "--quit"]);
        assert!(
            select(&p, "unrelated")
                .apply()
                .unwrap_err()
                .to_string()
                .contains("冲突")
        );
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), before);
    }
    #[test]
    fn mixed_index_and_rename_cannot_be_overwritten() {
        let (_tmp, p) = repo();
        let file = p.join("file");
        fs::write(&file, "partial").unwrap();
        git(&p, &["add", "file"]);
        fs::write(&file, "different").unwrap();
        let s = scm::scan(&p).unwrap();
        assert_eq!(s.changes.len(), 2);
        for c in &s.changes {
            assert!(Selection::capture(&p, "main", c).unwrap().apply().is_err());
        }
        assert_eq!(git::raw_text(&p, &["show", ":file"]).unwrap(), "partial");
        let (_tmp, p) = repo();
        git(&p, &["mv", "file", "renamed"]);
        assert!(Selection::capture(&p, "main", &scm::scan(&p).unwrap().changes[0]).is_err());
    }
}
