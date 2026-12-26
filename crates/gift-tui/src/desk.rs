use super::*;
use browser::{Action, Browser};
use std::io::Write;
mod tools;
mod workspace;

const LIMIT: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Files,
    Changes,
    History { from_changes: bool },
}

struct Tab {
    slot: usize,
    anchor: PathBuf,
    label: String,
    browser: Browser,
    panel: Option<scm::Panel>,
    history: Option<history::History>,
    pane: Pane,
}

impl Tab {
    fn new(slot: usize, path: PathBuf, label: String) -> Self {
        Self {
            slot,
            anchor: path.clone(),
            label,
            browser: Browser::new(path),
            panel: None,
            history: None,
            pane: Pane::Files,
        }
    }
    fn dir(&self) -> &Path {
        self.browser.dir()
    }
    fn show_git(&mut self) {
        if self.panel.is_none() {
            self.panel = Some(scm::Panel::new(self.dir().to_owned()));
        }
        self.pane = Pane::Changes;
    }
    fn toggle_history(&mut self) {
        self.pane = match self.pane {
            Pane::History { from_changes: true } => Pane::Changes,
            Pane::History {
                from_changes: false,
            } => Pane::Files,
            previous => {
                if self.history.is_none() {
                    self.history = Some(history::History::new(self.dir().to_owned()));
                }
                Pane::History {
                    from_changes: previous == Pane::Changes,
                }
            }
        };
    }
    fn caption(&self, width: usize) -> String {
        if width < 5 {
            return format!("{} ", self.slot);
        }
        let title = self.title();
        if Line::from(title.as_str()).width() <= width {
            return title;
        }
        let mut text = format!(" {} ", self.slot);
        let label = title
            .split_once(&text)
            .map_or(title.as_str(), |(_, s)| s)
            .trim_end();
        let mut end = String::new();
        for c in label.chars().rev() {
            if Line::from(end.as_str()).width() >= width.saturating_sub(5) / 3 {
                break;
            }
            end.insert(0, c);
        }
        let room = width.saturating_sub(Line::from(end.as_str()).width() + 1);
        for c in label.chars() {
            if Line::from(text.as_str()).width() + Span::raw(c.to_string()).width() > room {
                break;
            }
            text.push(c);
        }
        format!("{text}…{end}")
    }
    fn title(&self) -> String {
        let mut title = format!(" {} {}", self.slot, self.label);
        if let Some(panel) = &self.panel {
            if let Some(branch) = panel.branch() {
                if let Some((project, _)) = self.label.split_once('@') {
                    title = format!(" {} {project}", self.slot);
                }
                title.push_str(&format!("@{branch}"));
            }
            if let Some(count) = panel.count() {
                title.push_str(&format!(" ·{count}"));
            }
        }
        title.push(' ');
        title.replace(char::is_control, "�")
    }
}

