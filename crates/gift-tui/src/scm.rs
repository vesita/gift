use super::*;
use gift_core::scm::{Change, Layer, Snapshot, patch, scan};
use gift_core::stage::Selection;
use std::collections::HashMap;

pub(super) fn safe(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control()
            || matches!(ch,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{061c}'|'\u{200e}'|'\u{200f}')
        {
            output.extend(ch.escape_default());
        } else {
            output.push(ch);
        }
    }
    output
}

pub(super) fn group(layer: Layer) -> &'static str {
    match layer {
        Layer::Conflict => "冲突",
        Layer::Staged => "已暂存",
        Layer::Unstaged => "未暂存",
        Layer::Untracked => "未跟踪",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Meta,
    Hunk,
    Added,
    Removed,
    Context,
}

struct Row {
    kind: Kind,
    text: String,
    line: usize,
}

#[derive(Default)]
struct Diff {
    rows: Vec<Row>,
    hunks: Vec<usize>,
    width: usize,
}

// 普通补丁的行前缀占一列，合并差异则每个父提交各占一列。
fn header(text: &str) -> Option<(usize, usize)> {
    if !text.starts_with("@@") {
        return None;
    }
    let mut parts = text.split_ascii_whitespace();
    let marker = parts.next()?;
    if !matches!(marker, "@@" | "@@@") {
        return None;
    }
    let parents = marker.len() - 1;
    for _ in 0..parents {
        parts.next()?.strip_prefix('-')?;
    }
    let start = parts
        .next()?
        .strip_prefix('+')?
        .split(',')
        .next()?
        .parse()
        .ok()?;
    (parts.next()? == marker).then_some((parents, start))
}

impl Diff {
    fn parse(text: &str) -> Self {
        let mut diff = Self::default();
        let (mut parents, mut line) = (0, 1usize);
        for raw in text.lines() {
            let kind = if let Some((columns, start)) = header(raw) {
                parents = columns;
                line = start.max(1);
                diff.hunks.push(diff.rows.len());
                Kind::Hunk
            } else if parents == 0 {
                Kind::Meta
            } else {
                match raw.get(..parents) {
                    Some(prefix) if prefix.contains('-') => Kind::Removed,
                    Some(prefix) if prefix.contains('+') => Kind::Added,
                    Some(prefix) if prefix.trim().is_empty() => Kind::Context,
                    _ => Kind::Meta,
                }
            };
            let text = safe(&raw.replace('\t', "    "));
            diff.width = diff.width.max(Line::from(text.as_str()).width());
            diff.rows.push(Row { kind, text, line });
            if matches!(kind, Kind::Added | Kind::Context) {
                line = line.saturating_add(1);
            }
        }
        diff
    }

    fn source(&self, cursor: usize) -> usize {
        let Some(row) = self.rows.get(cursor) else {
            return 1;
        };
        if matches!(row.kind, Kind::Hunk | Kind::Meta) {
            return self.rows[cursor..]
                .iter()
                .find(|r| matches!(r.kind, Kind::Added | Kind::Removed))
                .map_or(row.line, |r| r.line);
        }
        row.line
    }
}

enum Request {
    Scan(PathBuf),
    Patch(PathBuf, String, Change),
    Apply(Box<Selection>, Option<usize>),
}
type Badges = HashMap<PathBuf, [char; 2]>;

fn badges(snapshot: &Snapshot) -> Badges {
    let mut badges = Badges::new();
    for c in &snapshot.changes {
        let pair = badges.entry(c.path.clone()).or_insert([' '; 2]);
        match c.layer {
            Layer::Conflict => *pair = ['U', 'U'],
            Layer::Staged => pair[0] = c.status,
            Layer::Unstaged => pair[1] = c.status,
            Layer::Untracked => *pair = ['?', '?'],
        }
    }
    badges
}

enum Reply {
    Scanned(Snapshot, Badges),
    Patched(Diff, Result<Box<Selection>, String>),
    Applied(Result<(), String>),
}

enum Action {
    Idle,
    Confirm(Box<Selection>, Option<usize>),
    Writing,
}

