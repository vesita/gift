use super::*;
use gift_core::controller::review::TaskReview;
use gift_core::controller::views::Overview;

pub(super) enum Review {
    Loading,
    Ready(Result<TaskReview, String>, usize),
}

impl Review {
    pub(super) fn render(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let mut title = "任务收尾检查".to_owned();
        let lines = match self {
            Self::Loading => vec![Line::from("正在读取本地 Git 引用…")],
            Self::Ready(Err(error), _) => vec![Line::styled(error.clone(), theme.danger_style())],
            Self::Ready(Ok(report), i) => {
                let mut lines = Vec::new();
                if let Some(row) = report.reviews.get(*i) {
                    title = format!(
                        "收尾检查 · {}/{} · {}",
                        i + 1,
                        report.reviews.len(),
                        report.check.task.id
                    );
                    lines.push(Line::styled(
                        format!("{}  {}", row.project, row.branch),
                        theme.accent_style(),
                    ));
                    lines.push(Line::from(row.summary()));
                    if let Some(error) = report
                        .check
                        .worktrees
                        .get(*i)
                        .and_then(|w| w.error.as_ref())
                    {
                        lines.push(Line::styled(error.clone(), theme.danger_style()));
                    }
                }
                lines.push(Line::from(""));
                lines.push(if report.check.ok {
                    Line::styled("任务工作树检查通过", theme.success_style())
                } else {
                    Line::styled("任务工作树检查未通过", theme.danger_style())
                });
                lines.push(Line::styled(
                    "同步和集成依据本地引用单独判断",
                    theme.muted_style(),
                ));
                lines
            }
        };
        frame.render_widget(
            Paragraph::new(lines)
                .block(panel_block(title, theme))
                .wrap(Wrap { trim: true }),
            area,
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum View {
    Projects,
    Tasks,
    Attention,
}

#[derive(Default)]
pub(super) struct Board {
    tasks: Vec<Group>,
    attention: Vec<Group>,
}

type TaskMember = (String, String, Option<PathBuf>);

struct Group {
    id: String,
    description: Option<String>,
    rows: Vec<Row>,
}

#[derive(Clone)]
struct Row {
    project: String,
    branch: String,
    source: Result<(usize, usize), String>,
}

impl Board {
    pub(super) fn new(statuses: &[ProjectStatus], overview: Overview) -> Self {
        let mut board = Self::default();
        for status in overview.attention {
            let id = status.project.id;
            let mut rows = Vec::new();
            if let Some(error) = status.error {
                rows.push(Row {
                    project: id.clone(),
                    branch: String::new(),
                    source: Err(error),
                });
            }
            for tree in status.worktrees {
                let source = locate(statuses, &id, |w| w.path == tree.path);
                rows.push(Row {
                    project: id.clone(),
                    branch: tree.branch.unwrap_or_else(|| "(detached)".into()),
                    source,
                });
            }
            board.attention.push(Group {
                id,
                description: None,
                rows,
            });
        }
        for task in overview.active_tasks {
            let mut rows = Vec::new();
            for relation in task.worktrees {
                let source = locate(statuses, &relation.project, |w| {
                    w.managed && w.branch.as_ref() == Some(&relation.branch) && w.path.is_dir()
                });
                let row = Row {
                    project: relation.project,
                    branch: relation.branch,
                    source,
                };
                if row.source.is_err() {
                    if let Some(group) = board.attention.iter_mut().find(|g| g.id == row.project) {
                        if !group
                            .rows
                            .iter()
                            .any(|r| r.branch == row.branch || r.branch.is_empty())
                        {
                            group.rows.push(row.clone());
                        }
                    } else {
                        board.attention.push(Group {
                            id: row.project.clone(),
                            description: None,
                            rows: vec![row.clone()],
                        });
                    }
                }
                rows.push(row);
            }
            board.tasks.push(Group {
                id: task.id,
                description: task.description,
                rows,
            });
        }
        board
    }
}

fn locate(
    statuses: &[ProjectStatus],
    project: &str,
    matches: impl Fn(&WorktreeInfo) -> bool,
) -> Result<(usize, usize), String> {
    let (i, status) = statuses
        .iter()
        .enumerate()
        .find(|(_, s)| s.project.id == project)
        .ok_or("项目不可用")?;
    if let Some(error) = &status.error {
        return Err(error.clone());
    }
    status
        .worktrees
        .iter()
        .position(matches)
        .map(|j| (i, j))
        .ok_or_else(|| "缺少受管理的工作树".into())
}

impl App {
    pub(super) fn request_review(&mut self) {
        if self.pending || self.loading {
            return;
        }
        let Some(task) = self.group_id().map(str::to_owned) else {
            return;
        };
        self.review_id += 1;
        let id = self.review_id;
        self.review = Some(Review::Loading);
        let root = self.root.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = Controller::open(&root)
                .and_then(|c| c.review_task(&task))
                .map_err(|e| e.to_string());
            let _ = tx.send(WorkerMsg::Reviewed(id, result));
        });
    }
    pub(super) fn review_key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Esc | KeyCode::Char('c') => self.review = None,
            KeyCode::Char('q') => return true,
            _ => {
                if let Some(Review::Ready(Ok(report), idx)) = &mut self.review {
                    let delta = match key {
                        KeyCode::Down | KeyCode::Char('j') => 1,
                        KeyCode::Up | KeyCode::Char('k') => -1,
                        _ => 0,
                    };
                    *idx = step(*idx, delta, report.reviews.len());
                }
            }
        }
        false
    }
    fn groups(&self) -> &[Group] {
        match self.view {
            View::Tasks => &self.board.tasks,
            View::Attention => &self.board.attention,
            View::Projects => &[],
        }
    }
    pub(super) fn group_count(&self) -> usize {
        if self.view == View::Projects {
            self.statuses.len()
        } else {
            self.groups().len()
        }
    }
    pub(super) fn id_at(&self, i: usize) -> Option<&str> {
        if self.view == View::Projects {
            Some(&self.statuses.get(i)?.project.id)
        } else {
            Some(&self.groups().get(i)?.id)
        }
    }
    pub(super) fn group_id(&self) -> Option<&str> {
        self.id_at(self.project_state.selected()?)
    }
    pub(super) fn task_members(&self) -> Option<Vec<TaskMember>> {
        if self.view != View::Tasks {
            return None;
        }
        let group = self.board.tasks.get(self.project_state.selected()?)?;
        let trees = group
            .rows
            .iter()
            .map(|row| {
                let path = self.resolve(row).map(|w| w.path.clone());
                (row.project.clone(), row.branch.clone(), path)
            })
            .collect();
        Some(trees)
    }
    pub(super) fn task_center(&self) -> Option<center::Center> {
        Some(center::Center::new(
            self.group_id()?.to_owned(),
            self.task_members()?,
        ))
    }
    fn rows(&self) -> impl Iterator<Item = &Row> {
        let filter = self.filter.as_ref().map(|s| s.to_lowercase());
        self.project_state
            .selected()
            .and_then(|i| self.groups().get(i))
            .into_iter()
            .flat_map(|g| &g.rows)
            .filter(move |row| {
                filter.as_ref().is_none_or(|f| {
                    row.project.to_lowercase().contains(f)
                        || row.branch.to_lowercase().contains(f)
                        || self
                            .resolve(row)
                            .is_some_and(|w| w.path.to_string_lossy().to_lowercase().contains(f))
                })
            })
    }
    fn resolve(&self, row: &Row) -> Option<&WorktreeInfo> {
        let &(i, j) = row.source.as_ref().ok()?;
        self.statuses.get(i)?.worktrees.get(j)
    }
    pub(super) fn row_count(&self) -> usize {
        if self.view == View::Projects {
            self.visible_worktrees().len()
        } else {
            self.rows().count()
        }
    }
    pub(super) fn tree_at(&self, i: usize) -> Option<&WorktreeInfo> {
        if self.view == View::Projects {
            return self.visible_worktrees().get(i).copied();
        }
        self.resolve(self.rows().nth(i)?)
    }
    pub(super) fn switch_view(&mut self, view: View) {
        self.view = view;
        self.filter = None;
        self.message = None;
        self.focus = Focus::Projects;
        self.project_state =
            ListState::default().with_selected((self.group_count() > 0).then_some(0));
        self.worktree_state =
            ListState::default().with_selected((self.row_count() > 0).then_some(0));
    }
    pub(super) fn go_to_project(&mut self) {
        if self.view == View::Projects {
            return;
        }
        let Some((i, j)) = self
            .worktree_state
            .selected()
            .and_then(|idx| self.rows().nth(idx))
            .and_then(|r| r.source.as_ref().ok())
            .copied()
        else {
            return;
        };
        self.switch_view(View::Projects);
        self.project_state.select(Some(i));
        self.worktree_state.select(Some(j));
        self.focus = Focus::Worktrees;
    }
    pub(super) fn tabs(&self, theme: &Theme) -> Vec<Span<'static>> {
        [
            (View::Projects, " 1 项目 "),
            (View::Tasks, " 2 任务 "),
            (View::Attention, " 3 关注 "),
        ]
        .into_iter()
        .map(|(v, title)| {
            Span::styled(
                title,
                if v == self.view {
                    theme.selected_style(true)
                } else {
                    theme.muted_style()
                },
            )
        })
        .collect()
    }
}

