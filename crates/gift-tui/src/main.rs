//! gift 终端工作台，按项目、任务或异常查看工作树。
//!
//! Git 查询与索引操作由 gift-core 执行，索引变更后刷新关联视图。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use clap::{Parser, ValueEnum};
mod blame;
mod board;
mod browser;
mod center;
mod commit;
mod compare;
mod desk;
mod finder;
mod history;
mod preflight;
mod scm;
mod session;
use board::{Board, View};
use gift_core::{
    Controller, GiftError, GiftResult, Ownership, ProjectStatus, WorktreeAddOptions, WorktreeInfo,
    find_root,
};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

#[derive(Debug, Parser)]
#[command(name = "gift-tui", version, about = "gift 项目与工作树终端界面")]
struct Args {
    /// 打开指定目录的代码浏览器，默认使用当前目录
    #[arg(value_name = "DIR", conflicts_with = "root")]
    directory: Option<PathBuf>,

    /// 按 C 确认后将目录写入新文件，供 Shell 切换目录
    #[arg(long, value_name = "FILE")]
    cwd_file: Option<PathBuf>,

    /// 控制目录；默认从当前目录向上查找 .gift/projects.toml
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,

    /// 指定工作台视图，默认在控制目录打开工作台，在其他位置浏览代码
    #[arg(long, value_enum)]
    view: Option<View>,

    /// 图标风格；auto 读取 GIFT_TUI_ICONS=nerd
    #[arg(long, value_enum, default_value_t = IconChoice::Auto)]
    icons: IconChoice,

    /// 颜色能力；auto 尊重 NO_COLOR/COLORTERM/TERM
    #[arg(long, value_enum, default_value_t = ColorChoice::Auto)]
    color: ColorChoice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum IconChoice {
    Auto,
    Ascii,
    Nerd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum ColorChoice {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    TrueColor,
    Ansi256,
    Ansi16,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IconMode {
    Ascii,
    Nerd,
}

#[derive(Debug, Clone, Copy)]
struct Palette {
    accent: Color,
    accent_alt: Color,
    success: Color,
    warning: Color,
    danger: Color,
    muted: Color,
    border: Color,
    selection_bg: Color,
    selection_fg: Color,
    text: Color,
}

#[derive(Debug, Clone, Copy)]
struct Icons {
    project: &'static str,
    branch: &'static str,
    clean: &'static str,
    dirty: &'static str,
    warning: &'static str,
}

#[derive(Debug, Clone)]
struct Theme {
    color: ColorMode,
    icons: Icons,
    palette: Palette,
    separator: &'static str,
}

impl Theme {
    fn new(color: ColorMode, icon_mode: IconMode) -> Self {
        let palette = match color {
            ColorMode::TrueColor => Palette {
                accent: Color::Rgb(137, 180, 250),
                accent_alt: Color::Rgb(148, 226, 213),
                success: Color::Rgb(166, 227, 161),
                warning: Color::Rgb(249, 226, 175),
                danger: Color::Rgb(243, 139, 168),
                muted: Color::Rgb(108, 112, 134),
                border: Color::Rgb(69, 71, 90),
                selection_bg: Color::Rgb(49, 50, 68),
                selection_fg: Color::Rgb(205, 214, 244),
                text: Color::Rgb(205, 214, 244),
            },
            ColorMode::Ansi256 => Palette {
                accent: Color::Indexed(117),
                accent_alt: Color::Indexed(116),
                success: Color::Indexed(114),
                warning: Color::Indexed(221),
                danger: Color::Indexed(203),
                muted: Color::Indexed(242),
                border: Color::Indexed(240),
                selection_bg: Color::Indexed(237),
                selection_fg: Color::Indexed(255),
                text: Color::Indexed(252),
            },
            ColorMode::Ansi16 => Palette {
                accent: Color::Cyan,
                accent_alt: Color::Magenta,
                success: Color::Green,
                warning: Color::Yellow,
                danger: Color::Red,
                muted: Color::DarkGray,
                border: Color::DarkGray,
                selection_bg: Color::Blue,
                selection_fg: Color::White,
                text: Color::Reset,
            },
            ColorMode::None => Palette {
                accent: Color::Reset,
                accent_alt: Color::Reset,
                success: Color::Reset,
                warning: Color::Reset,
                danger: Color::Reset,
                muted: Color::Reset,
                border: Color::Reset,
                selection_bg: Color::Reset,
                selection_fg: Color::Reset,
                text: Color::Reset,
            },
        };
        let icons = match icon_mode {
            IconMode::Ascii => Icons {
                project: "[P]",
                branch: "[B]",
                clean: "[ok]",
                dirty: "[!]",
                warning: "[!]",
            },
            IconMode::Nerd => Icons {
                project: "\u{f07b}",
                branch: "\u{e0a0}",
                clean: "\u{f00c}",
                dirty: "\u{f111}",
                warning: "\u{f071}",
            },
        };
        let separator = match icon_mode {
            IconMode::Ascii => "│",
            IconMode::Nerd => "\u{e0b0}",
        };
        Self {
            color,
            icons,
            palette,
            separator,
        }
    }

    fn detect(icons: IconChoice, color: ColorChoice) -> Self {
        let color = match color {
            ColorChoice::Never => ColorMode::None,
            ColorChoice::Always => detect_color_depth(),
            ColorChoice::Auto => {
                if std::env::var_os("NO_COLOR").is_some() {
                    ColorMode::None
                } else {
                    detect_color_depth()
                }
            }
        };
        let icon_mode = match icons {
            IconChoice::Ascii => IconMode::Ascii,
            IconChoice::Nerd => IconMode::Nerd,
            IconChoice::Auto => match std::env::var("GIFT_TUI_ICONS") {
                Ok(value) if value.eq_ignore_ascii_case("nerd") => IconMode::Nerd,
                _ => IconMode::Ascii,
            },
        };
        Self::new(color, icon_mode)
    }

    fn selected_style(&self, focused: bool) -> Style {
        if !focused {
            return Style::default();
        }
        if self.color == ColorMode::None {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            Style::default()
                .bg(self.palette.selection_bg)
                .fg(self.palette.selection_fg)
                .add_modifier(Modifier::BOLD)
        }
    }

    fn border_style(&self) -> Style {
        Style::default().fg(self.palette.border)
    }

    fn title_style(&self) -> Style {
        Style::default()
            .fg(self.palette.accent)
            .add_modifier(Modifier::BOLD)
    }

    fn brand_style(&self) -> Style {
        if self.color == ColorMode::None {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
                .bg(self.palette.accent)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD)
        }
    }

    fn accent_style(&self) -> Style {
        Style::default().fg(self.palette.accent)
    }

    fn accent_alt_style(&self) -> Style {
        Style::default().fg(self.palette.accent_alt)
    }

    fn success_style(&self) -> Style {
        Style::default().fg(self.palette.success)
    }

    fn warning_style(&self) -> Style {
        Style::default().fg(self.palette.warning)
    }

    fn danger_style(&self) -> Style {
        Style::default().fg(self.palette.danger)
    }

    fn muted_style(&self) -> Style {
        Style::default().fg(self.palette.muted)
    }

    fn text_style(&self) -> Style {
        Style::default().fg(self.palette.text)
    }
}

fn detect_color_depth() -> ColorMode {
    let colorterm = std::env::var("COLORTERM")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if colorterm.contains("truecolor") || colorterm.contains("24bit") {
        ColorMode::TrueColor
    } else if std::env::var("TERM")
        .unwrap_or_default()
        .contains("256color")
    {
        ColorMode::Ansi256
    } else {
        ColorMode::Ansi16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Projects,
    Worktrees,
}

#[derive(Debug, Clone)]
struct Confirm {
    project: String,
    branch: String,
    path: PathBuf,
}

#[derive(Debug, Clone, Copy)]
enum LaunchKind {
    Shell,
    Editor,
}

struct Launch {
    kind: LaunchKind,
    path: PathBuf,
    label: &'static str,
}

impl Launch {
    fn run(&self) -> std::io::Result<()> {
        let status = match self.kind {
            LaunchKind::Shell => {
                let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
                std::process::Command::new(shell)
                    .current_dir(&self.path)
                    .status()?
            }
            LaunchKind::Editor => {
                let editor = std::env::var("VISUAL")
                    .or_else(|_| std::env::var("EDITOR"))
                    .unwrap_or_else(|_| "vi".into());
                std::process::Command::new("sh")
                    .arg("-c")
                    .arg("exec $GIFT_TUI_EDITOR \"$1\"")
                    .arg("gift-tui")
                    .arg(&self.path)
                    .env("GIFT_TUI_EDITOR", editor)
                    .status()?
            }
        };
        if status.success() {
            Ok(())
        } else {
            Err(std::io::Error::other(format!(
                "进程退出码 {}",
                status.code().unwrap_or(1)
            )))
        }
    }
}

enum WorkerMsg {
    Reviewed(
        u64,
        Result<gift_core::controller::review::TaskReview, String>,
    ),
    Loaded(Result<(Vec<ProjectStatus>, Board), String>),
    Removed(Result<String, String>),
    Added(Result<String, String>),
}

struct App {
    root: PathBuf,
    theme: Theme,
    statuses: Vec<ProjectStatus>,
    board: Board,
    view: View,
    project_state: ListState,
    worktree_state: ListState,
    focus: Focus,
    loading: bool,
    pending: bool,
    message: Option<String>,
    error: Option<String>,
    confirm: Option<Confirm>,
    add: Option<String>,
    filter: Option<String>,
    filter_input: Option<String>,
    help: bool,
    review: Option<board::Review>,
    review_id: u64,
    launch: Option<Launch>,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
}

impl App {
    fn new(root: PathBuf, theme: Theme) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            root,
            theme,
            statuses: Vec::new(),
            board: Board::default(),
            view: View::Projects,
            project_state: ListState::default(),
            worktree_state: ListState::default(),
            focus: Focus::Projects,
            loading: false,
            pending: false,
            message: None,
            error: None,
            confirm: None,
            add: None,
            filter: None,
            filter_input: None,
            help: false,
            review: None,
            review_id: 0,
            launch: None,
            tx,
            rx,
        }
    }

    fn refresh(&mut self) {
        if self.loading || self.pending {
            return;
        }
        self.loading = true;
        self.error = None;
        let tx = self.tx.clone();
        let root = self.root.clone();
        thread::spawn(move || {
            let result = Controller::open(&root)
                .and_then(|controller| controller.workspace_snapshot())
                .map(|(statuses, overview)| {
                    let board = Board::new(&statuses, overview);
                    (statuses, board)
                })
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerMsg::Loaded(result));
        });
    }

