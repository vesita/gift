//! 本地分支的两端树比较。打开时固定对象，后续选择和补丁均使用同一批对象 ID。
use crate::{GiftError, GiftResult, git, history::File};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Tip {
    name: String,
    oid: String,
}
impl Tip {
    fn new(name: &str, oid: &str) -> GiftResult<Self> {
        if name.is_empty()
            || !matches!(oid.len(), 40 | 64)
            || !oid.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        Ok(Self {
            name: name.into(),
            oid: oid.into(),
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn short(&self) -> &str {
        &self.oid[..10]
    }
}
fn invalid() -> GiftError {
    GiftError::Other("分支记录无效，请刷新".into())
}

pub struct Branches {
    root: PathBuf,
    pub head: Tip,
    pub local: Vec<Tip>,
}
impl Branches {
    pub fn read(dir: &Path) -> GiftResult<Self> {
        let path = git::raw_text(dir, &["rev-parse", "--show-toplevel"])?;
        let root = PathBuf::from(path.strip_suffix('\n').ok_or_else(invalid)?);
        let read_head = || {
            git::run_readonly(
                &root,
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            )
        };
        let head = read_head()?;
        if head.status.code() == Some(1) {
            return Err(GiftError::Other("HEAD 尚无可用提交".into()));
        }
        if !head.status.success() {
            return Err(git::git_failure(&root, &["rev-parse", "HEAD"], &head));
        }
        let oid = std::str::from_utf8(&head.stdout)
            .map_err(|_| invalid())?
            .trim_end();
        let text = git::text(
            &root,
            &[
                "for-each-ref",
                "--sort=refname",
                "--format=%(objectname)%00%(refname:strip=2)",
                "refs/heads/",
            ],
        )?;
        let local = text
            .lines()
            .map(|line| {
                let (oid, name) = line.split_once('\0').ok_or_else(invalid)?;
                Tip::new(name, oid)
            })
            .collect::<GiftResult<Vec<_>>>()?;
        let end = read_head()?;
        if !end.status.success() || head.stdout != end.stdout {
            return Err(GiftError::Other("读取期间 HEAD 已变化，请刷新".into()));
        }
        Ok(Self {
            head: Tip::new("HEAD", oid)?,
            local,
            root,
        })
    }
    pub fn initial_base(&self) -> usize {
        self.local
            .iter()
            .position(|tip| tip.oid != self.head.oid)
            .unwrap_or(0)
    }
    pub fn pair(&self, base: &Tip, target: &Tip) -> Pair {
        Pair {
            root: self.root.clone(),
            base: base.oid.clone(),
            target: target.oid.clone(),
        }
    }
}
#[derive(Clone)]
pub struct Pair {
    root: PathBuf,
    base: String,
    target: String,
}
impl Pair {
    fn diff(&self) -> crate::history::TreeDiff<'_> {
        crate::history::TreeDiff {
            base: Some(&self.base),
            target: &self.target,
        }
    }
    pub fn files(&self) -> GiftResult<Vec<File>> {
        self.diff().files(&self.root)
    }
    pub fn patch(&self, file: &File) -> GiftResult<String> {
        self.diff().patch(&self.root, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command};
    fn git(path: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    #[test]
    fn compares_tips_without_index_or_merge_base_and_pins_both_refs() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        git(p, &["init", "-b", "main"]);
        assert!(Branches::read(p).is_err());
        git(p, &["commit", "--allow-empty", "-m", "root"]);
        git(p, &["switch", "-c", "feature/test"]);
        fs::write(p.join("gone"), "base only\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "side"]);
        git(p, &["switch", "main"]);
        fs::create_dir(p.join("dir")).unwrap();
        let special = "dir/中文*\nfile";
        fs::write(p.join(special), "target only\n").unwrap();
        fs::write(p.join("dir/中文other\nfile"), "wrong\n").unwrap();
        git(p, &["add", "."]);
        git(p, &["commit", "-m", "main"]);
        let refs = Branches::read(&p.join("dir")).unwrap();
        let base = &refs.local[refs.initial_base()];
        assert_eq!(base.name(), "feature/test");
        let pair = refs.pair(base, &refs.head);
        let files = pair.files().unwrap();
        assert_eq!(files.len(), 3);
        assert!(files.iter().any(|f| f.path == "gone" && f.status == "D"));
        git(p, &["branch", "-f", "feature/test", "HEAD"]);
        fs::write(p.join(special), "later\n").unwrap();
        git(p, &["commit", "-am", "new HEAD"]);
        fs::write(p.join(special), "staged\n").unwrap();
        git(p, &["add", "."]);
        fs::write(p.join(special), "dirty\n").unwrap();
        git(p, &["config", "diff.external", "false"]);
        git(p, &["config", "diff.block.textconv", "false"]);
        fs::write(p.join(".gitattributes"), "* diff=block\n").unwrap();
        let index = fs::read(p.join(".git/index")).unwrap();
        let patch = pair
            .patch(files.iter().find(|f| f.path == special).unwrap())
            .unwrap();
        assert!(patch.contains("+target only"), "{patch}");
        assert!(!patch.contains("wrong"));
        assert_eq!(pair.files().unwrap().len(), 3);
        assert_eq!(fs::read(p.join(".git/index")).unwrap(), index);
        let new = Branches::read(p).unwrap();
        assert_eq!(new.pair(&new.local[0], &new.head).files().unwrap().len(), 1);
        assert!(
            new.pair(&new.local[0], &new.local[0])
                .files()
                .unwrap()
                .is_empty()
        );
    }
}
