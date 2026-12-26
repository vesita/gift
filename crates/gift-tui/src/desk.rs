use super::*;
use browser::{Action, Browser};
use std::io::Write;

// 每个工作台持有自己的结果通道。切换根目录时一起丢弃，旧查询无法写入新工作台。
pub(super) struct Desk {
    theme: Theme,
    app: Option<App>,
    root: Option<PathBuf>,
    cwd: PathBuf,
    readers: Vec<Browser>,
    reading: bool,
    locate: bool,
    prompt: Option<Prompt>,
    targets: Vec<ProjectStatus>,
    locating: Option<Receiver<GiftResult<Vec<ProjectStatus>>>>,
    target_error: Option<String>,
    note: String,
    chosen: Option<PathBuf>,
    pub(super) launch: Option<Launch>,
}

enum Prompt {
    Path(String),
    Switch(String, usize),
}

fn directory(path: &Path) -> GiftResult<PathBuf> {
    let path = path.canonicalize().map_err(|e| GiftError::io(path, e))?;
    if !path.is_dir() {
        return Err(GiftError::Other(format!("需要目录 {}", path.display())));
    }
    Ok(path)
}

fn safe(path: &Path) -> String {
    path.to_string_lossy().replace(char::is_control, "�")
}

impl Desk {
    pub(super) fn start(args: &Args) -> GiftResult<Self> {
        let cwd = directory(
            args.root
                .as_deref()
                .or(args.directory.as_deref())
                .unwrap_or(Path::new(".")),
        )?;
        let root = find_root(&cwd);
        if (args.root.is_some() && root.as_ref() != Some(&cwd))
            || (args.view.is_some() && root.is_none())
        {
            return Err(GiftError::NotInitialized(cwd));
        }
        let reading =
            args.view.is_none() && (args.directory.is_some() || root.as_ref() != Some(&cwd));
        let mut desk = Self {
            theme: Theme::detect(args.icons, args.color),
            app: None,
            root,
            cwd,
            readers: vec![],
            reading,
            locate: false,
            prompt: None,
            targets: vec![],
            locating: None,
            target_error: None,
            note: String::new(),
            chosen: None,
            launch: None,
        };
        if reading {
            desk.readers.push(Browser::new(desk.cwd.clone()));
        } else {
            desk.workspace(args.view.unwrap_or(View::Projects));
        }
        Ok(desk)
    }

    fn ensure_app(&mut self, view: View) {
        if self.app.is_none()
            && let Some(root) = &self.root
        {
            let mut app = App::new(root.clone(), self.theme.clone());
            app.view = view;
            app.refresh();
            self.app = Some(app);
        }
    }

    fn workspace(&mut self, view: View) {
        self.discover();
        self.ensure_app(view);
        let Some(app) = self.app.as_mut() else {
            self.note = "未找到 gift 工作区，按 g 输入目录".into();
            return;
        };
        self.reading = false;
        app.switch_view(view);
        self.locate = view == View::Projects;
        self.select_current();
    }

    fn select_current(&mut self) {
        let Some(app) = self.app.as_mut() else {
            return;
        };
        if !self.locate || app.loading {
            return;
        }
        self.locate = false;
        if app.view != View::Projects {
            return;
        }
        let mut best = None;
        for (i, s) in app.statuses.iter().enumerate() {
            for (j, t) in s.worktrees.iter().enumerate() {
                let len = t.path.as_os_str().len();
                if self.cwd.starts_with(&t.path) && best.is_none_or(|(n, _, _)| len > n) {
                    best = Some((len, i, j));
                }
            }
        }
        if let Some((_, i, j)) = best {
            app.project_state.select(Some(i));
            app.worktree_state.select(Some(j));
            app.focus = Focus::Worktrees;
        }
    }

    fn discover(&mut self) {
        let root = find_root(&self.cwd);
        if root != self.root {
            self.root = root;
            self.app = None;
            self.locating = None;
            self.targets.clear();
            self.target_error = None;
            self.locate = false;
        }
    }

