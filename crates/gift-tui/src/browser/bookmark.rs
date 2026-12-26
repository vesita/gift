use super::*;
use serde::{Deserialize, Serialize};
use std::path::Component;

const MAX_EXPANDED: usize = 64;
const MAX_PATH: usize = 4096;

// 只序列化导航位置。搜索词、源码与 Git 状态均留在进程中。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bookmark {
    directory: PathBuf,
    expanded: Vec<PathBuf>,
    tabs: Vec<Position>,
    selected: Option<Position>,
    focused: bool,
    hidden: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    path: PathBuf,
    top: usize,
    left: usize,
    mark: Option<usize>,
}

impl Position {
    fn bounded(mut self) -> Self {
        self.top = self.top.min(MAX_LINES - 1);
        self.left = self.left.min(MAX_CHARS * 2);
        self.mark = self.mark.filter(|n| *n < MAX_LINES);
        self
    }
    fn capture(
        root: &Path,
        path: &Path,
        top: usize,
        left: usize,
        mark: Option<usize>,
    ) -> Option<Self> {
        Some(
            Self {
                path: relative(root, path)?,
                top,
                left,
                mark,
            }
            .bounded(),
        )
    }
}

pub(super) struct Restored {
    directory: PathBuf,
    listing: Listing,
    tabs: Vec<FileTab>,
    selected: Option<Position>,
    focused: bool,
    hidden: bool,
}

fn allowed(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|s| s.len() <= MAX_PATH && !s.contains('\0'))
        && path
            .components()
            .all(|part| matches!(part,Component::Normal(name) if name!=".git" && name!=".gift"))
}
fn relative(root: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(root).ok()?;
    resolve(root, rel).map(|_| rel.to_owned())
}

// 只允许普通目录和文件。逐层检查，避免中间链接或嵌套工作树越过当前根。
fn resolve(root: &Path, relative: &Path) -> Option<(PathBuf, Kind)> {
    if !allowed(relative) {
        return None;
    }
    let mut path = root.to_owned();
    let mut kind = Kind::Directory;
    for part in relative {
        if kind != Kind::Directory {
            return None;
        }
        path.push(part);
        let meta = path.symlink_metadata().ok()?;
        if meta.is_file() {
            kind = Kind::File;
        } else if !meta.is_dir()
            || !matches!(path.join(".git").symlink_metadata(),Err(e) if e.kind()==io::ErrorKind::NotFound)
            || path.join(".gift/projects.toml").is_file()
        {
            return None;
        }
    }
    Some((path, kind))
}

impl Bookmark {
    pub(super) fn load(self, root: &Path) -> io::Result<Restored> {
        check_directory(root)?;
        let directory = resolve(root, &self.directory)
            .filter(|(_, k)| *k == Kind::Directory)
            .map_or_else(|| root.to_owned(), |(p, _)| p);
        let mut tree = listing(&directory)?;
        for rel in self.expanded.into_iter().take(MAX_EXPANDED) {
            if tree.entries.len() >= MAX_ENTRIES {
                break;
            }
            if let Some((path, Kind::Directory)) = resolve(root, &rel)
                && let Some(i) = tree
                    .entries
                    .iter()
                    .position(|e| e.path == path && e.kind == Kind::Directory && !e.expanded)
                && let Ok(children) = listing(&path)
                && children.scope == tree.scope
            {
                tree.insert_children(i, children);
            }
        }
        let mut tabs = Vec::<FileTab>::new();
        for pos in self.tabs.into_iter().take(MAX_TABS) {
            if let Some((path, Kind::File)) = resolve(root, &pos.path)
                && !tabs.iter().any(|t| t.path == path)
            {
                let pos = pos.bounded();
                tabs.push(FileTab {
                    path,
                    top: pos.top,
                    left: pos.left,
                    mark: pos.mark,
                    ..Default::default()
                });
            }
        }
        let selected = self.selected.and_then(|p| {
            let (path, _) = resolve(root, &p.path)?;
            Some(Position {
                path,
                ..p.bounded()
            })
        });
        Ok(Restored {
            directory,
            listing: tree,
            tabs,
            selected,
            focused: self.focused,
            hidden: self.hidden,
        })
    }
}

impl Browser {
    pub(crate) fn bookmark(&mut self, root: &Path) -> Option<Bookmark> {
        if !root.is_absolute()
            || check_directory(root).is_err()
            || self
                .listing
                .scope
                .as_deref()
                .is_some_and(|scope| scope != root)
        {
            return None;
        }
        let directory = relative(root, &self.dir)?;
        self.save_tab();
        let tabs = self
            .tabs
            .iter()
            .take(MAX_TABS)
            .filter_map(|t| Position::capture(root, &t.path, t.top, t.left, t.mark))
            .collect();
        let selected = self
            .current()
            .filter(|e| matches!(e.kind, Kind::Directory | Kind::File))
            .and_then(|e| Position::capture(root, &e.path, self.top, self.left, self.mark));
        let expanded = self
            .listing
            .entries
            .iter()
            .filter(|e| e.expanded)
            .filter_map(|e| relative(root, &e.path))
            .take(MAX_EXPANDED)
            .collect();
        Some(Bookmark {
            directory,
            expanded,
            tabs,
            selected,
            focused: self.focused,
            hidden: self.hidden,
        })
    }
    pub(crate) fn restore(root: PathBuf, mark: Bookmark) -> Self {
        let mut browser = Self::empty(root.clone());
        browser.loading_dir = true;
        browser.reader.request(Request::Restore(root, mark));
        browser
    }
    pub(super) fn apply_bookmark(&mut self, state: Restored) {
        self.dir = state.directory;
        self.listing = state.listing;
        self.tabs = state.tabs;
        self.hidden = state.hidden;
        self.refilter(state.selected.as_ref().map(|p| p.path.as_path()));
        if let Some(p) = state.selected
            && self
                .current()
                .is_some_and(|e| e.kind == Kind::File && e.path == p.path)
        {
            self.focused = state.focused;
            self.top = p.top;
            self.left = p.left;
            self.mark = p.mark;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, process::Command, time::Instant};
    use tempfile::{TempDir, tempdir};

    fn repo() -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        let path = tmp.path().canonicalize().unwrap().join("repo");
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        (tmp, path)
    }