    fn apply(&mut self, message: WorkerMsg) {
        match message {
            WorkerMsg::Reviewed(id, result) => {
                if self.review_id == id && self.review.is_some() {
                    self.review = Some(board::Review::Ready(result, 0));
                }
            }
            WorkerMsg::Loaded(Ok((statuses, board))) => {
                let selected_project = self.group_id().map(str::to_owned);
                let selected_worktree = self.selected_worktree().map(|row| row.path.clone());
                self.statuses = statuses;
                self.board = board;
                self.loading = false;
                let project_index = selected_project
                    .and_then(|id| {
                        (0..self.group_count()).find(|&i| self.id_at(i) == Some(id.as_str()))
                    })
                    .unwrap_or(0);
                if self.group_count() == 0 {
                    self.project_state.select(None);
                    self.worktree_state.select(None);
                } else {
                    self.project_state.select(Some(project_index));
                    let worktree_index = selected_worktree
                        .and_then(|path| {
                            (0..self.row_count())
                                .find(|&i| self.tree_at(i).is_some_and(|row| row.path == path))
                        })
                        .unwrap_or(0);
                    let worktrees = self.row_count();
                    if worktrees == 0 {
                        self.worktree_state.select(None);
                    } else {
                        self.worktree_state
                            .select(Some(worktree_index.min(worktrees - 1)));
                    }
                }
            }
            WorkerMsg::Loaded(Err(error)) => {
                self.loading = false;
                self.error = Some(error);
            }
            WorkerMsg::Removed(Ok(message)) => {
                self.pending = false;
                self.message = Some(message);
                self.refresh();
            }
            WorkerMsg::Removed(Err(error)) => {
                self.pending = false;
                self.error = Some(error);
            }
            WorkerMsg::Added(Ok(message)) => {
                self.pending = false;
                self.message = Some(message);
                self.refresh();
            }
            WorkerMsg::Added(Err(error)) => {
                self.pending = false;
                self.error = Some(error);
            }
        }
    }

