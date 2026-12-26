use super::*;
use gift_core::commit::Preview;
use scm::safe;

enum State {
    Loading(Receiver<GiftResult<Preview>>),
    Editing(Preview),
    Confirming(Preview),
    Writing(Receiver<GiftResult<String>>),
    Done(String),
    Failed(String),
}

pub(super) struct Editor {
    root: PathBuf,
    branch: String,
    state: State,
    title: String,
    body: String,
    in_body: bool,
    scroll: usize,
    page: usize,
    limit: usize,
    visible: bool,
    changed: bool,
    notice: Option<String>,
    file_rows: Vec<String>,
    file_width: Option<u16>,
}

fn background<T: Send + 'static>(
    job: impl FnOnce() -> GiftResult<T> + Send + 'static,
) -> Receiver<GiftResult<T>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(job());
    });
    rx
}
fn receive<T>(rx: &Receiver<GiftResult<T>>) -> Option<GiftResult<T>> {
    match rx.try_recv() {
        Ok(r) => Some(r),
        Err(mpsc::TryRecvError::Empty) => None,
        Err(_) => Some(Err(GiftError::Other(
            "提交线程中断，请检查 git log 和 git status".into(),
        ))),
    }
}
impl Editor {
    pub(super) fn new(root: PathBuf, branch: String) -> Self {
        let path = root.clone();
        let name = branch.clone();
        Self {
            root,
            branch,
            state: State::Loading(background(move || Preview::read(&path, &name))),
            title: String::new(),
            body: String::new(),
            in_body: false,
            scroll: 0,
            page: 1,
            limit: 0,
            visible: false,
            changed: false,
            notice: None,
            file_rows: Vec::new(),
            file_width: None,
        }
    }
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Loading(_) | State::Writing(_))
    }
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }
    pub(super) fn poll(&mut self) -> bool {
        let next = match &self.state {
            State::Loading(rx) => receive(rx).map(|r| r.map(State::Editing)),
            State::Writing(rx) => receive(rx).map(|r| {
                r.map(|id| {
                    self.changed = true;
                    State::Done(id)
                })
            }),
            _ => None,
        };
        if let Some(result) = next {
            self.file_rows.clear();
            self.file_width = None;
            self.state = result.unwrap_or_else(|e| State::Failed(safe(&e.to_string())));
            self.scroll = 0;
            return true;
        }
        false
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press || matches!(self.state, State::Writing(_)) {
            return false;
        }
        let ctrl = key.modifiers.contains(event::KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('c') {
            return true;
        }
        let confirm = matches!(self.state, State::Confirming(_));
        self.notice = None;
        match key.code {
            KeyCode::Esc if !confirm => return true,
            KeyCode::Down => self.scroll = (self.scroll + 1).min(self.limit),
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::PageDown => self.scroll = (self.scroll + self.page).min(self.limit),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(self.page),
            KeyCode::Home => self.scroll = 0,
            KeyCode::End => self.scroll = self.limit,
            _ if matches!(self.state, State::Done(_) | State::Failed(_)) => {
                return matches!(key.code, KeyCode::Enter | KeyCode::Char('q'));
            }
            _ if self.busy() => {}
            KeyCode::Esc | KeyCode::Char('n') if confirm => {
                if let State::Confirming(p) =
                    std::mem::replace(&mut self.state, State::Failed(String::new()))
                {
                    self.state = State::Editing(p);
                    self.scroll = 0;
                }
            }
            KeyCode::Char('y') if confirm && key.modifiers.is_empty() && self.visible => {
                if let State::Confirming(p) =
                    std::mem::replace(&mut self.state, State::Failed(String::new()))
                {
                    let title = self.title.clone();
                    let body = self.body.clone();
                    self.state = State::Writing(background(move || p.submit(&title, &body)));
                }
            }
            _ if confirm => {}
            KeyCode::F(2) | KeyCode::Char('s') if key.code == KeyCode::F(2) || ctrl => {
                if self.title.trim().is_empty() {
                    self.notice = Some("请填写提交标题".into());
                } else if let State::Editing(p) =
                    std::mem::replace(&mut self.state, State::Failed(String::new()))
                {
                    self.state = State::Confirming(p);
                    self.visible = false;
                    self.scroll = 0;
                }
            }
            KeyCode::Tab | KeyCode::BackTab => self.in_body = !self.in_body,
            KeyCode::Enter if !self.in_body => self.in_body = true,
            KeyCode::Enter | KeyCode::Char(_) | KeyCode::Backspace if !ctrl => {
                let (value, limit) = if self.in_body {
                    (&mut self.body, 8192)
                } else {
                    (&mut self.title, 512)
                };
                match key.code {
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Enter if value.len() < limit => value.push('\n'),
                    KeyCode::Char(c) if !c.is_control() && value.len() + c.len_utf8() <= limit => {
                        value.push(c);
                    }
                    _ => self.notice = Some("输入已达上限".into()),
                }
            }
            _ => {}
        }
        false
    }
    pub(super) fn render(&mut self, f: &mut Frame, area: Rect, theme: &Theme) {
        let confirm = matches!(self.state, State::Confirming(_));
        let edit = matches!(self.state, State::Editing(_));
        let [header, inputs, list, hint] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(if edit { 4 } else { 0 }),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let mut lines = Vec::<String>::new();
        let (title, help) = match &self.state {
            State::Loading(_) => ("读取暂存区…".into(), "Esc 关闭"),
            State::Writing(_) => ("核验并提交中…".into(), "请等待 Git 完成"),
            State::Done(id) => {
                lines.push(id.clone());
                ("本地提交成功".into(), "Enter/Esc 返回")
            }
            State::Failed(e) => {
                lines.push(e.clone());
                ("无法提交".into(), "Enter/Esc 返回")
            }
            State::Editing(p) | State::Confirming(p) => {
                lines.push(format!("工作树 {}", safe(&self.root.to_string_lossy())));
                lines.push(format!("分支 {}", safe(&self.branch)));
                if confirm {
                    lines.push(format!("标题 {}", safe(self.title.trim())));
                    lines.push("── 提交正文 ──".into());
                    lines.extend(
                        self.body
                            .trim_end()
                            .split('\n')
                            .map(|s| format!("│ {}", safe(s))),
                    );
                }
                lines.push("── 已暂存文件清单 ──".into());
                if self.file_width != Some(list.width) {
                    self.file_rows = p
                        .files()
                        .iter()
                        .flat_map(|(kind, path)| {
                            wrapped(
                                &format!("{kind} {}", safe(&path.replace('\\', "\\\\"))),
                                list.width,
                            )
                        })
                        .collect();
                    self.file_width = Some(list.width);
                }
                if edit {
                    let [t, b] =
                        Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(inputs);
                    for (rect, label, value, active) in [
                        (t, "标题", &self.title, !self.in_body),
                        (b, "正文", &self.body, self.in_body),
                    ] {
                        let s = format!(
                            "{label} {}{}",
                            value.split('\n').map(safe).collect::<Vec<_>>().join("\n"),
                            if active { "▏" } else { "" }
                        );
                        let rows = wrapped(&s, rect.width);
                        let skip = rows.len().saturating_sub(usize::from(rect.height));
                        let text = rows
                            .into_iter()
                            .skip(skip)
                            .map(Line::raw)
                            .collect::<Vec<_>>();
                        f.render_widget(
                            Paragraph::new(text).style(if active {
                                theme.accent_style()
                            } else {
                                theme.text_style()
                            }),
                            rect,
                        );
                    }
                }
                (
                    format!(
                        "{} · 已暂存 {} 项",
                        if confirm {
                            "确认本地提交"
                        } else {
                            "本地提交"
                        },
                        p.files().len()
                    ),
                    if confirm {
                        "y 确认  n/Esc 编辑  ↑↓ 滚动"
                    } else {
                        "F2/Ctrl+S 确认  Tab 标题/正文  ↑↓ 清单  Esc 关闭"
                    },
                )
            }
        };
        let rows = lines
            .iter()
            .flat_map(|s| wrapped(s, list.width))
            .collect::<Vec<_>>();
        self.page = usize::from(list.height).max(1);
        let files = if edit || confirm {
            self.file_rows.as_slice()
        } else {
            &[]
        };
        self.limit = (rows.len() + files.len()).saturating_sub(self.page);
        self.scroll = self.scroll.min(self.limit);
        let title = if self.limit > 0 {
            format!("{title}  {}/{}", self.scroll + 1, self.limit + 1)
        } else {
            title
        };
        f.render_widget(Paragraph::new(title).style(theme.title_style()), header);
        f.render_widget(
            Paragraph::new(
                rows.iter()
                    .chain(files)
                    .skip(self.scroll)
                    .take(self.page)
                    .map(|s| Line::raw(s.as_str()))
                    .collect::<Vec<_>>(),
            ),
            list,
        );
        self.visible = confirm && list.width >= 24 && list.height >= 4;
        let help = if confirm && !self.visible {
            "请放大终端 · Esc 编辑"
        } else {
            self.notice.as_deref().unwrap_or(help)
        };
        f.render_widget(
            Paragraph::new(help).style(if confirm || self.notice.is_some() {
                theme.warning_style()
            } else {
                theme.accent_style()
            }),
            hint,
        );
    }
}
fn wrapped(s: &str, width: u16) -> Vec<String> {
    let width = usize::from(width).max(1);
    let mut rows = vec![];
    for part in s.split('\n') {
        let mut row = String::new();
        let mut used = 0;
        for ch in part.chars() {
            let n = Span::raw(ch.to_string()).width();
            if used + n > width {
                rows.push(row);
                row = String::new();
                used = 0;
            }
            row.push(ch);
            used += n;
        }
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use gift_core::git;
    use ratatui::{Terminal, backend::TestBackend};
    fn wait(e: &mut Editor) {
        let start = std::time::Instant::now();
        while e.busy() {
            assert!(start.elapsed() < Duration::from_secs(5));
            e.poll();
            thread::park_timeout(Duration::from_millis(1));
        }
    }
    fn screen(e: &mut Editor, width: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(width, 14)).unwrap();
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        t.draw(|f| e.render(f, f.area(), &theme))
            .unwrap()
            .buffer
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .replace(' ', "")
    }
    fn press(e: &mut Editor, code: KeyCode) -> bool {
        e.key(KeyEvent::new(code, event::KeyModifiers::NONE))
    }
    #[test]
    fn preview_scroll_confirm_cancel_and_submit() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        git::run_ok(&root, &["init", "-b", "main"]).unwrap();
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.org"),
            ("core.hooksPath", "hooks"),
            ("commit.gpgSign", "false"),
        ] {
            git::run_ok(&root, &["config", k, v]).unwrap();
        }
        for i in 0..30 {
            std::fs::write(root.join(format!("test{i:02}")), "text").unwrap();
        }
        git::run_ok(&root, &["add", "."]).unwrap();
        let mut e = Editor::new(root.clone(), "main".into());
        wait(&mut e);
        assert!(screen(&mut e, 40).contains("test00"));
        press(&mut e, KeyCode::End);
        assert!(screen(&mut e, 40).contains("test29"));
        press(&mut e, KeyCode::F(2));
        assert!(matches!(e.state, State::Editing(_)));
        press(&mut e, KeyCode::Char('题'));
        press(&mut e, KeyCode::Enter);
        press(&mut e, KeyCode::Char('文'));
        press(&mut e, KeyCode::F(2));
        let preview = screen(&mut e, 110);
        assert!(preview.contains("提交正文") && preview.contains("已暂存文件清单"));
        press(&mut e, KeyCode::Esc);
        assert!(matches!(e.state, State::Editing(_)));
        press(&mut e, KeyCode::F(2));
        screen(&mut e, 20);
        press(&mut e, KeyCode::Char('y'));
        assert!(!e.busy());
        screen(&mut e, 40);
        press(&mut e, KeyCode::Char('y'));
        assert!(e.busy());
        assert!(!press(&mut e, KeyCode::Esc));
        wait(&mut e);
        assert!(e.take_changed());
        assert!(!e.take_changed());
        assert!(screen(&mut e, 110).contains(&git::text(&root, &["rev-parse", "HEAD"]).unwrap()));
        assert_eq!(
            git::text(&root, &["log", "-1", "--format=%B"]).unwrap(),
            "题\n\n文"
        );
    }
}
