use super::*;
use gift_core::preflight::{Report, State, inspect};
use scm::safe;
use std::sync::Arc;

type Member = (String, String, Option<PathBuf>);
type Row = Result<Report, String>;

fn check((_, branch, path): &Member) -> Row {
    let root = path.as_deref().ok_or("缺失工作树")?;
    inspect(root, branch).map_err(|e| safe(&e.to_string()))
}

fn label(row: &Row) -> &'static str {
    match row.as_ref().map(|r| &r.state) {
        Ok(State::Clean) => "干净",
        Ok(State::Staged) => "有暂存",
        Ok(State::Unstaged) => "待暂存",
        Ok(State::Blocked(_)) => "阻碍",
        Err(_) => "异常",
    }
}

pub(super) struct Preflight {
    task: String,
    members: Arc<[Member]>,
    rows: Vec<Row>,
    selected: usize,
    page: usize,
    tx: Sender<u64>,
    rx: Receiver<(u64, Vec<Row>)>,
    generation: u64,
    pending: bool,
    failed: bool,
}

impl Preflight {
    pub(super) fn new(task: String, trees: Vec<Member>) -> Self {
        let members: Arc<[Member]> = trees.into();
        let sources = members.clone();
        let (tx, jobs) = mpsc::channel();
        let (results, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut next = None;
            'worker: while let Some(first) = next.take().or_else(|| jobs.recv().ok()) {
                let id = jobs.try_iter().last().unwrap_or(first);
                let mut rows = Vec::with_capacity(sources.len());
                for chunk in sources.chunks(4) {
                    thread::scope(|scope| {
                        let tasks = chunk
                            .iter()
                            .map(|member| scope.spawn(move || check(member)))
                            .collect::<Vec<_>>();
                        rows.extend(
                            tasks
                                .into_iter()
                                .map(|t| t.join().unwrap_or_else(|_| Err("检查线程中断".into()))),
                        );
                    });
                    match jobs.try_recv() {
                        Ok(new) => {
                            next = Some(new);
                            continue 'worker;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => break 'worker,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                if results.send((id, rows)).is_err() {
                    break;
                }
            }
        });
        let mut panel = Self {
            task: safe(&task),
            members,
            rows: vec![],
            selected: 0,
            page: 8,
            tx,
            rx,
            generation: 0,
            pending: false,
            failed: false,
        };
        panel.reload();
        panel
    }
    pub(super) fn reload(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.rows.clear();
        self.pending = self.tx.send(self.generation).is_ok();
        self.failed = !self.pending;
    }
    pub(super) fn busy(&self) -> bool {
        self.pending
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.pending {
            match self.rx.try_recv() {
                Ok((id, rows)) if id == self.generation => {
                    self.rows = rows;
                    self.pending = false;
                    return true;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending = false;
                    self.failed = true;
                    return true;
                }
            }
        }
        false
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<PathBuf> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let delta = match key.code {
            KeyCode::Char('r') => {
                self.reload();
                return None;
            }
            _ if self.rows.is_empty() => return None,
            KeyCode::Enter => {
                self.rows[self.selected].as_ref().ok()?;
                let path = self.members[self.selected].2.as_ref()?;
                if path.canonicalize().is_ok_and(|p| p == *path) && path.join(".git").exists() {
                    return Some(path.clone());
                }
                self.reload();
                return None;
            }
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
            .min(self.rows.len() - 1);
        None
    }
    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let narrow = area.width < 76;
        let [title, body, detail, keys] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(if area.height < 9 { 1 } else { 4 }),
            Constraint::Length(1),
        ])
        .areas(area);
        let status = if self.failed {
            "检查线程中断，请重新打开".into()
        } else if self.pending {
            "检查中…".into()
        } else if self.rows.is_empty() {
            "没有任务成员".into()
        } else {
            let failed = self.rows.iter().filter(|r| r.is_err()).count();
            let blocked = self
                .rows
                .iter()
                .filter(|r| {
                    matches!(
                        r,
                        Ok(Report {
                            state: State::Blocked(_),
                            ..
                        })
                    )
                })
                .count();
            format!("阻碍 {blocked}  异常 {failed}")
        };
        frame.render_widget(
            Paragraph::new(format!(
                "提交前检查 · {} 仓  {status}  {}",
                self.members.len(),
                self.task
            ))
            .style(theme.title_style()),
            title,
        );
        let block = panel_block("任务工作树".into(), theme);
        let inner = block.inner(body);
        frame.render_widget(block, body);
        self.page = usize::from(inner.height).max(1);
        let start = (self.selected + 1).saturating_sub(self.page);
        let rows = self
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(self.page)
            .map(|(i, row)| {
                let (project, branch, _) = &self.members[i];
                let active = i == self.selected;
                let mut text = format!(
                    "{} {}  {}",
                    if active { ">" } else { " " },
                    label(row),
                    safe(project)
                );
                if !narrow {
                    if let Ok(r) = row {
                        text.push_str(&format!(
                            "  已暂存 {}  未暂存 {}  未跟踪 {}  冲突 {}",
                            r.staged, r.unstaged, r.untracked, r.conflicts
                        ));
                    }
                    text.push_str(&format!("  {}", safe(branch)));
                }
                let style = if active {
                    theme.selected_style(true)
                } else if matches!(
                    row,
                    Err(_)
                        | Ok(Report {
                            state: State::Blocked(_),
                            ..
                        })
                ) {
                    theme.warning_style()
                } else {
                    theme.text_style()
                };
                Line::styled(text, style)
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(rows), inner);
        if let Some(row) = self.rows.get(self.selected) {
            let (project, branch, _) = &self.members[self.selected];
            let mut lines = vec![];
            match row {
                Ok(r) => {
                    let note = match &r.state {
                        State::Blocked(problems) => safe(&problems.join(" · ")),
                        State::Staged if r.unstaged + r.untracked > 0 => {
                            "索引检查通过，仍有未暂存或未跟踪文件".into()
                        }
                        State::Staged => "索引检查通过".into(),
                        State::Clean => "工作树干净".into(),
                        State::Unstaged => "尚无已暂存改动".into(),
                    };
                    lines.push(Line::styled(
                        note,
                        if matches!(r.state, State::Blocked(_)) {
                            theme.warning_style()
                        } else {
                            theme.accent_style()
                        },
                    ));
                    if narrow {
                        lines.push(Line::from(format!(
                            "已暂存 {} 未暂存 {} 未跟踪 {} 冲突 {}",
                            r.staged, r.unstaged, r.untracked, r.conflicts
                        )));
                    }
                }
                Err(e) => lines.push(Line::styled(e.as_str(), theme.warning_style())),
            }
            lines.push(Line::styled(
                format!("{}@{}", safe(project), safe(branch)),
                theme.muted_style(),
            ));
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), detail);
        }
        let hint = if narrow {
            "↑↓ 选择  Enter Git  r 刷新  Esc 返回"
        } else {
            "↑↓ 选择  Enter 打开 Git  r 刷新  Esc 返回  只读检查 · 不执行提交或项目脚本"
        };
        frame.render_widget(Paragraph::new(hint).style(theme.accent_style()), keys);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};

    fn settle(p: &mut Preflight) {
        let end = Instant::now() + Duration::from_secs(5);
        while p.busy() {
            assert!(Instant::now() < end);
            if !p.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
        assert!(!p.failed);
    }
    fn screen(p: &mut Preflight, width: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let frame = term.draw(|f| p.render(f, f.area(), &theme)).unwrap();
        frame
            .buffer
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .replace(' ', "")
    }
    #[test]
    fn mixed_members_narrow_screen_and_refresh_keep_selection() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let o = Command::new("git")
                .current_dir(&root)
                .args(args)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .output()
                .unwrap();
            assert!(o.status.success());
        };
        git(&["init", "-b", "main"]);
        fs::write(root.join("a"), "file\n").unwrap();
        let mut panel = Preflight::new(
            "task\x1b".into(),
            vec![
                ("absent".into(), "main".into(), None),
                ("wrong".into(), "other".into(), Some(root.clone())),
                ("ok".into(), "main".into(), Some(root.clone())),
            ],
        );
        let key = |code| KeyEvent::new(code, event::KeyModifiers::NONE);
        settle(&mut panel);
        let wide = screen(&mut panel, 110);
        assert!(wide.contains("异常2") && wide.contains("待暂存ok") && !wide.contains('\x1b'));
        assert!(panel.key(key(KeyCode::Enter)).is_none());
        panel.key(key(KeyCode::Down));
        assert!(screen(&mut panel, 40).contains("分支不匹配"));
        assert!(panel.key(key(KeyCode::Enter)).is_none());
        panel.key(key(KeyCode::End));
        assert!(screen(&mut panel, 40).contains("未跟踪1"));
        git(&["add", "a"]);
        for _ in 0..5 {
            panel.key(key(KeyCode::Char('r')));
        }
        assert!(panel.key(key(KeyCode::Enter)).is_none());
        settle(&mut panel);
        assert!(screen(&mut panel, 40).contains(">有暂存ok"));
        assert_eq!(panel.key(key(KeyCode::Enter)), Some(root.clone()));
        fs::write(root.join(".git/index.lock"), "").unwrap();
        panel.reload();
        settle(&mut panel);
        assert!(screen(&mut panel, 40).contains("索引锁存在"));
    }
}