    fn selected_project(&self) -> Option<&ProjectStatus> {
        if self.view != View::Projects {
            return None;
        }
        self.project_state
            .selected()
            .and_then(|index| self.statuses.get(index))
    }

    fn visible_worktrees(&self) -> Vec<&WorktreeInfo> {
        let Some(status) = self.selected_project() else {
            return Vec::new();
        };
        let Some(filter) = self.filter.as_deref().map(str::to_lowercase) else {
            return status.worktrees.iter().collect();
        };
        status
            .worktrees
            .iter()
            .filter(|row| {
                row.branch
                    .as_deref()
                    .is_some_and(|branch| branch.to_lowercase().contains(&filter))
                    || row
                        .path
                        .display()
                        .to_string()
                        .to_lowercase()
                        .contains(&filter)
            })
            .collect()
    }

    fn selected_worktree(&self) -> Option<&WorktreeInfo> {
        self.tree_at(self.worktree_state.selected()?)
    }

    fn counts(&self) -> (usize, usize, usize) {
        let worktrees: usize = self
            .statuses
            .iter()
            .map(|status| status.worktrees.len())
            .sum();
        let dirty = self
            .statuses
            .iter()
            .flat_map(|status| &status.worktrees)
            .filter(|worktree| worktree.dirty == Some(true))
            .count();
        (self.statuses.len(), worktrees, dirty)
    }

    fn move_selection(&mut self, delta: isize) {
        match self.focus {
            Focus::Projects => {
                let len = self.group_count();
                if len == 0 {
                    return;
                }
                let current = self.project_state.selected().unwrap_or(0);
                let next = step(current, delta, len);
                self.project_state.select(Some(next));
                let worktrees = self.row_count();
                if worktrees == 0 {
                    self.worktree_state.select(None);
                } else {
                    self.worktree_state.select(Some(0));
                }
            }
            Focus::Worktrees => {
                let len = self.row_count();
                if len == 0 {
                    return;
                }
                let current = self.worktree_state.selected().unwrap_or(0);
                self.worktree_state.select(Some(step(current, delta, len)));
            }
        }
    }

    fn request_delete(&mut self) {
        if self.focus != Focus::Worktrees {
            self.message = Some("先按 Tab 切到工作树列表".into());
            return;
        }
        let Some(project) = self.selected_project().map(|row| row.project.id.clone()) else {
            return;
        };
        let Some(worktree) = self.selected_worktree().cloned() else {
            return;
        };
        if !worktree.managed {
            self.message = Some("外部工作树不归 gift 管理，不会删除".into());
            return;
        }
        if worktree.bare || worktree.dirty != Some(false) {
            self.message = Some("只删除干净且非 bare 的工作树；--force 请用 CLI".into());
            return;
        }
        let Some(branch) = worktree.branch.clone() else {
            self.message = Some("detached 工作树请用 CLI 处理".into());
            return;
        };
        self.confirm = Some(Confirm {
            project,
            branch,
            path: worktree.path,
        });
    }

    fn confirm_delete(&mut self) {
        let Some(confirm) = self.confirm.take() else {
            return;
        };
        if self.pending {
            return;
        }
        self.pending = true;
        self.error = None;
        let tx = self.tx.clone();
        let root = self.root.clone();
        thread::spawn(move || {
            let result = Controller::open(&root)
                .and_then(|controller| {
                    controller.worktree_remove(&confirm.project, &confirm.branch, false)
                })
                .map(|_| format!("已移除工作树: {}", confirm.path.display()))
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerMsg::Removed(result));
        });
    }

    fn request_add(&mut self) {
        if self.loading || self.pending {
            return;
        }
        if self.selected_project().is_none() {
            self.message = Some("先选择项目".into());
            return;
        }
        self.add = Some(String::new());
    }

    fn request_launch(&mut self, kind: LaunchKind) {
        if self.loading || self.pending {
            return;
        }
        let Some(worktree) = self.selected_worktree() else {
            self.message = Some("先选择一个工作树".into());
            return;
        };
        if !worktree.path.is_dir() {
            self.message = Some("工作树目录不存在".into());
            return;
        }
        let label = match kind {
            LaunchKind::Shell => "shell",
            LaunchKind::Editor => "编辑器",
        };
        self.launch = Some(Launch {
            kind,
            path: worktree.path.clone(),
            label,
        });
    }

    fn confirm_add(&mut self) {
        let Some(branch) = self.add.take() else {
            return;
        };
        let branch = branch.trim().to_string();
        if branch.is_empty() {
            self.add = Some(branch);
            self.message = Some("分支名不能为空".into());
            return;
        }
        let Some(project) = self.selected_project().map(|row| row.project.id.clone()) else {
            return;
        };
        if self.pending {
            self.add = Some(branch);
            return;
        }
        self.pending = true;
        self.error = None;
        let tx = self.tx.clone();
        let root = self.root.clone();
        thread::spawn(move || {
            let result = Controller::open(&root)
                .and_then(|controller| {
                    controller.worktree_add(
                        &project,
                        &branch,
                        &WorktreeAddOptions {
                            new_branch: true,
                            from: None,
                        },
                    )
                })
                .map(|worktree| format!("已创建工作树: {branch} -> {}", worktree.path.display()))
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerMsg::Added(result));
        });
    }

    fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if key.modifiers.contains(event::KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return true;
        }
        if self.review.is_some() {
            return self.review_key(key.code);
        }
        if self.help {
            match key.code {
                KeyCode::Esc | KeyCode::Char('?') => self.help = false,
                KeyCode::Char('q') => return true,
                _ => {}
            }
            return false;
        }
        if self.confirm.is_some() {
            match key.code {
                KeyCode::Char('y') | KeyCode::Enter => self.confirm_delete(),
                KeyCode::Char('n') | KeyCode::Esc => self.confirm = None,
                _ => {}
            }
            return false;
        }
        if self.add.is_some() {
            match key.code {
                KeyCode::Char(ch) => {
                    if let Some(input) = self.add.as_mut() {
                        input.push(ch);
                    }
                }
                KeyCode::Backspace => {
                    if let Some(input) = self.add.as_mut() {
                        input.pop();
                    }
                }
                KeyCode::Enter => self.confirm_add(),
                KeyCode::Esc => self.add = None,
                _ => {}
            }
            return false;
        }
        if self.filter_input.is_some() {
            match key.code {
                KeyCode::Char(ch) => {
                    if let Some(input) = self.filter_input.as_mut() {
                        input.push(ch);
                    }
                }
                KeyCode::Backspace => {
                    if let Some(input) = self.filter_input.as_mut() {
                        input.pop();
                    }
                }
                KeyCode::Enter => self.apply_filter(),
                KeyCode::Esc => self.filter_input = None,
                _ => {}
            }
            return false;
        }
        match key.code {
            KeyCode::Char('1') => self.switch_view(View::Projects),
            KeyCode::Char('2') => self.switch_view(View::Tasks),
            KeyCode::Char('3') => self.switch_view(View::Attention),
            KeyCode::Char('c') if self.view == View::Tasks => self.request_review(),
            KeyCode::Char('q') => return true,
            KeyCode::Esc => {
                if self.filter.is_some() {
                    self.filter = None;
                    let len = self.row_count();
                    self.worktree_state
                        .select(if len == 0 { None } else { Some(0) });
                } else {
                    return true;
                }
            }
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Enter if self.focus == Focus::Worktrees => self.go_to_project(),
            KeyCode::Tab | KeyCode::Enter => {
                self.focus = match self.focus {
                    Focus::Projects => Focus::Worktrees,
                    Focus::Worktrees => Focus::Projects,
                };
                if self.focus == Focus::Worktrees
                    && self.worktree_state.selected().is_none()
                    && self.row_count() > 0
                {
                    self.worktree_state.select(Some(0));
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Char('d' | 'a') if self.view != View::Projects => {
                self.message = Some("在工作树列表按 Enter 定位到项目后再操作".into());
            }
            KeyCode::Char('d') => self.request_delete(),
            KeyCode::Char('a') => self.request_add(),
            KeyCode::Char('o') => self.request_launch(LaunchKind::Shell),
            KeyCode::Char('e') => self.request_launch(LaunchKind::Editor),
            KeyCode::Char('/') => {
                self.filter_input = Some(self.filter.clone().unwrap_or_default());
            }
            KeyCode::Char('?') => self.help = true,
            _ => {}
        }
        false
    }

    fn apply_filter(&mut self) {
        let Some(input) = self.filter_input.take() else {
            return;
        };
        let trimmed = input.trim();
        self.filter = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self.focus = Focus::Worktrees;
        let len = self.row_count();
        self.worktree_state
            .select(if len == 0 { None } else { Some(0) });
    }
}

