//! `tt` without arguments: print the timeline and exit.

use super::timeline;
use crate::model::View;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

fn sgr(fg: Color, m: Modifier) -> String {
    let mut codes = vec![];
    if m.contains(Modifier::BOLD) {
        codes.push("1");
    }
    if m.contains(Modifier::DIM) {
        codes.push("2");
    }
    codes.push(match fg {
        Color::Red => "31",
        Color::Green => "32",
        Color::Yellow => "33",
        Color::Blue => "34",
        Color::Cyan => "36",
        Color::Indexed(238) => "38;5;238",
        _ => "39",
    });
    format!("\x1b[0;{}m", codes.join(";"))
}

/// The timeline as text lines, with ANSI colors if `color`.
pub fn render(view: &View, width: u16, color: bool) -> Vec<String> {
    let mut out = view.notes.clone();
    let area = Rect::new(0, 0, width, view.rows.len() as u16);
    let mut buf = Buffer::empty(area);
    timeline::render(view, None, area, &mut buf);
    for y in 0..area.height {
        let mut line = String::new();
        let mut last = String::new();
        for x in 0..width {
            let cell = &buf[(x, y)];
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
