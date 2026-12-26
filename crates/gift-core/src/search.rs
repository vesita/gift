//! 工作树内的路径和字面文本检索。候选来自 Git，内容从当前工作目录读取。
use crate::{GiftError, GiftResult, git, scm};
use std::{
    io::Read,
    path::{Component, Path, PathBuf},
};

const LIST_BYTES: usize = 8 * 1024 * 1024;
const FILE_BYTES: usize = 1024 * 1024;
pub const LIMIT: usize = 500;

#[derive(Debug)]
pub struct Hit {
    pub relative: PathBuf,
    pub line: usize,
    pub excerpt: String,
}

#[derive(Default, Debug)]
pub struct Matches {
    pub hits: Vec<Hit>,
    pub truncated: bool,
    pub skipped: usize,
}

#[derive(Clone, Copy)]
pub enum Query<'a> {
    Path(&'a str),
    Text(&'a str),
}

fn verify(root: &Path, branch: Option<&str>) -> GiftResult<()> {
    if !root.is_absolute()
        || root.canonicalize().map_err(|e| GiftError::io(root, e))? != root
        || !root.join(".git").exists()
    {
        return Err(GiftError::Other("目录不是工作树根".into()));
    }
    let top = git::raw_text(root, &["rev-parse", "--show-toplevel"])?;
    if top.strip_suffix('\n').map(Path::new) != Some(root) {
        return Err(GiftError::Other("工作树根目录不匹配".into()));
    }
    if let Some(expected) = branch
        && git::text(root, &["symbolic-ref", "--quiet", "HEAD"])?
            != format!("refs/heads/{expected}")
    {
        return Err(GiftError::Other(format!("工作树分支与 {expected} 不符")));
    }
    Ok(())
}

fn excerpt(line: &str, at: usize) -> String {
    let start = line[..at]
        .char_indices()
        .rev()
        .nth(23)
        .map_or(0, |(i, _)| i);
    let mut text = if start > 0 {
        String::from("…")
    } else {
        String::new()
    };
    text.extend(line[start..].chars().take(160));
    text
}

/// 取消时调用方丢弃整个结果。每个文件最多读取 1 MiB 加一个截断检测字节。
pub fn search(
    root: &Path,
    branch: Option<&str>,
    query: Query<'_>,
    cancelled: impl Fn() -> bool,
) -> GiftResult<Matches> {
    let mut result = Matches::default();
    if cancelled() || matches!(query, Query::Text("")) {
        return Ok(result);
    }
    verify(root, branch)?;
    let mut data = git::readonly_prefix(
        root,
        &[
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
            "-z",
        ],
        LIST_BYTES + 1,
    )?;
    if data.len() > LIST_BYTES {
        result.truncated = true;
        data.truncate(
            data[..LIST_BYTES]
                .iter()
                .rposition(|&b| b == 0)
                .map_or(0, |i| i + 1),
        );
    }
    let files = std::str::from_utf8(&data).map_err(|e| GiftError::GitUtf8(e.to_string()))?;
    let filter = match query {
        Query::Path(s) => Some(s.to_lowercase()),
        Query::Text(_) => None,
    };
    let mut buffer = Vec::new();
    'paths: for name in files.split_terminator('\0') {
        if cancelled() {
            return Ok(Matches::default());
        }
        if let Some(filter) = &filter
            && !name.to_lowercase().contains(filter)
        {
            continue;
        }
        let path = Path::new(name);
        if name.is_empty() || !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(GiftError::Other("工作树文件路径无效".into()));
        }
        let Ok(file) = scm::regular_file(root, path) else {
            result.skipped += 1;
            continue;
        };
        match query {
            Query::Path(_) => result.hits.push(Hit {
                relative: path.into(),
                line: 1,
                excerpt: String::new(),
            }),
            Query::Text(needle) => {
                buffer.clear();
                if file.metadata().is_ok_and(|m| m.len() > FILE_BYTES as u64)
                    || file
                        .take(FILE_BYTES as u64 + 1)
                        .read_to_end(&mut buffer)
                        .is_err()
                    || buffer.len() > FILE_BYTES
                    || buffer.contains(&0)
                {
                    result.skipped += 1;
                    continue;
                }
                let Ok(body) = std::str::from_utf8(&buffer) else {
                    result.skipped += 1;
                    continue;
                };
                for (i, line) in body.lines().enumerate() {
                    if let Some(at) = line.find(needle) {
                        result.hits.push(Hit {
                            relative: path.into(),
                            line: i + 1,
                            excerpt: excerpt(line, at),
                        });
                        if result.hits.len() > LIMIT {
                            break 'paths;
                        }
                    }
                }
            }
        }
        if result.hits.len() > LIMIT {
            break;
        }
    }
    if result.hits.len() > LIMIT {
        result.hits.truncate(LIMIT);
        result.truncated = true;
    }
    verify(root, branch)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink, process::Command};
    fn git(root: &Path, args: &[&str]) {
        let o = Command::new("git")
            .current_dir(root)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
    }
    #[test]
    fn tracked_untracked_ignored_special_names_and_replaced_parents() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().canonicalize().unwrap();
        let root = p.join("repo");
        fs::create_dir_all(root.join("dir")).unwrap();
        git(&root, &["init", "-b", "main"]);
        let special = "中文\nTest.rs";
        fs::write(root.join(special), "old").unwrap();
        fs::write(root.join("dir/file"), "outside").unwrap();
        git(&root, &["add", "."]);
        let index = fs::read(root.join(".git/index")).unwrap();
        fs::write(root.join(special), "needle\r\n字面.* 字面.*\r\n").unwrap();
        fs::write(root.join("new.rs"), "字面.*\n").unwrap();
        fs::write(root.join(".gitignore"), "ignore\n").unwrap();
        fs::write(root.join("ignore"), "字面.*").unwrap();
        fs::write(root.join("binary"), "字面.*\0").unwrap();
        fs::rename(root.join("dir"), p.join("outside")).unwrap();
        fs::write(p.join("outside/file"), "字面.*").unwrap();
        symlink(p.join("outside"), root.join("dir")).unwrap();
        symlink(p.join("outside/file"), root.join("link")).unwrap();
        let result = search(&root, Some("main"), Query::Text("字面.*"), || false).unwrap();
        assert_eq!(result.hits.len(), 2);
        assert!(
            result
                .hits
                .iter()
                .any(|h| h.relative == Path::new(special) && h.line == 2)
        );
        assert_eq!(
            search(&root, None, Query::Path("TEST.RS"), || false)
                .unwrap()
                .hits
                .len(),
            1
        );
        for name in ["dir/file", "link", "ignore/"] {
            assert!(
                search(&root, None, Query::Path(name), || false)
                    .unwrap()
                    .hits
                    .is_empty()
            );
        }
        assert!(search(&root, Some("other"), Query::Path(""), || false).is_err());
        assert!(search(&root.join(".git"), None, Query::Path(""), || false).is_err());
        assert_eq!(index, fs::read(root.join(".git/index")).unwrap());
    }
    #[test]
    fn bounds_and_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git(&root, &["init", "-b", "main"]);
        fs::write(root.join("huge"), vec![b'a'; FILE_BYTES + 1]).unwrap();
        fs::write(root.join("many"), "a\n".repeat(LIMIT + 5)).unwrap();
        let r = search(&root, None, Query::Text("a"), || false).unwrap();
        assert!(r.truncated);
        assert_eq!(r.hits.len(), LIMIT);
        assert_eq!(r.skipped, 1);
        assert!(
            search(&root, None, Query::Text("A"), || false)
                .unwrap()
                .hits
                .is_empty()
        );
        assert!(
            search(&root, None, Query::Path(""), || true)
                .unwrap()
                .hits
                .is_empty()
        );
    }
}
