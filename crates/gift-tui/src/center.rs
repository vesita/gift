use super::*;
use gift_core::scm::{Change, patch, scan};
use scm::{PatchView, group, safe};
use std::sync::Arc;

type Tree = (String, String, Option<PathBuf>);

struct Repo {
    project: String,
    branch: String,
    root: Option<PathBuf>,
}

impl Repo {
    fn root(&self) -> Result<&Path, String> {
        let p = self.root.as_deref().ok_or("缺失工作树")?;
        if !p.is_dir() {
            return Err("缺失工作树".into());
        }
        if !p.is_absolute()
            || !p.canonicalize().is_ok_and(|dir| dir == p)
            || !p.join(".git").exists()
        {
            return Err("工作树根目录不匹配".into());
        }
        Ok(p)
    }

    fn inspect(&self) -> Result<Vec<Change>, String> {
        let root = self.root()?;
        let state = scan(root).map_err(|e| e.to_string())?;
        if state.root != root {
            return Err("工作树根目录不匹配".into());
        }
        if state.branch != self.branch {
            return Err(format!("分支不匹配，当前为 {}", state.branch));
        }
        Ok(state.changes)
    }

    fn diff(&self, change: &Change) -> Result<String, String> {
        let root = self.root()?;
        let check = || {
            if gift_core::repo::current_branch(root).as_ref() != Some(&self.branch) {
                return Err("分支已变化，请刷新任务".to_owned());
            }
            Ok(())
        };
        check()?;
        let text = patch(root, change).map_err(|e| e.to_string())?;
        check()?;
        Ok(text)
    }
}

enum Entry {
    File(Change),
    Clean,
    Error(String),
}

struct Row {
    repo: usize,
    total: usize,
    layer_count: usize,
    entry: Entry,
}

impl Row {
    fn change(&self) -> Option<&Change> {
        match &self.entry {
            Entry::File(c) => Some(c),
            _ => None,
        }
    }
    fn same_layer(&self, other: &Row) -> bool {
        self.repo == other.repo && self.change().map(|c| c.layer) == other.change().map(|c| c.layer)
    }
}

#[derive(Default)]
struct Review {
    rows: Vec<Row>,
    changes: usize,
    errors: usize,
    clean: usize,
}

impl Review {
    fn collect(repos: &[Repo]) -> Self {
        let mut report = Self::default();
        // 同一时间至多四个仓库读取 Git，展示顺序始终与任务登记顺序相同。
        for (chunk, batch) in repos.chunks(4).enumerate() {
            thread::scope(|scope| {
                let jobs = batch
                    .iter()
                    .map(|r| scope.spawn(|| r.inspect()))
                    .collect::<Vec<_>>();
                for (offset, job) in jobs.into_iter().enumerate() {
                    let repo = chunk * 4 + offset;
                    let entry = match job
                        .join()
                        .unwrap_or_else(|_| Err("仓库读取线程已退出".into()))
                    {
                        Err(e) => {
                            report.errors += 1;
                            Entry::Error(safe(&e))
                        }
                        Ok(files) if files.is_empty() => {
                            report.clean += 1;
                            Entry::Clean
                        }
                        Ok(files) => {
                            let total = files.len();
                            report.changes += total;
                            let mut files = files.into_iter().peekable();
                            while let Some(first) = files.peek() {
                                let layer = first.layer;
                                let start = report.rows.len();
                                while let Some(c) = files.next_if(|c| c.layer == layer) {
                                    report.rows.push(Row {
                                        repo,
                                        total,
                                        layer_count: 0,
                                        entry: Entry::File(c),
                                    });
                                }
                                let count = report.rows.len() - start;
                                for row in &mut report.rows[start..] {
                                    row.layer_count = count;
                                }
                            }
                            continue;
                        }
                    };
                    report.rows.push(Row {
                        repo,
                        total: 0,
                        layer_count: 0,
                        entry,
                    });
                }
            });
        }
        report
    }
}

