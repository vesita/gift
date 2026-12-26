use super::*;

impl Listing {
    pub(super) fn insert_children(&mut self, i: usize, mut children: Listing) {
        let available = MAX_ENTRIES.saturating_sub(self.entries.len());
        let entry = &mut self.entries[i];
        entry.expanded = true;
        self.truncated |= children.truncated || children.entries.len() > available;
        children.entries.truncate(available);
        for child in &mut children.entries {
            child.depth = entry.depth + 1;
            child.hidden |= entry.hidden;
        }
        self.entries.splice(i + 1..i + 1, children.entries);
    }
}

impl Browser {
    pub(super) fn tree_right(&mut self) {
        let Some(entry) = self.current().filter(|e| e.kind == Kind::Directory) else {
            return;
        };
        if entry.expanded {
            if self
                .visible
                .get(self.selected + 1)
                .is_some_and(|&i| self.listing.entries[i].depth > entry.depth)
            {
                self.move_by(1);
            }
        } else if self.listing.entries.len() >= MAX_ENTRIES {
            self.message = Some("文件树已达上限，按 Enter 单独进入目录".into());
        } else {
            let path = entry.path.clone();
            self.loading_dir = true;
            self.message = None;
            self.reader.request(Request::Expand(path));
        }
    }

    pub(super) fn expand(&mut self, path: &Path, children: Listing) {
        if self.listing.scope != children.scope {
            self.message = Some("独立工作区，按 Enter 进入".into());
            return;
        }
        let Some(&i) = self.visible.get(self.selected) else {
            return;
        };
        if self.listing.entries[i].path != path {
            return;
        }
        self.listing.insert_children(i, children);
        self.refilter(Some(path));
    }

    pub(super) fn tree_left(&mut self) {
        let Some(&i) = self.visible.get(self.selected) else {
            return;
        };
        let entry = &self.listing.entries[i];
        if entry.expanded {
            let depth = entry.depth;
            let path = entry.path.clone();
            let count = self.listing.entries[i + 1..]
                .iter()
                .take_while(|child| child.depth > depth)
                .count();
            self.listing.entries[i].expanded = false;
            self.listing.entries.drain(i + 1..i + 1 + count);
            self.refilter(Some(&path));
        } else if entry.depth > 0
            && let Some(parent) = entry.path.parent()
        {
            let parent = parent.to_owned();
            self.filter.clear();
            self.refilter(Some(&parent));
        }
    }

    fn tab_index(&self) -> Option<usize> {
        let current = self.current()?;
        self.tabs.iter().position(|t| t.path == current.path)
    }

    pub(super) fn pin(&mut self) {
        if self.tab_index().is_none()
            && let Some(e) = self.current()
        {
            let path = e.path.clone();
            if self.tabs.len() == MAX_TABS {
                self.tabs.remove(0);
            }
            self.tabs.push(FileTab {
                path,
                ..Default::default()
            });
        }
    }

    pub(super) fn save_tab(&mut self) {
        if self.code.is_some()
            && let Some(i) = self.tab_index()
        {
            let tab = &mut self.tabs[i];
            tab.top = self.top;
            tab.left = self.left;
            tab.query.clone_from(&self.search.query);
            tab.hit = self.search.current;
            tab.mark = self.mark;
        }
    }

    pub(super) fn restore_tab(&mut self) {
        let Some(i) = self.tab_index() else {
            return;
        };
        let tab = &self.tabs[i];
        if !tab.query.is_empty() {
            self.search.query.clone_from(&tab.query);
            let focused = self.focused;
            self.seek(0);
            self.focused = focused;
            self.search.current = self.tabs[i]
                .hit
                .min(self.search.lines.len().saturating_sub(1));
        }
        self.top = self.tabs[i].top;
        self.left = self.tabs[i].left;
        self.mark = self.tabs[i].mark;
    }

    pub(super) fn select_file(&mut self, file: &Path, line: Option<usize>) {
        self.refilter(Some(file));
        if self
            .current()
            .is_some_and(|e| e.path == file && e.kind == Kind::File)
        {
            self.pin();
            self.focused = true;
            self.mark = line;
            self.top = line.unwrap_or_default().saturating_sub(self.page / 3);
        } else {
            self.reader.cancel();
            self.focused = false;
            self.tabs.retain(|t| t.path != file);
            self.message = Some("目标文件不可用或不在目录预览范围内".into());
        }
    }

    pub(super) fn switch_tab(&mut self, forward: bool) {
        let n = self.tabs.len();
        if n == 0 {
            return;
        }
        let index = match (self.tab_index(), forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
        };
        self.open_file(self.tabs[index].path.clone(), None);
    }

    pub(super) fn close_tab(&mut self) {
        let Some(index) = self.tab_index() else {
            return;
        };
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.focused = false;
            self.search = Search::default();
            self.mark = None;
        } else {
            self.open_file(self.tabs[index.min(self.tabs.len() - 1)].path.clone(), None);
        }
    }

    pub(super) fn render_tabs(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let selected = self.tab_index();
        let shown = (usize::from(area.width) / 14).clamp(1, self.tabs.len());
        let start = (selected.unwrap_or_default() + 1).saturating_sub(shown);
        let width = usize::from(area.width) / shown;
        let spans = self
            .tabs
            .iter()
            .enumerate()
            .skip(start)
            .take(shown)
            .map(|(i, tab)| {
                let name = tab.path.file_name();
                let repeat = self
                    .tabs
                    .iter()
                    .any(|other| other.path != tab.path && other.path.file_name() == name);
                let parent = tab.path.parent().and_then(Path::file_name);
                let mut text = format!(" {} ", clean(&name.unwrap_or_default().to_string_lossy()));
                if repeat && let Some(parent) = parent {
                    text.push_str(&clean(&parent.to_string_lossy()));
                    text.push(' ');
                }
                if Line::from(text.as_str()).width() > width {
                    let end = text
                        .char_indices()
                        .nth(width.saturating_sub(2) / 2)
                        .map_or(text.len(), |(p, _)| p);
                    text.truncate(end);
                    text.push('…');
                }
                Span::styled(
                    text,
                    if Some(i) == selected {
                        theme.selected_style(true)
                    } else {
                        theme.muted_style()
                    },
                )
            })
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }
}
