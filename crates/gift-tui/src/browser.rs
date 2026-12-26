use super::*;
use rustix::fs::{Mode, OFlags, open};
use std::fs::{self, File};
use std::io::{self, Read};
mod bookmark;
pub(crate) use bookmark::Bookmark;
mod navigation;

const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 128 * 1024;
const MAX_LINES: usize = 4000;
const MAX_CHARS: usize = 4096;
const MAX_TABS: usize = 8;

pub(super) enum Action {
    None,
    Shell,
    Edit(PathBuf),
    Choose,
    Back,
    Quit,
    Workspace,
    Path,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Kind {
    Directory,
    File,
    Link,
    Special,
}

struct Entry {
    path: PathBuf,
    name: String,
    folded: String,
    kind: Kind,
    depth: usize,
    expanded: bool,
    hidden: bool,
}

struct Listing {
    entries: Vec<Entry>,
    truncated: bool,
    scope: Option<PathBuf>,
}

fn check_directory(path: &Path) -> io::Result<()> {
    if path.canonicalize()? != path {
        return Err(io::Error::other("目录路径已变化或含符号链接"));
    }
    Ok(())
}

fn listing(path: &Path) -> io::Result<Listing> {
    check_directory(path)?;
    let scope = path
        .ancestors()
        .find(|p| {
            p.join(".git").symlink_metadata().is_ok() || p.join(".gift/projects.toml").is_file()
        })
        .map(Path::to_owned);
    let mut entries = Vec::new();
    let mut truncated = false;
    for item in fs::read_dir(path)? {
        if entries.len() == MAX_ENTRIES {
            truncated = true;
            break;
        }
        let item = item?;
        let kind = match item.file_type() {
            Ok(t) if t.is_dir() => Kind::Directory,
            Ok(t) if t.is_file() => Kind::File,
            Ok(t) if t.is_symlink() => Kind::Link,
            _ => Kind::Special,
        };
        let name = clean(&item.file_name().to_string_lossy());
        entries.push(Entry {
            path: item.path(),
            depth: 0,
            expanded: false,
            hidden: name.starts_with('.'),
            folded: name.to_lowercase(),
            name,
            kind,
        });
    }
    entries
        .sort_unstable_by(|a, b| (a.kind, &a.folded, &a.path).cmp(&(b.kind, &b.folded, &b.path)));
    Ok(Listing {
        entries,
        truncated,
        scope,
    })
}

fn clean(input: &str) -> String {
    let mut text = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_control()
            || matches!(ch,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{061c}'|'\u{200e}'|'\u{200f}')
        {
            text.extend(ch.escape_default());
        } else {
            text.push(ch);
        }
    }
    text
}

struct Code {
    lines: Vec<String>,
    truncated: bool,
    width: usize,
}

fn preview(path: &Path) -> io::Result<Code> {
    if let Some(parent) = path.parent() {
        check_directory(parent)?;
    }
    let flags =
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY;
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("仅预览普通文件"));
    }
    let file = File::from(open(path, flags, Mode::empty())?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("文件类型发生变化"));
    }
    let mut data = Vec::new();
    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut data)?;
    if data.contains(&0) {
        return Err(io::Error::other("二进制文件，已跳过预览"));
    }
    let mut truncated = data.len() > MAX_BYTES;
    data.truncate(MAX_BYTES);
    let text = match std::str::from_utf8(&data) {
        Ok(text) => text,
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&data[..e.valid_up_to()]).map_err(io::Error::other)?
        }
        Err(_) => return Err(io::Error::other("文件不是 UTF-8 文本")),
    };
    let mut lines = Vec::new();
    let mut width = 0;
    for raw in text.lines() {
        if lines.len() == MAX_LINES {
            truncated = true;
            break;
        }
        let mut line = clean(&raw.replace('\t', "    "));
        if let Some((end, _)) = line.char_indices().nth(MAX_CHARS) {
            line.truncate(end);
            line.push('…');
            truncated = true;
        }
        width = width.max(Line::from(line.as_str()).width());
        lines.push(line);
    }
    Ok(Code {
        lines,
        truncated,
        width,
    })
}

enum Request {
    Restore(PathBuf, Bookmark),
    List(PathBuf),
    Expand(PathBuf),
    Preview(PathBuf),
}
enum Reply {
    Restored(io::Result<bookmark::Restored>),
    List(PathBuf, io::Result<Listing>),
    Expand(PathBuf, io::Result<Listing>),
    Preview(io::Result<Code>),
}

struct Reader {
    tx: Sender<(u64, Request)>,
    rx: Receiver<(u64, Reply)>,
    generation: u64,
    pending: bool,
}