type Message = (u64, Result<Reply, String>);

pub(super) struct Panel {
    target_visible: bool,
    action: Action,
    selection: Option<Result<Box<Selection>, String>>,
    changed: bool,
    notice: Option<String>,
    badges: Badges,
    dir: PathBuf,
    snapshot: Option<Snapshot>,
    selected: usize,
    view: PatchView,
    focused: bool,
    page: usize,
    error: Option<String>,
    tx: Sender<(u64, Request)>,
    rx: Receiver<Message>,
    generation: u64,
    pending: bool,
    scanning: bool,
}

impl Panel {
    pub(super) fn new(dir: PathBuf) -> Self {
        let (tx, jobs) = mpsc::channel();
        let (results, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                let (id, job) = jobs.try_iter().last().unwrap_or(first);
                let result = match job {
                    Request::Scan(dir) => scan(&dir).map(|mut snapshot| {
                        snapshot.branch = safe(&snapshot.branch);
                        let marks = badges(&snapshot);
                        Reply::Scanned(snapshot, marks)
                    }),
                    Request::Patch(root, branch, change) => {
                        let selection = Selection::capture(&root, &branch, &change)
                            .map(Box::new)
                            .map_err(|e| safe(&e.to_string()));
                        patch(&root, &change).map(|text| {
                            Reply::Patched(
                                Diff::parse(&text),
                                selection.map(|s| Box::new(s.with_preview(text))),
                            )
                        })
                    }
                    Request::Apply(selection, hunk) => Ok(Reply::Applied(
                        match hunk {
                            Some(i) => selection.apply_hunk(i),
                            None => selection.apply(),
                        }
                        .map_err(|e| safe(&e.to_string())),
                    )),
                };
                if results
                    .send((id, result.map_err(|e| safe(&e.to_string()))))
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut panel = Self {
            target_visible: false,
            action: Action::Idle,
            selection: None,
            changed: false,
            notice: None,
            badges: Badges::new(),
            dir,
            snapshot: None,
            selected: 0,
            view: PatchView::default(),
            focused: false,
            page: 10,
            error: None,
            tx,
            rx,
            generation: 0,
            pending: false,
            scanning: false,
        };
        panel.reload();
        panel
    }
    pub(super) fn root(&self) -> Option<&Path> {
        self.snapshot.as_ref().map(|s| s.root.as_path())
    }
    pub(super) fn branch(&self) -> Option<&str> {
        self.snapshot.as_ref().map(|s| s.branch.as_str())
    }
    pub(super) fn count(&self) -> Option<usize> {
        self.snapshot.as_ref().map(|s| s.changes.len())
    }
    pub(super) fn badge(&self, path: &Path) -> Option<[char; 2]> {
        self.badges
            .get(path.strip_prefix(self.root()?).ok()?)
            .copied()
    }
    pub(super) fn busy(&self) -> bool {
        self.pending
    }
    pub(super) fn reload(&mut self) {
        if !self.modal() {
            self.request(Request::Scan(self.dir.clone()));
        }
    }
    pub(super) fn modal(&self) -> bool {
        !matches!(self.action, Action::Idle)
    }
    pub(super) fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }
    fn current(&self) -> Option<&Change> {
        self.snapshot.as_ref()?.changes.get(self.selected)
    }
    fn request(&mut self, job: Request) {
        self.selection = None;
        self.generation = self.generation.wrapping_add(1);
        self.scanning = matches!(job, Request::Scan(_));
        self.pending = true;
        self.error = None;
        self.view = PatchView::default();
        if self.tx.send((self.generation, job)).is_err() {
            self.failed("读取线程已退出".into());
        }
    }
    fn failed(&mut self, error: String) {
        self.action = Action::Idle;
        if self.scanning {
            self.snapshot = None;
            self.focused = false;
        }
        self.pending = false;
        self.scanning = false;
        self.error = Some(error);
    }
    fn select(&mut self, index: usize) {
        self.selected = index;
        if let (Some(s), Some(change)) = (&self.snapshot, self.current()) {
            self.request(Request::Patch(
                s.root.clone(),
                s.branch.clone(),
                change.clone(),
            ));
        } else {
            self.focused = false;
        }
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.pending {
            let (id, result) = match self.rx.try_recv() {
                Ok(msg) => msg,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.failed("读取线程已退出".into());
                    return true;
                }
            };
            if id != self.generation {
                continue;
            }
            self.pending = false;
            match result {
                Err(e) => self.failed(e),
                Ok(Reply::Scanned(snapshot, marks)) => {
                    self.badges = marks;
                    self.dir = snapshot.root.clone();
                    self.scanning = false;
                    let pos = self
                        .current()
                        .and_then(|old| {
                            snapshot
                                .changes
                                .iter()
                                .position(|c| c.layer == old.layer && c.path == old.path)
                        })
                        .unwrap_or_else(|| {
                            self.selected.min(snapshot.changes.len().saturating_sub(1))
                        });
                    self.snapshot = Some(snapshot);
                    self.select(pos);
                }
                Ok(Reply::Patched(diff, selection)) => {
                    self.view.diff = diff;
                    self.selection = Some(selection);
                }
                Ok(Reply::Applied(result)) => {
                    self.action = Action::Idle;
                    self.notice = Some(match result {
                        Ok(()) => {
                            self.changed = true;
                            "索引已更新，工作目录未改动".into()
                        }
                        Err(e) => e,
                    });
                    self.reload();
                }
            }
            return true;
        }
        false
    }
    fn move_by(&mut self, delta: isize) {
        let pos = self
            .selected
            .saturating_add_signed(delta)
            .min(self.count().unwrap_or_default().saturating_sub(1));
        if pos != self.selected {
            self.select(pos);
        }
    }
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<(PathBuf, usize)> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        if self.modal() {
            if key.kind == KeyEventKind::Press
                && key.modifiers.is_empty()
                && matches!(self.action, Action::Confirm(..))
            {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('n') => {
                        if let Action::Confirm(s, _) =
                            std::mem::replace(&mut self.action, Action::Idle)
                        {
                            self.selection = Some(Ok(s));
                        }
                    }
                    KeyCode::Char('y') if self.target_visible => {
                        if let Action::Confirm(s, hunk) =
                            std::mem::replace(&mut self.action, Action::Writing)
                        {
                            self.request(Request::Apply(s, hunk));
                        }
                    }
                    _ => {}
                }
            }
            return None;
        }
        self.notice = None;
        match key.code {
            KeyCode::Char('r') => self.reload(),
            _ if self.scanning || self.current().is_none() => {}
            KeyCode::Char(c @ ('s' | 'u' | 'a' | 'z'))
                if key.modifiers.is_empty() && key.kind == KeyEventKind::Press =>
            {
                let change = self.current()?;
                let hunk = if matches!(c, 'a' | 'z') {
                    if change.status != 'M'
                        || !matches!(
                            (c, change.layer),
                            ('a', Layer::Unstaged) | ('z', Layer::Staged)
                        )
                    {
                        self.notice = Some("a 暂存未暂存修改块，z 取消已暂存修改块".into());
                        return None;
                    }
                    let idx = self
                        .view
                        .diff
                        .hunks
                        .partition_point(|&p| p <= self.view.cursor);
                    if !self.focused || idx == 0 {
                        self.notice = Some("先按 [ 或 ] 选择文本变更块".into());
                        return None;
                    }
                    Some(idx - 1)
                } else {
                    None
                };
                if !matches!(
                    (c, change.layer),
                    ('s', Layer::Unstaged | Layer::Untracked)
                        | ('u' | 'z', Layer::Staged)
                        | ('a', Layer::Unstaged)
                ) {
                    self.notice = Some("s 适用于未暂存或未跟踪，u 适用于已暂存".into());
                } else if self.snapshot.as_ref()?.changes.iter().any(|other| {
                    other.layer == Layer::Conflict
                        || other != change
                            && !(hunk.is_some() && other.status == 'M' && other.old_path.is_none())
                            && (other.path == change.path
                                || other.old_path.as_ref() == Some(&change.path))
                }) {
                    self.notice = Some("冲突、重命名或部分暂存请用 Git 处理".into());
                } else {
                    match self.selection.take() {
                        Some(Ok(s)) => {
                            if let Some(i) = hunk
                                && let Err(e) = s.hunk_patch(i)
                            {
                                self.notice = Some(safe(&e.to_string()));
                                self.selection = Some(Ok(s));
                                return None;
                            }
                            self.target_visible = false;
                            self.action = Action::Confirm(s, hunk);
                        }
                        Some(Err(e)) => {
                            self.notice = Some(e.clone());
                            self.selection = Some(Err(e));
                        }
                        None => self.notice = Some("请等差异加载完成或按 r 刷新".into()),
                    }
                }
            }
            KeyCode::Tab | KeyCode::BackTab => self.focused = !self.focused,
            KeyCode::Char('[' | ']') if !self.view.diff.hunks.is_empty() => {
                self.focused = true;
                self.view.key(key.code);
            }
            code if self.focused && code != KeyCode::Enter => self.view.key(code),
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-(self.page as isize)),
            KeyCode::PageDown => self.move_by(self.page as isize),
            KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Enter if !self.pending => {
                let path = self.root()?.join(&self.current()?.path);
                if path.symlink_metadata().is_ok_and(|m| m.is_file())
                    && path
                        .canonicalize()
                        .is_ok_and(|p| self.root().is_some_and(|root| p.starts_with(root)))
                {
                    return Some((path, self.view.line()));
                }
                self.error = Some("当前工作树没有可打开的普通文件".into());
            }
            _ => {}
        }
        None
    }

    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let [main, hints] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
        let narrow = main.width < 76;
        let width = if narrow {
            if self.focused { 0 } else { main.width }
        } else {
            (main.width / 3).min(50)
        };
        let [files, body] =
            Layout::horizontal([Constraint::Length(width), Constraint::Min(0)]).areas(main);
        self.page = usize::from(main.height.saturating_sub(2)).max(1);
        if files.width > 0 {
            self.files(frame, files, theme);
        }
        if body.width > 0 {
            self.preview(frame, body, theme);
        }
        let hint = if matches!(self.action, Action::Writing) {
            Line::styled("正在核验并更新索引…", theme.warning_style())
        } else if let Action::Confirm(_, hunk) = self.action
            && let Some(c) = self.current()
        {
            let action = if c.layer == Layer::Staged {
                "取消暂存"
            } else {
                "暂存"
            };
            let width = main.width.min(120);
            let height = main.height.min(28);
            let popup = Rect::new(
                main.x + (main.width - width) / 2,
                main.y + (main.height - height) / 2,
                width,
                height,
            );
            frame.render_widget(Clear, popup);
            let scope = if hunk.is_some() {
                "变更块"
            } else {
                "整文件"
            };
            let block = panel_block(format!(" {action}{scope} · {} ", c.status), theme)
                .border_style(theme.warning_style());
            let inner = block.inner(popup);
            frame.render_widget(block, popup);
            let mut rows = Vec::new();
            let block_info = hunk.map(|i| {
                let diff = &self.view.diff;
                let header = &diff.rows[diff.hunks[i]].text;
                let ranges = header.split(" @@").next().unwrap_or(header);
                format!("{}/{} {ranges} @@", i + 1, diff.hunks.len())
            });
            for (label, value) in [
                ("分支", self.branch().unwrap_or_default()),
                ("工作树", self.dir.to_str().unwrap_or_default()),
                ("文件", c.path.to_str().unwrap_or_default()),
            ]
            .into_iter()
            .chain(block_info.as_deref().map(|s| ("块", s)))
            {
                let mut row = format!("{label} ");
                let mut used = Line::from(row.as_str()).width();
                for ch in safe(&value.replace('\\', "\\\\")).chars() {
                    let n = Span::raw(ch.to_string()).width();
                    if used + n > usize::from(inner.width) {
                        rows.push(Line::raw(row));
                        row = String::new();
                        used = 0;
                    }
                    row.push(ch);
                    used += n;
                }
                rows.push(Line::raw(row));
            }
            let visible = inner.width >= 24 && rows.len() <= usize::from(inner.height);
            self.target_visible = visible;
            frame.render_widget(Paragraph::new(rows).style(theme.accent_style()), inner);
            Line::styled(
                if visible {
                    "y 确认  n/Esc 取消 · 仅更新索引"
                } else {
                    "请放大终端 · Esc 取消"
                },
                theme.warning_style(),
            )
        } else if let Some(e) = self.error.as_ref().or(self.notice.as_ref()) {
            Line::styled(e.as_str(), theme.warning_style())
        } else if self.scanning {
            Line::styled("正在读取 Git 变更…", theme.muted_style())
        } else if narrow {
            Line::from("s/u 整文件  [ ] 选块  a/z 块暂存/取消")
        } else {
            Line::from(
                " s/u 暂存/取消整文件  [ ] 选块  a/z 暂存/取消块  Tab 切换  Enter 源码  r 刷新",
            )
        };
        frame.render_widget(Paragraph::new(hint), hints);
    }
    fn files(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let block = panel_block(
            format!(" Git 变更 · {} ", self.count().unwrap_or_default()),
            theme,
        )
        .border_style(if self.focused {
            theme.border_style()
        } else {
            theme.accent_style()
        });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let changes = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |s| s.changes.as_slice());
        if changes.is_empty() {
            let text = self.error.as_deref().unwrap_or(if self.scanning {
                "正在读取…"
            } else {
                "工作树干净"
            });
            frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), inner);
            return;
        }
        // 仅为可见项构建终端文本，组标题随滚动保留。
        let height = usize::from(inner.height);
        let mut start = self.selected;
        let mut used = 2;
        while start > 0 {
            let cost = 1 + usize::from(changes[start - 1].layer != changes[start].layer);
            if used + cost > height {
                break;
            }
            used += cost;
            start -= 1;
        }
        let mut lines = Vec::new();
        for (i, c) in changes.iter().enumerate().skip(start) {
            if lines.len() >= height {
                break;
            }
            if height > 1 && (i == start || changes[i - 1].layer != c.layer) {
                let label = group(c.layer);
                let n = changes.partition_point(|x| x.layer <= c.layer)
                    - changes.partition_point(|x| x.layer < c.layer);
                lines.push(Line::styled(format!(" {label}  {n}"), theme.title_style()));
            }
            let style = match c.status {
                'A' | '?' => theme.success_style(),
                'D' | 'U' => theme.danger_style(),
                _ => theme.warning_style(),
            };
            let mut name = safe(&c.path.to_string_lossy());
            if Line::from(name.as_str()).width() + 4 > usize::from(inner.width)
                && let Some(base) = c.path.file_name()
            {
                name = safe(&base.to_string_lossy());
                if let Some(dir) = c.path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
                    name.push_str(&format!("  {}", safe(&dir.to_string_lossy())));
                }
            }
            if let Some(old) = &c.old_path {
                name.push_str(&format!(" ← {}", safe(&old.to_string_lossy())));
            }
            let selected = i == self.selected;
            lines.push(
                Line::from(vec![
                    Span::raw(if selected { "> " } else { "  " }),
                    Span::styled(format!("{} ", safe(&c.status.to_string())), style),
                    Span::raw(name),
                ])
                .style(theme.selected_style(selected && !self.focused)),
            );
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }
    fn preview(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let hunk = self
            .view
            .diff
            .hunks
            .partition_point(|&i| i <= self.view.cursor);
        let name = self
            .current()
            .map(|c| safe(&c.path.to_string_lossy()))
            .unwrap_or_default();
        let title = if self.view.diff.hunks.is_empty() {
            format!(" 差异 · {name} ")
        } else {
            format!(" 差异 {hunk}/{} · {name} ", self.view.diff.hunks.len())
        };
        let block = panel_block(title, theme).border_style(if self.focused {
            theme.accent_style()
        } else {
            theme.border_style()
        });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.view.diff.rows.is_empty() {
            let msg = self.error.as_deref().unwrap_or(if self.pending {
                "读取中…"
            } else if self.current().is_none() {
                "没有变更"
            } else {
                "没有文本差异"
            });
            frame.render_widget(Paragraph::new(msg).wrap(Wrap { trim: false }), inner);
            return;
        }
        self.view.draw(frame, inner, theme, self.focused);
    }
}

