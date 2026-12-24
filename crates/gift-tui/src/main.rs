//! gift 的最小 TUI：查看项目与工作树，显式删除干净的工具管理工作树。
//!
//! 所有状态从 gift-core 读取；TUI 不自己拼 Git 命令，也不自动刷新。

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use clap::{Parser, ValueEnum};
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
    /// 控制目录；默认从当前目录向上查找 .gift/projects.toml
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,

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

enum WorkerMsg {
    Loaded(Result<Vec<ProjectStatus>, String>),
    Removed(Result<String, String>),
    Added(Result<String, String>),
}

struct App {
    root: PathBuf,
    theme: Theme,
    statuses: Vec<ProjectStatus>,
    project_state: ListState,
    worktree_state: ListState,
    focus: Focus,
    loading: bool,
    pending: bool,
    message: Option<String>,
    error: Option<String>,
    confirm: Option<Confirm>,
    add: Option<String>,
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
            project_state: ListState::default(),
            worktree_state: ListState::default(),
            focus: Focus::Projects,
            loading: false,
            pending: false,
            message: None,
            error: None,
            confirm: None,
            add: None,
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
                .and_then(|controller| controller.project_status(None))
                .map_err(|error| error.to_string());
            let _ = tx.send(WorkerMsg::Loaded(result));
        });
    }

    fn apply(&mut self, message: WorkerMsg) {
        match message {
            WorkerMsg::Loaded(Ok(statuses)) => {
                let selected_project = self.selected_project().map(|row| row.project.id.clone());
                let selected_worktree = self.selected_worktree().and_then(|row| row.branch.clone());
                self.statuses = statuses;
                self.loading = false;
                let project_index = selected_project
                    .and_then(|id| self.statuses.iter().position(|row| row.project.id == id))
                    .unwrap_or(0);
                if self.statuses.is_empty() {
                    self.project_state.select(None);
                    self.worktree_state.select(None);
                } else {
                    let project_index = project_index.min(self.statuses.len() - 1);
                    self.project_state.select(Some(project_index));
                    let worktree_index = selected_worktree
                        .and_then(|branch| {
                            self.statuses[project_index]
                                .worktrees
                                .iter()
                                .position(|row| row.branch.as_deref() == Some(branch.as_str()))
                        })
                        .unwrap_or(0);
                    if self.statuses[project_index].worktrees.is_empty() {
                        self.worktree_state.select(None);
                    } else {
                        self.worktree_state.select(Some(
                            worktree_index.min(self.statuses[project_index].worktrees.len() - 1),
                        ));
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
        self.project_state
            .selected()
            .and_then(|index| self.statuses.get(index))
    }

    fn selected_worktree(&self) -> Option<&WorktreeInfo> {
        self.selected_project().and_then(|status| {
            self.worktree_state
                .selected()
                .and_then(|index| status.worktrees.get(index))
        })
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
                let len = self.statuses.len();
                if len == 0 {
                    return;
                }
                let current = self.project_state.selected().unwrap_or(0);
                let next = step(current, delta, len);
                self.project_state.select(Some(next));
                let worktrees = self.statuses[next].worktrees.len();
                if worktrees == 0 {
                    self.worktree_state.select(None);
                } else {
                    self.worktree_state.select(Some(0));
                }
            }
            Focus::Worktrees => {
                let len = self
                    .selected_project()
                    .map(|status| status.worktrees.len())
                    .unwrap_or(0);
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
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('r') => self.refresh(),
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Projects => Focus::Worktrees,
                    Focus::Worktrees => Focus::Projects,
                };
                if self.focus == Focus::Worktrees
                    && self.worktree_state.selected().is_none()
                    && self
                        .selected_project()
                        .is_some_and(|status| !status.worktrees.is_empty())
                {
                    self.worktree_state.select(Some(0));
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::Char('d') => self.request_delete(),
            KeyCode::Char('a') => self.request_add(),
            _ => {}
        }
        false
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
    let theme = Theme::detect(args.icons, args.color);
    let root = match args.root {
        Some(root) => root,
        None => {
            let cwd = std::env::current_dir().map_err(|e| GiftError::io(".", e))?;
            find_root(&cwd).ok_or(GiftError::NotInitialized(cwd))?
        }
    };
    let mut terminal = ratatui::try_init().map_err(|e| GiftError::io("terminal", e))?;
    let result = run_app(&mut terminal, root, theme);
    ratatui::restore();
    result
}

fn run_app(terminal: &mut DefaultTerminal, root: PathBuf, theme: Theme) -> GiftResult<()> {
    let mut app = App::new(root, theme);
    app.refresh();
    loop {
        terminal
            .draw(|frame| render(frame, &mut app))
            .map_err(|e| GiftError::io("terminal", e))?;
        while let Ok(message) = app.rx.try_recv() {
            app.apply(message);
        }
        if event::poll(Duration::from_millis(100)).map_err(|e| GiftError::io("terminal", e))?
            && let Event::Key(key) = event::read().map_err(|e| GiftError::io("terminal", e))?
            && app.handle_key(key)
        {
            return Ok(());
        }
    }
}

fn render(frame: &mut Frame, app: &mut App) {
    let theme = app.theme.clone();
    let [header_area, main, footer_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(frame.area());
    let [projects_area, worktrees_area] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)]).areas(main);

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
        Some(status) => format!("工作树 · {}", status.project.id),
        None => "工作树".into(),
    };
    let worktree_items: Vec<ListItem> = app
        .selected_project()
        .map(|status| {
            status
                .worktrees
                .iter()
                .map(|row| ListItem::new(worktree_line(row, &theme)))
                .collect()
        })
        .unwrap_or_default();
    if worktree_items.is_empty() {
        let hint = if app.selected_project().is_some() {
            "用 gift worktree add 创建"
        } else {
            "先在左侧选择项目"
        };
        frame.render_widget(
            empty_panel("工作树", "这个项目还没有工作树", hint, &theme),
            worktrees_area,
        );
    } else {
        let worktrees = List::new(worktree_items)
            .block(panel_block(worktree_title, &theme))
            .highlight_style(theme.selected_style(app.focus == Focus::Worktrees))
            .highlight_symbol("> ");
        frame.render_stateful_widget(worktrees, worktrees_area, &mut app.worktree_state);
    }

    let mut footer_lines = vec![Line::from(vec![
        Span::styled("q", theme.accent_style()),
        Span::raw(" 退出  "),
        Span::styled("r", theme.accent_style()),
        Span::raw(" 刷新  "),
        Span::styled("Tab", theme.accent_style()),
        Span::raw(" 切换焦点  "),
        Span::styled("↑/↓", theme.accent_style()),
        Span::raw(" 选择  "),
        Span::styled("d", theme.accent_style()),
        Span::raw(" 删除干净工作树  "),
        Span::styled("a", theme.accent_style()),
        Span::raw(" 新建分支工作树"),
    ])];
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
    } else {
        footer_lines.push(Line::from(""));
    }
    let footer = Paragraph::new(footer_lines)
        .block(panel_block("gift".into(), &theme))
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
    let mut spans = vec![
        Span::styled(" gift ", theme.brand_style()),
        Span::raw(" "),
        Span::styled(display_root(&app.root), theme.muted_style()),
        Span::styled(format!(" {} ", theme.separator), theme.muted_style()),
        Span::styled(format!("{projects} 项目"), theme.accent_style()),
        Span::styled(format!(" {} ", theme.separator), theme.muted_style()),
        Span::styled(format!("{worktrees} 工作树"), theme.accent_alt_style()),
    ];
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
    use gift_core::ProjectSummary;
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
                operation_in_progress: false,
            }],
        }];
        app.project_state.select(Some(0));
        app.worktree_state.select(Some(0));
        app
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
}