fn step(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let next = current as isize + delta;
    next.clamp(0, len as isize - 1) as usize
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("错误: {error}");
            ExitCode::from(1)
        }
    }
}

fn run(args: Args) -> GiftResult<()> {
    let mut desk = desk::Desk::start(&args)?;
    let terminal = ratatui::try_init().map_err(|e| GiftError::io("terminal", e))?;
    let result = run_app(terminal, &mut desk);
    ratatui::restore();
    result?;
    desk.finish(args.cwd_file.as_deref())
}

fn run_app(mut terminal: DefaultTerminal, desk: &mut desk::Desk) -> GiftResult<()> {
    let mut redraw = true;
    loop {
        redraw |= desk.poll();
        if redraw {
            terminal
                .draw(|frame| desk.draw(frame))
                .map_err(|e| GiftError::io("terminal", e))?;
            redraw = false;
        }
        if desk.busy()
            && !event::poll(Duration::from_millis(8)).map_err(|e| GiftError::io("terminal", e))?
        {
            continue;
        }
        redraw = true;
        if let Event::Key(key) = event::read().map_err(|e| GiftError::io("terminal", e))?
            && desk.key(key)
        {
            return Ok(());
        }
        if let Some(launch) = desk.launch.take() {
            ratatui::restore();
            let outcome = launch.run();
            terminal = ratatui::try_init().map_err(|e| GiftError::io("terminal", e))?;
            desk.returned(launch.label, outcome);
        }
    }
}