pub(super) fn render_board(frame: &mut Frame, app: &mut App, main: Rect, theme: &Theme) {
    let task = app.view == View::Tasks;
    let title = if task { "活动任务" } else { "需要关注" };
    if app.groups().is_empty() {
        let message = if app.loading {
            "读取中…"
        } else if app.error.is_some() {
            "读取失败"
        } else if task {
            "暂无活动任务"
        } else {
            "没有需要关注的项目"
        };
        frame.render_widget(empty_panel(title, message, "r 刷新", theme), main);
        return;
    }
    let compact = main.width < 76;
    let [left, right] = if compact {
        Layout::vertical([
            Constraint::Length(if main.height >= 14 { 5 } else { 3 }),
            Constraint::Min(1),
        ])
        .areas(main)
    } else {
        Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)]).areas(main)
    };
    let items: Vec<_> = app
        .groups()
        .iter()
        .map(|g| {
            let dirty = g.rows.iter().any(|r| {
                app.resolve(r)
                    .is_none_or(|w| w.dirty != Some(false) || w.operation_in_progress)
            });
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("{:>2} ", g.rows.len()),
                    if dirty {
                        theme.warning_style()
                    } else {
                        theme.accent_style()
                    },
                ),
                Span::styled(g.id.clone(), theme.text_style()),
            ]))
        })
        .collect();
    let list = List::new(items)
        .block(panel_block(
            format!("{title} · {}", app.group_count()),
            theme,
        ))
        .highlight_symbol("> ")
        .highlight_style(theme.selected_style(app.focus == Focus::Projects));
    frame.render_stateful_widget(list, left, &mut app.project_state);
    let [top, details] = Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(if right.height >= 11 {
            right.height / 2
        } else {
            0
        }),
    ])
    .areas(right);
    let mut heading = app.group_id().unwrap_or_default().to_owned();
    if let Some(filter) = &app.filter {
        heading = format!("过滤 {filter} · {heading}");
    } else if let Some(desc) = app
        .project_state
        .selected()
        .and_then(|i| app.groups().get(i))
        .and_then(|g| g.description.as_ref())
    {
        heading.push_str(&format!(" · {desc}"));
    }
    let items: Vec<_> = app
        .rows()
        .map(|row| {
            let mut spans = vec![];
            if task {
                spans.push(Span::styled(
                    format!("{}  ", row.project),
                    theme.accent_style(),
                ));
            }
            if let Some(w) = app.resolve(row) {
                let (state, style) = if w.changes.as_ref().is_some_and(|c| c.conflicted > 0) {
                    ("冲突", theme.danger_style())
                } else if w.operation_in_progress {
                    ("操作中", theme.warning_style())
                } else if w.prunable {
                    ("可修剪", theme.warning_style())
                } else if w.locked {
                    ("锁定", theme.warning_style())
                } else {
                    match w.dirty {
                        Some(true) => ("有改动", theme.warning_style()),
                        Some(false) => ("干净", theme.success_style()),
                        None => ("未知", theme.danger_style()),
                    }
                };
                spans.push(Span::styled(format!("{state}  "), style));
                if w.ahead.unwrap_or_default() > 0 || w.behind.unwrap_or_default() > 0 {
                    spans.push(Span::styled(
                        format!(
                            "↑{} ↓{}  ",
                            w.ahead.unwrap_or_default(),
                            w.behind.unwrap_or_default()
                        ),
                        theme.warning_style(),
                    ));
                }
            } else {
                spans.push(Span::styled("不可用  ", theme.danger_style()));
            }
            spans.push(Span::raw(row.branch.clone()));
            ListItem::new(Line::from(spans))
        })
        .collect();
    if items.is_empty() {
        frame.render_widget(
            empty_panel("工作树", "没有匹配项", "Esc 清除过滤", theme),
            top,
        );
    } else {
        let list = List::new(items)
            .block(panel_block(heading, theme))
            .highlight_symbol("> ")
            .highlight_style(theme.selected_style(app.focus == Focus::Worktrees));
        frame.render_stateful_widget(list, top, &mut app.worktree_state);
    }
    if details.height > 0 {
        if let Some(Err(error)) = app
            .worktree_state
            .selected()
            .and_then(|i| app.rows().nth(i))
            .map(|r| &r.source)
        {
            frame.render_widget(
                Paragraph::new(error.clone())
                    .block(panel_block("不可用".into(), theme))
                    .wrap(Wrap { trim: true }),
                details,
            );
        } else {
            render_details(frame, details, app, theme);
        }
    }
}
