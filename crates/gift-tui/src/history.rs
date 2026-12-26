use super::*;
use gift_core::history::{self, Commit, File, Scope};
use scm::{PatchView, safe};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Commits,
    Files,
    Patch,
}

enum Request {
    Log(Scope),
    Files(PathBuf, Commit),
    Patch(PathBuf, Commit, File),
}
enum ResultView {
    Log(PathBuf, Vec<Commit>),
    Files(Vec<File>),
    Patch(PatchView),
}
impl Request {
    fn load(self) -> GiftResult<ResultView> {
        Ok(match self {
            Self::Log(scope) => {
                let (root, list) = scope.load()?;
                ResultView::Log(root, list)
            }
            Self::Files(root, c) => ResultView::Files(c.files(&root)?),
            Self::Patch(root, c, file) => {
                let mut view = PatchView::default();
                view.set(&c.patch(&root, &file)?);
                ResultView::Patch(view)
            }
        })
    }
}

pub(super) struct History {
    scope: Scope,
    root: Option<PathBuf>,
    commits: Vec<Commit>,
    commit: usize,
    files: Vec<File>,
    file: usize,
    patch: PatchView,
    focus: Focus,
    page: usize,
    error: Option<String>,
    tx: Sender<(u64, Request)>,
    rx: Receiver<(u64, GiftResult<ResultView>)>,
    generation: u64,
    pending: Option<Focus>,
}

