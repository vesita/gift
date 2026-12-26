use super::*;
use gift_core::{
    compare::{Branches, Pair, Tip},
    history::File,
};
use scm::{PatchView, safe};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Branches,
    Files,
    Patch,
}
enum Request {
    Refs,
    Files(Pair),
    Patch(Pair, File),
}
enum Reply {
    Refs(Branches),
    Files(Vec<File>),
    Patch(PatchView),
}
impl Request {
    fn run(self, dir: &Path) -> GiftResult<Reply> {
        Ok(match self {
            Self::Refs => Reply::Refs(Branches::read(dir)?),
            Self::Files(pair) => Reply::Files(pair.files()?),
            Self::Patch(pair, file) => {
                let mut patch = PatchView::default();
                patch.set(&pair.patch(&file)?);
                Reply::Patch(patch)
            }
        })
    }
}

pub(super) struct Compare {
    refs: Option<Branches>,
    base: usize,
    target: usize,
    editing_target: bool,
    files: Vec<File>,
    file: usize,
    patch: PatchView,
    focus: Focus,
    page: usize,
    tx: Sender<(u64, Request)>,
    rx: Receiver<(u64, GiftResult<Reply>)>,
    generation: u64,
    pending: bool,
    error: Option<String>,
}
impl Compare {
    pub(super) fn new(dir: PathBuf) -> Self {
        let (tx, jobs) = mpsc::channel::<(u64, Request)>();
        let (results, rx) = mpsc::sync_channel(1);
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                let (id, job) = jobs.try_iter().last().unwrap_or(first);
                if results.send((id, job.run(&dir))).is_err() {
                    break;
                }
            }
        });
        let mut view = Self {
            refs: None,
            base: 0,
            target: 0,
            editing_target: false,
            files: vec![],
            file: 0,
            patch: PatchView::default(),
            focus: Focus::Branches,
            page: 10,
            tx,
            rx,
            generation: 0,
            pending: false,
            error: None,
        };
        view.request(Request::Refs);
        view
    }
    pub(super) fn busy(&self) -> bool {
        self.pending
    }
    fn disconnected(&mut self) {
        self.pending = false;
        self.error = Some("比较线程已退出，请重新打开".into());
    }
    fn request(&mut self, req: Request) {
        self.error = None;
        self.patch = PatchView::default();
        self.pending = true;
        self.generation = self.generation.wrapping_add(1);
        if self.tx.send((self.generation, req)).is_err() {
            self.disconnected();
        }
    }
    fn tip(&self, target: bool, i: usize) -> Option<&Tip> {
        let refs = self.refs.as_ref()?;
        if target && i == 0 {
            Some(&refs.head)
        } else {
            refs.local.get(i - usize::from(target))
        }
    }
    fn pair(&self) -> Option<Pair> {
        Some(
            self.refs
                .as_ref()?
                .pair(self.tip(false, self.base)?, self.tip(true, self.target)?),
        )
    }
    fn files(&mut self) {
        self.file = 0;
        self.files.clear();
        if let Some(pair) = self.pair() {
            self.request(Request::Files(pair));
        }
    }
    fn select(&mut self, i: usize) {
        self.file = i;
        if let (Some(pair), Some(file)) = (self.pair(), self.files.get(i)) {
            self.request(Request::Patch(pair, file.clone()));
        }
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.pending {
            let (id, result) = match self.rx.try_recv() {
                Ok(x) => x,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(_) => {
                    self.disconnected();
                    return true;
                }
            };
            if id != self.generation {
                continue;
            }
            self.pending = false;
            match result {
                Err(e) => self.error = Some(safe(&e.to_string())),
                Ok(Reply::Refs(refs)) => {
                    self.base = refs.initial_base();
                    self.target = 0;
                    self.refs = Some(refs);
                    self.files();
                }
                Ok(Reply::Files(files)) => {
                    self.files = files;
                    self.select(0);
                }
                Ok(Reply::Patch(patch)) => self.patch = patch,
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
            KeyCode::Char('B') => return true,
            KeyCode::Char('r') => {
                self.focus = Focus::Branches;
                self.editing_target = false;
                self.refs = None;
                self.base = 0;
                self.target = 0;
                self.files.clear();
                self.file = 0;
                self.request(Request::Refs);
            }
            KeyCode::Esc | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Branches => return key.code == KeyCode::Esc,
                    Focus::Files => Focus::Branches,
                    Focus::Patch => Focus::Files,
                }
            }
            KeyCode::Tab | KeyCode::Enter => {
                self.focus = match self.focus {
                    Focus::Branches if self.pair().is_some() => Focus::Files,
                    Focus::Files if !self.files.is_empty() => Focus::Patch,
                    Focus::Patch if key.code == KeyCode::Tab => Focus::Branches,
                    f => f,
                }
            }
            code if self.focus == Focus::Patch => self.patch.key(code),
            code @ KeyCode::Char('[' | ']') if !self.files.is_empty() => {
                self.focus = Focus::Patch;
                self.patch.key(code);
            }
            KeyCode::Left | KeyCode::Right if self.focus == Focus::Branches => {
                self.editing_target = key.code == KeyCode::Right;
            }
            code => {
                let (pos, len) = self.selection(self.focus);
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
                    if self.focus == Focus::Files {
                        self.select(next);
                    } else {
                        if self.editing_target {
                            self.target = next;
                        } else {
                            self.base = next;
                        }
                        self.files();
                    }
                }
            }
        }
        false
    }
    fn selection(&self, focus: Focus) -> (usize, usize) {
        if focus == Focus::Files {
            return (self.file, self.files.len());
        }
        let n = self
            .refs
            .as_ref()
            .map_or(0, |r| r.local.len() + usize::from(self.editing_target));
        (
            if self.editing_target {
                self.target
            } else {
                self.base
            },
            n,
        )
    }
    fn label(&self, target: bool) -> String {
        self.tip(target, if target { self.target } else { self.base })
            .map_or_else(
                || "—".into(),
                |tip| format!("{}@{}", safe(tip.name()), tip.short()),
            )
    }
    fn list(&self, f: &mut Frame, area: Rect, theme: &Theme, focus: Focus) {
        if area.is_empty() {
            return;
        }
        let (pos, len) = self.selection(focus);
        let active = self.focus == focus;
        let title = if focus == Focus::Files {
            format!("变更文件 · {len}")
        } else if self.editing_target {
            "目标分支 · ← 选基准".into()
        } else {
            "基准分支 · → 选目标".into()
        };
        let block = panel_block(title, theme).border_style(if active {
            theme.accent_style()
        } else {
            theme.border_style()
        });
        let inner = block.inner(area);
        f.render_widget(block, area);
        if len == 0 {
            let msg = if self.pending {
                "读取中…"
            } else if self.error.is_some() {
                "比较失败"
            } else if self.pair().is_none() {
                "没有本地分支"
            } else {
                "两端无差异"
            };
            f.render_widget(Paragraph::new(msg), inner);
            return;
        }
        let height = usize::from(inner.height);
        let start = (pos + 1).saturating_sub(height);
        let rows = (start..len.min(start + height))
            .map(|i| {
                let text = if focus == Focus::Files {
                    let file = &self.files[i];
                    let old = file
                        .old_path
                        .as_ref()
                        .map_or(String::new(), |s| format!("{} → ", safe(s)));
                    format!("{} {old}{}", safe(&file.status), safe(&file.path))
                } else {
                    self.tip(self.editing_target, i)
                        .map_or(String::new(), |tip| {
                            format!("{}  {}", safe(tip.name()), tip.short())
                        })
                };
                if i == pos {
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
        f.render_widget(Paragraph::new(rows), inner);
    }
    pub(super) fn render(&mut self, f: &mut Frame, area: Rect, theme: &Theme) {
        let narrow = area.width < 76;
        let [header, body, hint] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        let summary = vec![
            Line::from(format!(" 基准  {}", self.label(false))),
            Line::from(format!(" 目标  {}  · 两端直接比较", self.label(true))),
        ];
        f.render_widget(Paragraph::new(summary).style(theme.title_style()), header);
        let [branches, files, patch] = if narrow {
            let mut panes = [Rect::default(); 3];
            panes[self.focus as usize] = body;
            panes
        } else {
            let [left, right] =
                Layout::horizontal([Constraint::Percentage(38), Constraint::Min(1)]).areas(body);
            let [branches, files] =
                Layout::vertical([Constraint::Percentage(40), Constraint::Min(1)]).areas(left);
            [branches, files, right]
        };
        self.page = usize::from(
            if self.focus == Focus::Branches {
                branches
            } else {
                files
            }
            .height
            .saturating_sub(2),
        )
        .max(1);
        self.list(f, branches, theme, Focus::Branches);
        self.list(f, files, theme, Focus::Files);
        if !patch.is_empty() {
            let title = format!(
                "{}分支差异 · {}",
                if self.focus == Focus::Patch { "> " } else { "" },
                self.files.get(self.file).map_or("", |x| x.path.as_str())
            );
            if !self.pending && self.error.is_none() && !self.files.is_empty() {
                self.patch.render(f, patch, theme, &title);
            } else {
                let msg = if self.pending {
                    "正在比较…"
                } else if self.error.is_some() {
                    "比较失败"
                } else if self.pair().is_none() {
                    "没有本地分支"
                } else {
                    "两端无差异"
                };
                f.render_widget(
                    Paragraph::new(msg).block(panel_block(safe(&title), theme)),
                    patch,
                );
            }
        }
        let line = if let Some(e) = &self.error {
            Line::styled(e.as_str(), theme.warning_style())
        } else if narrow {
            Line::raw("←→ 两端 Enter 下一层 Esc 返回 B 关闭")
        } else {
            Line::raw(
                " ←→ 基准/目标  ↑↓ 选择  Enter/Tab 文件→差异  [ ] 块  Esc 返回  r 刷新  B 关闭",
            )
        };
        f.render_widget(Paragraph::new(line), hint);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};

    fn settle(c: &mut Compare) {
        let until = Instant::now() + Duration::from_secs(4);
        while c.busy() {
            assert!(Instant::now() < until);
            if !c.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
        assert!(c.error.is_none(), "{:?}", c.error);
    }
    fn key(c: &mut Compare, k: KeyCode) -> bool {
        c.key(KeyEvent::new(k, event::KeyModifiers::NONE))
    }
    fn screen(c: &mut Compare, w: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, 18)).unwrap();
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let frame = t.draw(|f| c.render(f, f.area(), &theme)).unwrap();
        frame
            .buffer
            .content
            .iter()
            .map(|c| c.symbol())
            .collect::<String>()
            .replace(' ', "")
    }
    #[test]
    fn switch_endpoints_in_narrow_view_and_back_out() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(p)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        git(&["init", "-b", "main"]);
        git(&["commit", "--allow-empty", "-m", "base"]);
        git(&["branch", "base"]);
        fs::write(p.join("demo.rs"), "first\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "first"]);
        git(&["branch", "alternate"]);
        fs::write(p.join("demo.rs"), "second\n").unwrap();
        git(&["commit", "-am", "second"]);
        let mut c = Compare::new(p.to_owned());
        settle(&mut c);
        assert!(screen(&mut c, 110).contains("+second"));
        key(&mut c, KeyCode::Down);
        key(&mut c, KeyCode::Right);
        key(&mut c, KeyCode::Down);
        key(&mut c, KeyCode::Down);
        key(&mut c, KeyCode::Up);
        settle(&mut c);
        assert!(screen(&mut c, 40).contains("目标分支"));
        key(&mut c, KeyCode::Enter);
        assert!(screen(&mut c, 40).contains("demo.rs"));
        key(&mut c, KeyCode::Tab);
        assert!(screen(&mut c, 40).contains("+first"));
        assert!(!key(&mut c, KeyCode::Esc));
        assert!(!key(&mut c, KeyCode::Esc));
        assert!(key(&mut c, KeyCode::Esc));
        key(&mut c, KeyCode::Down);
        settle(&mut c);
        assert!(screen(&mut c, 110).contains("两端无差异"));
        key(&mut c, KeyCode::Char('r'));
        settle(&mut c);
        assert!(screen(&mut c, 110).contains("+second"));
        assert!(key(&mut c, KeyCode::Char('B')));
    }
}
