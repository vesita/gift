//! 只读工作树变更。列表与补丁各自查询当前 Git，避免缓存文件内容。
use crate::{GiftError, GiftResult, git};
use rustix::fs::{Mode, OFlags, open, openat};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

const LIMIT: usize = 128 * 1024;
const TRUNCATED: &str = "\n… 补丁已截断（128 KiB）\n";

#[derive(Debug)]
pub struct Snapshot {
    pub root: PathBuf,
    pub branch: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub layer: Layer,
    pub status: char,
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Conflict,
    Staged,
    Unstaged,
    Untracked,
}

fn malformed() -> GiftError {
    GiftError::Other("无法解析 Git 工作树状态，请刷新".into())
}

pub fn scan(dir: &Path) -> GiftResult<Snapshot> {
    let raw = git::raw_text(dir, &["rev-parse", "--show-toplevel"])?;
    let root = PathBuf::from(raw.strip_suffix('\n').ok_or_else(malformed)?);
    let status = git::raw_text(
        &root,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--no-ahead-behind",
            "--untracked-files=all",
            "--renames",
        ],
    )?;
    let mut records = status.split_terminator('\0');
    let mut branch = None;
    let mut changes = Vec::new();
    while let Some(record) = records.next() {
        if let Some(name) = record.strip_prefix("# branch.head ") {
            branch = Some(name.to_owned());
            continue;
        }
        let Some((kind, data)) = record.split_once(' ') else {
            return Err(malformed());
        };
        let count = match kind {
            "#" | "!" => continue,
            "?" => {
                changes.push(Change {
                    layer: Layer::Untracked,
                    status: '?',
                    path: data.into(),
                    old_path: None,
                });
                continue;
            }
            "1" => 8,
            "2" => 9,
            "u" => 10,
            _ => return Err(malformed()),
        };
        // v2 的最后一个字段可含空格、制表符和换行。重命名来源独占下一个 NUL 字段。
        let mut fields = data.splitn(count, ' ');
        let [x, y] = fields.next().ok_or_else(malformed)?.as_bytes() else {
            return Err(malformed());
        };
        let path = fields.nth(count - 2).ok_or_else(malformed)?;
        if kind == "u" {
            changes.push(Change {
                layer: Layer::Conflict,
                status: 'U',
                path: path.into(),
                old_path: None,
            });
            continue;
        }
        let old = if kind == "2" {
            Some(records.next().ok_or_else(malformed)?)
        } else {
            None
        };
        for (layer, status) in [(Layer::Staged, *x), (Layer::Unstaged, *y)] {
            if status != b'.' {
                let old_path = old
                    .filter(|_| matches!(status, b'R' | b'C'))
                    .map(PathBuf::from);
                changes.push(Change {
                    layer,
                    status: char::from(status),
                    path: path.into(),
                    old_path,
                });
            }
        }
    }
    changes.sort_by_key(|c| c.layer);
    Ok(Snapshot {
        root,
        branch: branch.ok_or_else(malformed)?,
        changes,
    })
}

fn relative(path: &Path) -> GiftResult<&str> {
    if path.as_os_str().is_empty() || !path.components().all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(GiftError::Other("变更路径必须位于工作树内".into()));
    }
    path.to_str()
        .ok_or_else(|| GiftError::GitUtf8("变更路径不是 UTF-8".into()))
}

pub fn patch(root: &Path, change: &Change) -> GiftResult<String> {
    let path = relative(&change.path)?;
    let mut args = vec![
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--find-renames",
        "--submodule=short",
        "--unified=3",
    ];
    match change.layer {
        Layer::Staged => args.push("--cached"),
        Layer::Conflict => args.push("--cc"),
        Layer::Unstaged => {}
        Layer::Untracked => return untracked(root, path),
    }
    args.extend(["--", path]);
    if let Some(old) = &change.old_path {
        args.push(relative(old)?);
    }
    let data = git::readonly_prefix(root, &args, LIMIT + 1)?;
    if data.is_empty() {
        return Ok("当前没有可显示的差异，请刷新变更列表".into());
    }
    Ok(bounded(String::from_utf8_lossy(&data).into_owned()))
}

fn bounded(mut text: String) -> String {
    if text.len() > LIMIT {
        let mut end = LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str(TRUNCATED);
    }
    text
}

// 逐级相对目录描述符打开，避免状态扫描后父目录或文件被替换为符号链接。
pub(crate) fn regular_file(root: &Path, path: &Path) -> std::io::Result<File> {
    let flags =
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY;
    let mut parent = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let mut parts = path.iter().peekable();
    while let Some(name) = parts.next() {
        if parts.peek().is_some() {
            parent = openat(&parent, name, flags | OFlags::DIRECTORY, Mode::empty())?;
            continue;
        }
        let stat = rustix::fs::statat(&parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)?;
        if rustix::fs::FileType::from_raw_mode(stat.st_mode) == rustix::fs::FileType::RegularFile {
            let file = File::from(openat(&parent, name, flags, Mode::empty())?);
            if file.metadata()?.is_file() {
                return Ok(file);
            }
        }
    }
    Err(std::io::Error::other("仅预览普通文件"))
}

