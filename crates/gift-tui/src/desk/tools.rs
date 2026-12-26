use super::*;

pub(super) enum Tool {
    Log(Box<history::History>, Option<blame::Blame>),
    Commit(Box<commit::Editor>),
    Compare(compare::Compare),
    Blame(blame::Blame),
    Check(preflight::Preflight),
}

impl Tool {
    pub(super) fn poll(&mut self) -> bool {
        match self {
            Self::Compare(v) => v.poll(),
            Self::Log(v, _) => v.poll(),
            Self::Commit(v) => v.poll(),
            Self::Blame(v) => v.poll(),
            Self::Check(v) => v.poll(),
        }
    }
    pub(super) fn busy(&self) -> bool {
        match self {
            Self::Compare(v) => v.busy(),
            Self::Log(v, _) => v.busy(),
            Self::Commit(v) => v.busy(),
            Self::Blame(v) => v.busy(),
            Self::Check(v) => v.busy(),
        }
    }
    pub(super) fn draw(&mut self, f: &mut Frame, theme: &Theme) {
        let area = f.area();
        match self {
            Self::Compare(v) => v.render(f, area, theme),
            Self::Log(v, _) => v.render(f, area, theme),
            Self::Commit(v) => v.render(f, area, theme),
            Self::Blame(v) => v.render(f, area, theme),
            Self::Check(v) => v.render(f, area, theme),
        }
    }
}

impl Desk {
    pub(super) fn open_tool(&mut self, code: KeyCode) {
        self.tool = match code {
            KeyCode::Char('M') => {
                let Some(panel) = self
                    .readers
                    .first()
                    .filter(|t| self.reading && t.pane == Pane::Changes)
                    .and_then(|t| t.panel.as_ref())
                else {
                    self.notify("请先按 G 打开单仓 Git 面板".into());
                    return;
                };
                let (Some(root), Some(branch)) = (panel.root(), panel.branch()) else {
                    self.notify("请等待 Git 状态就绪或按 r 刷新".into());
                    return;
                };
                Some(Tool::Commit(Box::new(commit::Editor::new(
                    root.to_owned(),
                    branch.to_owned(),
                ))))
            }
            KeyCode::Char('I') => {
                let Some((file, _)) = self
                    .readers
                    .first()
                    .filter(|t| self.reading && t.pane == Pane::Files)
                    .and_then(|t| t.browser.source_position())
                else {
                    self.notify("请先打开文本源码".into());
                    return;
                };
                Some(Tool::Log(Box::new(history::History::for_file(file)), None))
            }
            KeyCode::Char('B') => {
                let dir = if self.reading {
                    Some(self.readers[0].dir())
                } else {
                    self.app
                        .as_ref()
                        .and_then(App::selected_worktree)
                        .filter(|t| !t.bare)
                        .map(|t| t.path.as_path())
                };
                let Some(dir) = dir else {
                    self.notify("请先选中工作树".into());
                    return;
                };
                Some(Tool::Compare(compare::Compare::new(dir.to_owned())))
            }
            KeyCode::Char('L') => {
                let Some((file, line)) = self
                    .readers
                    .first()
                    .filter(|t| self.reading && t.pane == Pane::Files)
                    .and_then(|t| t.browser.source_position())
                else {
                    self.notify("请先打开文本源码，Ctrl+G 可定位到指定行".into());
                    return;
                };
                Some(Tool::Blame(blame::Blame::new(file, line)))
            }
            KeyCode::Char('K') if self.reading => {
                let Some(mut check) = self.last_check.take() else {
                    self.notify("先在任务视图按 K 检查提交准备情况".into());
                    return;
                };
                check.reload();
                Some(Tool::Check(check))
            }
            KeyCode::Char('K') => {
                let Some((name, members)) = self
                    .app
                    .as_ref()
                    .and_then(|app| Some((app.group_id()?.to_owned(), app.task_members()?)))
                else {
                    self.notify("请切换到任务视图并选择任务".into());
                    return;
                };
                self.last_check = None;
                Some(Tool::Check(preflight::Preflight::new(name, members)))
            }
            _ => None,
        };
    }
    pub(super) fn tool_key(&mut self, mut tool: Tool, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('q') && !matches!(tool, Tool::Commit(_)) {
            return true;
        }
        match &mut tool {
            Tool::Commit(v) => {
                if v.key(key) {
                    return false;
                }
            }
            Tool::Log(v, back) => {
                if key.code == KeyCode::Char('H')
                    || (back.is_none() && key.code == KeyCode::Char('I'))
                    || v.key(key)
                {
                    self.tool = back.take().map(Tool::Blame);
                    return false;
                }
            }
            Tool::Compare(v) => {
                if v.key(key) {
                    return false;
                }
            }
            Tool::Blame(v) => {
                if key.code == KeyCode::Char('H')
                    && let Some((dir, oid)) = v.commit()
                {
                    let Tool::Blame(previous) = tool else {
                        unreachable!()
                    };
                    self.tool = Some(Tool::Log(
                        Box::new(history::History::for_commit(dir, oid)),
                        Some(previous),
                    ));
                    return false;
                }
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('L')) {
                    return false;
                }
                if let Some(line) = v.key(key) {
                    let browser = &mut self.readers[0].browser;
                    if let Some((file, _)) = browser.source_position() {
                        browser.jump(file, line);
                    }
                    return false;
                }
            }
            Tool::Check(v) => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Char('K')) {
                    return false;
                }
                if let Some(path) = v.key(key) {
                    if path.canonicalize().is_ok_and(|p| p == path)
                        && path.join(".git").exists()
                        && self.open_tree(&path)
                    {
                        let tab = &mut self.readers[0];
                        if let Some(panel) = &mut tab.panel {
                            panel.reload();
                        }
                        tab.show_git();
                        if let Tool::Check(check) = tool {
                            self.last_check = Some(check);
                        }
                        self.note = "K 返回并重新检查任务".into();
                        return false;
                    }
                    v.reload();
                }
            }
        }
        self.tool = Some(tool);
        false
    }
    pub(super) fn index_changed(&mut self) {
        if let Some(center) = &mut self.center {
            center.reload();
        }
        if let Some(app) = &mut self.app {
            app.refresh();
        }
        let (current, others) = self.readers.split_at_mut(1);
        let root = current[0].panel.as_ref().and_then(scm::Panel::root);
        for tab in others {
            if let Some(panel) = &mut tab.panel
                && root.is_some()
                && panel.root() == root
            {
                panel.reload();
            }
        }
    }
}
