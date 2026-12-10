//! `tt` without arguments: print the timeline and exit.

use super::timeline;
use crate::model::View;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

fn sgr(fg: Color, m: Modifier) -> String {
    let color = match fg {
        Color::Red => "31".to_string(),
        Color::Green => "32".to_string(),
        Color::Yellow => "33".to_string(),
        Color::LightYellow => "93".to_string(),
        Color::Blue => "34".to_string(),
        Color::Cyan => "36".to_string(),
        Color::Indexed(n) => format!("38;5;{n}"),
        _ => "39".to_string(),
    };
    let bold = if m.contains(Modifier::BOLD) { "1;" } else { "" };
    format!("\x1b[0;{bold}{color}m")
}

/// The timeline as text lines, with ANSI colors if `color` and pull request
/// hyperlinks if `links`.
pub fn render(view: &View, width: u16, color: bool, links: bool) -> Vec<String> {
    let mut out = view.notes.clone();
    let area = Rect::new(0, 0, width, view.rows.len() as u16);
    let mut buf = Buffer::empty(area);
    timeline::render(view, None, links, area, &mut buf);
    for y in 0..area.height {
        let mut line = String::new();
        let mut last = String::new();
        let mut skip = 0;
        for x in 0..width {
            // A hyperlink cell stands for several columns.
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let cell = &buf[(x, y)];
            if let CellDiffOption::ForcedWidth(n) = cell.diff_option {
                skip = n.get() - 1;
            }
            let code = sgr(cell.fg, cell.modifier);
            if color && code != last {
                line += &code;
                last = code;
            }
            line += cell.symbol();
        }
        let line = line.trim_end().to_string();
        out.push(if color { line + "\x1b[0m" } else { line });
    }
    out
}
