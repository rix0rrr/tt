//! Regenerates the README screenshots (`docs/screenshot-*.svg`) from the real
//! UI, drawn into a buffer over a scripted demo repository:
//!
//!     cargo test --test screenshots -- --ignored
mod common;
use common::Repo;
use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use tt::ui::app::{App, Mode, Screen};

struct NoScreen;
impl Screen for NoScreen {
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
}

fn hex(c: Color, default: &str) -> String {
    match c {
        Color::Red => "#e06c75".into(),
        Color::Green => "#7ec16e".into(),
        Color::Yellow => "#d7ba3d".into(),
        Color::LightYellow => "#ffe873".into(),
        Color::Blue => "#5c9cf5".into(),
        Color::Cyan => "#4ec9d4".into(),
        Color::Indexed(243) => "#767676".into(),
        Color::Indexed(238) => "#444444".into(),
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => default.into(),
    }
}

fn svg(buf: &Buffer) -> String {
    let (cw, ch, pad) = (8.4f32, 18.0f32, 12.0f32);
    let (w, h) = (buf.area.width, buf.area.height);
    let (bg0, fg0) = ("#1e1e1e", "#d4d4d4");
    let mut out = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{:.0}" height="{:.0}" font-family="ui-monospace, SFMono-Regular, Menlo, Consolas, monospace" font-size="14">
<rect width="100%" height="100%" rx="8" fill="{bg0}"/>
"#,
        w as f32 * cw + 2.0 * pad,
        h as f32 * ch + 2.0 * pad
    );
    for y in 0..h {
        // Runs of cells with the same look.
        let mut runs: Vec<(u16, String, String, String, bool)> = vec![];
        let mut x = 0;
        while x < w {
            let cell = &buf[(x, y)];
            let mut text = cell.symbol().to_string();
            let mut span = 1;
            if let CellDiffOption::ForcedWidth(n) = cell.diff_option {
                text = "[PR]".into();
                span = n.get();
            }
            let (mut fg, mut bg) = (hex(cell.fg, fg0), hex(cell.bg, bg0));
            if cell.modifier.contains(Modifier::REVERSED) {
                std::mem::swap(&mut fg, &mut bg);
            }
            let bold = cell.modifier.contains(Modifier::BOLD);
            match runs.last_mut() {
                Some((_, t, f, b, bo)) if *f == fg && *b == bg && *bo == bold => t.push_str(&text),
                _ => runs.push((x, text, fg, bg, bold)),
            }
            x += span;
        }
        for (x, text, fg, bg, bold) in runs {
            let n = text.chars().count() as f32;
            let (px, py) = (pad + x as f32 * cw, pad + y as f32 * ch);
            if bg != bg0 {
                out += &format!(r#"<rect x="{px:.1}" y="{py:.1}" width="{:.1}" height="{ch}" fill="{bg}"/>"#, n * cw);
                out.push('\n');
            }
            let text = text.trim_end().to_string();
            let n = text.chars().count() as f32;
            if text.is_empty() {
                continue;
            }
            let esc = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
            out += &format!(
                r#"<text x="{px:.1}" y="{:.1}" fill="{fg}" textLength="{:.1}" lengthAdjust="spacingAndGlyphs" xml:space="preserve"{}>{esc}</text>"#,
                py + 13.5,
                n * cw,
                if bold { r#" font-weight="bold""# } else { "" }
            );
            out.push('\n');
        }
    }
    out + "</svg>\n"
}

fn shot(app: &mut App, w: u16, h: u16, file: &str) {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    std::fs::write(format!("{}/docs/{file}", env!("CARGO_MANIFEST_DIR")), svg(&buf)).unwrap();
}

#[test]
#[ignore = "writes docs/screenshot-*.svg; run on purpose"]
fn screenshots() {
    let r = Repo::new();
    r.g(&["config", "user.name", "Sam Rivera"]);
    r.g(&["commit", "-q", "--amend", "-m", "Initial commit"]);
    let client = |attempts: &str, extra: &str| {
        format!(
            "pub struct Client {{\n    base_url: String,\n    timeout: Duration,\n}}\n\nimpl Client {{\n    pub fn get(&self, path: &str) -> Result<Response> {{\n        let attempts = {attempts};\n        self.send(Method::Get, path, attempts)\n    }}\n{extra}}}\n"
        )
    };
    std::fs::create_dir_all(r.path().join("src")).unwrap();
    r.g(&["checkout", "-q", "-b", "sam/api-client-1"]);
    r.commit("src/client.rs", &client("1", ""), "Add HTTP client wrapper");
    r.write("src/client.rs", &client("self.retry.max_attempts", "\n    fn is_idempotent(method: Method) -> bool {\n        matches!(method, Method::Get | Method::Put | Method::Delete)\n    }\n"));
    r.write("src/retry.rs", "pub struct Retry {\n    pub max_attempts: u32,\n}\n");
    r.g(&["add", "-A"]);
    r.g(&[
        "commit",
        "-q",
        "-m",
        "Retry idempotent requests",
        "-m",
        "A GET, PUT or DELETE that fails with a connection error is safe to\nsend again. POST is not, so it is never retried.",
    ]);
    r.g(&["checkout", "-q", "-b", "sam/api-client-2"]);
    r.commit(
        "src/response.rs",
        "pub struct Response<T> {\n    pub body: T,\n}\n",
        "Add typed responses",
    );
    r.g(&["checkout", "-q", "-b", "sam/api-client-3"]);
    r.commit("src/cache.rs", "pub struct Cache;\n", "Cache GET responses");
    r.commit(
        "src/cache.rs",
        "pub struct Cache;\n\nimpl Cache {\n    pub fn invalidate(&mut self) {}\n}\n",
        "Invalidate cache on wrtes",
    );
    r.g(&["checkout", "-q", "-b", "sam/api-client-4"]);
    r.commit("src/metrics.rs", "pub struct CacheMetrics;\n", "Expose cache metrics");
    let _origin = r.with_origin();

    // What `gh stack` knows: the stack, and pull requests for the lower three.
    let sha = |b: &str| r.g(&["rev-parse", b]);
    let entry = |n: u32, below: &str, pr: bool| {
        let pr = if pr {
            format!(
                r#", "pullRequest": {{"number": {}, "url": "https://github.com/acme/api/pull/{}"}}"#,
                410 + n,
                410 + n
            )
        } else {
            String::new()
        };
        format!(r#"{{"branch": "sam/api-client-{n}", "base": "{}"{pr}}}"#, sha(below))
    };
    let json = format!(
        r#"{{"schemaVersion": 1, "repository": "github.com:acme/api", "stacks": [{{"number": 7, "trunk": {{"branch": "main"}}, "branches": [{}, {}, {}, {}]}}]}}"#,
        entry(1, "main", true),
        entry(2, "sam/api-client-1", true),
        entry(3, "sam/api-client-2", true),
        entry(4, "sam/api-client-3", false)
    );
    std::fs::write(r.path().join(".git/gh-stack"), json).unwrap();

    // Since the last push: a typo fixed at the top of -3, a fix added to -1, and work in progress.
    r.g(&["checkout", "-q", "sam/api-client-3"]);
    r.g(&["commit", "-q", "--amend", "-m", "Invalidate cache on writes"]);
    r.g(&["checkout", "-q", "sam/api-client-1"]);
    r.commit("src/client.rs", &client("self.retry.max_attempts", "\n    fn is_idempotent(method: Method) -> bool {\n        matches!(method, Method::Get | Method::Put | Method::Delete)\n    }\n").replace("timeout: Duration,", "timeout: Option<Duration>,"), "Fix timeout handling");
    r.write(
        "src/retry.rs",
        "pub struct Retry {\n    pub max_attempts: u32,\n    pub backoff: Duration,\n}\n",
    );
    r.write("notes.txt", "todo\n");
    r.write("src/response.rs", "// wip\n");
    r.g(&["add", "src/retry.rs"]);

    let mut app = App::new(r.git.clone(), tt::forge::detect(), Mode::Edit);
    app.links = true;
    for c in "lj".chars() {
        app.key(c, &mut NoScreen);
    }
    shot(&mut app, 104, 13, "screenshot-timeline.svg");
    app.key('\n', &mut NoScreen);
    app.key('\t', &mut NoScreen);
    for c in "jjjjjjj".chars() {
        app.key(c, &mut NoScreen);
    }
    shot(&mut app, 104, 22, "screenshot-explorer.svg");
}
