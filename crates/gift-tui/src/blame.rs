use super::*;
use gift_core::blame::{Source, inspect};
use scm::safe;

enum State {
    Loading(Receiver<GiftResult<Source>>),
    Ready(Source),
    Failed(String),
}

pub(super) struct Blame {
    file: PathBuf,
    selected: usize,
    page: usize,
    state: State,
}

impl Blame {
    pub(super) fn new(file: PathBuf, line: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        let path = file.clone();
        thread::spawn(move || {
            let _ = tx.send(inspect(&path));
        });
        Self {
            file,
            selected: line.saturating_sub(1),
            page: 10,
            state: State::Loading(rx),
        }
    }
    pub(super) fn busy(&self) -> bool {
        matches!(self.state, State::Loading(_))
    }
    pub(super) fn poll(&mut self) -> bool {
        let State::Loading(rx) = &self.state else {
            return false;
        };
        self.state = match rx.try_recv() {
            Ok(Ok(source)) => {
                self.selected = self.selected.min(source.rows.len().saturating_sub(1));
                State::Ready(source)
            }
            Ok(Err(e)) => State::Failed(safe(&e.to_string())),
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                State::Failed("读取线程已退出，按 r 重试".into())
            }
        };
        true
    }
    pub(super) fn commit(&self) -> Option<(PathBuf, String)> {
        let State::Ready(source) = &self.state else {
            return None;
        };
        let row = source.rows.get(self.selected)?;
        Some((
            self.file.parent()?.to_owned(),
            row.revision.as_ref()?.oid.clone(),
        ))
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<usize> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if key.code == KeyCode::Char('r') && !self.busy() {
            *self = Self::new(self.file.clone(), self.selected + 1);
            return None;
        }
        let State::Ready(source) = &self.state else {
            return None;
        };
        let delta = match key.code {
            KeyCode::Enter => return Some(self.selected + 1),
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -(self.page as isize),
            KeyCode::PageDown => self.page as isize,
            KeyCode::Home => isize::MIN,
            KeyCode::End => isize::MAX,
            _ => return None,
        };
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(source.rows.len().saturating_sub(1));
        None
    }
    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [title, meta, summary, body, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let name = safe(&self.file.file_name().unwrap_or_default().to_string_lossy());
        let status = match &self.state {
            State::Ready(s) if s.truncated => format!("前 {} 行 · ", s.rows.len()),
            _ => String::new(),
        };
        frame.render_widget(
            Paragraph::new(format!(" Git Blame · {status}{name}")).style(theme.title_style()),
            title,
        );
        let hint = if self.commit().is_none() {
            "↑↓ 选择  Enter 源码  r 刷新  Esc 返回"
        } else if area.width < 68 {
            "H 提交详情  Enter 源码  Esc 返回"
        } else {
            "H 提交详情  ↑↓ 选择  PgUp/PgDn 翻页  Home/End 首尾  Enter 源码  r 刷新  L/Esc 返回"
        };
        frame.render_widget(Paragraph::new(hint).style(theme.muted_style()), keys);
        let source = match &self.state {
            State::Loading(_) => {
                frame.render_widget(Paragraph::new("正在读取行归属…"), meta);
                return;
            }
            State::Failed(error) => {
                frame.render_widget(
                    Paragraph::new("无法读取行归属").style(theme.warning_style()),
                    meta,
                );
                frame.render_widget(
                    Paragraph::new(error.as_str()).wrap(Wrap { trim: false }),
                    body,
                );
                return;
            }
            State::Ready(source) => source,
        };
        let Some(current) = source.rows.get(self.selected) else {
            return;
        };
        let (info, subject) = match &current.revision {
            Some(r) => (
                format!(" {}  {}  {}", &r.oid[..10], r.date, safe(&r.author)),
                safe(&r.summary),
            ),
            None => (" 未提交".into(), "当前工作区内容".into()),
        };
        frame.render_widget(Paragraph::new(info).style(theme.accent_style()), meta);
        frame.render_widget(
            Paragraph::new(format!(" {subject}")).style(theme.text_style()),
            summary,
        );
        let block = panel_block(format!("源码 · 第 {} 行", self.selected + 1), theme);
        let inner = block.inner(body);
        frame.render_widget(block, body);
        self.page = usize::from(inner.height).max(1);
        let start = self
            .selected
            .saturating_sub(self.page / 2)
            .min(source.rows.len().saturating_sub(self.page));
        let lines = source
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(self.page)
            .map(|(i, row)| {
                let marker = if self.selected == i { ">" } else { " " };
                let prefix = if inner.width >= 68 {
                    match &row.revision {
                        Some(r) => format!("{} {}  ", &r.oid[..10], r.date),
                        None => "未提交                 ".into(),
                    }
                } else {
                    String::new()
                };
                let code = safe(
                    &row.code
                        .chars()
                        .take(4096)
                        .collect::<String>()
                        .replace('\t', "    "),
                );
                let number = format!("{marker}{:4}  {prefix}", i + 1);
                if self.selected == i {
                    Line::styled(format!("{number}{code}"), theme.selected_style(true))
                } else {
                    Line::from(vec![
                        Span::styled(number, theme.muted_style()),
                        Span::styled(code, theme.text_style()),
                    ])
                }
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};
    fn wait(b: &mut Blame) {
        let end = Instant::now() + Duration::from_secs(5);
        while b.busy() {
            assert!(Instant::now() < end);
            if !b.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
    fn key(b: &mut Blame, k: KeyCode) -> Option<usize> {
        b.key(KeyEvent::new(k, event::KeyModifiers::NONE))
    }
    fn screen(b: &mut Blame, w: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, 12)).unwrap();
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let frame = t.draw(|f| b.render(f, f.area(), &theme)).unwrap();
        frame.buffer.content.iter().map(|c| c.symbol()).collect()
    }
    #[test]
    fn narrow_screen_local_line_paging_and_refresh() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let file = root.join("-a\n*.rs");
        let mut body = (1..=50).map(|n| format!("row_{n}\n")).collect::<String>();
        fs::write(&file, &body).unwrap();
        for args in [
            &["init", "-b", "main"][..],
            &["add", "."],
            &["commit", "-m", "initial change"],
        ] {
            let out = Command::new("git")
                .current_dir(&root)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .args([
                    "-c",
                    "user.name=Example",
                    "-c",
                    "user.email=test@example.test",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success());
        }
        body = body.replace("row_20", "edited\x1b[31m");
        fs::write(&file, body).unwrap();
        let mut b = Blame::new(file.clone(), 20);
        wait(&mut b);
        let view = screen(&mut b, 40);
        assert!(
            view.replace(' ', "").contains("未提交")
                && view.contains("edited")
                && !view.contains('\x1b'),
            "{view}"
        );
        assert_eq!(key(&mut b, KeyCode::Enter), Some(20));
        key(&mut b, KeyCode::Down);
        let view = screen(&mut b, 110);
        assert!(view.contains("initial change") && view.contains("Example"));
        key(&mut b, KeyCode::PageDown);
        assert!(b.selected > 20);
        key(&mut b, KeyCode::PageUp);
        assert_eq!(b.selected, 20);
        key(&mut b, KeyCode::End);
        assert_eq!(key(&mut b, KeyCode::Enter), Some(50));
        fs::write(file, "").unwrap();
        key(&mut b, KeyCode::Char('r'));
        wait(&mut b);
        assert!(screen(&mut b, 40).replace(' ', "").contains("空文件"));
        assert_eq!(key(&mut b, KeyCode::Enter), None);
    }
}