fn render(frame: &mut Frame, app: &mut App) {
    let theme = app.theme.clone();
    let [header_area, main, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(if frame.area().height < 18 { 3 } else { 5 }),
    ])
    .areas(frame.area());
    let [projects_area, worktrees_area] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)]).areas(main);
    let [worktree_list_area, details_area] =
        Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)])
            .areas(worktrees_area);

    let (project_count, worktree_count, dirty_count) = app.counts();
    frame.render_widget(
        Paragraph::new(header_line(
            app,
            &theme,
            project_count,
            worktree_count,
            dirty_count,
        )),
        header_area,
    );

    if let Some(review) = &app.review {
        review.render(frame, main, &theme);
    } else if app.view != View::Projects {
        board::render_board(frame, app, main, &theme);
    } else {
        let project_title = if app.loading {
            format!("项目 · {project_count} · 读取中…")
        } else {
            format!("项目 · {project_count}")
        };
        let project_items: Vec<ListItem> = app
            .statuses
            .iter()
            .map(|status| {
                let ownership_style = match status.project.ownership {
                    Ownership::Managed => theme.accent_alt_style(),
                    Ownership::Adopted => theme.muted_style(),
                };
                ListItem::new(Line::from(vec![
                    Span::styled(theme.icons.project, theme.accent_style()),
                    Span::raw(" "),
                    Span::styled(
                        status.project.id.clone(),
                        theme.text_style().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(" "),
                    Span::styled(
                        format!("[{}]", status.project.ownership.as_str()),
                        ownership_style,
                    ),
                ]))
            })
            .collect();
        if project_items.is_empty() {
            frame.render_widget(
                empty_panel("项目", "还没有项目", "用 gift project add 导入", &theme),
                projects_area,
            );
        } else {
            let projects = List::new(project_items)
                .block(panel_block(project_title, &theme))
                .highlight_style(theme.selected_style(app.focus == Focus::Projects))
                .highlight_symbol("> ");
            frame.render_stateful_widget(projects, projects_area, &mut app.project_state);
        }

        let worktree_title = match app.selected_project() {
            Some(status) if app.filter.is_some() => format!(
                "工作树 · {} · 过滤: {}",
                status.project.id,
                app.filter.as_deref().unwrap_or("")
            ),
            Some(status) => format!("工作树 · {}", status.project.id),
            None => "工作树".into(),
        };
        let (worktree_items, project_error) = {
            let visible = app.visible_worktrees();
            let items: Vec<ListItem> = visible
                .iter()
                .map(|row| ListItem::new(worktree_line(row, &theme)))
                .collect();
            let error = app
                .selected_project()
                .and_then(|status| status.error.clone());
            (items, error)
        };
        if let Some(error) = &project_error {
            frame.render_widget(
                empty_panel("工作树", "项目状态读取失败", error, &theme),
                worktree_list_area,
            );
        } else if worktree_items.is_empty() {
            let hint = if app.selected_project().is_some() {
                if app.filter.is_some() {
                    "按 Esc 清除过滤"
                } else {
                    "用 gift worktree add 创建"
                }
            } else {
                "先在左侧选择项目"
            };
            frame.render_widget(
                empty_panel("工作树", "这个项目还没有工作树", hint, &theme),
                worktree_list_area,
            );
        } else {
            let worktrees = List::new(worktree_items)
                .block(panel_block(worktree_title, &theme))
                .highlight_style(theme.selected_style(app.focus == Focus::Worktrees))
                .highlight_symbol("> ");
            frame.render_stateful_widget(worktrees, worktree_list_area, &mut app.worktree_state);
        }
        render_details(frame, details_area, app, &theme);
    }

    let key_line = if app.review.is_some() {
        Line::from("↑↓ 切换仓库  Esc 返回  q 退出")
    } else if app.view == View::Tasks {
        Line::from(if frame.area().width < 76 {
            "c 检查  / 过滤  Tab 切换  ? 帮助  q 退"
        } else {
            "c 收尾检查  Tab 焦点  Enter 定位  / 过滤  o Shell  e 编辑器  r 刷新  ? 帮助  q 退出"
        })
    } else if frame.area().width < 76 {
        Line::from("Tab 切换  / 过滤  r 刷新  ? 帮助  q 退")
    } else if app.view != View::Projects {
        Line::from(
            "Tab 焦点  ↑↓ 选择  Enter 定位  / 过滤  o Shell  e 编辑器  r 刷新  ? 帮助  q 退出",
        )
    } else {
        Line::from(vec![
            Span::styled("q", theme.accent_style()),
            Span::raw(" 退出 "),
            Span::styled("r", theme.accent_style()),
            Span::raw(" 刷新 "),
            Span::styled("Tab", theme.accent_style()),
            Span::raw(" 焦点 "),
            Span::styled("↑/↓", theme.accent_style()),
            Span::raw(" 选择 "),
            Span::styled("d", theme.accent_style()),
            Span::raw(" 删除 "),
            Span::styled("a", theme.accent_style()),
            Span::raw(" 新建 "),
            Span::styled("o", theme.accent_style()),
            Span::raw(" shell "),
            Span::styled("e", theme.accent_style()),
            Span::raw(" 编辑器 "),
            Span::styled("/", theme.accent_style()),
            Span::raw(" 过滤 "),
            Span::styled("?", theme.accent_style()),
            Span::raw(" 帮助"),
        ])
    };
    let mut footer_lines = Vec::new();
    if let Some(error) = &app.error {
        footer_lines.push(Line::from(vec![
            Span::styled(theme.icons.warning, theme.danger_style()),
            Span::raw(" "),
            Span::styled(error.clone(), theme.danger_style()),
        ]));
    } else if let Some(message) = &app.message {
        footer_lines.push(Line::from(vec![
            Span::styled(theme.icons.warning, theme.warning_style()),
            Span::raw(" "),
            Span::styled(message.clone(), theme.warning_style()),
        ]));
    } else if app.pending {
        footer_lines.push(Line::from(Span::styled("处理中…", theme.accent_style())));
    } else if app.loading {
        footer_lines.push(Line::from(Span::styled("读取中…", theme.accent_style())));
    } else if footer_area.height > 3 {
        footer_lines.push(Line::from(""));
    }
    footer_lines.push(key_line);
    let footer = Paragraph::new(footer_lines)
        .block(panel_block(
            if app.view == View::Tasks {
                "K 提交前检查  V 跨仓变更  T 打开任务  F 搜全文  Ctrl+O 找文件  B 比较  H 历史  G 变更  f 代码"
            } else {
                "G 变更  B 比较  H 历史  f 代码  4 阅读  Ctrl+P 切换  g 目录  C 选定退出"
            }
            .into(),
            &theme,
        ))
        .wrap(Wrap { trim: true });
    frame.render_widget(footer, footer_area);

    if let Some(confirm) = &app.confirm {
        let area = frame.area();
        let width = area.width.min(72);
        let height = 7;
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let text = vec![
            Line::from(vec![
                Span::styled(theme.icons.warning, theme.warning_style()),
                Span::raw(" "),
                Span::styled(
                    format!("删除工作树 {}？", confirm.branch),
                    theme.text_style().add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(Span::styled(
                confirm.path.display().to_string(),
                theme.muted_style(),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled(" y 确认 ", theme.brand_style()),
                Span::raw("  "),
                Span::styled(" n 取消 ", theme.muted_style()),
            ]),
        ];
        let paragraph = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(Span::styled("确认删除", theme.danger_style())))
                    .border_style(theme.danger_style()),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }

    if let Some(input) = &app.add {
        let area = frame.area();
        let width = area.width.min(72);
        let height = 7;
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let project = app
            .selected_project()
            .map(|row| row.project.id.clone())
            .unwrap_or_default();
        let text = vec![
            Line::from(Span::styled(
                format!("项目: {project}"),
                theme.text_style().add_modifier(Modifier::BOLD),
            )),
            Line::from(vec![
                Span::raw("分支名: "),
                Span::styled(format!("{input}▏"), theme.accent_style()),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(" Enter 创建 ", theme.brand_style()),
                Span::raw("  "),
                Span::styled(" Esc 取消 ", theme.muted_style()),
            ]),
        ];
        let paragraph = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(Span::styled(
                        "新建分支工作树",
                        theme.title_style(),
                    )))
                    .border_style(theme.accent_style()),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }

    if let Some(input) = &app.filter_input {
        let area = frame.area();
        let width = area.width.min(72);
        let height = 7;
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let text = vec![
            Line::from(vec![
                Span::raw(if app.view == View::Tasks {
                    "过滤项目、分支或路径 "
                } else {
                    "过滤分支或路径 "
                }),
                Span::styled(format!("{input}▏"), theme.accent_style()),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(" Enter 应用 ", theme.brand_style()),
                Span::raw("  "),
                Span::styled(" Esc 取消 ", theme.muted_style()),
            ]),
        ];
        let paragraph = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(Span::styled("过滤工作树", theme.title_style())))
                    .border_style(theme.accent_style()),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }

    if app.help {
        let area = frame.area();
        let width = area.width.min(72);
        let height = area.height.min(26);
        let x = area.x + area.width.saturating_sub(width) / 2;
        let y = area.y + area.height.saturating_sub(height) / 2;
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let text = vec![
            Line::from("q / Ctrl+C / Esc  退出"),
            Line::from("1 项目   2 活动任务   3 需要关注"),
            Line::from("c  在任务视图检查同步、集成和移除阻碍"),
            Line::from("Enter  进入工作树列表，再按一次定位到项目"),
            Line::from("f 浏览代码   4 返回阅读   g 打开目录"),
            Line::from("G 查看变更   T 打开任务中可见的工作树"),
            Line::from("V 任务全部仓库变更   H 提交历史"),
            Line::from("K 任务提交前检查   B 分支比较   L 源码逐行追溯"),
            Line::from("单仓 Git 面板 s 暂存   u 取消暂存   y 确认"),
            Line::from("[ ] 选择块   a 暂存块   z 取消暂存块   M 本地提交"),
            Line::from("I 文件历史   逐行追溯中按 H 查看所选提交"),
            Line::from("Ctrl+O 找文件   F 搜全文   Ctrl+G 跳行"),
            Line::from("S 保存阅读会话   R 恢复阅读会话"),
            Line::from("阅读时 1–6 切换标签   Ctrl+W 关闭标签"),
            Line::from("Ctrl+P 切换工作树   C 选定目录退出"),
            Line::from("r  刷新"),
            Line::from("Tab  切换焦点"),
            Line::from("↑/↓ 或 j/k  选择"),
            Line::from("a / d  在项目视图新建或删除工作树"),
            Line::from("o  在选中工作树打开 shell"),
            Line::from("e  在选中工作树打开编辑器"),
            Line::from("/  过滤当前列表中的工作树"),
            Line::from("Esc  清除过滤"),
            Line::from("?  显示或关闭本帮助"),
        ];
        let paragraph = Paragraph::new(text)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(Line::from(Span::styled("帮助", theme.title_style())))
                    .border_style(theme.accent_style()),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}

fn render_details(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let block = panel_block("详情".into(), theme);
    if let Some(error) = app
        .selected_project()
        .and_then(|status| status.error.as_ref())
    {
        let paragraph = Paragraph::new(vec![
            Line::from(Span::styled("项目状态读取失败", theme.danger_style())),
            Line::from(error.clone()),
        ])
        .block(block)
        .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, area);
        return;
    }
    let Some(worktree) = app.selected_worktree() else {
        let paragraph = Paragraph::new("选择一个工作树查看详情")
            .block(block)
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, area);
        return;
    };

    let branch = worktree
        .branch
        .clone()
        .unwrap_or_else(|| "(detached)".to_string());
    let ownership = if worktree.primary {
        "主检出"
    } else if worktree.managed {
        "工具管理"
    } else {
        "外部"
    };
    let mut lines = vec![
        detail_line("分支", branch, theme),
        detail_line("路径", worktree.path.display().to_string(), theme),
        detail_line("归属", ownership, theme),
    ];
    if let Some(head) = &worktree.head {
        lines.push(detail_line(
            "HEAD",
            head.chars().take(10).collect::<String>(),
            theme,
        ));
    }
    if let Some(upstream) = &worktree.upstream {
        let mut value = upstream.clone();
        if let (Some(ahead), Some(behind)) = (worktree.ahead, worktree.behind) {
            value.push_str(&format!("  ↑{ahead} ↓{behind}"));
        }
        lines.push(detail_line("上游", value, theme));
    }
    if let Some(changes) = &worktree.changes {
        lines.push(detail_line(
            "改动",
            format!(
                "staged {} / unstaged {} / untracked {} / conflict {}",
                changes.staged, changes.unstaged, changes.untracked, changes.conflicted
            ),
            theme,
        ));
    }
    if let Some(operation) = &worktree.operation {
        lines.push(detail_line("进行中", operation.clone(), theme));
    }
    if let Some(reason) = &worktree.lock_reason {
        lines.push(detail_line("锁定", reason.clone(), theme));
    } else if worktree.locked {
        lines.push(detail_line("锁定", "是", theme));
    }
    if let Some(reason) = &worktree.prunable_reason {
        lines.push(detail_line("prunable", reason.clone(), theme));
    } else if worktree.prunable {
        lines.push(detail_line("prunable", "是", theme));
    }
    if let Some(error) = &worktree.status_error {
        lines.push(detail_line("状态错误", error.clone(), theme));
    }
    let paragraph = Paragraph::new(lines).block(block).wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