// 每个工作台持有自己的结果通道。切换根目录时一起丢弃，旧查询无法写入新工作台。
pub(super) struct Desk {
    tool: Option<tools::Tool>,
    last_check: Option<preflight::Preflight>,
    finder: Option<finder::Finder>,
    last_finder: Option<finder::Finder>,
    pending_session: Option<workspace::Pending>,
    center: Option<center::Center>,
    reviewing: bool,
    theme: Theme,
    app: Option<App>,
    root: Option<PathBuf>,
    cwd: PathBuf,
    readers: Vec<Tab>,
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
    Line(String),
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
            tool: None,
            last_check: None,
            finder: None,
            last_finder: None,
            pending_session: None,
            center: None,
            reviewing: false,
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
            desk.open(&desk.cwd.clone());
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
            self.last_check = None;
            self.last_finder = None;
            self.center = None;
            self.reviewing = false;
            self.root = root;
            self.app = None;
            self.locating = None;
            self.targets.clear();
            self.target_error = None;
            self.locate = false;
        }
    }

    fn activate(&mut self, i: usize) {
        let tab = self.readers.remove(i);
        self.cwd = tab.dir().to_owned();
        self.readers.insert(0, tab);
        self.reading = true;
        self.discover();
    }

    fn label(&self, path: &Path) -> String {
        for s in self
            .app
            .iter()
            .flat_map(|a| &a.statuses)
            .chain(&self.targets)
        {
            if let Some(t) = s.worktrees.iter().find(|t| t.path == path) {
                return format!("{}@{}", s.project.id, t.branch.as_deref().unwrap_or("HEAD"));
            }
        }
        path.file_name()
            .map_or_else(|| safe(path), |s| s.to_string_lossy().into_owned())
    }

    fn open(&mut self, path: &Path) -> bool {
        let path = match directory(path) {
            Ok(p) => p,
            Err(e) => {
                self.notify(e.to_string());
                return false;
            }
        };
        if let Some(i) = self.readers.iter().position(|b| b.dir() == path) {
            self.activate(i);
        } else {
            self.readers.truncate(LIMIT - 1);
            let slot = (1..=LIMIT)
                .find(|&n| self.readers.iter().all(|t| t.slot != n))
                .unwrap_or(LIMIT);
            let label = self.label(&path);
            self.readers.insert(0, Tab::new(slot, path, label));
            self.activate(0);
        }
        true
    }

    fn open_tree(&mut self, path: &Path) -> bool {
        if let Some(i) = self
            .readers
            .iter()
            .position(|b| b.anchor == path && b.dir().is_dir())
        {
            self.activate(i);
            true
        } else {
            self.open(path)
        }
    }

    fn open_task(&mut self) {
        let Some(a) = &self.app else {
            return;
        };
        let total = a.row_count();
        let first = a.worktree_state.selected().unwrap_or(0);
        let paths = (first..total)
            .chain(0..first)
            .filter_map(|i| a.tree_at(i))
            .filter(|t| !t.bare && t.path.is_dir())
            .take(LIMIT)
            .map(|t| t.path.clone())
            .collect::<Vec<_>>();
        let mut opened = 0;
        let mut first_slot = None;
        let tabs = paths.iter().map(|p| self.label(p)).collect::<Vec<_>>();
        for (path, label) in paths.into_iter().zip(tabs) {
            if self.open_tree(&path) {
                self.readers[0].label = label;
                first_slot.get_or_insert(self.readers[0].slot);
                opened += 1;
            }
        }
        if let Some(i) = self.readers.iter().position(|t| Some(t.slot) == first_slot) {
            self.activate(i);
        }
        self.notify(format!(
            "已打开 {opened}/{total} 个任务工作树 · 数字切换 · G 查看变更"
        ));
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
        if let Some(tool) = &mut self.tool {
            let redraw = tool.poll();
            if let tools::Tool::Commit(v) = tool
                && v.take_changed()
            {
                let root = self.readers[0]
                    .panel
                    .as_ref()
                    .and_then(scm::Panel::root)
                    .map(Path::to_owned);
                for tab in &mut self.readers {
                    let same_tree = workspace::tree_root(tab.dir()) == root.as_deref();
                    if let Some(h) = &mut tab.history
                        && (h.root() == root.as_deref() || h.root().is_none() && same_tree)
                    {
                        h.reload();
                    }
                }
                if let Some(panel) = &mut self.readers[0].panel {
                    panel.reload();
                }
                self.index_changed();
            }
            return redraw;
        }
        if let Some(finder) = &mut self.finder {
            return finder.poll();
        }
        if self.pending_session.is_some() {
            return self.poll_session();
        }
        if self.reviewing
            && let Some(center) = &mut self.center
        {
            return center.poll();
        }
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
        for (i, tab) in self.readers.iter_mut().enumerate() {
            if tab.browser.poll() && i == 0 && self.reading {
                redraw = true;
            }
        }
        if self.reading {
            self.sync_dir();
            if let Some(panel) = &mut self.readers[0].panel {
                redraw |= panel.poll();
                if panel.take_changed() {
                    self.index_changed();
                }
            }
            if let Some(history) = &mut self.readers[0].history {
                redraw |= history.poll();
            }
        }
        redraw
    }

    fn sync_dir(&mut self) {
        if self.cwd != self.readers[0].dir() {
            self.cwd = self.readers[0].dir().to_owned();
            let tab = &mut self.readers[0];
            if !self.cwd.starts_with(&tab.anchor)
                || self.cwd.join(".git").exists() && self.cwd != tab.anchor
            {
                tab.anchor = self.cwd.clone();
                tab.label = self
                    .cwd
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
            }
            let outside = |root: &Path| {
                !self.cwd.starts_with(root)
                    || self
                        .cwd
                        .ancestors()
                        .take_while(|d| *d != root)
                        .any(|d| d.join(".git").exists())
            };
            if tab
                .history
                .as_ref()
                .is_some_and(|h| h.root().is_none_or(outside))
            {
                tab.history = None;
                if matches!(tab.pane, Pane::History { .. }) {
                    tab.pane = Pane::Files;
                }
            }
            if tab
                .panel
                .as_ref()
                .is_some_and(|p| p.root().is_none_or(outside))
            {
                tab.panel = None;
                tab.pane = Pane::Files;
            }
            self.discover();
        }
    }

    pub(super) fn busy(&self) -> bool {
        if let Some(tool) = &self.tool {
            return tool.busy();
        }
        if let Some(finder) = &self.finder {
            return finder.busy();
        }
        if self.pending_session.is_some() {
            return true;
        }
        if self.reviewing
            && let Some(center) = &self.center
        {
            return center.busy();
        }
        self.locating.is_some()
            || self.readers.iter().any(|t| t.browser.busy())
            || (self.reading
                && (self.readers[0]
                    .history
                    .as_ref()
                    .is_some_and(history::History::busy)
                    || self.readers[0].panel.as_ref().is_some_and(scm::Panel::busy)))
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
            add(format!("最近 {} {}", b.title(), safe(b.dir())), b.dir());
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
        if let Prompt::Line(s) = &mut prompt {
            match key {
                KeyCode::Esc => return,
                KeyCode::Enter => {
                    let result = s
                        .parse()
                        .map_err(|_| "请输入有效行号".to_owned())
                        .and_then(|n| self.readers[0].browser.goto_line(n));
                    if let Err(e) = result {
                        self.notify(e);
                    }
                    return;
                }
                KeyCode::Backspace => {
                    s.pop();
                }
                KeyCode::Char(c) if c.is_ascii_digit() && s.len() < 10 => s.push(c),
                _ => {}
            }
            self.prompt = Some(prompt);
            return;
        }
        let (text, idx) = match &mut prompt {
            Prompt::Path(s) | Prompt::Line(s) => (s, None),
            Prompt::Switch(s, i) => (s, Some(i)),
        };
        match key {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(i) = idx {
                    let Some((_, path)) = self.choices(text).into_iter().nth(*i) else {
                        self.prompt = Some(prompt);
                        return;
                    };
                    self.open_tree(&path);
                    return;
                }
                let path = if (text == "~" || text.starts_with("~/"))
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

    fn search(&mut self, text: bool) {
        let trees = if self.reading {
            workspace::tree_root(self.readers[0].dir())
                .map(|p| vec![(self.label(p), None, Some(p.to_owned()))])
        } else if let Some(app) = &self.app {
            if app.view == View::Tasks {
                app.task_members().map(|members| {
                    members
                        .into_iter()
                        .map(|(name, branch, path)| (name, Some(branch), path))
                        .collect()
                })
            } else {
                app.selected_worktree()
                    .filter(|t| !t.bare)
                    .map(|t| vec![(self.label(&t.path), t.branch.clone(), Some(t.path.clone()))])
            }
        } else {
            None
        };
        if let Some(trees) = trees {
            self.last_finder = None;
            self.finder = Some(finder::Finder::new(trees, text));
        } else {
            self.notify("请先选择任务或 Git 工作树".into());
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if self.reading
            && self.readers[0].pane == Pane::Changes
            && let Some(panel) = &mut self.readers[0].panel
            && panel.modal()
        {
            panel.key(key);
            return false;
        }
        let ctrl = key.modifiers.contains(event::KeyModifiers::CONTROL);
        if ctrl
            && key.code == KeyCode::Char('c')
            && !matches!(self.tool, Some(tools::Tool::Commit(_)))
        {
            return true;
        }
        if self.pending_session.is_some() {
            return false;
        }
        self.note.clear();
        if let Some(tool) = self.tool.take() {
            return self.tool_key(tool, key);
        }
        if let Some(finder) = &mut self.finder {
            if key.code == KeyCode::Esc {
                self.finder = None;
            } else if let Some((root, file, line)) = finder.key(key) {
                self.last_finder = self.finder.take();
                if !file.is_file()
                    || !file.canonicalize().is_ok_and(|p| p == file)
                    || file.parent().and_then(workspace::tree_root) != Some(root.as_path())
                {
                    self.notify("文件已变化，请重新搜索".into());
                    return false;
                }
                let current = self.reading
                    && workspace::tree_root(self.readers[0].dir()) == Some(root.as_path());
                if current || self.open_tree(&root) {
                    let tab = &mut self.readers[0];
                    tab.pane = Pane::Files;
                    tab.browser.jump(file, line);
                    if self.last_finder.is_some() {
                        self.note = "Ctrl+B 返回搜索结果".into();
                    }
                }
            }
            return false;
        }
        if self.reviewing
            && let Some(center) = &mut self.center
        {
            match key.code {
                KeyCode::Char('q') => return true,
                KeyCode::Esc | KeyCode::Char('V') => self.reviewing = false,
                _ => {
                    if let Some((root, file, line)) = center.key(key) {
                        if file.starts_with(&root)
                            && file.canonicalize().is_ok_and(|path| path == file)
                            && self.open_tree(&root)
                        {
                            self.reviewing = false;
                            let tab = &mut self.readers[0];
                            tab.pane = Pane::Files;
                            tab.browser.jump(file, line);
                            self.note = "V 返回任务变更".into();
                        } else {
                            self.note = "无法定位文件，请按 r 刷新".into();
                        }
                    }
                }
            }
            return false;
        }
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
        if !self.reading
            || self.readers[0].pane != Pane::Files
            || !self.readers[0].browser.editing_input()
        {
            match key.code {
                KeyCode::Char('B' | 'K' | 'L' | 'I' | 'M') if !ctrl => {
                    self.open_tool(key.code);
                    return false;
                }
                KeyCode::Char('b') if ctrl => {
                    self.finder = self.last_finder.take();
                    if self.finder.is_none() {
                        self.notify("先按 F 搜全文或 Ctrl+O 找文件".into());
                    }
                    return false;
                }
                KeyCode::Char('o') if ctrl => {
                    self.search(false);
                    return false;
                }
                KeyCode::Char('F') => {
                    self.search(true);
                    return false;
                }
                KeyCode::Char('f')
                    if ctrl && key.modifiers.contains(event::KeyModifiers::SHIFT) =>
                {
                    self.search(true);
                    return false;
                }
                KeyCode::Char('g') if ctrl => {
                    if self.reading && self.readers[0].pane == Pane::Files {
                        self.prompt = Some(Prompt::Line(String::new()));
                    } else {
                        self.notify("请先打开源码".into());
                    }
                    return false;
                }
                KeyCode::Char(c @ ('S' | 'R')) if !ctrl => {
                    self.session(c == 'S');
                    return false;
                }
                _ => {}
            }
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
            let i = usize::from(self.reading);
            if i < self.readers.len() {
                self.activate(i);
            } else {
                self.notify("按 Ctrl+P 选择工作树或 g 打开目录".into());
            }
            return false;
        }
        if self.reading {
            if ctrl && key.code == KeyCode::Char('w') {
                if self.readers.len() > 1 {
                    self.readers.remove(0);
                    self.activate(0);
                } else {
                    self.notify("仅剩一个标签，按 q 退出".into());
                }
                return false;
            }
            if self.readers[0].pane != Pane::Files || !self.readers[0].browser.editing_input() {
                match key.code {
                    KeyCode::Char(c @ '1'..='6') => {
                        if let Some(i) = self
                            .readers
                            .iter()
                            .position(|t| t.slot == c as usize - '0' as usize)
                        {
                            self.activate(i);
                        }
                        return false;
                    }
                    KeyCode::Char('V') => {
                        if self.center.is_some() {
                            self.reviewing = true;
                        } else {
                            self.notify("先在任务视图按 V 打开跨仓变更".into());
                        }
                        return false;
                    }
                    KeyCode::Char('H') => {
                        self.readers[0].toggle_history();
                        return false;
                    }
                    KeyCode::Char('G') => {
                        let t = &mut self.readers[0];
                        if t.pane == Pane::Changes {
                            t.pane = Pane::Files;
                        } else {
                            t.show_git();
                        }
                        return false;
                    }
                    _ => {}
                }
            }
            if self.readers[0].pane != Pane::Files {
                match key.code {
                    KeyCode::Char('q') => return true,
                    KeyCode::Char('w') => self.workspace(View::Projects),
                    KeyCode::Char('g') => self.prompt = Some(Prompt::Path(String::new())),
                    KeyCode::Char('C') => return self.choose(self.cwd.clone()),
                    _ if matches!(self.readers[0].pane, Pane::History { .. }) => {
                        let tab = &mut self.readers[0];
                        if let Some(h) = &mut tab.history
                            && h.key(key)
                        {
                            tab.toggle_history();
                        }
                    }
                    KeyCode::Esc => self.readers[0].pane = Pane::Files,
                    _ => {
                        if let Some(panel) = &mut self.readers[0].panel
                            && let Some((file, line)) = panel.key(key)
                        {
                            if panel.root().is_some_and(|root| {
                                file.starts_with(root)
                                    && file.canonicalize().is_ok_and(|p| p == file)
                            }) {
                                let tab = &mut self.readers[0];
                                tab.browser.jump(file, line);
                                tab.pane = Pane::Files;
                            } else {
                                self.notify("文件已移动或路径含符号链接，请刷新".into());
                            }
                        }
                    }
                }
                return false;
            }
            if key.code == KeyCode::Char('r')
                && !self.readers[0].browser.editing_input()
                && let Some(panel) = &mut self.readers[0].panel
            {
                panel.reload();
            }
            let action = self.readers[0].browser.key(key);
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
                KeyCode::Char('T') if app.view == View::Tasks => self.open_task(),
                KeyCode::Char('V') if app.view == View::Tasks => {
                    if let Some(center) = app.task_center() {
                        self.center = Some(center);
                        self.reviewing = true;
                    } else {
                        app.message = Some("请先选择活动任务".into());
                    }
                }
                KeyCode::Char('f' | 'C' | 'G' | 'H') => {
                    let Some(path) = app.selected_worktree().map(|t| t.path.clone()) else {
                        app.message = Some("请先选中工作树".into());
                        return false;
                    };
                    if key.code == KeyCode::Char('C') {
                        return self.choose(path);
                    }
                    if self.open_tree(&path) {
                        let tab = &mut self.readers[0];
                        if key.code == KeyCode::Char('G') {
                            tab.show_git();
                        } else if key.code == KeyCode::Char('H') {
                            if !matches!(tab.pane, Pane::History { .. }) {
                                tab.toggle_history();
                            }
                        } else {
                            tab.pane = Pane::Files;
                        }
                    }
                }
                KeyCode::Char('4') => {
                    if self.readers.is_empty() {
                        self.open(&self.cwd.clone());
                    } else {
                        self.activate(0);
                    }
                }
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
            self.readers[0].browser.reload();
            if let Some(panel) = &mut self.readers[0].panel {
                panel.reload();
            }
            if let Some(history) = &mut self.readers[0].history {
                history.reload();
            }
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
        if let Some(tool) = &mut self.tool {
            tool.draw(f, theme);
            return;
        }
        if let Some(finder) = &mut self.finder {
            finder.render(f, f.area(), theme);
            return;
        }
        if self.reviewing
            && let Some(center) = &mut self.center
        {
            center.render(f, f.area(), theme);
            if !self.note.is_empty() {
                let area = f.area();
                f.render_widget(
                    Paragraph::new(self.note.as_str()).style(theme.warning_style()),
                    Rect::new(0, area.height.saturating_sub(1), area.width, 1),
                );
            }
            return;
        }
        if self.reading {
            let [header, tabs, body, status] = Layout::vertical([
                Constraint::Length(1),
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
                    Span::styled(
                        match self.readers[0].pane {
                            Pane::Changes => " M 本地提交  a/z 暂存块/取消  s/u 整文件  G 源码  B 比较  H 历史  w 工作台  ",
                            Pane::History { .. } => " H 返回  G 变更  Ctrl+P 切换  w 工作台  ",
                            Pane::Files => " Ctrl+O 文件  F 全文  I 文件历史  L 追溯  Ctrl+G 行  B 比较  G 变更  H 历史  Ctrl+P 切换  w 工作台  S 保存  R 恢复  ",
                        },
                        theme.accent_style(),
                    ),
                    Span::styled(root, theme.muted_style()),
                ])),
                header,
            );
            let mut order = self.readers.iter().collect::<Vec<_>>();
            order.sort_by_key(|t| t.slot);
            let active = self.readers[0].slot;
            let width = tabs.width as usize / order.len();
            let spans = order
                .iter()
                .map(|t| {
                    Span::styled(
                        t.caption(width),
                        if t.slot == active {
                            theme.selected_style(true)
                        } else {
                            theme.muted_style()
                        },
                    )
                })
                .collect::<Vec<_>>();
            f.render_widget(Paragraph::new(Line::from(spans)), tabs);
            let tab = &mut self.readers[0];
            match (&tab.pane, &mut tab.panel, &mut tab.history) {
                (Pane::Changes, Some(panel), _) => panel.render(f, body, theme),
                (Pane::History { .. }, _, Some(history)) => history.render(f, body, theme),
                (_, panel, _) => tab.browser.render(f, body, theme, panel.as_ref()),
            }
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
            let h = area
                .height
                .min(if matches!(prompt, Prompt::Path(_) | Prompt::Line(_)) {
                    3
                } else {
                    14
                });
            let popup = Rect::new((area.width - w) / 2, (area.height - h) / 3, w, h);
            f.render_widget(Clear, popup);
            let (title, s) = match prompt {
                Prompt::Line(s) => ("跳到行 · Enter 确认", s),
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

    fn workspace_with_projects(root: &Path) -> Controller {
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
        controller
    }

    fn screen(d: &mut Desk, width: u16) -> String {
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 25)).unwrap();
        let frame = term.draw(|f| d.draw(f)).unwrap();
        frame.buffer.content.iter().map(|c| c.symbol()).collect()
    }

    #[test]
    fn commit_one_hunk_then_follow_its_line_back_to_the_commit() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let git = |args: &[&str]| gift_core::git::run_ok(&root, args).unwrap();
        git(&["init", "-b", "main"]);
        for (name, value) in [
            ("user.name", "Demo"),
            ("user.email", "demo@example.test"),
            ("commit.gpgSign", "false"),
            ("core.hooksPath", ".git/hooks-disabled"),
        ] {
            git(&["config", name, value]);
        }
        let file = root.join("sample.rs");
        let base = (1..=50).map(|i| format!("line {i}\n")).collect::<String>();
        fs::write(&file, &base).unwrap();
        git(&["add", "sample.rs"]);
        git(&["commit", "-m", "BASE_CHANGE"]);
        let first = base.replace("line 5\n", "FIRST_CHANGE\n");
        let both = first.replace("line 42\n", "LAST_CHANGE\n");
        fs::write(&file, &both).unwrap();
        let mut d = start(&root);
        wait(&mut d);
        press(&mut d, 'G');
        wait(&mut d);
        press(&mut d, ']');
        press(&mut d, 'a');
        screen(&mut d, 120);
        press(&mut d, 'y');
        wait(&mut d);
        assert_eq!(
            git(&["show", ":sample.rs"]).stdout,
            first.as_bytes(),
            "{}",
            screen(&mut d, 120)
        );
        press(&mut d, 'M');
        wait(&mut d);
        for c in "fix: qG selected".chars() {
            assert!(!press(&mut d, c));
        }
        let enter = KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE);
        d.key(enter);
        for c in "body text".chars() {
            assert!(!press(&mut d, c));
        }
        screen(&mut d, 120);
        d.key(KeyEvent::new(KeyCode::F(2), event::KeyModifiers::NONE));
        wait(&mut d);
        screen(&mut d, 120);
        press(&mut d, 'y');
        wait(&mut d);
        assert_eq!(
            git(&["show", "HEAD:sample.rs"]).stdout,
            first.as_bytes(),
            "{}",
            screen(&mut d, 120)
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), both);
        let message = String::from_utf8(git(&["log", "-1", "--format=%B"]).stdout).unwrap();
        assert_eq!(message.trim(), "fix: qG selected\n\nbody text");
        if d.tool.is_some() {
            d.key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        }
        wait(&mut d);
        press(&mut d, 'G');
        d.readers[0].browser.jump(file.clone(), 5);
        wait(&mut d);
        press(&mut d, 'I');
        wait(&mut d);
        let view = screen(&mut d, 120);
        assert!(
            view.contains("BASE_CHANGE") && view.contains("selected"),
            "{view}"
        );
        press(&mut d, 'I');
        press(&mut d, 'L');
        wait(&mut d);
        press(&mut d, 'H');
        wait(&mut d);
        assert!(matches!(d.tool, Some(tools::Tool::Log(_, Some(_)))));
        assert!(screen(&mut d, 120).contains("FIRST_CHANGE"));
        press(&mut d, 'H');
        assert!(matches!(d.tool, Some(tools::Tool::Blame(_))));
        d.key(enter);
        wait(&mut d);
        assert_eq!(d.readers[0].browser.source_position(), Some((file, 5)));
    }

    #[test]
    fn task_preflight_roundtrip_changes_only_the_selected_index() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut c = workspace_with_projects(&root);
        c.create_task(
            "prepare",
            None,
            vec!["alpha".into(), "beta".into()],
            gift_core::FlowKind::Feature,
        )
        .unwrap();
        let alpha = c.worktree_path("alpha", "feature/prepare").unwrap();
        let beta = c.worktree_path("beta", "feature/prepare").unwrap();
        for p in [&alpha, &beta] {
            fs::write(p.join("same.rs"), "local\nsecond\n").unwrap();
        }
        let staged =
            |p: &Path| gift_core::git::raw_text(p, &["diff", "--cached", "--name-only"]).unwrap();
        let mut d = start(&root);
        d.workspace(View::Tasks);
        wait(&mut d);
        d.app.as_mut().unwrap().filter = Some("beta".into());
        press(&mut d, 'K');
        wait(&mut d);
        let view = screen(&mut d, 110);
        assert!(view.contains("alpha") && view.contains("beta"));
        let enter = KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE);
        d.key(enter);
        wait(&mut d);
        assert_eq!(d.cwd, alpha);
        press(&mut d, 's');
        assert!(d.readers[0].panel.as_ref().unwrap().modal());
        for key in ['K', 'G', 'B', 'w', '2', 'q'] {
            assert!(!press(&mut d, key));
        }
        assert!(d.tool.is_none() && d.reading);
        press(&mut d, 'n');
        wait(&mut d);
        assert_eq!(staged(&alpha), "");
        press(&mut d, 's');
        screen(&mut d, 110);
        press(&mut d, 'y');
        wait(&mut d);
        assert_eq!(staged(&alpha), "same.rs\n");
        assert_eq!(staged(&beta), "");
        press(&mut d, 'K');
        wait(&mut d);
        assert!(screen(&mut d, 110).replace(' ', "").contains("有暂存alpha"));
        d.key(enter);
        wait(&mut d);
        press(&mut d, 'u');
        screen(&mut d, 110);
        press(&mut d, 'y');
        wait(&mut d);
        assert_eq!(staged(&alpha), "");
        assert_eq!(
            fs::read_to_string(alpha.join("same.rs")).unwrap(),
            "local\nsecond\n"
        );
        press(&mut d, 'B');
        wait(&mut d);
        assert!(
            screen(&mut d, 110)
                .replace(' ', "")
                .contains("两端直接比较")
        );
        press(&mut d, 'B');
        assert!(d.readers[0].pane == Pane::Changes);
        d.key(enter);
        wait(&mut d);
        press(&mut d, 'L');
        wait(&mut d);
        assert!(screen(&mut d, 40).replace(' ', "").contains("未提交"));
        d.key(KeyEvent::new(KeyCode::End, event::KeyModifiers::NONE));
        d.key(enter);
        wait(&mut d);
        assert_eq!(
            d.readers[0].browser.source_position(),
            Some((alpha.join("same.rs"), 2))
        );
    }

    #[test]
    fn task_search_opens_filtered_member_and_accepts_line_numbers() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut c = workspace_with_projects(&root);
        c.create_task(
            "lookup",
            None,
            vec!["alpha".into(), "beta".into()],
            gift_core::FlowKind::Feature,
        )
        .unwrap();
        for id in ["alpha", "beta"] {
            let p = c.worktree_path(id, "feature/lookup").unwrap();
            fs::write(
                p.join("same.rs"),
                format!("first_line\n{}{}_target\n", "padding\n".repeat(98), id),
            )
            .unwrap();
        }
        let mut d = start(&root);
        d.workspace(View::Tasks);
        wait(&mut d);
        d.app.as_mut().unwrap().filter = Some("alpha".into());
        press(&mut d, 'F');
        for ch in "beta_target".chars() {
            press(&mut d, ch);
        }
        wait(&mut d);
        assert!(screen(&mut d, 110).contains("same.rs"));
        let enter = KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE);
        d.key(enter);
        wait(&mut d);
        assert!(d.cwd.ends_with("beta/feature/lookup"));
        assert!(screen(&mut d, 40).contains("beta_target"));
        d.key(KeyEvent::new(
            KeyCode::Char('b'),
            event::KeyModifiers::CONTROL,
        ));
        assert!(screen(&mut d, 110).contains("same.rs:100"));
        d.key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        assert!(d.finder.is_none());
        d.key(KeyEvent::new(
            KeyCode::Char('g'),
            event::KeyModifiers::CONTROL,
        ));
        press(&mut d, '1');
        d.key(enter);
        assert!(screen(&mut d, 110).contains("first_line"));
        let tabs = d.readers.len();
        let slot = d.readers[0].slot;
        d.key(KeyEvent::new(
            KeyCode::Char('o'),
            event::KeyModifiers::CONTROL,
        ));
        for ch in "SAME".chars() {
            press(&mut d, ch);
        }
        wait(&mut d);
        assert!(screen(&mut d, 110).contains("same.rs"));
        d.key(enter);
        wait(&mut d);
        assert_eq!(d.readers.len(), tabs);
        assert_eq!(d.readers[0].slot, slot);
    }

    #[test]
    fn restore_rechecks_registered_trees_and_preserves_slots() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        workspace_with_projects(&root);
        let mut d = start(&root.join("projects/alpha"));
        d.open(&root.join("projects/beta"));
        wait(&mut d);
        press(&mut d, 'S');
        wait(&mut d);
        assert!(d.note.contains("2/2"), "{}", d.note);
        let mut fresh = start(&root);
        press(&mut fresh, 'R');
        wait(&mut fresh);
        assert_eq!(fresh.readers.len(), 2);
        assert_eq!(fresh.readers[0].slot, 2);
        assert!(fresh.cwd.ends_with("projects/beta"));
        fs::rename(root.join("projects/beta"), root.join("moved")).unwrap();
        press(&mut fresh, 'R');
        wait(&mut fresh);
        assert_eq!(fresh.readers.len(), 1, "{}", fresh.note);
        assert!(fresh.cwd.ends_with("projects/alpha"));
        let file = root.join(".gift/tui-session.json");
        fs::write(&file, "broken").unwrap();
        for ch in ['R', 'S'] {
            press(&mut fresh, ch);
            wait(&mut fresh);
            assert_eq!(fresh.readers.len(), 1);
            assert_eq!(fs::read_to_string(&file).unwrap(), "broken");
        }
    }

    #[test]
    fn review_includes_filtered_repositories_and_returns_to_exact_file() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut controller = workspace_with_projects(&root);
        controller
            .create_task(
                "audit",
                None,
                vec!["alpha".into(), "beta".into()],
                gift_core::FlowKind::Feature,
            )
            .unwrap();
        for id in ["alpha", "beta"] {
            let tree = controller.worktree_path(id, "feature/audit").unwrap();
            fs::create_dir_all(tree.join("src")).unwrap();
            fs::write(tree.join("src/change.rs"), format!("{id}_payload\n")).unwrap();
        }
        let mut d = start(&root);
        d.workspace(View::Tasks);
        wait(&mut d);
        let a = d.app.as_mut().unwrap();
        a.filter = Some("alpha".into());
        assert_eq!(a.row_count(), 1);
        press(&mut d, 'V');
        wait(&mut d);
        assert!(d.reviewing);
        assert!(screen(&mut d, 112).contains("alpha_payload"));
        press(&mut d, 'j');
        wait(&mut d);
        assert!(screen(&mut d, 112).contains("beta_payload"));
        d.key(KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE));
        wait(&mut d);
        assert!(!d.reviewing);
        assert!(d.cwd.ends_with("beta/feature/audit/src"));
        assert!(screen(&mut d, 40).contains("beta_payload"));
        press(&mut d, 'H');
        wait(&mut d);
        assert!(screen(&mut d, 112).contains("initial"));
        press(&mut d, 'H');
        assert!(screen(&mut d, 112).contains("beta_payload"));
        press(&mut d, 'V');
        assert!(d.reviewing);
        assert!(screen(&mut d, 112).contains("beta_payload"));
        d.key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        assert!(d.reading && !d.reviewing);
        press(&mut d, 'G');
        wait(&mut d);
        press(&mut d, 'H');
        press(&mut d, 'H');
        assert!(d.readers[0].pane == Pane::Changes);
    }

    #[test]
    fn switcher_uses_topology_and_board_selects_nested_repo() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        workspace_with_projects(root);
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
    fn git_tabs_keep_separate_results_and_jump_into_hidden_source() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let mut d = start(&root);
        for name in ["alpha", "beta"] {
            let repo = root.join(name);
            fs::create_dir_all(repo.join("src")).unwrap();
            assert!(
                Command::new("git")
                    .current_dir(&repo)
                    .args(["init", "-b", name])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            fs::write(repo.join("src/.hidden"), format!("{name}_only\n")).unwrap();
            d.open(&repo);
            press(&mut d, 'G');
        }
        for (key, name) in [('2', "alpha"), ('3', "beta"), ('2', "alpha")] {
            press(&mut d, key);
            wait(&mut d);
            assert_eq!(d.readers[0].panel.as_ref().unwrap().branch(), Some(name));
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
            let frame = term.draw(|f| d.draw(f)).unwrap();
            let text: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
            assert!(text.contains(&format!("+{name}_only")), "{text}");
        }
        d.key(KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE));
        wait(&mut d);
        assert_eq!(d.cwd, root.join("alpha/src"));
        assert!(d.readers[0].pane == Pane::Files);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 12)).unwrap();
        let frame = term.draw(|f| d.draw(f)).unwrap();
        let text: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("alpha_only") && text.contains("1>"), "{text}");
        press(&mut d, 'G');
        assert_eq!(d.readers[0].panel.as_ref().unwrap().count(), Some(1));
        d.key(KeyEvent::new(
            KeyCode::Char('w'),
            event::KeyModifiers::CONTROL,
        ));
        assert_eq!(d.cwd, root.join("beta"));
        assert_eq!(d.readers.len(), 2);
        assert!(root.join("alpha/src/.hidden").exists());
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