impl History {
    pub(super) fn new(dir: PathBuf) -> Self {
        Self::start(Scope::Recent(dir))
    }
    pub(super) fn for_file(file: PathBuf) -> Self {
        Self::start(Scope::File(file))
    }
    pub(super) fn for_commit(dir: PathBuf, oid: String) -> Self {
        Self::start(Scope::Commit(dir, oid))
    }
    fn start(scope: Scope) -> Self {
        let (tx, jobs) = mpsc::channel::<(u64, Request)>();
        let (results, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                let (id, job) = jobs.try_iter().last().unwrap_or(first);
                if results.send((id, job.load())).is_err() {
                    break;
                }
            }
        });
        let mut history = Self {
            scope,
            root: None,
            commits: vec![],
            commit: 0,
            files: vec![],
            file: 0,
            patch: PatchView::default(),
            focus: Focus::Commits,
            page: 10,
            error: None,
            tx,
            rx,
            generation: 0,
            pending: None,
        };
        history.reload();
        history
    }
    pub(super) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }
    pub(super) fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn reload(&mut self) {
        self.focus = self.outer();
        self.commits.clear();
        self.commit = 0;
        self.files.clear();
        self.file = 0;
        let scope = match (&self.scope, &self.root) {
            (Scope::Recent(_), Some(root)) => Scope::Recent(root.clone()),
            (Scope::Commit(_, oid), Some(root)) => Scope::Commit(root.clone(), oid.clone()),
            _ => self.scope.clone(),
        };
        self.request(Request::Log(scope));
    }
    fn outer(&self) -> Focus {
        if matches!(self.scope, Scope::Commit(..)) {
            Focus::Files
        } else {
            Focus::Commits
        }
    }
    fn request(&mut self, job: Request) {
        self.generation = self.generation.wrapping_add(1);
        self.error = None;
        self.patch = PatchView::default();
        self.pending = Some(match job {
            Request::Log(_) => Focus::Commits,
            Request::Files(..) => Focus::Files,
            Request::Patch(..) => Focus::Patch,
        });
        if self.tx.send((self.generation, job)).is_err() {
            self.disconnected();
        }
    }
    fn disconnected(&mut self) {
        self.pending = None;
        self.error = Some("历史读取线程已退出，请重新打开工作树".into());
    }
    fn select_commit(&mut self, i: usize) {
        self.commit = i;
        self.files.clear();
        self.file = 0;
        if let (Some(root), Some(c)) = (&self.root, self.commits.get(i)) {
            if let Some(file) = c.followed_file() {
                self.files.push(file.clone());
                self.select_file(0);
            } else {
                self.request(Request::Files(root.clone(), c.clone()));
            }
        }
    }
    fn select_file(&mut self, i: usize) {
        self.file = i;
        if let (Some(root), Some(c), Some(file)) =
            (&self.root, self.commits.get(self.commit), self.files.get(i))
        {
            self.request(Request::Patch(root.clone(), c.clone(), file.clone()));
        }
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.busy() {
            let (id, outcome) = match self.rx.try_recv() {
                Ok(pair) => pair,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.disconnected();
                    return true;
                }
            };
            if id != self.generation {
                continue;
            }
            self.pending = None;
            match outcome {
                Err(e) => self.error = Some(safe(&e.to_string())),
                Ok(ResultView::Log(root, commits)) => {
                    self.root = Some(root);
                    self.commits = commits;
                    self.select_commit(0);
                }
                Ok(ResultView::Files(files)) => {
                    self.files = files;
                    self.select_file(0);
                }
                Ok(ResultView::Patch(view)) => self.patch = view,
            }
            return true;
        }
        false
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::BackTab => {
                self.focus = match self.focus {
                    focus if focus == self.outer() => return key.code == KeyCode::Esc,
                    Focus::Patch if !matches!(self.scope, Scope::File(_)) => Focus::Files,
                    _ => Focus::Commits,
                }
            }
            KeyCode::Char('r') => self.reload(),
            KeyCode::Enter | KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Commits
                        if matches!(self.scope, Scope::File(_)) && !self.files.is_empty() =>
                    {
                        Focus::Patch
                    }
                    Focus::Commits if !self.commits.is_empty() => Focus::Files,
                    Focus::Files if !self.files.is_empty() => Focus::Patch,
                    Focus::Patch if key.code == KeyCode::Tab => self.outer(),
                    f => f,
                }
            }
            code if self.focus == Focus::Patch => self.patch.key(code),
            code @ KeyCode::Char('[' | ']') if !self.files.is_empty() => {
                self.focus = Focus::Patch;
                self.patch.key(code);
            }
            code => {
                let (pos, len) = if self.focus == Focus::Commits {
                    (self.commit, self.commits.len())
                } else {
                    (self.file, self.files.len())
                };
                let next = match code {
                    KeyCode::Up | KeyCode::Char('k') => pos.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => pos + 1,
                    KeyCode::PageUp => pos.saturating_sub(self.page),
                    KeyCode::PageDown => pos + self.page,
                    KeyCode::Home => 0,
                    KeyCode::End => len,
                    _ => pos,
                }
                .min(len.saturating_sub(1));
                if next != pos {
                    if self.focus == Focus::Commits {
                        self.select_commit(next);
                    } else {
                        self.select_file(next);
                    }
                }
            }
        }
        false
    }

    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [summary, body, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let details = self
            .commits
            .get(self.commit)
            .map(|c| {
                let base = match c.parent_count() {
                    0 => "根提交",
                    1 => "父提交",
                    _ => "合并 · 第一父",
                };
                format!(
                    " {}  {}  {}  {}  {}",
                    c.short(),
                    base,
                    c.date,
                    safe(&c.author),
                    safe(&c.subject)
                )
            })
            .unwrap_or_else(|| " 提交历史".into());
        frame.render_widget(Paragraph::new(details).style(theme.accent_style()), summary);
        let areas = if body.width >= 76 {
            let [side, patch] =
                Layout::horizontal([Constraint::Percentage(38), Constraint::Min(1)]).areas(body);
            let [log, files] = match self.scope {
                Scope::Recent(_) => {
                    Layout::vertical([Constraint::Percentage(55), Constraint::Min(1)]).areas(side)
                }
                Scope::File(_) => [side, Rect::default()],
                Scope::Commit(..) => [Rect::default(), side],
            };
            [log, files, patch]
        } else {
            let mut parts = [Rect::default(); 3];
            parts[self.focus as usize] = body;
            parts
        };
        let [log, files, patch] = areas;
        self.page = usize::from(areas[self.focus as usize].height.saturating_sub(2)).max(1);
        for (area, focus, selection, len, title) in [
            (
                log,
                Focus::Commits,
                self.commit,
                self.commits.len(),
                match &self.scope {
                    Scope::File(file) => format!(
                        "文件历史 · {}",
                        safe(&file.file_name().unwrap_or_default().to_string_lossy())
                    ),
                    _ => format!("提交历史 · 最近 {} 条以内", history::RECENT),
                },
            ),
            (
                files,
                Focus::Files,
                self.file,
                self.files.len(),
                format!("提交文件 · {}", self.files.len()),
            ),
        ] {
            if area.is_empty() {
                continue;
            }
            let active = self.focus == focus;
            let block = panel_block(title, theme).border_style(if active {
                theme.accent_style()
            } else {
                theme.border_style()
            });
            let inner = block.inner(area);
            frame.render_widget(block, area);
            if len == 0 {
                let message = if self.pending == Some(focus)
                    || self.pending == Some(Focus::Commits) && self.outer() == Focus::Files
                {
                    "读取中…"
                } else if self.error.is_some() || self.pending == Some(Focus::Commits) {
                    ""
                } else if focus == Focus::Commits && matches!(self.scope, Scope::File(_)) {
                    "当前分支没有该文件的提交记录"
                } else if focus == Focus::Commits {
                    "尚无提交"
                } else {
                    "无文件变更"
                };
                frame.render_widget(Paragraph::new(message), inner);
                continue;
            }
            let height = inner.height as usize;
            let start = (selection + 1).saturating_sub(height);
            let lines = (start..len.min(start + height))
                .map(|i| {
                    let text = if focus == Focus::Commits {
                        let c = &self.commits[i];
                        format!("{} {}", c.short(), safe(&c.subject))
                    } else {
                        let file = &self.files[i];
                        let old = file
                            .old_path
                            .as_ref()
                            .map_or(String::new(), |s| format!("{} → ", safe(s)));
                        format!("{} {old}{}", file.status, safe(&file.path))
                    };
                    if i == selection {
                        Line::styled(
                            format!("> {text}"),
                            if active {
                                theme.selected_style(true)
                            } else {
                                theme.accent_style()
                            },
                        )
                    } else {
                        Line::raw(format!("  {text}"))
                    }
                })
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(lines), inner);
        }
        if !patch.is_empty() {
            let name = self.files.get(self.file).map_or("", |f| f.path.as_str());
            let title = format!(
                "{}历史差异 · {name}",
                if self.focus == Focus::Patch { "> " } else { "" }
            );
            if !self.busy() && self.error.is_none() && !name.is_empty() {
                self.patch.render(frame, patch, theme, &title);
            } else {
                let msg = if self.busy() {
                    "正在读取历史…"
                } else {
                    ""
                };
                frame.render_widget(
                    Paragraph::new(msg).block(panel_block(safe(&title), theme)),
                    patch,
                );
            }
        }
        let hint_line = if let Some(e) = &self.error {
            Line::styled(e.as_str(), theme.warning_style())
        } else if body.width < 76 || !matches!(self.scope, Scope::Recent(_)) {
            Line::raw("Enter 下一层  Esc 返回  [ ] 块  r 刷新")
        } else {
            Line::raw(" ↑↓ 选择  Enter/Tab 提交→文件→差异  [ ] 变更块  Esc 返回  r 刷新")
        };
        frame.render_widget(Paragraph::new(hint_line), hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};

    fn wait(view: &mut History) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while view.busy() {
            assert!(Instant::now() < deadline);
            if !view.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
        assert!(view.error.is_none(), "{:?}", view.error);
    }
    fn screen(view: &mut History, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 18)).unwrap();
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let frame = terminal
            .draw(|frame| view.render(frame, frame.area(), &theme))
            .unwrap();
        frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
            .replace(' ', "")
    }
    fn press(view: &mut History, key: KeyCode) -> bool {
        view.key(KeyEvent::new(key, event::KeyModifiers::NONE))
    }

    #[test]
    fn file_and_exact_commit_keep_scope_on_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let run = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .trim_end()
                .to_owned()
        };
        run(&["init", "-b", "main"]);
        fs::write(dir.join("before"), "first_patch\n").unwrap();
        fs::write(dir.join("unrelated"), "other_patch\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "origin"]);
        let oid = run(&["rev-parse", "HEAD"]);
        run(&["mv", "before", "after"]);
        run(&["commit", "-m", "rename"]);
        let mut history = History::for_file(dir.join("after"));
        wait(&mut history);
        assert!(screen(&mut history, 110).contains("renametoafter"));
        press(&mut history, KeyCode::Char('r'));
        wait(&mut history);
        assert!(screen(&mut history, 40).contains("文件历史"));
        press(&mut history, KeyCode::End);
        wait(&mut history);
        press(&mut history, KeyCode::Enter);
        let text = screen(&mut history, 40);
        assert!(
            text.contains("+first_patch") && !text.contains("other_patch"),
            "{text}"
        );
        assert!(!press(&mut history, KeyCode::Esc));
        assert!(press(&mut history, KeyCode::Esc));
        let mut detail = History::for_commit(dir, oid);
        wait(&mut detail);
        press(&mut detail, KeyCode::Char('r'));
        wait(&mut detail);
        let text = screen(&mut detail, 40);
        assert!(
            text.contains("unrelated") && text.contains("before"),
            "{text}"
        );
        press(&mut detail, KeyCode::Down);
        wait(&mut detail);
        assert!(screen(&mut detail, 110).contains("+other_patch"));
        assert!(press(&mut detail, KeyCode::Esc));
    }
    #[test]
    fn rapid_selection_keeps_correct_commit_and_esc_returns_one_level() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
        };
        run(&["init", "-b", "main"]);
        let mut view = History::new(dir.to_owned());
        wait(&mut view);
        assert!(screen(&mut view, 40).contains("尚无提交"));
        for (file, text) in [
            ("one\nfile", "initial"),
            ("two", "second"),
            ("three", "last"),
        ] {
            fs::write(dir.join(file), format!("{text}\n")).unwrap();
            run(&["add", "."]);
            run(&["commit", "-m", text]);
        }
        view.reload();
        wait(&mut view);
        assert!(screen(&mut view, 110).contains("+last"));
        for key in [
            KeyCode::Down,
            KeyCode::End,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Enter,
        ] {
            assert!(!press(&mut view, key));
        }
        wait(&mut view);
        assert!(screen(&mut view, 40).contains("one\\nfile"));
        press(&mut view, KeyCode::Enter);
        press(&mut view, KeyCode::Char(']'));
        let text = screen(&mut view, 40);
        assert!(text.contains("+initial"), "{text}");
        assert!(!press(&mut view, KeyCode::Esc));
        assert!(!press(&mut view, KeyCode::Esc));
        assert!(press(&mut view, KeyCode::Esc));
    }
}