fn detail_line(label: &str, value: impl Into<String>, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label}: "), theme.muted_style()),
        Span::raw(value.into()),
    ])
}

fn panel_block(title: String, theme: &Theme) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(Line::from(Span::styled(title, theme.title_style())))
        .border_style(theme.border_style())
}

fn header_line(
    app: &App,
    theme: &Theme,
    projects: usize,
    worktrees: usize,
    dirty: usize,
) -> Line<'static> {
    let mut spans = vec![Span::styled(" gift ", theme.brand_style())];
    spans.extend(app.tabs(theme));
    spans.extend([
        Span::raw(" "),
        Span::styled(display_root(&app.root), theme.muted_style()),
        Span::styled(format!(" {} ", theme.separator), theme.muted_style()),
        Span::styled(format!("{projects} 项目"), theme.accent_style()),
        Span::styled(format!(" {} ", theme.separator), theme.muted_style()),
        Span::styled(format!("{worktrees} 工作树"), theme.accent_alt_style()),
    ]);
    if dirty > 0 {
        spans.push(Span::styled(
            format!(" {} ", theme.separator),
            theme.muted_style(),
        ));
        spans.push(Span::styled(
            format!("{dirty} 有改动"),
            theme.warning_style(),
        ));
    }
    Line::from(spans)
}

