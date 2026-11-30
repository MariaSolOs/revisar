use crate::{
    diff::{Kind, Snapshot},
    editor::{Editor, VimMode},
    review::{Anchor, Comment, Side},
    tree::{self, Entry},
};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

#[derive(Clone, Default)]
pub struct View {
    pub row: usize,
    // Viewport top in screen rows (source rows when nowrap).
    pub top: usize,
    pub left: usize,
    // Wrapped screen-row starts, including an end sentinel; populated by the UI.
    pub row_starts: Vec<usize>,
    pub continuation: usize,
    // One-shot request, applied with the actual viewport height on the next draw.
    pub center: bool,
    pub align_top: bool,
}

pub struct Draft {
    pub anchor: Anchor,
    pub editing: Option<usize>,
    pub editor: Editor,
}

#[derive(Clone, Copy)]
pub enum Confirmation {
    Stale,
    Discard,
    Delete(usize),
}

pub enum Mode {
    Normal,
    Search(Editor),
    Comment(Draft),
    Confirm(Confirmation),
    Help(usize),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Continue,
    Send,
    SendStale,
    Cancel,
    // Open a working-tree file at a 1-based line, then reload the snapshot.
    Edit(PathBuf, usize),
}

pub struct App {
    pub snapshot: Snapshot,
    pub file: usize,
    pub views: Vec<View>,
    pub comments: Vec<Comment>,
    pub mode: Mode,
    pub files_focused: bool,
    // Directory paths collapsed in the file list.
    pub collapsed: HashSet<String>,
    // Directory selected in the file list; otherwise the current file is.
    pub folder: Option<String>,
    pub selection: Option<usize>,
    pub summary: bool,
    pub wrap: bool,
    pub comment: usize,
    pub summary_scroll: usize,
    pub query: String,
    pub matches: Vec<(usize, usize)>,
    pub message: String,
    pub height: usize,
    // Bumped whenever the snapshot is replaced, so render caches can be dropped.
    pub revision: usize,
    line_prefix: Option<usize>,
}

impl App {
    pub fn new(snapshot: Snapshot) -> Self {
        let count = snapshot.files.len();
        Self {
            snapshot,
            file: 0,
            views: vec![View::default(); count],
            comments: vec![],
            mode: Mode::Normal,
            files_focused: false,
            collapsed: HashSet::new(),
            folder: None,
            selection: None,
            summary: false,
            wrap: true,
            comment: 0,
            summary_scroll: 0,
            query: String::new(),
            matches: vec![],
            message: String::new(),
            height: 20,
            revision: 0,
            line_prefix: None,
        }
    }

    pub fn event(&mut self, event: Event) -> Action {
        match event {
            Event::Paste(text) => match &mut self.mode {
                Mode::Comment(d) => d.editor.paste(&text),
                Mode::Search(e) => e.insert(&text.replace(['\r', '\n'], " ")),
                _ => (),
            },
            Event::Key(key) if key.kind != KeyEventKind::Release => return self.key(key),
            _ => (),
        }
        Action::Continue
    }