fn untracked(root: &Path, path: &str) -> GiftResult<String> {
    let mut data = Vec::new();
    regular_file(root, Path::new(path))
        .and_then(|f| f.take((LIMIT + 1) as u64).read_to_end(&mut data))
        .map_err(|e| GiftError::io(root.join(path), e))?;
    if data.is_empty() {
        return Ok("新增空文件".into());
    }
    let text = match std::str::from_utf8(&data) {
        Ok(text) if !data.contains(&0) => text,
        Err(e) if data.len() > LIMIT && !data.contains(&0) && e.error_len().is_none() => {
            std::str::from_utf8(&data[..e.valid_up_to()]).map_err(|_| malformed())?
        }
        _ => return Ok("二进制或非 UTF-8 文件，已跳过预览".into()),
    };
    let path = path
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    let mut result = format!(
        "--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        text.lines().count()
    );
    for line in text.split_inclusive('\n') {
        result.push('+');
        result.push_str(line);
        if result.len() > LIMIT {
            break;
        }
    }
    if !text.ends_with('\n') {
        result.push_str("\n\\ No newline at end of file\n");
    }
    Ok(bounded(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};
    use tempfile::TempDir;

    fn repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        let p = dir.path();
        for args in [
            ["init", "-b", "main"],
            ["config", "user.name", "Test"],
            ["config", "user.email", "user@example.test"],
            ["config", "commit.gpgsign", "false"],
        ] {
            git::run_ok(p, &args).unwrap();
        }
        for name in ["old\tname", "*.rs", "other.rs", "foo"] {
            fs::write(p.join(name), format!("original {name}\n")).unwrap();
        }
        git::run_ok(p, &["add", "."]).unwrap();
        git::run_ok(p, &["commit", "-m", "start"]).unwrap();
        dir
    }

    #[test]
    fn split_rename_literal_paths_disabled_drivers_and_index_unchanged() {
        let tmp = repo();
        let p = tmp.path();
        let name = "新\nname";
        git::run_ok(p, &["mv", "old\tname", name]).unwrap();
        fs::write(p.join(name), "edited\n").unwrap();
        fs::write(p.join("*.rs"), "staged\n").unwrap();
        git::run_ok(p, &["--literal-pathspecs", "add", "--", "*.rs"]).unwrap();
        fs::write(p.join("*.rs"), "unstaged\n").unwrap();
        fs::write(p.join("other.rs"), "not this one\n").unwrap();
        fs::create_dir(p.join("src")).unwrap();
        fs::write(p.join("src/  :file\n"), "new line\nlast").unwrap();
        fs::write(p.join(".git/info/attributes"), "*.rs diff=test\n").unwrap();
        for key in ["diff.external", "diff.test.command", "diff.test.textconv"] {
            git::run_ok(p, &["config", key, "false"]).unwrap();
        }
        let before = fs::read(p.join(".git/index")).unwrap();
        let s = scan(&p.join("src")).unwrap();
        assert_eq!(s.root, p.canonicalize().unwrap());
        assert_eq!(s.branch, "main");
        assert_eq!(s.changes.len(), 6);
        let row = |layer: Layer, path: &str| {
            s.changes
                .iter()
                .find(|c| c.layer == layer && c.path == Path::new(path))
                .unwrap()
        };
        let rename = row(Layer::Staged, name);
        assert_eq!(rename.old_path.as_deref(), Some(Path::new("old\tname")));
        assert!(patch(p, rename).unwrap().contains("rename from"));
        let edit = row(Layer::Unstaged, name);
        assert_eq!(edit.old_path, None);
        assert!(patch(p, edit).unwrap().contains("+edited"));
        assert!(
            patch(p, row(Layer::Staged, "*.rs"))
                .unwrap()
                .contains("+staged")
        );
        let diff = patch(p, row(Layer::Unstaged, "*.rs")).unwrap();
        assert!(diff.contains("-staged\n+unstaged"));
        assert!(!diff.contains("not this one"));
        let add = patch(p, row(Layer::Untracked, "src/  :file\n")).unwrap();
        assert!(add.contains("@@ -0,0 +1,2 @@\n+new line\n+last"));
        assert_eq!(before, fs::read(p.join(".git/index")).unwrap());
    }

    #[test]
    fn conflict_is_one_combined_diff() {
        let tmp = repo();
        let p = tmp.path();
        git::run_ok(p, &["switch", "-c", "side"]).unwrap();
        for branch in ["side", "main"] {
            git::run_ok(p, &["switch", branch]).unwrap();
            fs::write(p.join("foo"), format!("{branch}\n")).unwrap();
            git::run_ok(p, &["commit", "-am", branch]).unwrap();
        }
        assert!(!git::run(p, &["merge", "side"]).unwrap().status.success());
        let s = scan(p).unwrap();
        assert_eq!(s.changes.len(), 1);
        assert_eq!(s.changes[0].layer, Layer::Conflict);
        assert!(patch(p, &s.changes[0]).unwrap().contains("@@@"));
    }

    #[test]
    fn untracked_refuses_links_special_files_and_escape() {
        let tmp = repo();
        let p = tmp.path();
        symlink("foo", p.join("link")).unwrap();
        symlink(".", p.join("parent")).unwrap();
        rustix::fs::mkfifoat(rustix::fs::CWD, p.join("pipe"), Mode::RUSR).unwrap();
        let preview = |name: &str| {
            patch(
                p,
                &Change {
                    layer: Layer::Untracked,
                    status: '?',
                    path: name.into(),
                    old_path: None,
                },
            )
        };
        for name in ["link", "parent/foo", "pipe", "../foo", "/etc/passwd"] {
            assert!(preview(name).is_err());
        }
        fs::write(p.join("data"), [1, 0, 3]).unwrap();
        assert!(preview("data").unwrap().contains("二进制"));
    }

    #[test]
    fn patch_limits_apply_to_tracked_and_untracked_files() {
        let tmp = repo();
        let p = tmp.path();
        for name in ["foo", "new"] {
            fs::write(p.join(name), "中文\n".repeat(LIMIT)).unwrap();
        }
        let s = scan(p).unwrap();
        assert_eq!(s.changes.len(), 2);
        for c in s.changes {
            let text = patch(p, &c).unwrap();
            assert!(text.ends_with(TRUNCATED));
            assert!(text.len() <= LIMIT + TRUNCATED.len());
        }
    }
}