fn worktree_line(row: &WorktreeInfo, theme: &Theme) -> Line<'static> {
    let branch = row
        .branch
        .clone()
        .unwrap_or_else(|| "(detached)".to_string());
    let (state_icon, state_text, state_style) = match row.dirty {
        Some(true) => (theme.icons.dirty, "有改动", theme.warning_style()),
        Some(false) => (theme.icons.clean, "干净", theme.success_style()),
        None => (theme.icons.warning, "未知", theme.muted_style()),
    };
    let (ownership, ownership_style) = if row.primary {
        ("主检出", theme.muted_style())
    } else if row.managed {
        ("工具", theme.accent_alt_style())
    } else {
        ("外部", theme.muted_style())
    };
    let mut spans = vec![
        Span::styled(theme.icons.branch, theme.accent_style()),
        Span::raw(" "),
        Span::styled(branch, theme.text_style().add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(format!("{state_icon} {state_text}"), state_style),
        Span::raw("  "),
        Span::styled(format!("[{ownership}]"), ownership_style),
    ];
    if row.bare {
        spans.push(Span::styled(" [bare]", theme.muted_style()));
    }
    if row.operation_in_progress {
        spans.push(Span::styled(" [合并/变基中]", theme.danger_style()));
    }
    if let (Some(ahead), Some(behind)) = (row.ahead, row.behind) {
        spans.push(Span::styled(
            format!(" ↑{ahead} ↓{behind}"),
            theme.muted_style(),
        ));
    }
    if row.locked {
        spans.push(Span::styled(" [locked]", theme.muted_style()));
    }
    if row.prunable {
        spans.push(Span::styled(" [prunable]", theme.warning_style()));
    }
    Line::from(spans)
}

fn empty_panel(title: &str, message: &str, hint: &str, theme: &Theme) -> Paragraph<'static> {
    let text = vec![
        Line::from(Span::styled(message.to_string(), theme.title_style())),
        Line::from(""),
        Line::from(Span::styled(hint.to_string(), theme.muted_style())),
    ];
    Paragraph::new(text)
        .block(panel_block(title.to_string(), theme))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true })
}