    fn wait(browser: &mut Browser) {
        let end = Instant::now() + Duration::from_secs(5);
        while browser.busy() {
            assert!(Instant::now() < end);
            if !browser.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn round_trip_preserves_navigation_without_content_or_search() {
        let (_tmp, root) = repo();
        let src = root.join("src");
        fs::create_dir(&src).unwrap();
        let file = src.join("a 中.rs");
        fs::write(&file, "private source content\n".repeat(99)).unwrap();
        fs::write(root.join("b.rs"), "hello").unwrap();
        let mut b = Browser::new(root.clone());
        wait(&mut b);
        b.tree_right();
        wait(&mut b);
        b.jump(root.join("b.rs"), 1);
        wait(&mut b);
        b.jump(file.clone(), 1);
        wait(&mut b);
        b.goto_line(61).unwrap();
        b.search.query = "private search".into();
        b.filter = "private filter".into();
        b.left = 3;
        let json = serde_json::to_string(&b.bookmark(&root).unwrap()).unwrap();
        assert!(!json.contains("private") && !json.contains(root.to_str().unwrap()));
        let mut restored = Browser::restore(root, serde_json::from_str(&json).unwrap());
        assert!(restored.busy());
        wait(&mut restored);
        assert!(restored.focused);
        assert!(
            restored
                .listing
                .entries
                .iter()
                .any(|e| e.path == src && e.expanded)
        );
        assert_eq!(restored.current().unwrap().path, file);
        assert_eq!(restored.dir(), src);
        assert_eq!(
            (restored.top, restored.left, restored.mark),
            (b.top, 3, Some(60))
        );
        assert_eq!(restored.tabs.len(), 2);
        assert!(restored.search.query.is_empty() && restored.filter.is_empty());
        restored.switch_tab(false);
        wait(&mut restored);
        assert!(restored.current().unwrap().path.ends_with("b.rs"));
    }

    #[test]
    fn rejected_paths_and_extreme_offsets_do_not_escape_or_panic() {
        let (tmp, root) = repo();
        let outside = tmp.path().join("outside");
        fs::write(&outside, "secret").unwrap();
        symlink(&outside, root.join("alias")).unwrap();
        symlink(tmp.path(), root.join("link")).unwrap();
        let nested = root.join("inner");
        assert!(
            Command::new("git")
                .args(["init", "-q", "-b", "main"])
                .arg(&nested)
                .status()
                .unwrap()
                .success()
        );
        fs::write(nested.join("a"), "secret").unwrap();
        let bad = [
            "../outside",
            "alias",
            "link/outside",
            "inner/a",
            "missing",
            ".git/config",
            outside.to_str().unwrap(),
        ];
        let file = root.join("ok");
        fs::write(&file, "valid\n").unwrap();
        let pos = |s: &str| Position {
            path: s.into(),
            top: usize::MAX,
            left: usize::MAX,
            mark: Some(usize::MAX),
        };
        let mark = Bookmark {
            directory: "link".into(),
            selected: Some(pos("ok")),
            expanded: vec!["inner".into(), "link".into()],
            tabs: bad
                .into_iter()
                .chain(std::iter::repeat_n("ok", 99))
                .map(pos)
                .collect(),
            hidden: true,
            focused: true,
        };
        let mut b = Browser::restore(root.clone(), mark);
        wait(&mut b);
        assert_eq!(b.dir(), root);
        assert_eq!(b.tabs.len(), 1);
        assert_eq!(b.tabs[0].path, file);
        assert!(b.listing.entries.iter().all(|e| !e.expanded));
        assert!(b.top < MAX_LINES && b.left <= 2 * MAX_CHARS && b.mark.is_none());
        assert_eq!(b.code.as_ref().unwrap().lines, ["valid"]);
    }

    #[test]
    fn goto_checks_real_preview_range_before_changing_selection() {
        let (_tmp, root) = repo();
        let file = root.join("a");
        fs::write(&file, "x\n".repeat(MAX_LINES + 1)).unwrap();
        let mut b = Browser::new(root);
        wait(&mut b);
        b.goto_line(MAX_LINES).unwrap();
        for n in [0, MAX_LINES + 1, usize::MAX] {
            assert!(b.goto_line(n).is_err());
        }
        assert_eq!(b.mark, Some(MAX_LINES - 1));
        b.jump(file, MAX_LINES + 1);
        wait(&mut b);
        assert!(b.message.unwrap().contains("超出当前预览"));
    }
}