impl Reader {
    fn new() -> Self {
        let (tx, jobs) = mpsc::channel();
        let (results, rx) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(first) = jobs.recv() {
                // 每个实例只保留一条工作线程，跳过快速导航时积压的中间选择。
                let (id, job) = jobs.try_iter().last().unwrap_or(first);
                let reply = match job {
                    Request::Restore(root, mark) => Reply::Restored(mark.load(&root)),
                    Request::List(path) => {
                        let listing = listing(&path);
                        Reply::List(path, listing)
                    }
                    Request::Expand(path) => {
                        let result = listing(&path);
                        Reply::Expand(path, result)
                    }
                    Request::Preview(path) => Reply::Preview(preview(&path)),
                };
                if results.send((id, reply)).is_err() {
                    break;
                }
            }
        });
        Self {
            tx,
            rx,
            generation: 0,
            pending: false,
        }
    }
    fn cancel(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = false;
    }
    fn request(&mut self, job: Request) {
        self.cancel();
        self.pending = true;
        let _ = self.tx.send((self.generation, job));
    }
}

#[derive(Default)]
struct Search {
    input: bool,
    query: String,
    lines: Vec<usize>,
    current: usize,
}

#[derive(Default)]
struct FileTab {
    path: PathBuf,
    top: usize,
    left: usize,
    query: String,
    hit: usize,
    mark: Option<usize>,
}

pub(super) struct Browser {
    jump: Option<(PathBuf, Option<usize>)>,
    tabs: Vec<FileTab>,
    mark: Option<usize>,
    search: Search,
    dir: PathBuf,
    reader: Reader,
    listing: Listing,
    visible: Vec<usize>,
    selected: usize,
    loading_dir: bool,
    message: Option<String>,
    hidden: bool,
    filter: String,
    typing: bool,
    focused: bool,
    code: Option<Code>,
    top: usize,
    left: usize,
    page: usize,
    columns: usize,
}

impl Browser {
    pub(super) fn new(dir: PathBuf) -> Self {
        let mut browser = Self::empty(dir);
        browser.reload();
        browser
    }
    fn empty(dir: PathBuf) -> Self {
        Self {
            jump: None,
            tabs: vec![],
            mark: None,
            search: Search::default(),
            dir,
            reader: Reader::new(),
            listing: Listing {
                entries: vec![],
                truncated: false,
                scope: None,
            },
            visible: vec![],
            selected: 0,
            loading_dir: false,
            message: None,
            hidden: false,
            filter: String::new(),
            typing: false,
            focused: false,
            code: None,
            top: 0,
            left: 0,
            page: 10,
            columns: 40,
        }
    }
    pub(crate) fn goto_line(&mut self, line: usize) -> Result<(), String> {
        if self.busy() {
            return Err("仍在读取文件，请稍后重试".into());
        }
        let len = self.code.as_ref().ok_or("请先打开文本文件")?.lines.len();
        if len == 0 {
            return Err("当前文件为空".into());
        }
        if !(1..=len).contains(&line) {
            return Err(format!("行号超出当前预览范围 1–{len}"));
        }
        self.pin();
        self.mark = Some(line - 1);
        self.top = (line - 1).saturating_sub(self.page / 3);
        self.left = 0;
        self.focused = true;
        self.message = None;
        self.save_tab();
        Ok(())
    }
    pub(super) fn dir(&self) -> &Path {
        if self.focused
            && let Some(e) = self.current()
            && let Some(parent) = e.path.parent()
        {
            return parent;
        }
        &self.dir
    }
    pub(super) fn editing_input(&self) -> bool {
        self.typing || self.search.input
    }