#[derive(Default)]
pub(super) struct PatchView {
    diff: Diff,
    cursor: usize,
    left: usize,
    page: usize,
    columns: usize,
}
impl PatchView {
    pub(super) fn set(&mut self, text: &str) {
        self.diff = Diff::parse(text);
        self.cursor = 0;
        self.left = 0;
    }
    pub(super) fn line(&self) -> usize {
        self.diff.source(self.cursor)
    }
    fn move_by(&mut self, delta: isize) {
        self.cursor = self
            .cursor
            .saturating_add_signed(delta)
            .min(self.diff.rows.len().saturating_sub(1));
    }
    pub(super) fn key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-(self.page as isize)),
            KeyCode::PageDown => self.move_by(self.page as isize),
            KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Left | KeyCode::Char('h') => {
                self.left = self.left.saturating_sub(8);
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.left = (self.left + 8).min(self.diff.width.saturating_sub(self.columns));
            }
            KeyCode::Char('[' | ']') if !self.diff.hunks.is_empty() => {
                let hunks = &self.diff.hunks;
                let i = if code == KeyCode::Char(']') {
                    hunks.partition_point(|&p| p <= self.cursor) % hunks.len()
                } else {
                    (hunks.partition_point(|&p| p < self.cursor) + hunks.len() - 1) % hunks.len()
                };

                self.cursor = hunks[i];
                self.left = 0;
            }
            _ => {}
        }
    }
    pub(super) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme, title: &str) {
        let block = panel_block(safe(title), theme);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.draw(frame, inner, theme, true);
    }
    fn draw(&mut self, frame: &mut Frame, inner: Rect, theme: &Theme, focused: bool) {
        self.page = usize::from(inner.height).max(1);
        let [gutter, code] =
            Layout::horizontal([Constraint::Length(7), Constraint::Min(1)]).areas(inner);
        self.columns = usize::from(code.width);
        self.left = self.left.min(self.diff.width.saturating_sub(self.columns));
        let start = self
            .cursor
            .saturating_sub(self.page / 3)
            .min(self.diff.rows.len().saturating_sub(self.page));
        let mut nums = Vec::new();
        let mut lines = Vec::new();
        for (i, row) in self
            .diff
            .rows
            .iter()
            .enumerate()
            .skip(start)
            .take(self.page)
        {
            let style = match row.kind {
                Kind::Meta => theme.muted_style(),
                Kind::Hunk => theme.accent_style(),
                Kind::Added => theme.success_style(),
                Kind::Removed => theme.danger_style(),
                Kind::Context => theme.text_style(),
            };
            let n = if matches!(row.kind, Kind::Added | Kind::Context) {
                format!("{:>5}", row.line)
            } else {
                "     ".into()
            };
            let selected = i == self.cursor && focused;
            nums.push(Line::styled(
                format!("{}{n} ", if selected { ">" } else { " " }),
                if selected {
                    theme.selected_style(true)
                } else {
                    theme.muted_style()
                },
            ));
            lines.push(Line::styled(row.text.as_str(), style));
        }
        frame.render_widget(Paragraph::new(nums), gutter);
        frame.render_widget(
            Paragraph::new(lines).scroll((0, self.left.min(u16::MAX as usize) as u16)),
            code,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::{fs, process::Command, time::Instant};
    use tempfile::{TempDir, tempdir};

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.test"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    fn setup() -> TempDir {
        let repo = tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "-b", "main"]);
        fs::create_dir(root.join("src")).unwrap();
        let lines = (1..=40).map(|i| format!("base {i}\n")).collect::<String>();
        fs::write(root.join("src/main.rs"), lines).unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-m", "base"]);
        repo
    }
    fn settle(p: &mut Panel) {
        let end = Instant::now() + Duration::from_secs(5);
        while p.busy() {
            assert!(Instant::now() < end);
            if !p.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
        assert!(p.error.is_none(), "{:?}", p.error);
    }
    fn key(p: &mut Panel, k: KeyCode) -> Option<(PathBuf, usize)> {
        p.key(KeyEvent::new(k, event::KeyModifiers::NONE))
    }
    fn screen(p: &mut Panel, w: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, 15)).unwrap();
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
    fn selecting_a_hunk_cancel_confirm_and_reverse_keeps_other_changes() {
        let repo = setup();
        let root = repo.path().canonicalize().unwrap();
        let path = root.join("src/main.rs");
        let base = fs::read_to_string(&path).unwrap();
        let second = base.replace("base 35\n", "second\n");
        let all = second.replace("base 4\n", "first\n");
        fs::write(&path, &all).unwrap();
        let mut p = Panel::new(root.clone());
        settle(&mut p);
        let index = || gift_core::git::raw_text(&root, &["show", ":src/main.rs"]).unwrap();
        key(&mut p, KeyCode::Char('a'));
        assert!(!p.modal());
        for c in [']', ']', 'a'] {
            key(&mut p, KeyCode::Char(c));
        }
        assert!(p.modal());
        let prompt = screen(&mut p, 40);
        assert!(
            prompt.contains("暂存变更块") && prompt.contains("2/2@@"),
            "{prompt}"
        );
        key(&mut p, KeyCode::Esc);
        assert_eq!(index(), base);
        key(&mut p, KeyCode::Char('a'));
        screen(&mut p, 110);
        key(&mut p, KeyCode::Char('y'));
        settle(&mut p);
        assert!(p.take_changed(), "{:?}", p.notice);
        assert_eq!(index(), second);
        assert_eq!(p.badge(&path), Some(['M', 'M']));
        if p.focused {
            key(&mut p, KeyCode::Tab);
        }
        key(&mut p, KeyCode::Home);
        settle(&mut p);
        key(&mut p, KeyCode::Char('u'));
        assert!(!p.modal());
        for c in [']', 'z'] {
            key(&mut p, KeyCode::Char(c));
        }
        assert!(screen(&mut p, 110).contains("取消暂存变更块"));
        key(&mut p, KeyCode::Char('y'));
        settle(&mut p);
        assert!(p.take_changed());
        assert_eq!(index(), base);
        assert_eq!(fs::read_to_string(path).unwrap(), all);
    }
    #[test]
    fn staging_requires_confirmation_and_emits_one_refresh() {
        let repo = setup();
        let file = repo.path().join("src/main.rs");
        fs::write(&file, "edit").unwrap();
        let mut p = Panel::new(repo.path().into());
        settle(&mut p);
        for cancel in [KeyCode::Esc, KeyCode::Char('n')] {
            key(&mut p, KeyCode::Char('s'));
            assert!(p.modal());
            let confirmation = screen(&mut p, 40);
            for part in ["y确认", "暂存整文件", "分支main", "工作树", "src/main.rs"] {
                assert!(confirmation.contains(part), "{confirmation}");
            }
            key(&mut p, KeyCode::Enter);
            assert!(p.modal());
            key(&mut p, cancel);
            assert!(!p.modal() && !p.take_changed());
            assert_eq!(p.badge(&file), Some([' ', 'M']));
        }
        for (action, badge) in [('s', ['M', ' ']), ('u', [' ', 'M'])] {
            key(&mut p, KeyCode::Char(action));
            screen(&mut p, 20);
            key(&mut p, KeyCode::Char('y'));
            assert!(matches!(p.action, Action::Confirm(..)));
            screen(&mut p, 40);
            key(&mut p, KeyCode::Char('y'));
            assert!(p.modal());
            key(&mut p, KeyCode::Char('r'));
            settle(&mut p);
            assert!(!p.modal());
            assert!(p.take_changed(), "{:?}", p.notice);
            assert!(!p.take_changed());
            assert_eq!(p.badge(&file), Some(badge));
            assert_eq!(fs::read_to_string(&file).unwrap(), "edit");
        }
        key(&mut p, KeyCode::Char('s'));
        screen(&mut p, 110);
        fs::write(&file, "later change").unwrap();
        key(&mut p, KeyCode::Char('y'));
        settle(&mut p);
        assert!(!p.take_changed());
        assert_eq!(p.badge(&file), Some([' ', 'M']));
        assert!(screen(&mut p, 110).contains("重新确认"));
    }
    #[test]
    fn rapid_selection_refresh_and_narrow_diff_keep_correct_layer() {
        let repo = setup();
        let root = repo.path().canonicalize().unwrap();
        let file = root.join("src/main.rs");
        let first = fs::read_to_string(&file)
            .unwrap()
            .replace("base 4\n", "staged\n")
            .replace("base 35\n", "second\n");
        fs::write(&file, &first).unwrap();
        git(&root, &["add", "."]);
        fs::write(&file, first.replace("staged", "unstaged")).unwrap();
        fs::write(root.join("new\nfile"), "untracked\x1b[2J").unwrap();
        let mut p = Panel::new(root.join("src"));
        settle(&mut p);
        assert_eq!(p.root(), Some(root.as_path()));
        assert_eq!(p.branch(), Some("main"));
        assert_eq!(p.count(), Some(3));
        assert_eq!(p.badge(&file), Some(['M', 'M']));
        assert_eq!(p.badge(&root.join("new\nfile")), Some(['?', '?']));
        let wide = screen(&mut p, 110);
        for part in ["已暂存", "未暂存", "未跟踪", "+staged", "new\\nfile"] {
            assert!(wide.contains(part), "{wide}");
        }
        assert_eq!(key(&mut p, KeyCode::Enter), Some((file.clone(), 4)));
        key(&mut p, KeyCode::Char(']'));
        key(&mut p, KeyCode::Char(']'));
        assert!(screen(&mut p, 40).contains("+second"));
        assert_eq!(key(&mut p, KeyCode::Enter), Some((file.clone(), 35)));
        key(&mut p, KeyCode::Char('['));
        assert_eq!(key(&mut p, KeyCode::Enter), Some((file, 4)));
        key(&mut p, KeyCode::Tab);
        for k in [
            KeyCode::Down,
            KeyCode::Down,
            KeyCode::Up,
            KeyCode::Home,
            KeyCode::End,
        ] {
            key(&mut p, k);
        }
        assert!(key(&mut p, KeyCode::Enter).is_none());
        settle(&mut p);
        let wide = screen(&mut p, 110);
        assert!(wide.contains("+untracked"));
        assert!(!wide.contains('\x1b'));
        key(&mut p, KeyCode::Up);
        settle(&mut p);
        assert!(screen(&mut p, 110).contains("+unstaged"));
        p.reload();
        settle(&mut p);
        assert_eq!(p.current().unwrap().layer, Layer::Unstaged);
    }
    #[test]
    fn empty_worktree_and_deleted_file() {
        let repo = setup();
        let mut p = Panel::new(repo.path().into());
        settle(&mut p);
        assert!(screen(&mut p, 40).contains("工作树干净"));
        assert!(key(&mut p, KeyCode::Enter).is_none());
        fs::remove_file(repo.path().join("src/main.rs")).unwrap();
        p.reload();
        settle(&mut p);
        assert!(key(&mut p, KeyCode::Enter).is_none());
        assert!(screen(&mut p, 40).contains("普通文件"));
    }
    #[test]
    fn combined_patch_counts_only_result_lines() {
        let nested = Diff::parse("@@ -1,2 +1,2 @@\n @@ -9,1 +9,1 @@\n-old\n+new\n");
        assert_eq!(nested.hunks, vec![0]);
        let d =
            Diff::parse("@@@ -9,3 -8,3 +6,5 @@@\n  neutral\n- removed\n +added\n++more\n  end\n");
        assert_eq!(d.source(0), 7);
        assert_eq!(d.source(3), 7);
        assert_eq!(d.source(5), 9);
        assert_eq!(safe("a\x1b\u{202e}b"), "a\\u{1b}\\u{202e}b");
    }
}
