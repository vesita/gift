use super::*;
use gift_core::search::{Hit, LIMIT, Query, search};
use scm::safe;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

type Tree = (String, Option<String>, Option<PathBuf>);
#[derive(Default)]
struct Report {
    rows: Vec<(usize, Hit)>,
    errors: Vec<String>,
    skipped: usize,
    truncated: bool,
}

fn collect(trees: &[Tree], query: Query<'_>, cancelled: impl Fn() -> bool + Sync) -> Report {
    let mut report = Report::default();
    let mut groups = vec![];
    // 各仓库轮流获得一个结果名额，避免大量重复匹配遮住其他仓库。
    for (batch, chunk) in trees.chunks(4).enumerate() {
        if cancelled() {
            return Report::default();
        }
        thread::scope(|scope| {
            let jobs = chunk
                .iter()
                .map(|(_, branch, path)| {
                    scope.spawn(|| {
                        let root = path.as_ref().ok_or_else(|| "工作树缺失".to_string())?;
                        search(root, branch.as_deref(), query, &cancelled)
                            .map_err(|e| e.to_string())
                    })
                })
                .collect::<Vec<_>>();
            for (i, job) in jobs.into_iter().enumerate() {
                let tree = batch * 4 + i;
                match job.join().unwrap_or_else(|_| Err("检索线程退出".into())) {
                    Err(e) => report.errors.push(safe(&format!("{}  {e}", trees[tree].0))),
                    Ok(found) => {
                        report.skipped += found.skipped;
                        report.truncated |= found.truncated;
                        groups.extend(
                            found
                                .hits
                                .into_iter()
                                .enumerate()
                                .map(|(rank, hit)| (rank, tree, hit)),
                        );
                        if groups.len() > LIMIT {
                            report.truncated = true;
                            groups.select_nth_unstable_by_key(LIMIT, |(rank, tree, _)| {
                                (*rank, *tree)
                            });
                            groups.truncate(LIMIT);
                        }
                    }
                }
            }
        });
    }
    // 优先保留同仓相邻行的自然阅读顺序。
    groups.sort_unstable_by_key(|(rank, tree, _)| (*tree, *rank));
    report.rows = groups
        .into_iter()
        .map(|(_, tree, hit)| (tree, hit))
        .collect();
    report
}

pub(super) struct Finder {
    trees: Arc<[Tree]>,
    text: bool,
    query: String,
    generation: Arc<AtomicU64>,
    tx: Sender<(u64, String)>,
    rx: Receiver<(u64, Report)>,
    pending: bool,
    report: Report,
    selected: usize,
    page: usize,
    notice: Option<String>,
}

impl Drop for Finder {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }
}