    pub(super) fn jump(&mut self, file: PathBuf, line: usize) {
        self.save_tab();
        self.open_file(file, Some(line.saturating_sub(1)));
    }
    fn open_file(&mut self, file: PathBuf, line: Option<usize>) {
        let Some(parent) = file.parent() else {
            return;
        };
        self.filter.clear();
        self.typing = false;
        self.search = Search::default();
        self.hidden |= file
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
        if let Some(entry) = self
            .listing
            .entries
            .iter()
            .find(|entry| entry.path == file && entry.kind == Kind::File)
        {
            self.hidden |= entry.hidden;
            self.jump = None;
            self.loading_dir = false;
            self.select_file(&file, line);
        } else {
            self.navigate(parent.to_owned());
            self.jump = Some((file, line));
        }
    }
    pub(super) fn busy(&self) -> bool {
        self.reader.pending
    }
    pub(super) fn reload(&mut self) {
        self.save_tab();
        if self.focused
            && let Some(entry) = self.current()
        {
            let file = entry.path.clone();
            if let Some(parent) = file.parent() {
                self.navigate(parent.to_owned());
                self.jump = Some((file, None));
                return;
            }
        }
        self.navigate(self.dir.clone());
    }
    fn navigate(&mut self, path: PathBuf) {
        self.jump = None;
        self.loading_dir = true;
        self.message = None;
        self.reader.request(Request::List(path));
    }
    fn current(&self) -> Option<&Entry> {
        self.listing.entries.get(*self.visible.get(self.selected)?)
    }
    pub(super) fn source_position(&self) -> Option<(PathBuf, usize)> {
        let entry = self.current()?;
        if self.busy() || entry.kind != Kind::File || self.code.as_ref()?.lines.is_empty() {
            return None;
        }
        let visible = self.top..self.top.saturating_add(self.page.max(1));
        let line = self
            .mark
            .filter(|n| visible.contains(n))
            .or_else(|| {
                self.search
                    .lines
                    .get(self.search.current)
                    .copied()
                    .filter(|n| visible.contains(n))
            })
            .unwrap_or(self.top);
        Some((entry.path.clone(), line + 1))
    }
    pub(super) fn poll(&mut self) -> bool {
        while self.busy() {
            let (generation, reply) = match self.reader.rx.try_recv() {
                Ok(pair) => pair,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.reader.cancel();
                    self.loading_dir = false;
                    self.message = Some("读取线程已退出".into());
                    return true;
                }
            };
            if generation != self.reader.generation {
                continue;
            }
            self.reader.pending = false;
            self.loading_dir = false;
            match reply {
                Reply::Restored(Ok(state)) => self.apply_bookmark(state),
                Reply::Expand(path, Ok(listing)) => self.expand(&path, listing),
                Reply::List(path, Ok(listing)) => {
                    if self.listing.scope != listing.scope {
                        self.tabs.clear();
                    }
                    let previous = if path == self.dir {
                        self.current().map(|e| e.path.clone())
                    } else {
                        self.focused = false;
                        self.typing = false;
                        self.filter.clear();
                        Some(self.dir.clone())
                    };
                    self.dir = path;
                    self.listing = listing;
                    if let Some((file, line)) = self.jump.take() {
                        self.select_file(&file, line);
                        return true;
                    }
                    self.refilter(previous.as_deref());
                }
                Reply::Preview(Ok(code)) => {
                    self.code = Some(code);
                    if self.mark.is_none() {
                        self.restore_tab();
                    }
                    if self
                        .mark
                        .is_some_and(|n| n >= self.code.as_ref().map_or(0, |c| c.lines.len()))
                    {
                        self.mark = None;
                        self.message = Some("目标行超出当前预览，按 e 查看完整文件".into());
                    }
                }
                Reply::Restored(Err(error))
                | Reply::Expand(_, Err(error))
                | Reply::List(_, Err(error)) => {
                    if let Some((file, _)) = self.jump.take() {
                        self.tabs.retain(|t| t.path != file);
                    }
                    self.message = Some(clean(&error.to_string()));
                }
                Reply::Preview(Err(error)) => {
                    self.code = None;
                    self.message = Some(clean(&error.to_string()));
                }
            }
            return true;
        }
        false
    }
    fn refilter(&mut self, preferred: Option<&Path>) {
        let query = self.filter.to_lowercase();
        self.visible = self
            .listing
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| (self.hidden || !e.hidden) && e.folded.contains(&query))
            .map(|(i, _)| i)
            .collect();
        self.selected = self
            .visible
            .iter()
            .position(|&i| Some(self.listing.entries[i].path.as_path()) == preferred)
            .unwrap_or_default();
        self.refresh_preview();
    }
    fn refresh_preview(&mut self) {
        self.mark = None;
        self.search = Search::default();
        self.reader.cancel();
        self.code = None;
        self.message = None;
        self.top = 0;
        self.left = 0;
        if let Some(entry) = self.current().filter(|e| e.kind == Kind::File) {
            self.reader.request(Request::Preview(entry.path.clone()));
        } else {
            self.focused = false;
        }
    }
    fn focus_or_enter(&mut self) {
        if let Some(e) = self.current() {
            match e.kind {
                Kind::Directory => self.navigate(e.path.clone()),
                Kind::File => {
                    self.pin();
                    self.focused = true;
                }
                _ => {}
            }
        }
    }
    fn move_by(&mut self, delta: isize) {
        if self.focused {
            let len = self.code.as_ref().map_or(0, |c| c.lines.len());
            self.top = self
                .top
                .saturating_add_signed(delta)
                .min(len.saturating_sub(self.page));
        } else {
            let target = self
                .selected
                .saturating_add_signed(delta)
                .min(self.visible.len().saturating_sub(1));
            if target != self.selected {
                self.selected = target;
                self.refresh_preview();
            }
        }
    }
    fn seek(&mut self, delta: isize) {
        let Some(code) = &self.code else {
            return;
        };
        let s = &mut self.search;
        if delta == 0 {
            s.lines.clear();
            if !s.query.is_empty() {
                s.lines.extend(
                    code.lines
                        .iter()
                        .enumerate()
                        .filter_map(|(i, line)| line.contains(&s.query).then_some(i)),
                );
            }
            s.current = 0;
        }
        if s.lines.is_empty() {
            return;
        }
        s.current = (s.current as isize + delta).rem_euclid(s.lines.len() as isize) as usize;
        let line = s.lines[s.current];
        self.top = line.saturating_sub(self.page / 3);
        if let Some((prefix, _)) = code.lines[line].split_once(&s.query) {
            self.left = Line::from(prefix).width().saturating_sub(self.columns / 3);
        }
        self.focused = true;
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Action {
        if key.kind == KeyEventKind::Release {
            return Action::None;
        }
        if key.modifiers.contains(event::KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Action::Quit;
        }
        self.save_tab();
        if self.search.input {
            match key.code {
                KeyCode::Esc => self.search = Search::default(),
                KeyCode::Enter => self.search.input = false,
                KeyCode::Backspace => {
                    self.search.query.pop();
                    self.seek(0);
                }
                KeyCode::Char(c) if !c.is_control() && self.search.query.len() < 256 => {
                    self.search.query.push(c);
                    self.seek(0);
                }
                _ => {}
            }
            return Action::None;
        }
        if self.typing {
            match key.code {
                KeyCode::Esc => {
                    self.typing = false;
                    self.filter.clear();
                }
                KeyCode::Enter => {
                    self.typing = false;
                    return Action::None;
                }
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) if !c.is_control() && self.filter.len() < 256 => {
                    self.filter.push(c);
                }
                _ => return Action::None,
            }
            self.refilter(None);
            return Action::None;
        }
        match key.code {
            KeyCode::Char('q') => return Action::Quit,
            KeyCode::Esc if !self.search.query.is_empty() => self.search = Search::default(),
            KeyCode::Esc if !self.filter.is_empty() && !self.loading_dir => {
                self.filter.clear();
                self.refilter(None);
            }
            KeyCode::Esc => return Action::Back,
            KeyCode::Char('w') => return Action::Workspace,
            KeyCode::Char('g') => return Action::Path,
            _ if self.loading_dir => {}
            KeyCode::Char('{') => self.switch_tab(false),
            KeyCode::Char('}') => self.switch_tab(true),
            KeyCode::Char('X') => self.close_tab(),
            KeyCode::Right if !self.focused => self.tree_right(),
            KeyCode::Left if !self.focused => self.tree_left(),
            KeyCode::Char('f')
                if key.modifiers.contains(event::KeyModifiers::CONTROL) && self.code.is_some() =>
            {
                self.focused = true;
                self.search.input = true;
            }
            KeyCode::Char('n') => self.seek(1),
            KeyCode::Char('N') => self.seek(-1),
            KeyCode::Char('C') => return Action::Choose,
            KeyCode::Char('o') => return Action::Shell,
            KeyCode::Char('e') => match self.current() {
                Some(e) if matches!(e.kind, Kind::Directory | Kind::File) => {
                    return Action::Edit(e.path.clone());
                }
                None => return Action::Edit(self.dir.clone()),
                _ => {}
            },
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('.') => {
                let selected = self.current().map(|e| e.path.clone());
                self.hidden = !self.hidden;
                self.refilter(selected.as_deref());
            }
            KeyCode::Char('/') => {
                self.focused = false;
                self.typing = true;
            }
            KeyCode::Tab | KeyCode::BackTab
                if self.current().is_some_and(|e| e.kind == Kind::File) =>
            {
                self.focused = !self.focused;
            }
            KeyCode::Enter => self.focus_or_enter(),
            KeyCode::Backspace => {
                if let Some(parent) = self.dir().parent() {
                    self.navigate(parent.to_owned());
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::PageUp => self.move_by(-(self.page as isize)),
            KeyCode::PageDown => self.move_by(self.page as isize),
            KeyCode::Right | KeyCode::Char('l') if self.focused => {
                let width = self.code.as_ref().map_or(0, |c| c.width);
                self.left = (self.left + 8).min(width.saturating_sub(self.columns));
            }
            KeyCode::Left | KeyCode::Char('h') if self.focused => {
                self.left = self.left.saturating_sub(8);
            }
            _ => {}
        }
        Action::None
    }

    pub(super) fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        git: Option<&scm::Panel>,
    ) {
        let [tabbar, body, hints] = Layout::vertical([
            Constraint::Length(u16::from(!self.tabs.is_empty() && area.height >= 6)),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .areas(area);
        if tabbar.height > 0 {
            self.render_tabs(frame, tabbar, theme);
        }
        let compact = body.width < 68;
        let [side, code] = Layout::horizontal([
            Constraint::Length(if compact {
                if self.focused { 0 } else { body.width }
            } else {
                (body.width / 3).min(42)
            }),
            Constraint::Min(0),
        ])
        .areas(body);
        self.page = usize::from(body.height.saturating_sub(2)).max(1);
        if side.width > 0 {
            self.render_tree(frame, side, theme, git);
        }
        if code.width > 0 {
            self.render_code(frame, code, theme);
        }
        let hint = if self.search.input || !self.search.query.is_empty() {
            let s = &self.search;
            let pos = if s.lines.is_empty() { 0 } else { s.current + 1 };
            let keys = if s.input {
                "▏ Enter 确认"
            } else {
                "  n/N 跳转"
            };
            format!(
                " 查找 {pos}/{} 行  {}{keys}  Esc 清除",
                s.lines.len(),
                clean(&s.query)
            )
        } else if self.typing {
            format!(" /{}▏  Enter 应用  Esc 清除", clean(&self.filter))
        } else if let Some(error) = &self.message {
            format!(" ! {error}  r 刷新")
        } else if self.loading_dir {
            " 正在读取目录…".into()
        } else if self.focused {
            " Tab 文件  { } 切换  X 关闭  Ctrl+F 查找  ↑↓ 行  ←→ 列  PgUp/Dn 翻页  e 编辑".into()
        } else if compact {
            " ←→ 目录  Enter 打开  / 过滤  . 隐藏".into()
        } else {
            " ←→ 展开收起  Enter 打开  Tab 聚焦  Backspace 上级  / 过滤  . 隐藏  r 刷新  o Shell  e 编辑  q 退出".into()
        };
        frame.render_widget(
            Paragraph::new(hint).style(if self.message.is_some() {
                theme.warning_style()
            } else {
                theme.accent_style()
            }),
            hints,
        );
    }
    fn render_tree(&self, frame: &mut Frame, area: Rect, theme: &Theme, git: Option<&scm::Panel>) {
        let mut title = format!(" 文件 · {} ", self.visible.len());
        if self.listing.truncated {
            title.push_str("已截断 ");
        }
        if self.hidden {
            title.push_str("含隐藏 ");
        }
        if !self.filter.is_empty() {
            title.push_str(&format!("/{}", clean(&self.filter)));
        }
        let block = panel_block(title, theme).border_style(if self.focused {
            theme.border_style()
        } else {
            theme.accent_style()
        });
        if self.visible.is_empty() {
            let text = if self.loading_dir {
                "读取中…"
            } else if !self.filter.is_empty() {
                "无匹配项"
            } else {
                "没有可见文件"
            };
            frame.render_widget(Paragraph::new(text).block(block), area);
            return;
        }
        let start = (self.selected + 1).saturating_sub(self.page);
        let items = self.visible.iter().skip(start).take(self.page).map(|&i| {
            let entry = &self.listing.entries[i];
            let (tag, style) = match entry.kind {
                Kind::Directory if entry.expanded => ("- ", theme.accent_style()),
                Kind::Directory => ("+ ", theme.accent_style()),
                Kind::Link => ("@ ", theme.accent_alt_style()),
                Kind::Special => ("! ", theme.warning_style()),
                Kind::File => ("  ", theme.text_style()),
            };
            let mut spans = vec![];
            if let Some(panel) = git
                && panel.root().is_some()
            {
                let (text, color) = match panel.badge(&entry.path) {
                    Some([a, b]) => (
                        format!("{a}{b} "),
                        match (a, b) {
                            ('U', _) => theme.danger_style(),
                            (_, ' ') => theme.success_style(),
                            _ => theme.warning_style(),
                        },
                    ),
                    None => ("   ".into(), theme.muted_style()),
                };
                spans.push(Span::styled(text, color));
            }
            if entry.depth > 0 {
                spans.push(Span::raw(
                    "  ".repeat(entry.depth.min(usize::from(area.width) / 5)),
                ));
            }
            spans.push(Span::styled(tag, style));
            spans.push(Span::styled(entry.name.as_str(), style));
            ListItem::new(Line::from(spans))
        });
        let list = List::new(items)
            .block(block)
            .highlight_symbol("> ")
            .highlight_style(theme.selected_style(!self.focused));
        frame.render_stateful_widget(
            list,
            area,
            &mut ListState::default().with_selected(Some(self.selected - start)),
        );
    }
    fn render_code(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let mut title = self
            .current()
            .map_or_else(|| "预览".into(), |e| e.name.clone());
        if let Some(code) = &self.code {
            title = format!(
                "{} · {} 行 · {title}",
                if code.truncated {
                    "部分预览"
                } else {
                    "代码"
                },
                code.lines.len()
            );
        }
        let block = panel_block(format!(" {title} "), theme).border_style(if self.focused {
            theme.accent_style()
        } else {
            theme.border_style()
        });
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let Some(code) = &self.code else {
            let hint = self.message.as_deref().unwrap_or_else(|| {
                if self.busy() {
                    "读取中…"
                } else {
                    match self.current().map(|e| e.kind) {
                        Some(Kind::Directory) => "Enter 进入目录",
                        Some(Kind::Link) => "符号链接，不跟随",
                        Some(Kind::Special) => "仅预览普通文件",
                        _ => "选择文件查看内容",
                    }
                }
            });
            frame.render_widget(
                Paragraph::new(hint)
                    .style(theme.muted_style())
                    .wrap(Wrap { trim: false }),
                inner,
            );
            return;
        };
        if code.lines.is_empty() {
            frame.render_widget(Paragraph::new("空文件").style(theme.muted_style()), inner);
            return;
        }
        let [gutter, content] =
            Layout::horizontal([Constraint::Length(6), Constraint::Min(1)]).areas(inner);
        self.columns = usize::from(content.width);
        self.top = self.top.min(code.lines.len().saturating_sub(self.page));
        self.left = self.left.min(code.width.saturating_sub(self.columns));
        let end = (self.top + self.page).min(code.lines.len());
        let numbers = (self.top + 1..=end)
            .map(|i| {
                if self.mark == Some(i - 1) {
                    Line::styled(format!("{i:>4}> "), theme.selected_style(true))
                } else {
                    Line::styled(format!("{i:>4}  "), theme.muted_style())
                }
            })
            .collect::<Vec<_>>();
        let lines = code.lines[self.top..end]
            .iter()
            .enumerate()
            .map(|(i, line)| {
                if self.search.lines.get(self.search.current) == Some(&(i + self.top))
                    && let Some((before, after)) = line.split_once(&self.search.query)
                {
                    Line::from(vec![
                        Span::raw(before),
                        Span::styled(
                            self.search.query.as_str(),
                            Style::default().add_modifier(Modifier::REVERSED),
                        ),
                        Span::raw(after),
                    ])
                } else {
                    highlight(line, theme)
                }
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(numbers), gutter);
        frame.render_widget(Paragraph::new(lines).scroll((0, self.left as u16)), content);
    }
}

fn highlight<'a>(mut text: &'a str, theme: &Theme) -> Line<'a> {
    if theme.color == ColorMode::None {
        return Line::from(text);
    }
    let mut spans = Vec::new();
    while let Some(first) = text.chars().next() {
        let (len, style) = if text.starts_with("//") || (first == '#' && !text.starts_with("#[")) {
            (text.len(), theme.muted_style())
        } else if matches!(first, '"' | '\'' | '`') {
            let mut escaped = false;
            let mut end = text.len();
            for (i, ch) in text.char_indices().skip(1) {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == first {
                    end = i + 1;
                    break;
                }
            }
            (end, theme.success_style())
        } else if first.is_alphanumeric() || first == '_' {
            let end = text
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(text.len());
            let style = match &text[..end] {
                "fn" | "let" | "pub" | "use" | "mod" | "impl" | "trait" | "enum" | "struct"
                | "class" | "import" | "from" | "def" | "const" | "var" | "mut" | "async"
                | "await" | "return" | "function" | "type" | "if" | "else" | "for" | "in"
                | "while" | "match" | "export" | "package" | "func" => {
                    theme.accent_alt_style().add_modifier(Modifier::BOLD)
                }
                "true" | "false" | "null" | "None" => theme.warning_style(),
                _ if first.is_ascii_digit() => theme.warning_style(),
                _ if text[end..].starts_with('(') => theme.accent_style(),
                _ => theme.text_style(),
            };
            (end, style)
        } else if first.is_whitespace() {
            (
                text.find(|c: char| !c.is_whitespace())
                    .unwrap_or(text.len()),
                theme.text_style(),
            )
        } else {
            (first.len_utf8(), theme.text_style())
        };
        spans.push(Span::styled(&text[..len], style));
        text = &text[len..];
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::time::Instant;
    use tempfile::tempdir;

    fn settle(b: &mut Browser) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while b.busy() {
            assert!(Instant::now() < deadline, "reader stalled");
            if !b.poll() {
                thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
    fn key(b: &mut Browser, k: KeyCode) -> Action {
        b.key(KeyEvent::new(k, event::KeyModifiers::NONE))
    }
    fn screen(b: &mut Browser, width: u16) -> String {
        let theme = Theme::new(ColorMode::None, IconMode::Ascii);
        let mut term = Terminal::new(TestBackend::new(width, 12)).unwrap();
        let frame = term.draw(|f| b.render(f, f.area(), &theme, None)).unwrap();
        frame
            .buffer
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }
    #[test]
    fn nested_navigation_filter_and_actions_keep_actual_paths() {
        let root = tempdir().unwrap();
        let sub = root.path().join("src");
        fs::create_dir(&sub).unwrap();
        fs::write(root.path().join(".hidden"), "secret").unwrap();
        fs::write(root.path().join("a"), "first").unwrap();
        let special = root.path().join("query\n.rs");
        fs::write(&special, "last").unwrap();
        let mut b = Browser::new(root.path().into());
        settle(&mut b);
        assert_eq!(b.visible.len(), 3);
        key(&mut b, KeyCode::Enter);
        settle(&mut b);
        assert_eq!(b.dir(), sub);
        key(&mut b, KeyCode::Backspace);
        settle(&mut b);
        assert_eq!(b.current().unwrap().path, sub);
        key(&mut b, KeyCode::Char('.'));
        assert_eq!(b.visible.len(), 4);
        for c in "/query".chars() {
            assert!(matches!(key(&mut b, KeyCode::Char(c)), Action::None));
        }
        key(&mut b, KeyCode::Enter);
        settle(&mut b);
        assert_eq!(b.visible.len(), 1);
        assert!(screen(&mut b, 100).contains("query\\n.rs"));
        assert!(matches!(key(&mut b,KeyCode::Char('e')),Action::Edit(path) if path==special));
        assert!(matches!(key(&mut b, KeyCode::Char('C')), Action::Choose));
        key(&mut b, KeyCode::Esc);
        assert_eq!(b.visible.len(), 4);
        assert!(matches!(key(&mut b, KeyCode::Esc), Action::Back));
    }
    #[test]
    fn quick_changes_and_narrow_preview_keep_latest_selection() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("a"), "stale").unwrap();
        fs::write(
            root.path().join("b"),
            format!("{}end\n", "let name = 42; // comment\n".repeat(30)),
        )
        .unwrap();
        let mut b = Browser::new(root.path().into());
        settle(&mut b);
        for k in [KeyCode::Down, KeyCode::Up, KeyCode::Down, KeyCode::Tab] {
            key(&mut b, k);
        }
        settle(&mut b);
        let text = screen(&mut b, 40);
        assert!(text.contains("1  let name"), "{text}");
        key(&mut b, KeyCode::End);
        assert!(screen(&mut b, 40).contains("31  end"));
        key(&mut b, KeyCode::Tab);
        assert!(screen(&mut b, 40).contains("  b"));
        assert!(screen(&mut b, 110).contains("31  end"));
        key(&mut b, KeyCode::Enter);
        key(&mut b, KeyCode::Home);
        assert_eq!(b.top, 0);
    }
    #[test]
    fn preview_is_bounded_escaped_and_skips_links_and_special_files() {
        let root = tempdir().unwrap();
        let file = root.path().join("test");
        fs::write(&file, "\u{1b}[31m\u{202e}x\t☆").unwrap();
        let code = preview(&file).unwrap();
        assert!(!code.lines[0].chars().any(char::is_control));
        assert!(!code.lines[0].contains('\u{202e}'));
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(preview(&link).is_err());
        assert!(preview(root.path()).is_err());
        let fifo = root.path().join("pipe");
        rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, Mode::RUSR).unwrap();
        assert!(preview(&fifo).is_err());
        fs::write(&file, [0, 1]).unwrap();
        assert!(preview(&file).is_err());
        fs::write(&file, [255]).unwrap();
        assert!(preview(&file).is_err());
        fs::write(&file, "字".repeat(MAX_BYTES)).unwrap();
        let code = preview(&file).unwrap();
        assert!(code.truncated);
        assert_eq!(code.lines[0].chars().count(), MAX_CHARS + 1);
        fs::write(&file, "abc\n".repeat(MAX_LINES + 1)).unwrap();
        let code = preview(&file).unwrap();
        assert!(code.truncated);
        assert_eq!(code.lines.len(), MAX_LINES);
    }
    #[test]
    fn search_wraps_and_resets_when_file_changes() {
        let root = tempdir().unwrap();
        fs::write(
            root.path().join("a"),
            format!("首个匹配\n{}最后匹配\n", "line\n".repeat(90)),
        )
        .unwrap();
        fs::write(root.path().join("b"), "other").unwrap();
        let mut b = Browser::new(root.path().into());
        settle(&mut b);
        b.key(KeyEvent::new(
            KeyCode::Char('f'),
            event::KeyModifiers::CONTROL,
        ));
        for c in "匹配".chars() {
            key(&mut b, KeyCode::Char(c));
        }
        key(&mut b, KeyCode::Enter);
        assert_eq!(b.search.lines, [0, 91]);
        key(&mut b, KeyCode::Char('N'));
        assert!(screen(&mut b, 40).replace(' ', "").contains("最后匹配"));
        key(&mut b, KeyCode::Char('n'));
        assert_eq!(b.top, 0);
        key(&mut b, KeyCode::Tab);
        key(&mut b, KeyCode::Down);
        assert!(b.search.lines.is_empty());
    }
    #[test]
    fn expand_collapse_preserves_siblings_and_skips_links() {
        let root = tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        fs::create_dir_all(dir.join("src/nested")).unwrap();
        fs::write(dir.join("src/nested/a"), "nested").unwrap();
        fs::write(dir.join("src/.hidden"), "hidden").unwrap();
        fs::write(dir.join("z"), "sibling").unwrap();
        std::os::unix::fs::symlink(dir.join("src"), dir.join("link")).unwrap();
        let mut b = Browser::new(dir.clone());
        settle(&mut b);
        for code in [KeyCode::Right, KeyCode::Down, KeyCode::Right, KeyCode::Down] {
            key(&mut b, code);
            settle(&mut b);
        }
        assert_eq!(b.current().unwrap().depth, 2);
        assert_eq!(b.visible.len(), 5);
        assert!(screen(&mut b, 110).contains("nested"));
        key(&mut b, KeyCode::Enter);
        assert_eq!(b.dir(), dir.join("src/nested"));
        key(&mut b, KeyCode::Tab);
        key(&mut b, KeyCode::Left);
        key(&mut b, KeyCode::Left);
        assert_eq!(b.visible.len(), 4);
        key(&mut b, KeyCode::Left);
        key(&mut b, KeyCode::Left);
        assert_eq!(b.visible.len(), 3);
        key(&mut b, KeyCode::End);
        key(&mut b, KeyCode::Right);
        assert!(!b.busy());
        assert!(b.current().unwrap().kind == Kind::Link);
        assert!(listing(&dir.join("link")).is_err());
        assert!(preview(&dir.join("link/nested/a")).is_err());
        key(&mut b, KeyCode::Home);
        key(&mut b, KeyCode::Enter);
        settle(&mut b);
        assert_eq!(b.dir(), dir.join("src"));
    }
    #[test]
    fn tabs_restore_scroll_and_matches_after_cross_directory_git_jump() {
        let root = tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        for sub in ["one", "two"] {
            fs::create_dir(dir.join(sub)).unwrap();
        }
        let a = dir.join("one/mod.rs");
        let other = dir.join("two/mod.rs");
        fs::write(
            &a,
            format!("find\n{}find\n{}", "text\n".repeat(40), "text\n".repeat(30)),
        )
        .unwrap();
        fs::write(&other, "second\n".repeat(80)).unwrap();
        let mut b = Browser::new(dir.join("one"));
        settle(&mut b);
        key(&mut b, KeyCode::Enter);
        b.key(KeyEvent::new(
            KeyCode::Char('f'),
            event::KeyModifiers::CONTROL,
        ));
        for ch in "find".chars() {
            key(&mut b, KeyCode::Char(ch));
        }
        key(&mut b, KeyCode::Enter);
        key(&mut b, KeyCode::Char('n'));
        let top = b.top;
        b.jump(other.clone(), 45);
        settle(&mut b);
        assert_eq!(b.tabs.len(), 2);
        assert_eq!(b.mark, Some(44));
        assert_eq!(b.dir(), dir.join("two"));
        let text = screen(&mut b, 110);
        assert!(
            text.contains("45>") && text.contains("one") && text.contains("two"),
            "{text}"
        );
        key(&mut b, KeyCode::Char('{'));
        settle(&mut b);
        assert_eq!(b.dir(), dir.join("one"));
        assert_eq!(b.top, top);
        assert_eq!(b.search.current, 1);
        assert_eq!(b.search.lines, [0, 41]);
        key(&mut b, KeyCode::Char('}'));
        settle(&mut b);
        assert_eq!(b.mark, Some(44));
        key(&mut b, KeyCode::Char('X'));
        settle(&mut b);
        assert_eq!(b.current().unwrap().path, a);
        assert_eq!(b.tabs.len(), 1);
        assert!(other.exists());
        key(&mut b, KeyCode::Char('X'));
        assert!(b.tabs.is_empty());
        assert!(a.exists());
    }
    #[test]
    fn tabs_are_bounded_and_reset_when_entering_another_git_root() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for name in ["one", "two"] {
            assert!(
                std::process::Command::new("git")
                    .current_dir(&root)
                    .args(["init", "-q", name])
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let mut b = Browser::new(root.join("one"));
        settle(&mut b);
        for i in 0..=MAX_TABS {
            let p = root.join("one").join(i.to_string());
            fs::write(&p, "text").unwrap();
            b.jump(p, 1);
            settle(&mut b);
        }
        assert_eq!(b.tabs.len(), MAX_TABS);
        assert!(b.tabs[0].path.ends_with("1"));
        let other = root.join("two/file");
        fs::write(&other, "two").unwrap();
        b.jump(other.clone(), 1);
        settle(&mut b);
        assert_eq!(b.tabs.len(), 1);
        assert_eq!(b.tabs[0].path, other);
    }
    #[test]
    fn code_color_respects_plain_mode() {
        let source = "fn 打印() { let s = \"hello\"; } // note";
        for color in [ColorMode::None, ColorMode::Ansi16] {
            let line = highlight(source, &Theme::new(color, IconMode::Ascii));
            assert_eq!(line.to_string(), source);
            assert_eq!(
                line.spans.iter().any(|s| s.style.fg.is_some()),
                color != ColorMode::None
            );
        }
    }
}