enum Request {
    Scan,
    Diff(usize, Change),
}
enum Reply {
    Scanned(Review),
    Patched(Result<PatchView, String>),
}
enum State {
    Scanning,
    Loading,
    Ready,
    Notice(String),
}

pub(super) struct Center {
    task: String,
    repos: Arc<[Repo]>,
    review: Review,
    index: usize,
    focused: bool,
    page: usize,
    state: State,
    note: Option<&'static str>,
    view: PatchView,
    generation: u64,
    tx: Sender<(u64, Request)>,
    rx: Receiver<(u64, Reply)>,
}

impl Center {
    pub(super) fn new(task: String, trees: Vec<Tree>) -> Self {
        let repos: Arc<[Repo]> = trees
            .into_iter()
            .map(|(project, branch, root)| Repo {
                project: safe(&project),
                branch,
                root,
            })
            .collect();
        let (tx, jobs) = mpsc::channel();
        let (results, rx) = mpsc::channel();
        let sources = repos.clone();
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                let (id, req) = jobs.try_iter().last().unwrap_or(first);
                let reply = match req {
                    Request::Scan => Reply::Scanned(Review::collect(&sources)),
                    Request::Diff(i, c) => Reply::Patched(sources[i].diff(&c).map(|text| {
                        let mut view = PatchView::default();
                        view.set(&text);
                        view
                    })),
                };
                if results.send((id, reply)).is_err() {
                    break;
                }
            }
        });
        let mut center = Self {
            task: safe(&task),
            repos,
            review: Review::default(),
            index: 0,
            focused: false,
            page: 8,
            state: State::Scanning,
            note: None,
            view: PatchView::default(),
            generation: 0,
            tx,
            rx,
        };
        center.request(Request::Scan);
        center
    }
    pub(super) fn reload(&mut self) {
        self.request(Request::Scan);
    }
    fn request(&mut self, req: Request) {
        self.state = match &req {
            Request::Scan => State::Scanning,
            Request::Diff(..) => State::Loading,
        };
        self.generation = self.generation.wrapping_add(1);
        if self.tx.send((self.generation, req)).is_err() {
            self.state = State::Notice("查询线程已退出".into());
        }
    }
    fn current(&self) -> Option<&Row> {
        self.review.rows.get(self.index)
    }
    fn select(&mut self, index: usize) {
        self.index = index;
        let Some(row) = self.current() else {
            self.state = State::Notice("任务尚无工作树".into());
            return;
        };
        match &row.entry {
            Entry::File(c) => self.request(Request::Diff(row.repo, c.clone())),
            Entry::Error(e) => self.state = State::Notice(e.clone()),
            Entry::Clean => self.state = State::Notice("工作树干净".into()),
        }
    }
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Scanning | State::Loading)
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.busy() {
            let (id, reply) = match self.rx.try_recv() {
                Ok(msg) => msg,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.state = State::Notice("查询线程已退出".into());
                    return true;
                }
            };
            if id != self.generation {
                continue;
            }
            match reply {
                Reply::Scanned(review) => {
                    let index = self
                        .current()
                        .and_then(|old| {
                            review.rows.iter().position(|r| {
                                r.repo == old.repo
                                    && match (r.change(), old.change()) {
                                        (Some(a), Some(b)) => {
                                            a.path == b.path && a.layer == b.layer
                                        }
                                        (None, None) => true,
                                        _ => false,
                                    }
                            })
                        })
                        .or_else(|| review.rows.iter().position(|r| r.change().is_some()))
                        .unwrap_or(0);
                    self.review = review;
                    self.select(index);
                }
                Reply::Patched(Ok(view)) => {
                    self.view = view;
                    self.state = State::Ready;
                }
                Reply::Patched(Err(e)) => self.state = State::Notice(safe(&e)),
            }
            return true;
        }
        false
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<(PathBuf, PathBuf, usize)> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.note = None;
        match key.code {
            KeyCode::Char('r') => self.reload(),
            _ if matches!(self.state, State::Scanning) => {}
            KeyCode::Tab | KeyCode::BackTab => self.focused = !self.focused,
            KeyCode::Enter if matches!(self.state, State::Ready) => {
                let row = self.current()?;
                let root = self.repos[row.repo].root.as_ref()?;
                let path = root.join(&row.change()?.path);
                if path.starts_with(root)
                    && path.is_file()
                    && path.canonicalize().is_ok_and(|p| p == path)
                {
                    return Some((root.clone(), path, self.view.line().max(1)));
                }
                self.note = Some("工作树中没有可打开的普通文件");
            }
            code if self.focused || matches!(code, KeyCode::Char('[' | ']')) => {
                if matches!(self.state, State::Ready) {
                    self.focused = true;
                    self.view.key(code);
                }
            }
            code => {
                let delta = match code {
                    KeyCode::Up | KeyCode::Char('k') => -1,
                    KeyCode::Down | KeyCode::Char('j') => 1,
                    KeyCode::PageUp => -(self.page as isize),
                    KeyCode::PageDown => self.page as isize,
                    KeyCode::Home => isize::MIN,
                    KeyCode::End => isize::MAX,
                    _ => return None,
                };
                let next = self
                    .index
                    .saturating_add_signed(delta)
                    .min(self.review.rows.len().saturating_sub(1));
                if next != self.index {
                    self.select(next);
                }
            }
        }
        None
    }
    fn list(&self, f: &mut Frame, area: Rect, t: &Theme) {
        let block = panel_block(format!(" 工作树 · {} ", self.repos.len()), t).border_style(
            if self.focused {
                t.border_style()
            } else {
                t.accent_style()
            },
        );
        let inner = block.inner(area);
        f.render_widget(block, area);
        if matches!(self.state, State::Scanning) || self.review.rows.is_empty() {
            let label = match &self.state {
                State::Notice(e) => e.as_str(),
                _ => "读取任务工作树…",
            };
            f.render_widget(Paragraph::new(label), inner);
            return;
        }
        let rows = &self.review.rows;
        let height = inner.height as usize;
        let mut start = self.index;
        let mut used = 2 + usize::from(rows[start].change().is_some());
        while start > 0 {
            let prev = &rows[start - 1];
            let row = &rows[start];
            let cost = 1
                + usize::from(prev.repo != row.repo)
                + usize::from(prev.change().is_some() && !prev.same_layer(row));
            if used + cost > height {
                break;
            }
            start -= 1;
            used += cost;
        }
        let mut lines = Vec::new();
        for (i, row) in rows.iter().enumerate().skip(start) {
            if lines.len() >= height {
                break;
            }
            let repo = &self.repos[row.repo];
            if height >= 2 && (i == start || rows[i - 1].repo != row.repo) {
                lines.push(Line::styled(
                    format!("{} · {}  {}", repo.project, row.total, safe(&repo.branch)),
                    t.title_style(),
                ));
            }
            if height >= 3
                && (i == start || !row.same_layer(&rows[i - 1]))
                && let Some(c) = row.change()
            {
                lines.push(Line::styled(
                    format!("  {}  {}", group(c.layer), row.layer_count),
                    t.accent_alt_style(),
                ));
            }
            let (label, style) = match &row.entry {
                Entry::Clean => ("干净".into(), t.success_style()),
                Entry::Error(e) => (e.clone(), t.danger_style()),
                Entry::File(c) => {
                    let mut path = safe(&c.path.to_string_lossy());
                    if Line::from(path.as_str()).width() + 4 > inner.width as usize
                        && let Some(file) = c.path.file_name()
                    {
                        path = safe(&file.to_string_lossy());
                    }
                    (format!("{} {path}", c.status), t.text_style())
                }
            };
            let line = if i == self.index {
                Line::styled(format!("> {label}"), t.selected_style(!self.focused))
            } else {
                Line::styled(format!("  {label}"), style)
            };
            lines.push(line);
        }
        f.render_widget(Paragraph::new(lines), inner);
    }
    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [header, body, hints] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let summary = if matches!(self.state, State::Scanning) {
            format!("任务变更 · {} · 读取中…", self.task)
        } else {
            format!(
                "任务变更 · {} 条  干净 {}  异常 {}  {}",
                self.review.changes, self.review.clean, self.review.errors, self.task
            )
        };
        frame.render_widget(Paragraph::new(summary).style(theme.title_style()), header);
        let narrow = area.width < 76;
        let width = if narrow {
            if self.focused { 0 } else { body.width }
        } else {
            (body.width.saturating_mul(2) / 5).min(55)
        };
        let [left, right] =
            Layout::horizontal([Constraint::Length(width), Constraint::Min(0)]).areas(body);
        self.page = usize::from(body.height.saturating_sub(4)).max(1);
        if left.width > 0 {
            self.list(frame, left, theme);
        }
        if right.width > 0 {
            let title = self
                .current()
                .map(|row| {
                    let name = &self.repos[row.repo].project;
                    row.change().map_or_else(
                        || name.clone(),
                        |c| {
                            format!(
                                "{name} · {} · {}",
                                group(c.layer),
                                safe(&c.path.to_string_lossy())
                            )
                        },
                    )
                })
                .unwrap_or_else(|| "差异".into());
            let msg = match &self.state {
                State::Scanning => Some("读取工作树…"),
                State::Loading => Some("读取补丁…"),
                State::Notice(e) => Some(e.as_str()),
                State::Ready => None,
            };
            if let Some(msg) = msg {
                frame.render_widget(
                    Paragraph::new(msg)
                        .block(panel_block(title, theme))
                        .wrap(Wrap { trim: false }),
                    right,
                );
            } else {
                self.view.render(frame, right, theme, &title);
            }
        }
        let hint = if narrow {
            "Tab 切栏  Enter 源码  r 刷新  Esc 返回"
        } else {
            " ↑↓ 选择  Tab 文件/差异  [ ] 变更块  Enter 源码  r 刷新  Esc 返回  q 退出"
        };
        let note = self.note.or_else(|| match &self.state {
            State::Notice(message)
                if narrow
                    && !self.focused
                    && self.current().is_some_and(|r| r.change().is_some()) =>
            {
                Some(message.as_str())
            }
            _ => None,
        });
        let hint = if let Some(note) = note {
            Paragraph::new(note).style(theme.warning_style())
        } else {
            Paragraph::new(hint).style(theme.accent_style())
        };
        frame.render_widget(hint, hints);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};
    use tempfile::tempdir;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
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
    fn repo(base: &Path, name: &str) -> PathBuf {
        let dir = base.join(name);
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "-b", "main"]);
        fs::write(dir.join("file.rs"), "line\nbase\n").unwrap();
        git(&dir, &["add", "."]);
        git(
            &dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=demo@example.test",
                "commit",
                "-m",
                "initial",
            ],
        );
        dir
    }
    fn wait(c: &mut Center) {
        let end = Instant::now() + Duration::from_secs(5);
        while c.busy() {
            assert!(Instant::now() < end);
            if !c.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
    fn key(c: &mut Center, code: KeyCode) -> Option<(PathBuf, PathBuf, usize)> {
        c.key(KeyEvent::new(code, event::KeyModifiers::NONE))
    }
    fn draw(c: &mut Center, w: u16) -> String {
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let mut terminal = Terminal::new(TestBackend::new(w, 24)).unwrap();
        let frame = terminal.draw(|f| c.render(f, f.area(), &theme)).unwrap();
        frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .replace(' ', "")
    }

    #[test]
    fn missing_source_keeps_patch_visible() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let a = repo(&root, "api");
        fs::remove_file(a.join("file.rs")).unwrap();
        let mut c = Center::new(
            "delete".into(),
            vec![("api".into(), "main".into(), Some(a))],
        );
        wait(&mut c);
        assert!(key(&mut c, KeyCode::Enter).is_none());
        let text = draw(&mut c, 110);
        assert!(
            text.contains("-base") && text.contains("没有可打开"),
            "{text}"
        );
    }

    #[test]
    fn independent_layers_refresh_and_cross_repo_jump() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let a = repo(&root, "api");
        let b = repo(&root, "web");
        fs::write(a.join("file.rs"), "line\nstaged_api\n").unwrap();
        git(&a, &["add", "."]);
        fs::write(a.join("file.rs"), "line\nworking_api\n").unwrap();
        fs::write(b.join("file.rs"), "line\nworking_web\n").unwrap();
        let mut c = Center::new(
            "login".into(),
            vec![
                ("api".into(), "main".into(), Some(a.clone())),
                ("web".into(), "main".into(), Some(b.clone())),
            ],
        );
        wait(&mut c);
        let screen = draw(&mut c, 110);
        for part in ["api", "web", "已暂存", "未暂存", "+staged_api"] {
            assert!(screen.contains(part), "{screen}");
        }
        assert_eq!(c.review.changes, 3);
        key(&mut c, KeyCode::Down);
        wait(&mut c);
        assert!(draw(&mut c, 110).contains("+working_api"));
        for code in [KeyCode::Home, KeyCode::End, KeyCode::Up, KeyCode::End] {
            key(&mut c, code);
        }
        assert!(key(&mut c, KeyCode::Enter).is_none());
        wait(&mut c);
        key(&mut c, KeyCode::Tab);
        assert!(draw(&mut c, 40).contains("+working_web"));
        assert_eq!(
            key(&mut c, KeyCode::Enter),
            Some((b.clone(), b.join("file.rs"), 2))
        );
        fs::write(a.join("another"), "new").unwrap();
        key(&mut c, KeyCode::Char('r'));
        wait(&mut c);
        assert_eq!(c.index, 3);
        assert!(draw(&mut c, 40).contains("+working_web"));
        key(&mut c, KeyCode::Tab);
        git(&a, &["switch", "-c", "changed"]);
        key(&mut c, KeyCode::Home);
        wait(&mut c);
        assert!(draw(&mut c, 110).contains("分支已变化"));
        assert!(key(&mut c, KeyCode::Enter).is_none());
    }

    #[test]
    fn mixed_task_shows_missing_clean_and_invalid_without_scanning_parent() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let clean = repo(&root, "clean");
        let a = repo(&root, "dirty");
        let missing = root.join("missing");
        fs::create_dir(a.join("sub")).unwrap();
        fs::write(a.join("new\nfile"), "safe\x1b[2J").unwrap();
        let trees = [
            ("clean", "main", Some(clean)),
            ("lost", "main", None),
            ("gone", "main", Some(missing.clone())),
            ("wrong", "main", Some(a.join("sub"))),
            ("stale", "dev", Some(a.clone())),
            ("dirty", "main", Some(a)),
        ]
        .into_iter()
        .map(|(name, branch, path)| (name.into(), branch.into(), path))
        .collect();
        let mut c = Center::new("test\x1b".into(), trees);
        wait(&mut c);
        assert_eq!(
            (c.review.changes, c.review.errors, c.review.clean),
            (1, 4, 1)
        );
        assert!(!missing.exists());
        let screen = draw(&mut c, 110);
        for part in [
            "干净",
            "缺失工作树",
            "工作树根目录不匹配",
            "分支不匹配",
            "new\\nfile",
            "+safe",
        ] {
            assert!(screen.contains(part), "{screen}");
        }
        assert!(!screen.contains('\x1b'));
        key(&mut c, KeyCode::Home);
        assert!(!c.busy());
        assert!(key(&mut c, KeyCode::Enter).is_none());
    }
}