    fn open(&mut self, path: &Path) {
        let path = match directory(path) {
            Ok(p) => p,
            Err(e) => {
                self.notify(e.to_string());
                return;
            }
        };
        if let Some(i) = self.readers.iter().position(|b| b.dir() == path) {
            let reader = self.readers.remove(i);
            self.readers.insert(0, reader);
        } else {
            self.readers.truncate(5);
            self.readers.insert(0, Browser::new(path.clone()));
        }
        self.reading = true;
        self.cwd = path;
        self.discover();
    }

    fn notify(&mut self, s: String) {
        if !self.reading
            && let Some(app) = &mut self.app
        {
            app.message = Some(s);
        } else {
            self.note = s;
        }
    }

    pub(super) fn poll(&mut self) -> bool {
        let mut redraw = false;
        if let Some(rx) = &self.locating {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => {}
                result => {
                    self.locating = None;
                    redraw = self.prompt.is_some();
                    match result {
                        Ok(Ok(rows)) => self.targets = rows,
                        Ok(Err(e)) => self.target_error = Some(e.to_string()),
                        Err(_) => self.target_error = Some("工作树查询线程已退出".into()),
                    }
                }
            }
        }
        if let Some(app) = &mut self.app {
            while let Ok(msg) = app.rx.try_recv() {
                app.apply(msg);
                redraw = !self.reading || self.prompt.is_some();
            }
            self.select_current();
        }
        if self.reading {
            redraw |= self.readers[0].poll();
            self.sync_dir();
        }
        redraw
    }

    fn sync_dir(&mut self) {
        if self.cwd != self.readers[0].dir() {
            self.cwd = self.readers[0].dir().to_owned();
            self.discover();
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.locating.is_some()
            || (self.reading && self.readers[0].busy())
            || self.app.as_ref().is_some_and(|a| {
                a.loading || a.pending || matches!(a.review, Some(board::Review::Loading))
            })
    }

    fn choices(&self, query: &str) -> Vec<(String, PathBuf)> {
        let query = query.to_lowercase();
        let mut rows = Vec::new();
        let mut add = |label: String, path: &Path| {
            if label.to_lowercase().contains(&query) {
                rows.push((label, path.to_owned()));
            }
        };
        for b in &self.readers {
            add(format!("最近  {}", safe(b.dir())), b.dir());
        }
        let targets = self
            .app
            .as_ref()
            .filter(|a| !a.statuses.is_empty())
            .map_or(&self.targets, |a| &a.statuses);
        for s in targets {
            for t in &s.worktrees {
                if !t.bare {
                    add(
                        format!(
                            "{}  {}  {}",
                            s.project.id,
                            t.branch.as_deref().unwrap_or("HEAD"),
                            safe(&t.path)
                        ),
                        &t.path,
                    );
                }
            }
        }
        rows
    }

    fn prompt_key(&mut self, mut prompt: Prompt, key: KeyCode) {
        let (text, idx) = match &mut prompt {
            Prompt::Path(s) => (s, None),
            Prompt::Switch(s, i) => (s, Some(i)),
        };
        match key {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                let path = if let Some(i) = idx {
                    let Some((_, path)) = self.choices(text).into_iter().nth(*i) else {
                        self.prompt = Some(prompt);
                        return;
                    };
                    path
                } else if (text == "~" || text.starts_with("~/"))
                    && let Some(home) = std::env::var_os("HOME")
                {
                    PathBuf::from(home).join(text.trim_start_matches('~').trim_start_matches('/'))
                } else {
                    self.cwd.join(text)
                };
                self.open(&path);
                return;
            }
            KeyCode::Up | KeyCode::Down => {
                if let Some(i) = idx {
                    *i = step(
                        *i,
                        if key == KeyCode::Up { -1 } else { 1 },
                        self.choices(text).len(),
                    );
                }
            }
            KeyCode::Backspace => {
                text.pop();
                if let Some(i) = idx {
                    *i = 0;
                }
            }
            KeyCode::Char(c) if !c.is_control() => {
                text.push(c);
                if let Some(i) = idx {
                    *i = 0;
                }
            }
            _ => {}
        }
        self.prompt = Some(prompt);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        let ctrl = key.modifiers.contains(event::KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return true;
        }
        self.note.clear();
        if let Some(prompt) = self.prompt.take() {
            self.prompt_key(prompt, key.code);
            return false;
        }
        if !self.reading
            && let Some(a) = &mut self.app
            && (a.pending
                || a.help
                || a.review.is_some()
                || a.confirm.is_some()
                || a.filter_input.is_some()
                || a.add.is_some())
        {
            return a.handle_key(key);
        }
        if ctrl && key.code == KeyCode::Char('p') {
            if self
                .app
                .as_ref()
                .is_none_or(|a| a.loading && a.statuses.is_empty())
                && self.locating.is_none()
                && let Some(root) = self.root.clone()
            {
                self.targets.clear();
                self.target_error = None;
                let (tx, rx) = mpsc::channel();
                self.locating = Some(rx);
                thread::spawn(move || {
                    let _ = tx.send(Controller::open(&root).and_then(|c| c.project_topology(None)));
                });
            }
            self.prompt = Some(Prompt::Switch(String::new(), 0));
            return false;
        }
        if ctrl && key.code == KeyCode::Char('t') {
            if let Some(b) = self.readers.get(usize::from(self.reading)) {
                let p = b.dir().to_owned();
                self.open(&p);
            } else {
                self.notify("按 Ctrl+P 选择工作树或 g 打开目录".into());
            }
            return false;
        }
        if self.reading {
            let action = self.readers[0].key(key);
            self.sync_dir();
            match action {
                Action::None => {}
                Action::Quit => return true,
                Action::Choose => return self.choose(self.cwd.clone()),
                Action::Path => self.prompt = Some(Prompt::Path(String::new())),
                Action::Back | Action::Workspace => self.workspace(View::Projects),
                Action::Shell => {
                    self.launch = Some(Launch {
                        kind: LaunchKind::Shell,
                        path: self.cwd.clone(),
                        label: "Shell",
                    });
                }
                Action::Edit(path) => {
                    self.launch = Some(Launch {
                        kind: LaunchKind::Editor,
                        path,
                        label: "编辑器",
                    });
                }
            }
        } else if let Some(app) = &mut self.app {
            match key.code {
                KeyCode::Char('f' | 'C') => {
                    let Some(path) = app.selected_worktree().map(|t| t.path.clone()) else {
                        app.message = Some("请先选中工作树".into());
                        return false;
                    };
                    if key.code == KeyCode::Char('C') {
                        return self.choose(path);
                    }
                    self.open(&path);
                }
                KeyCode::Char('4') => self.open(&self.cwd.clone()),
                KeyCode::Char('g') => self.prompt = Some(Prompt::Path(String::new())),
                _ => {
                    let quit = app.handle_key(key);
                    self.launch = app.launch.take();
                    return quit;
                }
            }
        }
        false
    }

    fn choose(&mut self, path: PathBuf) -> bool {
        match directory(&path) {
            Ok(p) if p.to_str().is_some_and(|s| !s.contains(char::is_control)) => {
                self.chosen = Some(p);
                true
            }
            Ok(_) => {
                self.notify("请选择不含控制字符的 UTF-8 目录".into());
                false
            }
            Err(e) => {
                self.notify(e.to_string());
                false
            }
        }
    }

    pub(super) fn finish(&self, file: Option<&Path>) -> GiftResult<()> {
        if let Some(path) = &self.chosen {
            if let Some(file) = file {
                std::fs::File::create_new(file)
                    .and_then(|mut f| f.write_all(path.as_os_str().as_encoded_bytes()))
                    .map_err(|e| GiftError::io(file, e))?;
            } else {
                println!("{}", path.display());
            }
        }
        Ok(())
    }

    pub(super) fn returned(&mut self, label: &str, result: std::io::Result<()>) {
        if self.reading {
            self.readers[0].reload();
        }
        if let Some(app) = &mut self.app {
            app.refresh();
        }
        if let Err(e) = result {
            self.notify(format!("打开{label}失败 {e}"));
        }
    }

    pub(super) fn draw(&mut self, f: &mut Frame) {
        let theme = &self.theme;
        if self.reading {
            let [header, body, status] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(1),
                Constraint::Length(1),
            ])
            .areas(f.area());
            let root = self
                .root
                .as_deref()
                .map(safe)
                .unwrap_or_else(|| "未发现 gift 工作区".into());
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" gift ", theme.brand_style()),
                    Span::styled(" w 工作台  Ctrl+P 切换  g 目录  ", theme.accent_style()),
                    Span::styled(root, theme.muted_style()),
                ])),
                header,
            );
            self.readers[0].render(f, body, theme);
            let line = if self.note.is_empty() {
                Line::from(vec![
                    Span::styled(
                        if status.width < 68 {
                            " C 选定  ".into()
                        } else {
                            format!(" {} / 6  Ctrl+T 上次  C 选定退出  ", self.readers.len())
                        },
                        theme.accent_alt_style(),
                    ),
                    Span::raw({
                        let path = safe(&self.cwd);
                        let available = usize::from(status.width)
                            .saturating_sub(if status.width < 68 { 10 } else { 34 });
                        if Line::from(path.as_str()).width() > available {
                            let tail = path.chars().rev().take(available / 2).collect::<Vec<_>>();
                            format!("…{}", tail.into_iter().rev().collect::<String>())
                        } else {
                            path
                        }
                    }),
                ])
            } else {
                Line::styled(
                    self.note.replace(char::is_control, "�"),
                    theme.warning_style(),
                )
            };
            f.render_widget(Paragraph::new(line), status);
        } else if let Some(a) = &mut self.app {
            render(f, a);
        }
        if let Some(prompt) = &self.prompt {
            let area = f.area();
            let w = area.width.min(96);
            let h = area.height.min(if matches!(prompt, Prompt::Path(_)) {
                3
            } else {
                14
            });
            let popup = Rect::new((area.width - w) / 2, (area.height - h) / 3, w, h);
            f.render_widget(Clear, popup);
            let (title, s) = match prompt {
                Prompt::Path(s) => ("打开目录 · Enter 确认", s),
                Prompt::Switch(s, _) => ("切换工作区 · ↑↓ 选择", s),
            };
            let block = panel_block(title.into(), theme);
            let inner = block.inner(popup);
            f.render_widget(block, popup);
            let [input, list] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inner);
            let line = Line::styled(format!("> {s}▏"), theme.accent_style());
            let offset = line.width().saturating_sub(input.width as usize);
            f.render_widget(Paragraph::new(line).scroll((0, offset as u16)), input);
            if let Prompt::Switch(_, i) = prompt {
                let rows = self.choices(s);
                if rows.is_empty() {
                    let msg = match &self.app {
                        _ if self.locating.is_some() => "正在读取工作树…",
                        None if self.root.is_some() => {
                            self.target_error.as_deref().unwrap_or("没有匹配项")
                        }
                        Some(a) if a.loading => "正在读取工作树…",
                        Some(a) => a.error.as_deref().unwrap_or("没有匹配项"),
                        None => "没有匹配项，Esc 后按 g 输入目录",
                    };
                    f.render_widget(Paragraph::new(msg), list);
                } else {
                    let items = List::new(rows.into_iter().map(|(label, _)| ListItem::new(label)))
                        .highlight_style(theme.selected_style(true))
                        .highlight_symbol("> ");
                    f.render_stateful_widget(
                        items,
                        list,
                        &mut ListState::default().with_selected(Some(*i)),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, process::Command, time::Instant};
    use tempfile::tempdir;

    fn start(path: &Path) -> Desk {
        let args = Args::parse_from(["gift-tui", path.to_str().unwrap()]);
        Desk::start(&args).unwrap()
    }
    fn wait(d: &mut Desk) {
        let end = Instant::now() + Duration::from_secs(5);
        while d.busy() {
            assert!(Instant::now() < end);
            if !d.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
    fn press(d: &mut Desk, c: char) -> bool {
        d.key(KeyEvent::new(KeyCode::Char(c), event::KeyModifiers::NONE))
    }

    #[test]
    fn nested_workspace_switch_drops_old_results_and_retains_readers() {
        let tmp = tempdir().unwrap();
        let outer = tmp.path().join("outer");
        let inner = outer.join("inner");
        Controller::init(&outer).unwrap();
        Controller::init(&inner).unwrap();
        let mut d = start(tmp.path());
        assert!(d.root.is_none());
        assert!(d.reading);
        press(&mut d, 'w');
        assert!(d.app.is_none());
        assert!(!tmp.path().join(".gift").exists());
        d.open(&inner.join("projects"));
        assert_eq!(d.root.as_ref(), Some(&inner));
        press(&mut d, 'w');
        assert_eq!(d.app.as_ref().unwrap().root, inner);
        d.open(&outer);
        assert!(d.app.is_none());
        assert_eq!(d.root.as_ref(), Some(&outer));
        d.key(KeyEvent::new(
            KeyCode::Char('t'),
            event::KeyModifiers::CONTROL,
        ));
        assert_eq!(d.root, Some(inner));
        for i in 0..8 {
            let dir = tmp.path().join(i.to_string());
            fs::create_dir(&dir).unwrap();
            d.open(&dir);
        }
        assert_eq!(d.readers.len(), 6);
    }

    #[test]
    fn switcher_uses_topology_and_board_selects_nested_repo() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        Controller::init(root).unwrap();
        let mut controller = Controller::open(root).unwrap();
        for name in ["alpha", "beta"] {
            let repo = root.join("projects").join(name);
            fs::create_dir_all(repo.join("src")).unwrap();
            for args in [
                &["init", "-b", "main"][..],
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.test",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "initial",
                ],
            ] {
                let out = Command::new("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args(args)
                    .output()
                    .unwrap();
                assert!(out.status.success());
            }
            controller
                .add_project(&repo, gift_core::ProjectOptions::default())
                .unwrap();
        }
        let mut d = start(&root.join("projects/beta/src"));
        d.key(KeyEvent::new(
            KeyCode::Char('p'),
            event::KeyModifiers::CONTROL,
        ));
        wait(&mut d);
        assert_eq!(d.targets.len(), 2);
        assert_eq!(d.targets[0].worktrees[0].dirty, None);
        assert!(d.app.is_none());
        assert_eq!(d.choices("alpha").len(), 1);
        d.prompt = None;
        press(&mut d, 'w');
        wait(&mut d);
        let a = d.app.as_ref().unwrap();
        assert_eq!(a.selected_project().unwrap().project.id, "beta");
        assert_eq!(a.selected_worktree().unwrap().dirty, Some(false));
        press(&mut d, '4');
        assert!(d.cwd.ends_with("beta/src"));
    }

    #[test]
    fn directory_export_requires_confirmation_and_never_overwrites() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("中文 space");
        fs::create_dir(&dir).unwrap();
        let file = tmp.path().join("cwd");
        let mut d = start(&dir);
        wait(&mut d);
        assert!(press(&mut d, 'q'));
        d.finish(Some(&file)).unwrap();
        assert!(!file.exists());
        assert!(press(&mut d, 'C'));
        d.finish(Some(&file)).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            dir.canonicalize().unwrap().to_str().unwrap()
        );
        assert!(d.finish(Some(&file)).is_err());
        let args = Args::parse_from(["gift-tui", "--root", dir.to_str().unwrap()]);
        assert!(Desk::start(&args).is_err());
    }
}