impl Finder {
    pub(super) fn new(trees: Vec<Tree>, text: bool) -> Self {
        let trees: Arc<[Tree]> = trees.into();
        let generation = Arc::new(AtomicU64::new(0));
        let (tx, jobs) = mpsc::channel::<(u64, String)>();
        let (results, rx) = mpsc::sync_channel(1);
        let sources = trees.clone();
        let current = generation.clone();
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                let (mut id, mut value) = jobs.try_iter().last().unwrap_or(first);
                while !value.is_empty() {
                    match jobs.recv_timeout(Duration::from_millis(if text { 55 } else { 20 })) {
                        Ok(new) => (id, value) = new,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                    }
                }
                let cancelled = || current.load(Ordering::Relaxed) != id;
                if cancelled() {
                    continue;
                }
                let query = if text {
                    Query::Text(&value)
                } else {
                    Query::Path(&value)
                };
                let report = collect(&sources, query, cancelled);
                if !cancelled() && results.send((id, report)).is_err() {
                    break;
                }
            }
        });
        let mut finder = Self {
            trees,
            text,
            query: String::new(),
            generation,
            tx,
            rx,
            pending: false,
            report: Report::default(),
            selected: 0,
            page: 10,
            notice: None,
        };
        finder.request();
        finder
    }
    fn request(&mut self) {
        let id = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        self.report = Report::default();
        self.selected = 0;
        self.notice = None;
        self.pending = !self.text || !self.query.is_empty();
        if self.pending && self.tx.send((id, self.query.clone())).is_err() {
            self.failed();
        }
    }
    fn failed(&mut self) {
        self.pending = false;
        self.notice = Some("检索线程退出，请重新打开搜索".into());
    }
    pub(super) fn busy(&self) -> bool {
        self.pending
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.pending {
            match self.rx.try_recv() {
                Ok((id, report)) if self.generation.load(Ordering::Relaxed) == id => {
                    self.pending = false;
                    self.report = report;
                    return true;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed();
                    return true;
                }
            }
        }
        false
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<(PathBuf, PathBuf, usize)> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let ctrl = key.modifiers.contains(event::KeyModifiers::CONTROL);
        self.notice = None;
        let delta = match key.code {
            KeyCode::Enter => {
                let (tree, hit) = self.report.rows.get(self.selected)?;
                let root = self.trees[*tree].2.as_ref()?;
                let path = root.join(&hit.relative);
                if path.is_file() && path.canonicalize().is_ok_and(|p| p == path) {
                    return Some((root.clone(), path, hit.line));
                }
                self.notice = Some("文件已移动或含链接，按 Ctrl+R 刷新".into());
                return None;
            }
            KeyCode::Up => -1,
            KeyCode::Down => 1,
            KeyCode::PageUp => -(self.page as isize),
            KeyCode::PageDown => self.page as isize,
            KeyCode::Home => isize::MIN,
            KeyCode::End => isize::MAX,
            KeyCode::Char('r') if ctrl => {
                self.request();
                return None;
            }
            KeyCode::Char('u') if ctrl => {
                self.query.clear();
                self.request();
                return None;
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.request();
                return None;
            }
            KeyCode::Char(c) if !ctrl && !c.is_control() && self.query.len() < 256 => {
                self.query.push(c);
                self.request();
                return None;
            }
            _ => return None,
        };
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.report.rows.len().saturating_sub(1));
        None
    }
    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [title, input, list, status, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let mode = if self.text {
            "全文搜索"
        } else {
            "文件搜索"
        };
        let r = &self.report;
        let label = if self.pending {
            "检索中…".into()
        } else {
            format!(
                "{} 条{}  异常 {}  跳过 {}",
                r.rows.len(),
                if r.truncated { " · 已截断" } else { "" },
                r.errors.len(),
                r.skipped
            )
        };
        frame.render_widget(
            Paragraph::new(format!(" {mode} · {} 仓  {label}", self.trees.len()))
                .style(theme.title_style()),
            title,
        );
        let line = Line::styled(format!(" > {}▏", safe(&self.query)), theme.accent_style());
        let offset = line.width().saturating_sub(input.width as usize) as u16;
        frame.render_widget(Paragraph::new(line).scroll((0, offset)), input);
        let block = panel_block(
            if self.text {
                "项目 · 路径:行 · 区分大小写"
            } else {
                "项目 · 相对路径 · 忽略大小写"
            }
            .into(),
            theme,
        );
        let inner = block.inner(list);
        frame.render_widget(block, list);
        self.page = usize::from(inner.height).max(1);
        let start = (self.selected + 1).saturating_sub(self.page);
        let lines = r
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(self.page)
            .map(|(i, (tree, hit))| {
                let selected = self.selected == i;
                let path = safe(&hit.relative.to_string_lossy());
                let loc = if self.text {
                    format!("{path}:{}", hit.line)
                } else {
                    path
                };
                let marker = if selected { ">" } else { " " };
                let prefix = format!("{marker} {}  {loc}", safe(&self.trees[*tree].0));
                let suffix = if self.text {
                    format!("  {}", safe(hit.excerpt.trim()))
                } else {
                    String::new()
                };
                Line::styled(
                    format!("{prefix}{suffix}"),
                    if selected {
                        theme.selected_style(true)
                    } else {
                        theme.text_style()
                    },
                )
            })
            .collect::<Vec<_>>();
        if lines.is_empty() {
            let hint = if self.pending {
                "正在读取工作树…"
            } else if self.query.is_empty() && self.text {
                "输入要查找的文本"
            } else {
                "没有匹配项"
            };
            let mut lines = vec![Line::raw(hint)];
            lines.extend(
                r.errors
                    .iter()
                    .take(self.page - 1)
                    .map(|e| Line::styled(e, theme.warning_style())),
            );
            frame.render_widget(Paragraph::new(lines), inner);
        } else {
            frame.render_widget(Paragraph::new(lines), inner);
        }
        let msg = if let Some(note) = &self.notice {
            note.clone()
        } else if let Some(error) = r.errors.first() {
            format!("! {error}")
        } else if let Some((_, hit)) = r.rows.get(self.selected)
            && self.text
        {
            if hit.line > 4000 {
                format!("第 {} 行超出预览，打开后按 e 查看", hit.line)
            } else if area.width < 76 {
                format!("{}  {}", hit.line, safe(hit.excerpt.trim()))
            } else {
                "全文限 1 MiB UTF-8 文件，源码预览限 128 KiB / 4,000 行".into()
            }
        } else {
            "已跟踪与未忽略的新文件".into()
        };
        frame.render_widget(Paragraph::new(msg).style(theme.warning_style()), status);
        frame.render_widget(
            Paragraph::new("↑↓ 选择  Enter 打开  Esc 返回  Ctrl+U 清空  Ctrl+R 刷新")
                .style(theme.accent_style()),
            keys,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};
    use tempfile::tempdir;

    fn key(f: &mut Finder, code: KeyCode) -> Option<(PathBuf, PathBuf, usize)> {
        f.key(KeyEvent::new(code, event::KeyModifiers::NONE))
    }
    fn settle(f: &mut Finder) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while f.busy() {
            assert!(Instant::now() < deadline);
            if !f.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
    fn repo(root: &Path, name: &str, source: &str) -> Tree {
        let dir = root.join(name);
        fs::create_dir(&dir).unwrap();
        assert!(
            Command::new("git")
                .current_dir(&dir)
                .args(["init", "-b", "feature"])
                .output()
                .unwrap()
                .status
                .success()
        );
        fs::write(dir.join("same.rs"), source).unwrap();
        (name.into(), Some("feature".into()), Some(dir))
    }
    #[test]
    fn narrow_search_jump_cancels_previous_query_and_keeps_healthy_roots() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut f = Finder::new(
            vec![
                repo(&root, "one", "demo\nMatch\n"),
                ("lost".into(), None, None),
                repo(&root, "two", "first\nsecond\nMatch\x1b[31m\n"),
            ],
            true,
        );
        for ch in "Match".chars() {
            key(&mut f, KeyCode::Char(ch));
        }
        assert!(key(&mut f, KeyCode::Enter).is_none());
        settle(&mut f);
        assert_eq!(f.report.rows.len(), 2);
        assert_eq!(f.report.errors.len(), 1);
        key(&mut f, KeyCode::Down);
        for w in [40, 110] {
            let mut term = Terminal::new(TestBackend::new(w, 12)).unwrap();
            let theme = Theme::new(ColorMode::None, IconMode::Ascii);
            let frame = term
                .draw(|frame| f.render(frame, frame.area(), &theme))
                .unwrap();
            let s: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
            assert!(
                s.contains("same.rs:3") && s.contains("lost") && !s.contains('\x1b'),
                "{s}"
            );
        }
        assert_eq!(
            key(&mut f, KeyCode::Enter),
            Some((root.join("two"), root.join("two/same.rs"), 3))
        );
        key(&mut f, KeyCode::Char('Z'));
        assert!(key(&mut f, KeyCode::Enter).is_none());
        settle(&mut f);
        assert!(f.report.rows.is_empty());
    }
    #[test]
    fn cap_keeps_other_repository_matches_and_path_mode_uses_line_one() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let trees = vec![
            repo(&root, "large", &"repeat\n".repeat(LIMIT + 20)),
            repo(&root, "small", "repeat\n"),
        ];
        let r = collect(&trees, Query::Text("repeat"), || false);
        assert_eq!(r.rows.len(), LIMIT);
        assert!(r.truncated);
        assert_eq!(r.rows.last().unwrap().0, 1);
        let mut f = Finder::new(trees, false);
        for ch in "SAME.RS".chars() {
            key(&mut f, KeyCode::Char(ch));
        }
        settle(&mut f);
        assert_eq!(
            key(&mut f, KeyCode::Enter),
            Some((root.join("large"), root.join("large/same.rs"), 1))
        );
    }
}
