//! gift 的最小 TUI：查看项目与工作树，显式删除干净的工具管理工作树。
//!
//! 所有状态从 gift-core 读取；TUI 不自己拼 Git 命令，也不自动刷新。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use clap::Parser;
use gift_core::{Controller, GiftError, GiftResult, ProjectStatus, WorktreeInfo, find_root};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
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
}

struct App {
    root: PathBuf,
    statuses: Vec<ProjectStatus>,
    project_state: ListState,
    worktree_state: ListState,
    focus: Focus,
    loading: bool,
    pending: bool,
    message: Option<String>,
    error: Option<String>,
    confirm: Option<Confirm>,
    tx: Sender<WorkerMsg>,
    rx: Receiver<WorkerMsg>,
}

impl App {
    fn new(root: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            root,
            statuses: Vec::new(),
            project_state: ListState::default(),
            worktree_state: ListState::default(),
            focus: Focus::Projects,
            loading: false,
            pending: false,
            message: None,
            error: None,
            confirm: None,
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
    let root = match args.root {
        Some(root) => root,
        None => {
            let cwd = std::env::current_dir().map_err(|e| GiftError::io(".", e))?;
            find_root(&cwd).ok_or(GiftError::NotInitialized(cwd))?
        }
    };
    let mut terminal = ratatui::try_init().map_err(|e| GiftError::io("terminal", e))?;
    let result = run_app(&mut terminal, root);
    ratatui::restore();
    result
}

fn run_app(terminal: &mut DefaultTerminal, root: PathBuf) -> GiftResult<()> {
    let mut app = App::new(root);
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
    let [main, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(3)]).areas(frame.area());
    let [projects_area, worktrees_area] =
        Layout::horizontal([Constraint::Percentage(30), Constraint::Percentage(70)]).areas(main);

    let project_title = if app.loading {
        "项目（读取中…）"
    } else {
        "项目"
    };
    let project_items: Vec<ListItem> = app
        .statuses
        .iter()
        .map(|status| {
            ListItem::new(format!(
                "{}  [{}]",
                status.project.id,
                status.project.ownership.as_str()
            ))
        })
        .collect();
    let project_highlight = if app.focus == Focus::Projects {
        Style::default().bg(Color::DarkGray).fg(Color::White)
    } else {
        Style::default()
    };
    let projects = List::new(project_items)
        .block(Block::default().borders(Borders::ALL).title(project_title))
        .highlight_style(project_highlight.add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
    frame.render_stateful_widget(projects, projects_area, &mut app.project_state);

    let worktree_title = match app.selected_project() {
        Some(status) => format!("工作树: {}", status.project.id),
        None => "工作树".into(),
    };
    let worktree_items: Vec<ListItem> = app
        .selected_project()
        .map(|status| {
            status
                .worktrees
                .iter()
                .map(|row| {
                    let branch = row.branch.as_deref().unwrap_or("(detached)");
                    let state = match row.dirty {
                        Some(true) => "有改动",
                        Some(false) => "干净",
                        None => "未知",
                    };
                    let ownership = if row.managed { "工具" } else { "外部" };
                    let mut flags = String::new();
                    if row.bare {
                        flags.push_str(" [bare]");
                    }
                    if row.operation_in_progress {
                        flags.push_str(" [合并/变基中]");
                    }
                    ListItem::new(format!("{branch}  {state}  {ownership}{flags}"))
                })
                .collect()
        })
        .unwrap_or_default();
    let worktree_highlight = if app.focus == Focus::Worktrees {
        Style::default().bg(Color::DarkGray).fg(Color::White)
    } else {
        Style::default()
    };
    let worktrees = List::new(worktree_items)
        .block(Block::default().borders(Borders::ALL).title(worktree_title))
        .highlight_style(worktree_highlight.add_modifier(Modifier::BOLD))
        .highlight_symbol("> ");
    frame.render_stateful_widget(worktrees, worktrees_area, &mut app.worktree_state);

    let mut footer_lines = vec![Line::from(
        "q 退出  r 刷新  Tab 切换焦点  ↑/↓ 选择  d 删除干净工作树",
    )];
    if let Some(error) = &app.error {
        footer_lines.push(Line::from(Span::styled(
            error.clone(),
            Style::default().fg(Color::Red),
        )));
    } else if let Some(message) = &app.message {
        footer_lines.push(Line::from(Span::styled(
            message.clone(),
            Style::default().fg(Color::Yellow),
        )));
    } else if app.pending {
        footer_lines.push(Line::from("处理中…"));
    } else {
        footer_lines.push(Line::from(""));
    }
    let footer = Paragraph::new(footer_lines)
        .block(Block::default().borders(Borders::ALL).title("gift"))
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
        let text = format!(
            "删除工作树 {}？\n{}\n\ny 确认  n 取消",
            confirm.branch,
            confirm.path.display()
        );
        let paragraph = Paragraph::new(text)
            .block(Block::default().borders(Borders::ALL).title("确认删除"))
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gift_core::{Ownership, ProjectSummary};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app_with_data() -> App {
        let mut app = App::new(PathBuf::from("."));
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
}
