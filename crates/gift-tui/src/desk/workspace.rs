use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Position {
    slot: usize,
    tree: PathBuf,
    mark: browser::Bookmark,
}

pub(super) enum Reply {
    Saved(usize, usize),
    Restored(Vec<Tab>, usize),
}

pub(super) type Pending = Receiver<Result<Reply, String>>;

fn load(root: &Path) -> Result<Option<Vec<Position>>, String> {
    let Some(rows) = session::load::<Vec<Position>>(root)? else {
        return Ok(None);
    };
    if rows.is_empty()
        || rows.len() > LIMIT
        || rows.iter().enumerate().any(|(i, row)| {
            !(1..=LIMIT).contains(&row.slot)
                || rows[..i].iter().any(|r| r.slot == row.slot)
                || row.tree.as_os_str().is_empty()
                || row
                    .tree
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
        })
    {
        return Err("会话位置无效，请检查会话文件".into());
    }
    Ok(Some(rows))
}

fn run(root: PathBuf, save: Option<(Vec<Position>, usize)>) -> Result<Reply, String> {
    let existing = load(&root)?;
    let saving = save.is_some();
    let (mut rows, total) = match save {
        Some(pair) => pair,
        None => {
            let rows = existing.ok_or("没有已保存的会话，先按 S 保存")?;
            let n = rows.len();
            (rows, n)
        }
    };
    let statuses = Controller::open(&root)
        .and_then(|c| c.project_topology(None))
        .map_err(|e| e.to_string())?;
    let mut labels = std::collections::HashMap::new();
    for s in statuses.into_iter().filter(|s| s.error.is_none()) {
        for t in s.worktrees.into_iter().filter(|t| !t.bare) {
            labels.insert(
                t.path,
                format!("{}@{}", s.project.id, t.branch.as_deref().unwrap_or("HEAD")),
            );
        }
    }
    rows.retain(|row| {
        let tree = root.join(&row.tree);
        labels.contains_key(&tree)
            && tree.canonicalize().is_ok_and(|p| p == tree)
            && tree.join(".git").exists()
            && find_root(&tree).as_ref() == Some(&root)
    });
    if rows.is_empty() {
        return Err("没有可用的已登记工作树，保留原会话".into());
    }
    if saving {
        session::save(&root, &rows)?;
        return Ok(Reply::Saved(rows.len(), total));
    }
    let tabs = rows
        .into_iter()
        .map(|row| {
            let path = root.join(row.tree);
            Tab {
                slot: row.slot,
                label: labels[&path].clone(),
                anchor: path.clone(),
                browser: Browser::restore(path, row.mark),
                panel: None,
                history: None,
                pane: Pane::Files,
            }
        })
        .collect();
    Ok(Reply::Restored(tabs, total))
}

pub(super) fn tree_root(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|p| p.join(".git").exists())
}

impl Desk {
    pub(super) fn session(&mut self, saving: bool) {
        let Some(root) = self.root.clone() else {
            self.notify("会话需要 gift 工作区".into());
            return;
        };
        let data = if saving {
            if self.readers.iter().any(|t| t.browser.busy()) {
                self.notify("文件读取中，请稍后按 S 保存".into());
                return;
            }
            let rows = self
                .readers
                .iter_mut()
                .filter_map(|t| {
                    let path = tree_root(t.dir())?.to_owned();
                    let tree = path.strip_prefix(&root).ok()?.to_owned();
                    let mark = t.browser.bookmark(&path)?;
                    Some(Position {
                        slot: t.slot,
                        tree,
                        mark,
                    })
                })
                .collect::<Vec<_>>();
            if rows.is_empty() {
                self.notify("请先打开此工作区的 Git 工作树".into());
                return;
            }
            Some((rows, self.readers.len()))
        } else {
            None
        };
        let (tx, rx) = mpsc::channel();
        self.pending_session = Some(rx);
        self.notify(
            if saving {
                "正在保存会话…"
            } else {
                "正在恢复会话…"
            }
            .into(),
        );
        thread::spawn(move || {
            let _ = tx.send(run(root, data));
        });
    }
    pub(super) fn poll_session(&mut self) -> bool {
        let Some(rx) = &self.pending_session else {
            return false;
        };
        let result = match rx.try_recv() {
            Ok(v) => v,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("会话处理线程中断".into()),
        };
        self.pending_session = None;
        self.notify_session(result);
        true
    }
    fn notify_session(&mut self, result: Result<Reply, String>) {
        match result {
            Ok(Reply::Saved(n, total)) => {
                self.notify(format!("已保存 {n}/{total} 个阅读标签 · R 恢复"));
            }
            Ok(Reply::Restored(tabs, total)) => {
                self.readers = tabs;
                self.center = None;
                self.last_check = None;
                self.last_finder = None;
                self.activate(0);
                self.notify(format!("已恢复 {}/{total} 个阅读标签", self.readers.len()));
            }
            Err(e) => self.notify(scm::safe(&e)),
        }
    }
}