fn display_root(root: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if let Ok(rest) = root.strip_prefix(&home) {
            if rest.as_os_str().is_empty() {
                return "~".into();
            }
            return format!("~/{}", rest.display());
        }
    }
    root.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gift_core::{ChangeSummary, ProjectSummary, Workflow};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app_with_data() -> App {
        let mut app = App::new(
            PathBuf::from("."),
            Theme::new(ColorMode::Ansi16, IconMode::Ascii),
        );
        app.statuses = vec![ProjectStatus {
            project: ProjectSummary {
                id: "demo".into(),
                path: PathBuf::from("/tmp/demo"),
                ownership: Ownership::Adopted,
                remote: None,
                default_branch: "main".into(),
                worktree_root: PathBuf::from("/tmp/worktrees/demo"),
                workflow: Workflow::Trunk,
                develop_branch: None,
                feature_prefix: None,
                release_prefix: None,
                hotfix_prefix: None,
            },
            worktrees: vec![WorktreeInfo {
                path: PathBuf::from("/tmp/worktrees/demo/feat/x"),
                branch: Some("feat/x".into()),
                head: None,
                detached: false,
                bare: false,
                locked: false,
                prunable: false,
                primary: false,
                managed: true,
                dirty: Some(false),
                status_error: None,
                upstream: Some("origin/feat/x".into()),
                ahead: Some(1),
                behind: Some(2),
                changes: Some(ChangeSummary {
                    staged: 0,
                    unstaged: 1,
                    untracked: 2,
                    conflicted: 0,
                }),
                operation_in_progress: false,
                operation: None,
                lock_reason: None,
                prunable_reason: None,
            }],
            error: None,
        }];
        app.project_state.select(Some(0));
        app.worktree_state.select(Some(0));
        app
    }

    #[test]
    fn task_navigation_uses_project_and_branch_and_preserves_path_after_refresh() {
        let mut app = app_with_data();
        let mut other = app.statuses[0].clone();
        other.project.id = "web".into();
        let temp = std::env::temp_dir();
        app.statuses[0].worktrees[0].path = temp.clone();
        other.worktrees[0].path = std::env::current_dir().unwrap();
        app.statuses.push(other);
        let board = |statuses: &[ProjectStatus]| {
            Board::new(
                statuses,
                gift_core::controller::views::Overview {
                    active_tasks: vec![gift_core::TaskSummary {
                        id: "login".into(),
                        archived: false,
                        description: None,
                        worktrees: ["demo", "web"]
                            .map(|p| gift_core::TaskWorktree {
                                project: p.into(),
                                branch: "feat/x".into(),
                            })
                            .into(),
                    }],
                    ..Default::default()
                },
            )
        };
        app.board = board(&app.statuses);
        let key = |code| KeyEvent::new(code, event::KeyModifiers::NONE);
        for c in "2/web".chars() {
            app.handle_key(key(KeyCode::Char(c)));
        }
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.row_count(), 1);
        assert_eq!(
            app.selected_worktree().unwrap().path,
            std::env::current_dir().unwrap()
        );
        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Down));
        let mut statuses = app.statuses.clone();
        statuses.reverse();
        let updated = board(&statuses);
        app.apply(WorkerMsg::Loaded(Ok((statuses, updated))));
        assert_eq!(app.worktree_state.selected(), Some(1));
        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.confirm.is_none());
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.view, View::Projects);
        assert_eq!(app.group_id(), Some("web"));
    }

    #[test]
    fn missing_task_rows_never_launch_and_appear_in_attention() {
        let mut app = app_with_data();
        app.board = Board::new(
            &app.statuses,
            gift_core::controller::views::Overview {
                active_tasks: vec![gift_core::TaskSummary {
                    id: "login".into(),
                    archived: false,
                    description: None,
                    worktrees: vec![gift_core::TaskWorktree {
                        project: "demo".into(),
                        branch: "feat/missing".into(),
                    }],
                }],
                ..Default::default()
            },
        );
        for view in [View::Tasks, View::Attention] {
            app.switch_view(view);
            assert_eq!(app.row_count(), 1);
            app.request_launch(LaunchKind::Editor);
            assert!(app.launch.is_none());
            app.handle_key(KeyEvent::new(KeyCode::Char('a'), event::KeyModifiers::NONE));
            assert!(app.add.is_none());
            for (width, height) in [(40, 12), (110, 30)] {
                let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
                term.draw(|f| render(f, &mut app)).unwrap();
                let text: String = term
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                assert!(text.contains("feat/missing"));
                assert!(text.replace(' ', "").contains("不可用"));
            }
        }
    }

    #[test]
    fn narrow_review_keeps_full_ahead_count_after_repository_change() {
        use gift_core::controller::review::{SyncStatus, TaskReview, WorktreeReview};
        let mut app = app_with_data();
        let reviews =
            [("demo_frontend", 1), ("demo_deploy", 93)].map(|(project, ahead)| WorktreeReview {
                project: project.into(),
                branch: "feat/demo-release-check".into(),
                sync: SyncStatus::Ahead { ahead },
                integration: vec![],
                removal_blockers: vec![],
            });
        app.review = Some(board::Review::Ready(
            Ok(TaskReview {
                check: gift_core::TaskCheck {
                    task: gift_core::TaskSummary {
                        id: "demo-release-check".into(),
                        description: None,
                        archived: false,
                        worktrees: vec![],
                    },
                    ok: true,
                    worktrees: vec![],
                    warnings: vec![],
                },
                reviews: reviews.into(),
            }),
            0,
        ));
        let mut term = Terminal::new(TestBackend::new(40, 12)).unwrap();
        term.draw(|f| render(f, &mut app)).unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Down, event::KeyModifiers::NONE));
        let frame = term.draw(|f| render(f, &mut app)).unwrap();
        let text: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains("demo_deploy"));
        assert!(
            term.backend()
                .buffer()
                .content
                .windows(2)
                .any(|c| c[0].symbol() == "9" && c[1].symbol() == "3")
        );
        assert!(text.replace(' ', "").contains("领先上游93"), "{text}");
    }

    #[test]
    fn closed_or_outdated_review_cannot_replace_new_request() {
        let mut app = app_with_data();
        app.review_id = 2;
        app.review = Some(board::Review::Loading);
        app.apply(WorkerMsg::Reviewed(1, Err("旧结果".into())));
        assert!(matches!(app.review, Some(board::Review::Loading)));
        app.handle_key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        app.apply(WorkerMsg::Reviewed(2, Err("已关闭".into())));
        assert!(app.review.is_none());
    }

    #[test]
    fn renders_project_and_worktree_names() {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("测试终端");
        let mut app = app_with_data();
        terminal
            .draw(|frame| render(frame, &mut app))
            .expect("渲染");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("demo"));
        assert!(text.contains("feat/x"));
        let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(compact.contains("干净"));
    }

    #[test]
    fn tab_switches_focus_and_enter_confirms_only_clean_managed() {
        let mut app = app_with_data();
        app.handle_key(KeyEvent::new(KeyCode::Tab, event::KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Worktrees);
        app.handle_key(KeyEvent::new(KeyCode::Char('d'), event::KeyModifiers::NONE));
        assert!(app.confirm.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), event::KeyModifiers::NONE));
        assert!(app.confirm.is_none());
    }

    #[test]
    fn theme_modes_select_icons_and_plain_selection() {
        let ascii = Theme::new(ColorMode::Ansi16, IconMode::Ascii);
        assert_eq!(ascii.icons.project, "[P]");
        let nerd = Theme::new(ColorMode::TrueColor, IconMode::Nerd);
        assert_eq!(nerd.icons.branch, "\u{e0a0}");
        assert_eq!(nerd.separator, "\u{e0b0}");
        let plain = Theme::new(ColorMode::None, IconMode::Ascii);
        assert_eq!(
            plain.selected_style(true),
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        );
    }

    #[test]
    fn renders_in_narrow_terminal() {
        let mut terminal = Terminal::new(TestBackend::new(40, 12)).expect("测试终端");
        let mut app = app_with_data();
        terminal
            .draw(|frame| render(frame, &mut app))
            .expect("窄终端渲染");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("gift"));
    }

    #[test]
    fn a_opens_add_modal_and_esc_cancels() {
        let mut app = app_with_data();
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), event::KeyModifiers::NONE));
        assert!(app.add.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), event::KeyModifiers::NONE));
        assert_eq!(app.add.as_deref(), Some("f"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        assert!(app.add.is_none());
    }

    #[test]
    fn renders_footer_error_message() {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("测试终端");
        let mut app = app_with_data();
        app.error = Some("状态读取失败：测试错误".into());
        terminal
            .draw(|frame| render(frame, &mut app))
            .expect("渲染错误状态");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
        assert!(
            compact.contains("测试错误"),
            "footer 错误行必须可见，实际缓冲区：{text:?}"
        );
    }

    #[test]
    fn filter_limits_visible_worktrees() {
        let mut app = app_with_data();
        app.filter = Some("feat".into());
        assert_eq!(app.visible_worktrees().len(), 1);
        app.filter = Some("not-found".into());
        assert!(app.visible_worktrees().is_empty());
    }

    #[test]
    fn renders_worktree_details() {
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("测试终端");
        let mut app = app_with_data();
        terminal
            .draw(|frame| render(frame, &mut app))
            .expect("渲染详情");
        let text: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("origin/feat/x"));
        assert!(text.contains("staged 0"));
    }

    #[test]
    fn help_toggles_with_question_mark_and_escape() {
        let mut app = app_with_data();
        app.handle_key(KeyEvent::new(KeyCode::Char('?'), event::KeyModifiers::NONE));
        assert!(app.help);
        app.handle_key(KeyEvent::new(KeyCode::Esc, event::KeyModifiers::NONE));
        assert!(!app.help);
    }

    #[test]
    fn slash_filters_visible_worktrees() {
        let mut app = app_with_data();
        app.handle_key(KeyEvent::new(KeyCode::Char('/'), event::KeyModifiers::NONE));
        assert!(app.filter_input.is_some());
        app.handle_key(KeyEvent::new(KeyCode::Char('f'), event::KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, event::KeyModifiers::NONE));
        assert_eq!(app.filter.as_deref(), Some("f"));
        assert_eq!(app.visible_worktrees().len(), 1);
    }

    #[test]
    fn editor_shortcut_requests_launch_for_existing_worktree() {
        let mut app = app_with_data();
        let path = std::env::current_dir().expect("当前目录");
        app.statuses[0].worktrees[0].path = path.clone();
        app.handle_key(KeyEvent::new(KeyCode::Char('e'), event::KeyModifiers::NONE));
        let launch = app.launch.as_ref().expect("应请求打开编辑器");
        assert!(matches!(launch.kind, LaunchKind::Editor));
        assert_eq!(launch.path, path);
    }
}