    fn key(&mut self, key: KeyEvent) -> Action {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.mode {
            Mode::Comment(draft) => {
                let normal = draft.editor.mode == VimMode::Normal;
                if key.code == KeyCode::Esc {
                    // Esc leaves Insert mode or a pending operator before discarding.
                    if !draft.editor.escape() {
                        self.mode = Mode::Normal;
                    }
                } else if ctrl && key.code == KeyCode::Char('c') {
                    self.mode = Mode::Normal;
                } else if (ctrl && key.code == KeyCode::Char('s'))
                    || (normal && key.code == KeyCode::Enter)
                {
                    let body = draft.editor.text().trim().to_string();
                    if body.is_empty() {
                        self.message = "A comment cannot be empty".into();
                    } else {
                        let comment = Comment {
                            anchor: draft.anchor.clone(),
                            body,
                        };
                        if let Some(i) = draft.editing {
                            self.comments[i] = comment;
                        } else {
                            self.comments.push(comment);
                            self.comment = self.comments.len() - 1;
                        }
                        self.mode = Mode::Normal;
                        self.selection = None;
                        self.message = "Comment added to this review. S sends all feedback.".into();
                    }
                } else {
                    draft.editor.vim(key);
                }
                return Action::Continue;
            }
            Mode::Search(editor) => {
                if key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c')) {
                    self.mode = Mode::Normal;
                } else if key.code == KeyCode::Enter {
                    self.query = editor.text();
                    self.mode = Mode::Normal;
                    self.search();
                    self.next_match(false);
                } else {
                    editor.input(key);
                }
                return Action::Continue;
            }
            Mode::Confirm(confirmation) => {
                let confirmation = *confirmation;
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
                    self.mode = Mode::Normal;
                    return match confirmation {
                        Confirmation::Stale => Action::SendStale,
                        Confirmation::Discard => Action::Cancel,
                        Confirmation::Delete(i) => {
                            self.comments.remove(i);
                            self.comment = self.comment.min(self.comments.len().saturating_sub(1));
                            self.summary_scroll = 0;
                            Action::Continue
                        }
                    };
                }
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q')
                ) || ctrl
                {
                    self.mode = Mode::Normal;
                }
                return Action::Continue;
            }
            Mode::Help(scroll) => {
                match key.code {
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') => {
                        self.mode = Mode::Normal
                    }
                    KeyCode::Down | KeyCode::Char('j') => *scroll = scroll.saturating_add(1),
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Char('d') if ctrl => *scroll = scroll.saturating_add(10),
                    KeyCode::Char('u') if ctrl => *scroll = scroll.saturating_sub(10),
                    KeyCode::Char('g') => *scroll = 0,
                    KeyCode::Char('G') => *scroll = usize::MAX,
                    _ => (),
                }
                return Action::Continue;
            }
            Mode::Normal => (),
        }
        self.message.clear();
        let line_prefix = self.line_prefix.take();
        if !self.files_focused
            && !self.summary
            && !self.snapshot.files.is_empty()
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            && let KeyCode::Char(digit @ '0'..='9') = key.code
        {
            let line = line_prefix
                .unwrap_or(0)
                .saturating_mul(10)
                .saturating_add((digit as u8 - b'0') as usize);
            self.line_prefix = Some(line);
            self.message = format!("{line} (G: jump to line, Esc: cancel)");
            return Action::Continue;
        }
        if ctrl {
            match key.code {
                KeyCode::Char('c') => return self.quit(),
                KeyCode::Char('d') => self.page(1),
                KeyCode::Char('u') => self.page(-1),
                _ => (),
            }
            return Action::Continue;
        }
        match key.code {
            KeyCode::Char('q') => return self.quit(),
            KeyCode::Char('?') => self.mode = Mode::Help(0),
            KeyCode::Char('w') => {
                self.wrap = !self.wrap;
                for view in &mut self.views {
                    view.continuation = 0;
                    view.center = true;
                }
                self.message = if self.wrap { "wrap" } else { "nowrap" }.into();
            }
            KeyCode::Char('S') => {
                if self.comments.is_empty() {
                    self.message = "No comments to send. q closes without feedback.".into();
                } else {
                    return Action::Send;
                }
            }
            KeyCode::Char('r') => {
                self.summary = !self.summary;
                self.summary_scroll = 0;
                self.files_focused = false;
                self.selection = None;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.files_focused = !self.files_focused;
                self.selection = None;
            }
            KeyCode::Esc => {
                self.selection = None;
                self.summary = false;
                self.query.clear();
                self.matches.clear();
            }
            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::PageDown => self.page(2),
            KeyCode::PageUp => self.page(-2),
            KeyCode::Char('g') | KeyCode::Home => self.move_by(isize::MIN),
            KeyCode::Char('G') => {
                if let Some(line) = line_prefix {
                    self.jump_line(line);
                } else {
                    self.move_by(isize::MAX);
                }
            }
            KeyCode::End => self.move_by(isize::MAX),
            KeyCode::Char('{') => self.change_file(self.file.saturating_sub(1)),
            KeyCode::Char('}') => self.change_file(self.file.saturating_add(1)),
            KeyCode::Char('a') => self.draft(Anchor::general()),
            KeyCode::Char('i') => {
                if let Some(i) = self.current_comment() {
                    let c = &self.comments[i];
                    self.mode = Mode::Comment(Draft {
                        anchor: c.anchor.clone(),
                        editing: Some(i),
                        editor: Editor::new(&c.body),
                    });
                } else {
                    self.message = "No comment here. r opens the comment summary.".into();
                }
            }
            KeyCode::Char('d') => {
                if let Some(i) = self.current_comment() {
                    self.mode = Mode::Confirm(Confirmation::Delete(i));
                }
            }
            KeyCode::Enter if self.files_focused && self.folder.is_some() => {
                let folder = self.folder.clone().unwrap_or_default();
                if !self.collapsed.remove(&folder) {
                    self.collapsed.insert(folder);
                }
            }
            KeyCode::Enter if self.files_focused => {
                self.files_focused = false;
                self.summary = false;
            }
            KeyCode::Enter if self.summary => self.jump_comment(),
            KeyCode::Char('/') => {
                self.selection = None;
                self.mode = Mode::Search(Editor::new(&self.query));
            }
            KeyCode::Char('n') => self.next_match(false),
            KeyCode::Char('N') => self.next_match(true),
            _ if self.snapshot.files.is_empty() => (),
            KeyCode::Char('C') => self.draft(Anchor::file(&self.snapshot.files[self.file])),
            KeyCode::Char('e') if !self.summary => return self.edit(),
            _ if self.summary || self.files_focused => (),
            KeyCode::Char('h') | KeyCode::Left if !self.wrap => {
                self.views[self.file].left = self.views[self.file].left.saturating_sub(4)
            }
            KeyCode::Char('l') | KeyCode::Right if !self.wrap => {
                self.views[self.file].left = (self.views[self.file].left + 4).min(100_000)
            }
            KeyCode::Char('[') => self.hunk(false),
            KeyCode::Char(']') => self.hunk(true),
            KeyCode::Char('v') | KeyCode::Char('V') => {
                self.selection = if self.selection.is_some() {
                    None
                } else {
                    Some(self.views[self.file].row)
                };
            }
            KeyCode::Char('c') | KeyCode::Enter => {
                let row = self.views[self.file].row;
                let file = &self.snapshot.files[self.file];
                if key.code == KeyCode::Enter && self.selection.is_none() {
                    return Action::Continue;
                }
                if self.selection.is_none()
                    && file.rows[row].old.is_none()
                    && file.rows[row].new.is_none()
                {
                    self.draft(Anchor::file(file));
                } else {
                    match Anchor::lines(file, self.selection.unwrap_or(row), row) {
                        Ok(anchor) => self.draft(anchor),
                        Err(e) => self.message = e.to_string(),
                    }
                }
            }
            _ => (),
        }
        Action::Continue
    }

    fn quit(&mut self) -> Action {
        if self.comments.is_empty() {
            Action::Cancel
        } else {
            self.mode = Mode::Confirm(Confirmation::Discard);
            Action::Continue
        }
    }

    fn draft(&mut self, anchor: Anchor) {
        self.mode = Mode::Comment(Draft {
            anchor,
            editing: None,
            editor: Editor::default(),
        });
    }

    fn edit(&mut self) -> Action {
        let file = &self.snapshot.files[self.file];
        if file.status == 'D' {
            self.message = format!("{} was deleted; nothing to open", file.path);
            return Action::Continue;
        }
        let line = edit_line(&file.rows, self.views[self.file].row);
        Action::Edit(self.snapshot.root.join(&file.path), line)
    }

    /// Replace the snapshot after external edits. Comments keep their original
    /// anchors; views follow their files by path and their rows by new-side line.
    pub fn reload(&mut self, snapshot: Snapshot) {
        let current = self.snapshot.files.get(self.file).map(|f| f.path.clone());
        let mut old: HashMap<_, _> = self
            .snapshot
            .files
            .iter()
            .zip(&self.views)
            .map(|(f, v)| (f.path.clone(), (edit_line(&f.rows, v.row), v.left)))
            .collect();
        self.views = snapshot
            .files
            .iter()
            .map(|f| {
                let Some((line, left)) = old.remove(&f.path) else {
                    return View::default();
                };
                let row = f
                    .rows
                    .iter()
                    .position(|r| r.new.is_some_and(|n| n >= line))
                    .unwrap_or(f.rows.len().saturating_sub(1));
                View {
                    row,
                    left,
                    center: true,
                    ..View::default()
                }
            })
            .collect();
        self.file = current
            .and_then(|p| snapshot.files.iter().position(|f| f.path == p))
            .unwrap_or(self.file)
            .min(snapshot.files.len().saturating_sub(1));
        self.snapshot = snapshot;
        self.revision += 1;
        self.selection = None;
        self.mode = Mode::Normal;
        self.search();
    }

    fn search(&mut self) {
        self.matches.clear();
        if self.query.is_empty() {
            return;
        }
        let q = self.query.to_lowercase();
        for (f, file) in self.snapshot.files.iter().enumerate() {
            for (r, row) in file.rows.iter().enumerate() {
                if row.text.to_lowercase().contains(&q) {
                    self.matches.push((f, r));
                }
            }
        }
    }

    fn change_file(&mut self, file: usize) {
        self.file = file.min(self.snapshot.files.len().saturating_sub(1));
        self.selection = None;
        self.folder = None;
        // Expand the directories containing the newly shown file.
        if let Some(f) = self.snapshot.files.get(self.file) {
            let path = &f.path;
            self.collapsed
                .retain(|d| !(path.starts_with(d.as_str()) && path[d.len()..].starts_with('/')));
        }
    }

    /// Visible file list rows.
    pub fn tree(&self) -> Vec<Entry> {
        tree::entries(
            self.snapshot.files.iter().map(|f| f.path.as_str()),
            &self.collapsed,
        )
    }

    /// Selected file list row: the selected folder, else the current file, else
    /// the collapsed folder hiding it.
    pub fn tree_row(&self, entries: &[Entry]) -> Option<usize> {
        let folder = self.folder.as_deref().and_then(|folder| {
            entries
                .iter()
                .position(|e| matches!(e, Entry::Dir { path, .. } if path == folder))
        });
        let path = self.snapshot.files.get(self.file)?.path.as_str();
        folder
            .or_else(|| {
                entries
                    .iter()
                    .position(|e| matches!(e, Entry::File { index, .. } if *index == self.file))
            })
            .or_else(|| {
                entries.iter().position(|e| {
                    matches!(e, Entry::Dir { path: d, collapsed: true, .. }
                        if path.starts_with(d.as_str()) && path[d.len()..].starts_with('/'))
                })
            })
    }

    fn move_by(&mut self, delta: isize) {
        if self.files_focused {
            let entries = self.tree();
            let Some(row) = self.tree_row(&entries) else {
                return;
            };
            let row = row
                .saturating_add_signed(delta)
                .min(entries.len().saturating_sub(1));
            match &entries[row] {
                Entry::Dir { path, .. } => {
                    self.folder = Some(path.clone());
                    self.selection = None;
                }
                Entry::File { index, .. } => self.change_file(*index),
            }
        } else if self.summary {
            self.comment = self
                .comment
                .saturating_add_signed(delta)
                .min(self.comments.len().saturating_sub(1));
            self.summary_scroll = 0;
        } else if let Some(view) = self.views.get_mut(self.file) {
            view.continuation = 0;
            view.row = view
                .row
                .saturating_add_signed(delta)
                .min(self.snapshot.files[self.file].rows.len().saturating_sub(1));
        }
    }

    fn page(&mut self, direction: isize) {
        let amount = direction * (self.height / 2).max(1) as isize;
        if self.summary && !self.files_focused {
            self.summary_scroll = self.summary_scroll.saturating_add_signed(amount);
        } else if self.wrap
            && !self.files_focused
            && let Some(view) = self.views.get_mut(self.file)
            && let Some(&total) = view.row_starts.last()
            && total > 0
        {
            let screen = (view.row_starts[view.row] + view.continuation)
                .saturating_add_signed(amount)
                .min(total - 1);
            view.row = view.row_starts.partition_point(|&start| start <= screen) - 1;
            view.continuation = screen - view.row_starts[view.row];
            view.center = true;
        } else {
            self.move_by(amount);
            if !self.files_focused
                && let Some(view) = self.views.get_mut(self.file)
            {
                view.center = true;
            }
        }
    }

    fn jump_line(&mut self, line: usize) {
        let Some(file) = self.snapshot.files.get(self.file) else {
            return;
        };
        let target = file
            .rows
            .iter()
            .position(|row| row.new == Some(line))
            .or_else(|| file.rows.iter().position(|row| row.old == Some(line)));
        if let Some(row) = target {
            self.views[self.file].row = row;
            self.views[self.file].continuation = 0;
            self.views[self.file].center = true;
        } else {
            self.message = format!("Line {line} is not shown in this diff");
        }
    }

    fn hunk(&mut self, forward: bool) {
        let rows = &self.snapshot.files[self.file].rows;
        let row = self.views[self.file].row;
        let target = if forward {
            rows.iter()
                .enumerate()
                .find(|(i, r)| *i > row && r.kind == Kind::Hunk)
        } else {
            rows.iter()
                .enumerate()
                .rev()
                .find(|(i, r)| *i < row && r.kind == Kind::Hunk)
        };
        if let Some((i, _)) = target {
            self.views[self.file].row = i;
            self.views[self.file].continuation = 0;
            self.views[self.file].align_top = true;
        }
    }

    fn next_match(&mut self, backwards: bool) {
        let current = (self.file, self.views.get(self.file).map_or(0, |v| v.row));
        let target = if backwards {
            self.matches
                .iter()
                .rev()
                .find(|m| **m < current)
                .or_else(|| self.matches.last())
        } else {
            self.matches
                .iter()
                .find(|m| **m > current)
                .or_else(|| self.matches.first())
        }
        .copied();
        if let Some((f, r)) = target {
            self.change_file(f);
            self.views[f].row = r;
            self.views[f].continuation = 0;
            self.views[f].left = 0;
            self.views[f].center = true;
            self.summary = false;
            self.files_focused = false;
            self.message = format!("{} matching lines", self.matches.len());
        } else {
            self.message = "No matching lines".into();
        }
    }

    pub fn comment_on_row(&self, comment: &Comment, row: usize) -> bool {
        let Some(file) = self.snapshot.files.get(self.file) else {
            return false;
        };
        if comment.anchor.path.as_deref() != Some(&file.path) {
            return false;
        }
        let r = &file.rows[row];
        if let Some(start) = comment.anchor.start {
            let n = if comment.anchor.side == Some(Side::Old) {
                r.old
            } else {
                r.new
            };
            n.is_some_and(|n| n >= start && n <= comment.anchor.end.unwrap_or(start))
        } else {
            r.old.is_none() && r.new.is_none()
        }
    }

    pub fn current_comment(&self) -> Option<usize> {
        if self.summary {
            return (self.comment < self.comments.len()).then_some(self.comment);
        }
        let row = self.views.get(self.file)?.row;
        self.comments
            .iter()
            .position(|c| self.comment_on_row(c, row))
    }

    fn jump_comment(&mut self) {
        let Some(comment) = self.comments.get(self.comment) else {
            return;
        };
        let anchor = comment.anchor.clone();
        if let Some(f) = self
            .snapshot
            .files
            .iter()
            .position(|f| Some(&f.path) == anchor.path.as_ref())
        {
            self.change_file(f);
            self.views[f].continuation = 0;
            if let Some(start) = anchor.start {
                self.views[f].row = self.snapshot.files[f]
                    .rows
                    .iter()
                    .position(|r| {
                        (if anchor.side == Some(Side::Old) {
                            r.old
                        } else {
                            r.new
                        }) == Some(start)
                    })
                    .unwrap_or(0);
            } else {
                self.views[f].row = 0;
            }
            self.summary = false;
        }
    }
}

