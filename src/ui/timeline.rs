//! The timeline: one row per commit, branch labels in a narrow left column.

use crate::model::{Kind, Phase, Row, View};
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use std::num::NonZeroU16;

/// Branch names are cut to this width (with an ellipsis on the left).
pub const MAX_BRANCH: usize = 18;
const PR_TAG: &str = "[PR]";

/// Secondary text. An explicit mid gray: the terminal's "dim" attribute is
/// often barely distinguishable from normal text.
pub const GRAY: Color = Color::Indexed(243);
/// Darker still, so the restack line recedes behind the commits.
pub const LINE_GRAY: Color = Color::Indexed(238);

pub fn dim() -> Style {
    Style::new().fg(GRAY)
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Cursor {
    pub row: usize,
    /// On the branch label rather than the commit.
    pub on_branch: bool,
}

fn width(s: &str) -> usize {
    s.chars().count()
}

/// Keep the end of `s`: the distinguishing part of a branch name.
pub fn truncate_left(s: &str, w: usize) -> String {
    let n = width(s);
    if n <= w {
        return s.to_string();
    }
    let tail: String = s.chars().skip(n - w.saturating_sub(1)).collect();
    format!("…{tail}")
}

const MERGED: &str = " (merged)";

/// The branch name as shown in full. Remote status is not part of it: that
/// has its own column.
fn label_text(row: &Row) -> Option<String> {
    let l = row.label.as_ref()?;
    Some(if l.merged { format!("{}{MERGED}", l.name) } else { l.name.clone() })
}

pub fn branch_width(view: &View) -> usize {
    view.rows
        .iter()
        .filter_map(label_text)
        .map(|t| width(&t))
        .max()
        .unwrap_or(0)
        .min(MAX_BRANCH)
}

/// Width of the remote status column (`↑2`, `⇅`, `?`); 0 when no branch has one.
fn status_width(view: &View) -> usize {
    view.rows
        .iter()
        .filter_map(|r| r.label.as_ref())
        .map(|l| width(&l.markers))
        .max()
        .unwrap_or(0)
}

fn commit_cell(row: &Row) -> Vec<(String, Style)> {
    let dim = dim();
    let files = |n: &usize| format!("  {n} file{}", if *n == 1 { "" } else { "s" });
    let phase = match row.phase {
        Some(Phase::Done) => dim,
        Some(Phase::Stopped) => Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        Some(Phase::Todo) => Style::new().fg(Color::Blue),
        None => Style::new(),
    };
    let arrow = if row.phase == Some(Phase::Stopped) { "→ " } else { "" };
    match &row.kind {
        Kind::WorkingCopy(n) => vec![("○ working copy".into(), Style::new().fg(Color::Red)), (files(n), dim)],
        Kind::Staged(n) => vec![("● staged".into(), Style::new().fg(Color::Green)), (files(n), dim)],
        Kind::Commit(c) => vec![
            (
                format!("{arrow}{} ", c.sha.chars().take(7).collect::<String>()),
                // Applied commits are gray all over; the rest keep a cyan id.
                if row.phase == Some(Phase::Done) {
                    dim
                } else {
                    phase.fg(Color::Cyan)
                },
            ),
            (c.subject.clone(), phase),
        ],
        Kind::Trunk(c) => vec![(format!("{} {}", c.sha.chars().take(7).collect::<String>(), c.subject), dim)],
        Kind::EmptyBranch => vec![("(no commits)".into(), dim)],
        Kind::RestackLine | Kind::RebaseLine => vec![],
        Kind::Note(t) => vec![(t.clone(), phase.add_modifier(Modifier::ITALIC))],
    }
}

fn label_style(row: &Row) -> Style {
    let l = row.label.as_ref().unwrap();
    match (&row.kind, l.current) {
        (Kind::Trunk(_), false) => dim(),
        (_, false) if l.merged => dim(),
        (_, true) => Style::new().fg(Color::LightYellow).add_modifier(Modifier::BOLD),
        _ => Style::new().fg(Color::Yellow),
    }
}

/// First row to draw so that the cursor row is visible, roughly centered.
pub fn scroll_for(rows: usize, cursor: usize, height: usize) -> usize {
    cursor.saturating_sub(height / 2).min(rows.saturating_sub(height))
}

/// `links`: the terminal understands hyperlinks, so pull requests get a `[PR]` tag.
pub fn render(view: &View, cursor: Option<Cursor>, links: bool, area: Rect, buf: &mut Buffer) {
    let bw = branch_width(view);
    // Columns: branch name, remote status (if any branch has one), commit.
    let sw = status_width(view);
    let status_x = area.x + 1 + bw as u16 + 1;
    let commit_x = status_x + if sw > 0 { sw as u16 + 1 } else { 0 };
    let top = scroll_for(view.rows.len(), cursor.map_or(0, |c| c.row), area.height as usize);
    let right = area.x + area.width;
    for (i, row) in view.rows.iter().enumerate().skip(top).take(area.height as usize) {
        let y = area.y + (i - top) as u16;
        let here = cursor.filter(|c| c.row == i);
        let select = Style::new().add_modifier(Modifier::REVERSED);
        if row.kind.is_line() {
            // The words start where the commit column does.
            let words = if row.kind == Kind::RebaseLine {
                "(needs rebase: B)"
            } else {
                "(needs restack: R)"
            };
            let rule = "─".repeat(area.width as usize);
            let line = format!("{}{words}{rule}", "─".repeat((commit_x - area.x) as usize));
            buf.set_stringn(area.x, y, line, area.width as usize, Style::new().fg(LINE_GRAY));
            continue;
        }

        if let Some(l) = row.label.as_ref().filter(|l| !l.markers.is_empty()) {
            let style = if l.gone { Style::new().fg(Color::Yellow) } else { dim() };
            buf.set_stringn(status_x, y, &l.markers, (right.saturating_sub(status_x)) as usize, style);
        }
        let mut x = commit_x;
        // Keep room for the tag, so a long title cannot push it off screen.
        let url = row.label.as_ref().and_then(|l| l.url.as_ref()).filter(|_| links);
        let right = right.saturating_sub(if url.is_some() { PR_TAG.len() as u16 + 1 } else { 0 });
        for (text, style) in commit_cell(row) {
            if x >= right {
                break;
            }
            let style = if here.is_some_and(|c| !c.on_branch) {
                style.patch(select)
            } else {
                style
            };
            let (nx, _) = buf.set_stringn(x, y, &text, (right - x) as usize, style);
            x = nx;
        }
        let right = area.x + area.width;
        if let (Some(url), true) = (url, x + 1 + PR_TAG.len() as u16 <= right) {
            // The whole link, escape codes included, goes into one cell that
            // counts as four columns; ratatui has no other way to emit it.
            let link = format!("\x1b]8;;{url}\x1b\\{PR_TAG}\x1b]8;;\x1b\\");
            let width = NonZeroU16::new(PR_TAG.len() as u16).unwrap();
            let style = Style::new().fg(Color::Blue);
            buf[(x + 1, y)]
                .set_symbol(&link)
                .set_style(style)
                .set_diff_option(CellDiffOption::ForcedWidth(width));
            // The columns the link covers also hold its letters. ratatui skips
            // them while the link is there, but compares them when the screen
            // changes: left blank, they would look unchanged and the tag would
            // stay on screen after switching views.
            for (k, ch) in PR_TAG.chars().enumerate().skip(1) {
                buf[(x + 1 + k as u16, y)].set_char(ch).set_style(style);
            }
        }
        if let Some(full) = label_text(row) {
            let selected = here.is_some_and(|c| c.on_branch);
            // The selected branch is drawn in full, on top of the columns to its right.
            let (text, style) = match selected {
                true => (full, label_style(row).patch(select)),
                false => {
                    let l = row.label.as_ref().unwrap();
                    let suffix = if l.merged { MERGED } else { "" };
                    let name = truncate_left(&l.name, bw.saturating_sub(width(suffix)));
                    (format!("{name}{suffix}"), label_style(row))
                }
            };
            let (end, _) = buf.set_stringn(area.x + 1, y, &text, area.width.saturating_sub(1) as usize, style);
            // A blank cell keeps a full-length label apart from the commit text it covers.
            if selected && end < right {
                buf.set_string(end, y, " ", Style::new());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Commit, Label};

    fn view() -> View {
        let row = |name: &str, markers: &str, sha: &str, subject: &str| Row {
            kind: Kind::Commit(Commit {
                sha: sha.into(),
                subject: subject.into(),
            }),
            label: (!name.is_empty()).then(|| Label {
                name: name.into(),
                markers: markers.into(),
                ..Default::default()
            }),
            branch: Some(0),
            phase: None,
        };
        View {
            rows: vec![
                row("huijbers/feature/long-login-3", "↑2", "aaaaaaa1", "Top commit"),
                row("", "", "bbbbbbb2", "Middle commit"),
                row("short", "", "ccccccc3", "Bottom commit"),
            ],
            ..Default::default()
        }
    }

    fn draw(cursor: Option<Cursor>) -> Vec<String> {
        let area = Rect::new(0, 0, 60, 3);
        let mut buf = Buffer::empty(area);
        render(&view(), cursor, false, area, &mut buf);
        (0..3)
            .map(|y| (0..60).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_string())
            .collect()
    }

    #[test]
    fn long_names_are_cut_on_the_left_and_columns_line_up() {
        let lines = draw(None);
        assert_eq!(lines[0], " …ture/long-login-3 ↑2 aaaaaaa Top commit");
        assert_eq!(lines[1], "                       bbbbbbb Middle commit");
        assert_eq!(lines[2], " short                 ccccccc Bottom commit");
    }

    #[test]
    fn selected_branch_shows_in_full_over_the_commit_without_shifting_rows() {
        let lines = draw(Some(Cursor { row: 0, on_branch: true }));
        assert_eq!(lines[0], " huijbers/feature/long-login-3 Top commit");
        assert_eq!(lines[1..], draw(None)[1..]);
    }

    #[test]
    fn pull_request_tag_is_a_hyperlink_after_the_title_only_when_links_work() {
        let mut v = view();
        v.rows[2].label.as_mut().unwrap().url = Some("https://example.com/pull/7".into());
        let area = Rect::new(0, 0, 60, 3);
        let draw = |links: bool| {
            let mut buf = Buffer::empty(area);
            render(&v, None, links, area, &mut buf);
            (0..60).map(|x| buf[(x, 2)].symbol().to_string()).collect::<String>()
        };
        assert!(!draw(false).contains("[PR]"));
        let line = draw(true);
        assert!(
            line.contains("Bottom commit \x1b]8;;https://example.com/pull/7\x1b\\[PR]\x1b]8;;\x1b\\"),
            "{line:?}"
        );

        // A title too long for the row is cut to keep the tag.
        if let Kind::Commit(c) = &mut v.rows[2].kind {
            c.subject = "x".repeat(100);
        }
        let mut buf = Buffer::empty(area);
        render(&v, None, true, area, &mut buf);
        assert!(buf[(56, 2)].symbol().contains("[PR]"), "tag sits in the last four columns");
    }

    #[test]
    fn pull_request_tag_is_erased_when_the_screen_changes() {
        let mut v = view();
        v.rows[2].label.as_mut().unwrap().url = Some("https://example.com/pull/7".into());
        let area = Rect::new(0, 0, 60, 3);
        let mut with_tag = Buffer::empty(area);
        render(&v, None, true, area, &mut with_tag);
        let tag_x = (0..60).find(|&x| with_tag[(x, 2)].symbol().contains("[PR]")).unwrap();

        // What ratatui sends to the terminal when the next frame is blank there.
        let blank = Buffer::empty(area);
        let updates = with_tag.diff(&blank);
        for x in tag_x..tag_x + 4 {
            assert!(
                updates.iter().any(|(ux, uy, _)| (*ux, *uy) == (x, 2)),
                "column {x} of the tag is not redrawn"
            );
        }
        // And while the tag stays, nothing is redrawn.
        assert!(with_tag.diff(&with_tag.clone()).is_empty());
    }

    #[test]
    fn remote_status_has_its_own_column_and_is_not_selected_with_the_name() {
        let mut v = view();
        v.rows[0].label.as_mut().unwrap().name = "top".into();
        let area = Rect::new(0, 0, 40, 3);
        let mut buf = Buffer::empty(area);
        render(&v, Some(Cursor { row: 0, on_branch: true }), false, area, &mut buf);
        let line: String = (0..40).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(line.trim_end(), " top   ↑2 aaaaaaa Top commit");
        let reversed = |x: u16| buf[(x, 0)].modifier.contains(Modifier::REVERSED);
        assert!(reversed(1) && reversed(3), "the name is highlighted");
        assert!(!reversed(7) && !reversed(8), "the status is not");

        // Without any status in the stack there is no such column.
        v.rows[0].label.as_mut().unwrap().markers.clear();
        let mut buf = Buffer::empty(area);
        render(&v, None, false, area, &mut buf);
        let line: String = (0..40).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(line.trim_end(), " top   aaaaaaa Top commit");
    }

    #[test]
    fn scrolling_keeps_the_cursor_visible() {
        assert_eq!(scroll_for(100, 0, 10), 0);
        assert_eq!(scroll_for(100, 50, 10), 45);
        assert_eq!(scroll_for(100, 99, 10), 90);
        assert_eq!(scroll_for(5, 4, 10), 0);
    }
}
