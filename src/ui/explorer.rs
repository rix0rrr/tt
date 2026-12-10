//! Commit explorer: commit message(s) on top, tree of changed files on the
//! left, diff on the right.

use crate::diff::{self, FileDiff, Line, MsgKind, Source};
use crate::git::Git;
use anyhow::Result;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Focus {
    Message,
    Files,
    Diff,
}

pub struct Explorer {
    pub source: Source,
    pub files: Vec<FileDiff>,
    pub file: usize,
    pub focus: Focus,
    /// Cursor line in the diff pane.
    pub line: usize,
    scroll: usize,
    /// Commit titles and messages, shown above the panes.
    pub message: Vec<(MsgKind, String)>,
    message_scroll: usize,
}

/// One line of the diff pane.
enum DLine<'a> {
    Hunk(usize, &'a str),
    Text(usize, &'a Line),
    Note(&'static str),
}

/// Display lines of the file tree: text and, for files, the index into `files`.
pub fn tree(files: &[FileDiff]) -> Vec<(String, Option<usize>)> {
    let mut out = vec![];
    let mut open: Vec<&str> = vec![];
    for (i, f) in files.iter().enumerate() {
        let mut parts: Vec<&str> = f.path.split('/').collect();
        let name = parts.pop().unwrap_or("");
        let shared = open.iter().zip(&parts).take_while(|(a, b)| a == b).count();
        for (depth, dir) in parts.iter().enumerate().skip(shared) {
            out.push((format!("  {}{dir}/", "  ".repeat(depth)), None));
        }
        out.push((format!("{} {}{name}", f.status, "  ".repeat(parts.len())), Some(i)));
        open = parts;
    }
    out
}

impl Explorer {
    pub fn open(git: &Git, source: Source) -> Result<Explorer> {
        let files = diff::load(git, &source)?;
        Ok(Explorer {
            message: diff::describe(git, &source),
            message_scroll: 0,
            source,
            files,
            file: 0,
            focus: Focus::Files,
            line: 0,
            scroll: 0,
        })
    }

    /// Re-read the diff, staying on the same file if it is still there.
    pub fn reload(&mut self, git: &Git) -> Result<()> {
        let path = self.files.get(self.file).map(|f| f.path.clone());
        self.files = diff::load(git, &self.source)?;
        self.file = self
            .files
            .iter()
            .position(|f| Some(&f.path) == path.as_ref())
            .unwrap_or(self.file.min(self.files.len().saturating_sub(1)));
        self.line = self.line.min(self.lines().len().saturating_sub(1));
        Ok(())
    }

    pub fn can_stage(&self) -> bool {
        matches!(self.source, Source::WorkingCopy | Source::Staged)
    }

    fn lines(&self) -> Vec<DLine<'_>> {
        let Some(f) = self.files.get(self.file) else { return vec![] };
        if f.binary {
            return vec![DLine::Note("Binary file")];
        }
        if f.hunks.is_empty() {
            return vec![DLine::Note("No content changes (rename or mode change)")];
        }
        let mut out = vec![];
        for (i, h) in f.hunks.iter().enumerate() {
            out.push(DLine::Hunk(i, &h.header));
            out.extend(h.lines.iter().map(|l| DLine::Text(i, l)));
        }
        out
    }

    fn hunk(&self) -> usize {
        match self.lines().get(self.line) {
            Some(DLine::Hunk(i, _)) | Some(DLine::Text(i, _)) => *i,
            _ => 0,
        }
    }

    fn select_file(&mut self, delta: isize) {
        let next = self.file as isize + delta;
        if next >= 0 && (next as usize) < self.files.len() {
            self.file = next as usize;
            self.line = 0;
            self.scroll = 0;
        }
    }

    fn move_line(&mut self, delta: isize) {
        let max = self.lines().len().saturating_sub(1) as isize;
        self.line = (self.line as isize + delta).clamp(0, max) as usize;
    }

    fn jump_hunk(&mut self, forward: bool) {
        let lines = self.lines();
        let is_hunk = |i: &usize| matches!(lines[*i], DLine::Hunk(..));
        let found = match forward {
            true => (self.line + 1..lines.len()).find(is_hunk),
            false => (0..self.line).rev().find(is_hunk),
        };
        self.line = found.unwrap_or(self.line);
    }

    /// Handle a key in the files or diff pane. Returns true if the index changed.
    pub fn key(&mut self, git: &Git, c: char) -> Result<bool> {
        match (self.focus, c) {
            (Focus::Message, '\t') => self.focus = Focus::Files,
            (Focus::Files, '\t') => self.focus = Focus::Diff,
            (Focus::Diff, '\t') => self.focus = Focus::Message,
            (Focus::Message, 'j') => self.message_scroll = (self.message_scroll + 1).min(self.message.len().saturating_sub(1)),
            (Focus::Message, 'k') => self.message_scroll = self.message_scroll.saturating_sub(1),
            (Focus::Files, 'j') => self.select_file(1),
            (Focus::Files, 'k') => self.select_file(-1),
            (Focus::Files, 'l') | (Focus::Files, '\n') => self.focus = Focus::Diff,
            (Focus::Diff, 'h') => self.focus = Focus::Files,
            (Focus::Diff, 'j') => self.move_line(1),
            (Focus::Diff, 'k') => self.move_line(-1),
            (Focus::Diff, 'd') => self.move_line(15),
            (Focus::Diff, 'u') => self.move_line(-15),
            (Focus::Diff, 'g') => self.line = 0,
            (Focus::Diff, 'G') => self.move_line(isize::MAX / 2),
            (Focus::Diff, 'n') => self.jump_hunk(true),
            (Focus::Diff, 'N') => self.jump_hunk(false),
            (Focus::Files | Focus::Diff, 's') if self.can_stage() => {
                let Some(f) = self.files.get(self.file) else { return Ok(false) };
                match self.focus {
                    Focus::Diff => diff::toggle_hunk(git, &self.source, f, self.hunk())?,
                    _ => diff::toggle_file(git, &self.source, f)?,
                }
                self.reload(git)?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let dim = super::timeline::dim();
        let left_w = (area.width / 3).clamp(20, 40).min(area.width);

        // Commit message(s), then a rule that meets the pane separator.
        let msg_h = (self.message.len() as u16).clamp(1, (area.height / 3).max(1));
        self.message_scroll = self.message_scroll.min(self.message.len().saturating_sub(msg_h as usize));
        for (n, (kind, text)) in self.message.iter().skip(self.message_scroll).take(msg_h as usize).enumerate() {
            let style = match kind {
                MsgKind::Meta => dim,
                MsgKind::Title => Style::new().add_modifier(Modifier::BOLD),
                MsgKind::Body => Style::new(),
            };
            buf.set_stringn(area.x + 1, area.y + n as u16, text, area.width.saturating_sub(1) as usize, style);
        }
        if self.focus == Focus::Message {
            buf.set_string(area.x, area.y, "▌", Style::new().fg(Color::Yellow));
        }
        let rule_y = area.y + msg_h;
        buf.set_string(area.x, rule_y, "─".repeat(area.width as usize), dim);
        let area = Rect {
            y: rule_y + 1,
            height: area.height.saturating_sub(msg_h + 1),
            ..area
        };
        if left_w < area.width {
            buf.set_string(area.x + left_w, rule_y, "┬", dim);
        }

        let left = Rect { width: left_w, ..area };
        let right = Rect {
            x: area.x + left_w + 1,
            width: area.width.saturating_sub(left_w + 1),
            ..area
        };
        for y in area.y..area.y + area.height {
            buf.set_string(area.x + left_w, y, "│", dim);
        }

        // Files.
        let tree = tree(&self.files);
        let selected = tree.iter().position(|(_, i)| *i == Some(self.file)).unwrap_or(0);
        let top = super::timeline::scroll_for(tree.len(), selected, left.height as usize);
        for (n, (text, idx)) in tree.iter().enumerate().skip(top).take(left.height as usize) {
            let mut style = if idx.is_some() { Style::new() } else { dim };
            if *idx == Some(self.file) {
                style = style.add_modifier(if self.focus == Focus::Files {
                    Modifier::REVERSED
                } else {
                    Modifier::BOLD
                });
            }
            buf.set_stringn(left.x, left.y + (n - top) as u16, text, left.width as usize, style);
        }
        if self.files.is_empty() {
            buf.set_stringn(left.x, left.y, "(no changes)", left.width as usize, dim);
        }

        // Diff.
        let h = right.height as usize;
        if self.line < self.scroll {
            self.scroll = self.line;
        } else if h > 0 && self.line >= self.scroll + h {
            self.scroll = self.line + 1 - h;
        }
        let current_hunk = self.hunk();
        let show_cursor = self.focus == Focus::Diff;
        let stageable = self.can_stage();
        for (n, line) in self.lines().iter().enumerate().skip(self.scroll).take(h) {
            let y = right.y + (n - self.scroll) as u16;
            let row = Rect { y, height: 1, ..right };
            let mut x = right.x;
            if show_cursor && n == self.line {
                buf.set_string(x, y, "▌", Style::new().fg(Color::Yellow));
            }
            x += 1;
            let room = |x: u16| (right.x + right.width).saturating_sub(x) as usize;
            match line {
                DLine::Note(t) => {
                    buf.set_stringn(x, y, t, room(x), dim);
                }
                DLine::Hunk(i, header) => {
                    let mut style = Style::new().fg(Color::Cyan);
                    if stageable && show_cursor && *i == current_hunk {
                        style = style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                    }
                    buf.set_stringn(x, y, header, room(x), style);
                }
                DLine::Text(_, l) => {
                    // Changed lines get a dark background, the changed part a brighter one.
                    let (base, bright) = match l.kind {
                        '+' => (Style::new().bg(Color::Rgb(0, 40, 0)), Style::new().bg(Color::Rgb(0, 128, 0))),
                        '-' => (Style::new().bg(Color::Rgb(72, 0, 0)), Style::new().bg(Color::Rgb(150, 0, 0))),
                        // Unchanged context recedes behind the changes.
                        _ => (dim, dim),
                    };
                    buf.set_style(
                        Rect {
                            x,
                            width: row.width.saturating_sub(1),
                            ..row
                        },
                        base,
                    );
                    let (nx, _) = buf.set_stringn(x, y, l.kind.to_string(), room(x), base);
                    x = nx;
                    let mut at = 0;
                    let mut put = |text: &str, style: Style, x: &mut u16| {
                        let (nx, _) = buf.set_stringn(*x, y, text.replace('\t', "    "), room(*x), style);
                        *x = nx;
                    };
                    for span in &l.spans {
                        put(&l.text[at..span.start], base, &mut x);
                        put(&l.text[span.clone()], bright, &mut x);
                        at = span.end;
                    }
                    put(&l.text[at..], base, &mut x);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_groups_files_under_their_directories() {
        let f = |path: &str, status| FileDiff {
            path: path.into(),
            status,
            ..Default::default()
        };
        let files = [
            f("README.md", 'A'),
            f("src/auth/login.rs", 'M'),
            f("src/auth/token.rs", 'M'),
            f("src/main.rs", 'D'),
        ];
        let lines: Vec<String> = tree(&files).into_iter().map(|(t, _)| t).collect();
        assert_eq!(
            lines,
            [
                "A README.md",
                "  src/",
                "    auth/",
                "M     login.rs",
                "M     token.rs",
                "D   main.rs"
            ]
        );
    }
}