/// Working-tree line for a diff row: its new-side line, else the next one in
/// the same hunk (where deleted lines were), else the previous one, else 1.
fn edit_line(rows: &[crate::diff::Row], row: usize) -> usize {
    let row = row.min(rows.len().saturating_sub(1));
    rows.get(row..)
        .unwrap_or_default()
        .iter()
        .enumerate()
        .take_while(|(i, r)| *i == 0 || r.kind != Kind::Hunk)
        .find_map(|(_, r)| r.new)
        .or_else(|| {
            rows.get(..row)
                .unwrap_or_default()
                .iter()
                .rev()
                .find_map(|r| r.new)
        })
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn app() -> App {
        App::new(Snapshot {
            root: "/repo".into(),
            base: "abc".into(),
            target: None,
            files: vec![crate::diff::FileDiff {
                path: "a.rs".into(),
                status: 'M',
                patch: vec![],
                rows: crate::diff::parse_patch("@@ -1 +1 @@\n-old\n+new\n").unwrap(),
            }],
        })
    }
    fn press(a: &mut App, key: char) -> Action {
        a.event(Event::Key(KeyEvent::new(
            KeyCode::Char(key),
            KeyModifiers::NONE,
        )))
    }
    #[test]
    fn file_list_selects_folders_and_enter_collapses_them() {
        let mut a = app();
        let file = a.snapshot.files[0].clone();
        a.snapshot.files = ["README.md", "src/a.rs", "src/b.rs", "tests/c.rs"]
            .map(|path| crate::diff::FileDiff {
                path: path.into(),
                ..file.clone()
            })
            .into();
        a.views = vec![View::default(); 4];
        a.files_focused = true;
        let enter = |a: &mut App| a.event(Event::Key(KeyCode::Enter.into()));
        press(&mut a, 'j');
        assert_eq!(a.folder.as_deref(), Some("src"));
        assert_eq!(a.file, 0);
        enter(&mut a);
        assert!(a.files_focused && a.collapsed.contains("src"));
        assert_eq!(a.tree().len(), 4);
        press(&mut a, 'j');
        assert_eq!(a.folder.as_deref(), Some("tests"));
        press(&mut a, 'j');
        assert_eq!((a.folder.as_deref(), a.file), (None, 3));
        press(&mut a, 'k');
        press(&mut a, 'k');
        enter(&mut a);
        assert!(a.collapsed.is_empty());
        press(&mut a, 'j');
        assert_eq!((a.folder.as_deref(), a.file), (None, 1));
        // A hidden current file selects its collapsed folder; file jumps reveal it.
        a.collapsed.insert("src".into());
        assert_eq!(a.tree_row(&a.tree()), Some(1));
        a.files_focused = false;
        press(&mut a, '}');
        assert_eq!(a.file, 2);
        assert!(a.collapsed.is_empty());
        a.files_focused = true;
        enter(&mut a);
        assert!(!a.files_focused);
    }

    #[test]
    fn wrap_toggle_is_session_wide_and_does_not_consume_editor_input() {
        let mut a = app();
        assert!(a.wrap);
        press(&mut a, 'l');
        assert_eq!(a.views[0].left, 0);
        press(&mut a, 'w');
        assert!(!a.wrap);
        assert_eq!(a.message, "nowrap");
        press(&mut a, 'l');
        assert_eq!(a.views[0].left, 4);
        a.selection = Some(0);
        press(&mut a, 'w');
        assert!(a.wrap);
        assert_eq!(a.message, "wrap");
        assert_eq!(a.selection, Some(0));
        for code in [
            KeyCode::Char('h'),
            KeyCode::Char('l'),
            KeyCode::Left,
            KeyCode::Right,
        ] {
            a.event(Event::Key(code.into()));
            assert_eq!(a.views[0].left, 4);
        }
        press(&mut a, '/');
        press(&mut a, 'w');
        assert!(a.wrap);
        assert!(matches!(&a.mode, Mode::Search(editor) if editor.text() == "w"));
        a.event(Event::Key(KeyCode::Esc.into()));
        press(&mut a, 'a');
        press(&mut a, 'w');
        assert!(matches!(&a.mode, Mode::Comment(draft) if draft.editor.text() == "w"));
        // Insert -> Normal -> discard.
        a.event(Event::Key(KeyCode::Esc.into()));
        a.event(Event::Key(KeyCode::Esc.into()));
        assert!(matches!(a.mode, Mode::Normal));
        press(&mut a, '?');
        press(&mut a, 'w');
        assert!(a.wrap);
        a.event(Event::Key(KeyCode::Esc.into()));
        a.files_focused = true;
        press(&mut a, 'w');
        assert!(!a.wrap);
        assert_eq!(a.message, "nowrap");
        a.files_focused = false;
        press(&mut a, 'l');
        assert_eq!(a.views[0].left, 8);
        a.snapshot.files.clear();
        a.views.clear();
        press(&mut a, 'w');
        assert!(a.wrap);
    }

    #[test]
    fn comment_submit_cancel_and_delete_are_explicit() {
        let mut a = app();
        press(&mut a, 'j');
        press(&mut a, 'c');
        a.event(Event::Paste("Please fix".into()));
        // Enter is a newline in Insert mode and keeps the comment in Normal mode.
        a.event(Event::Key(KeyCode::Enter.into()));
        assert!(a.comments.is_empty());
        a.event(Event::Key(KeyCode::Esc.into()));
        a.event(Event::Key(KeyCode::Enter.into()));
        assert_eq!(a.comments.len(), 1);
        assert_eq!(a.comments[0].body, "Please fix");
        press(&mut a, 'a');
        a.event(Event::Paste("Ctrl-s".into()));
        a.event(Event::Key(KeyEvent::new(
            KeyCode::Char('s'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(a.comments.len(), 2);
        press(&mut a, 'a');
        a.event(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(matches!(a.mode, Mode::Normal));
        a.comments.truncate(1);
        a.comment = 0;
        assert_eq!(press(&mut a, 'q'), Action::Continue);
        assert!(matches!(a.mode, Mode::Confirm(Confirmation::Discard)));
        press(&mut a, 'n');
        assert_eq!(press(&mut a, 'S'), Action::Send);
        assert!(matches!(a.mode, Mode::Normal));
        press(&mut a, 'r');
        press(&mut a, 'd');
        press(&mut a, 'y');
        assert!(a.comments.is_empty());
    }
    #[test]
    fn summary_uses_r() {
        let mut a = app();
        a.views[0].row = 2;
        press(&mut a, 'p');
        assert!(matches!(a.mode, Mode::Normal));
        assert!(!a.summary);
        a.files_focused = true;
        a.selection = Some(2);
        a.summary_scroll = 10;
        press(&mut a, 'r');
        assert!(a.summary);
        assert!(!a.files_focused);
        assert!(a.selection.is_none());
        assert_eq!(a.summary_scroll, 0);
        press(&mut a, 'r');
        assert!(!a.summary);
    }

    #[test]
    fn send_without_comments_stays_in_review() {
        let mut a = app();
        assert_eq!(press(&mut a, 'S'), Action::Continue);
        assert!(matches!(a.mode, Mode::Normal));
        assert!(a.message.contains("No comments to send"));
    }
    #[test]
    fn numbered_g_uses_source_lines_preferring_new_then_old() {
        let mut a = app();
        a.snapshot.files[0].rows = crate::diff::parse_patch(
            "diff --git a/a.rs b/a.rs\n@@ -10,3 +10,2 @@\n-old\n+new\n context\n-deleted\n@@ -30 +29 @@\n later\n",
        )
        .unwrap();
        for (keys, row) in [("10G", 2), ("11G", 3), ("12G", 4), ("29G", 6), ("30G", 6)] {
            for key in keys.chars() {
                press(&mut a, key);
            }
            assert_eq!(a.views[0].row, row, "{keys}");
            assert!(a.views[0].center);
            assert!(a.line_prefix.is_none());
        }
        press(&mut a, 'g');
        assert_eq!(a.views[0].row, 0);
        press(&mut a, 'G');
        assert_eq!(a.views[0].row, 6);

        a.snapshot.files[0].status = 'D';
        a.snapshot.files[0].rows =
            crate::diff::parse_patch("@@ -1,2 +0,0 @@\n-one\n-two\n").unwrap();
        for key in "1G".chars() {
            press(&mut a, key);
        }
        assert_eq!(a.views[0].row, 1);
    }

    #[test]
    fn missing_lines_zero_and_overflow_leave_the_cursor_unchanged() {
        let mut a = app();
        for keys in ["0G", "42G", "999999999999999999999999999999999999999G"] {
            for key in keys.chars() {
                press(&mut a, key);
            }
            assert_eq!(a.views[0].row, 0);
            assert!(!a.views[0].center);
            assert!(a.message.contains("is not shown in this diff"));
            assert!(a.line_prefix.is_none());
        }
        a.snapshot.files[0].rows = crate::diff::parse_patch("Binary files differ\n").unwrap();
        for key in "1G".chars() {
            press(&mut a, key);
        }
        assert_eq!(a.views[0].row, 0);
        assert!(a.message.contains("is not shown in this diff"));
    }

    #[test]
    fn line_prefix_is_visible_and_cleared_by_other_commands() {
        for key in [
            KeyCode::Esc,
            KeyCode::Char('j'),
            KeyCode::Char('?'),
            KeyCode::Char('w'),
            KeyCode::Char('/'),
            KeyCode::Char('c'),
            KeyCode::Char('r'),
            KeyCode::Char('}'),
            KeyCode::Tab,
            KeyCode::End,
        ] {
            let mut a = app();
            press(&mut a, '1');
            press(&mut a, '2');
            assert_eq!(a.line_prefix, Some(12));
            assert!(a.message.starts_with("12 (G:"));
            assert_eq!(a.views[0].row, 0);
            a.event(Event::Key(key.into()));
            assert!(a.line_prefix.is_none(), "{key:?}");
        }
        let mut a = app();
        press(&mut a, '1');
        a.event(Event::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        assert!(a.line_prefix.is_none());
        press(&mut a, 'G');
        assert_eq!(a.views[0].row, 2);
    }

    #[test]
    fn line_prefix_is_limited_to_the_diff_and_preserves_range_selection() {
        let mut a = app();
        a.files_focused = true;
        press(&mut a, '1');
        assert!(a.line_prefix.is_none());
        a.files_focused = false;
        a.summary = true;
        press(&mut a, '1');
        assert!(a.line_prefix.is_none());
        a.summary = false;
        press(&mut a, '/');
        press(&mut a, '1');
        assert!(matches!(&a.mode, Mode::Search(editor) if editor.text() == "1"));
        a.event(Event::Key(KeyCode::Esc.into()));
        press(&mut a, 'a');
        press(&mut a, '2');
        assert!(matches!(&a.mode, Mode::Comment(draft) if draft.editor.text() == "2"));
        a.event(Event::Key(KeyCode::Esc.into()));
        a.event(Event::Key(KeyCode::Esc.into()));
        press(&mut a, 'v');
        for key in "1G".chars() {
            press(&mut a, key);
        }
        assert_eq!(a.selection, Some(0));
        assert_eq!(a.views[0].row, 2);
    }

    #[test]
    fn paging_other_panels_does_not_request_diff_centering() {
        let mut a = app();
        a.files_focused = true;
        a.page(1);
        assert!(!a.views[0].center);
        assert_eq!(a.views[0].row, 0);

        a.files_focused = false;
        a.summary = true;
        a.page(1);
        assert_eq!(a.summary_scroll, 10);
        assert!(!a.views[0].center);
        assert_eq!(a.views[0].row, 0);
    }

    #[test]
    fn search_wraps_and_empty_tree_is_safe() {
        let mut a = app();
        press(&mut a, '/');
        a.event(Event::Paste("NEW".into()));
        a.event(Event::Key(KeyCode::Enter.into()));
        assert_eq!(a.views[0].row, 2);
        press(&mut a, 'n');
        assert_eq!(a.views[0].row, 2);
        let mut a = App::new(Snapshot {
            root: "/repo".into(),
            base: "".into(),
            target: None,
            files: vec![],
        });
        for c in "123GjkgG{}[]vcprCSsdei/nN".chars() {
            press(&mut a, c);
        }
    }

    #[test]
    fn e_opens_the_working_tree_line_for_the_current_row() {
        let mut a = app();
        a.snapshot.files[0].rows =
            crate::diff::parse_patch("@@ -1,3 +1,2 @@\n one\n-gone\n two\n@@ -9 +8,0 @@\n-tail\n")
                .unwrap();
        // Rows: hunk, one(1), gone(old), two(2), hunk, tail(old).
        for (row, line) in [(0, 1), (1, 1), (2, 2), (3, 2), (4, 2), (5, 2)] {
            a.views[0].row = row;
            assert_eq!(
                press(&mut a, 'e'),
                Action::Edit("/repo/a.rs".into(), line),
                "row {row}"
            );
        }
        a.files_focused = true;
        assert!(matches!(press(&mut a, 'e'), Action::Edit(..)));
        a.files_focused = false;
        a.summary = true;
        assert_eq!(press(&mut a, 'e'), Action::Continue);
        a.summary = false;
        a.snapshot.files[0].status = 'D';
        assert_eq!(press(&mut a, 'e'), Action::Continue);
        assert!(a.message.contains("was deleted"));
    }

    #[test]
    fn reload_keeps_comments_file_and_line_and_refreshes_search() {
        let file = |path: &str, patch: &str| crate::diff::FileDiff {
            path: path.into(),
            status: 'M',
            patch: patch.into(),
            rows: crate::diff::parse_patch(patch).unwrap(),
        };
        let mut a = app();
        a.snapshot
            .files
            .push(file("b.rs", "@@ -1,2 +1,2 @@\n x\n-y\n+z\n"));
        a.views.push(View::default());
        a.change_file(1);
        a.views[1].row = 3;
        a.views[1].left = 8;
        a.selection = Some(1);
        a.comments.push(Comment {
            anchor: Anchor::lines(&a.snapshot.files[1], 3, 3).unwrap(),
            body: "keep".into(),
        });
        a.query = "z".into();
        let mut snapshot = a.snapshot.clone();
        snapshot.files.remove(0);
        snapshot.files.push(file("c.rs", "@@ -0,0 +1 @@\n+z\n"));
        snapshot.files[0] = file("b.rs", "@@ -1,2 +1,3 @@\n x\n+w\n-y\n+z\n");
        a.reload(snapshot);
        assert_eq!(a.file, 0);
        assert_eq!(a.snapshot.files[0].rows[a.views[0].row].new, Some(2));
        assert_eq!(a.views[0].left, 8);
        assert!(a.views[0].center);
        assert_eq!(a.views[1].row, 0);
        assert!(a.selection.is_none());
        assert_eq!(a.comments[0].body, "keep");
        assert_eq!(a.comments[0].anchor.start, Some(2));
        assert_eq!(a.matches, vec![(0, 4), (1, 1)]);
    }
}
