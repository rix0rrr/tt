mod common;
use common::{NoForge, Repo};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use tt::ui::app::{App, Mode, Screen};

struct NoScreen;
impl Screen for NoScreen {
    fn suspend(&mut self) {}
    fn resume(&mut self) {}
}

fn stack3(on: &str) -> Repo {
    let r = Repo::new();
    for b in ["a", "b", "c"] {
        r.branch(b);
    }
    r.g(&["checkout", "-q", on]);
    r
}

fn app(r: &Repo, mode: Mode) -> App {
    App::new(r.git.clone(), Box::new(NoForge), mode)
}

fn keys(app: &mut App, keys: &str) {
    keys.chars().for_each(|c| app.key(c, &mut NoScreen));
}

fn screen(app: &mut App) -> Vec<String> {
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    (0..24)
        .map(|y| (0..80).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_string())
        .collect()
}

#[test]
fn move_mode_checks_out_the_picked_branch_and_quits() {
    let r = stack3("b");
    let mut app = app(&r, Mode::Move);
    assert_eq!(app.cursor.row, 1, "starts on the current branch");
    keys(&mut app, "k\n");
    assert!(app.quit);
    assert_eq!(r.git.current_branch().unwrap(), "c");
}

#[test]
fn edit_mode_restacks_moves_and_adds_a_branch() {
    let r = stack3("a");
    let mut app = app(&r, Mode::Edit);
    r.commit("a2.txt", "x\n", "a2");
    app.tick();
    assert!(screen(&mut app).iter().any(|l| l.contains("b ⟳")), "{:#?}", screen(&mut app));

    keys(&mut app, "R");
    assert_eq!(app.msg, "done (u to undo)");
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);

    // Cursor is on `a` (row of a2). Add a branch at the commit below it; accept the suggestion.
    keys(&mut app, "ljb");
    assert!(screen(&mut app).iter().any(|l| l.contains("a-1█")));
    keys(&mut app, "\n");
    assert_eq!(app.view.stack.as_ref().unwrap().names(), ["a-1", "a", "b", "c"]);
    assert_eq!(r.subjects("main..a-1"), ["a"]);

    // Move commit a2 up within... it is alone in `a`, so it crosses into `b`: label only.
    keys(&mut app, "lgjj"); // rows: c, b, a2, a
    keys(&mut app, "K");
    assert_eq!(r.subjects("a-1..a"), Vec::<String>::new());
    keys(&mut app, "u");
    assert_eq!(app.msg, "undone");
    assert_eq!(r.subjects("a-1..a"), ["a2"]);

    // Dropping asks first.
    keys(&mut app, "d");
    assert!(screen(&mut app).iter().any(|l| l.contains("Drop commit")));
    keys(&mut app, "n");
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
}

#[test]
fn explorer_shows_files_and_stages_a_file() {
    let r = stack3("b");
    r.write("b.txt", "changed\n");
    let mut app = app(&r, Mode::Edit);
    // Rows: c, working copy, b, a, main. The cursor starts on b's label row.
    keys(&mut app, "k\n");
    let s = screen(&mut app);
    assert!(s.iter().any(|l| l.contains("M b.txt")), "{s:#?}");
    assert!(s.iter().any(|l| l.contains("+changed")), "{s:#?}");
    keys(&mut app, "s");
    assert_eq!(r.g(&["diff", "--cached", "--name-only"]), "b.txt");
    assert!(app.explorer.is_none(), "closes when nothing is left to stage");
    assert!(screen(&mut app).iter().any(|l| l.contains("● staged")));

    // A commit: timeline stays on top, diff below.
    keys(&mut app, "G\n");
    let s = screen(&mut app);
    assert!(
        s.iter().any(|l| l.contains("A root.txt")) && s.iter().any(|l| l.contains("+root")),
        "{s:#?}"
    );
    keys(&mut app, "q");
    assert!(app.explorer.is_none() && !app.quit);
}
