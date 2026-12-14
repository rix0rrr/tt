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
    // The line sits between the stale branches and the commit that was added.
    let s = screen(&mut app);
    let row = |text: &str| {
        s.iter()
            .position(|l| l.contains(text))
            .unwrap_or_else(|| panic!("{text} not in {s:#?}"))
    };
    // (Match the subject at the end of the line: "a2" can also occur in a commit id.)
    let a2 = s.iter().position(|l| l.ends_with(" a2")).unwrap();
    assert!(row(" b ") < row("─(needs restack: R)─") && row("─(needs restack: R)─") < a2);

    keys(&mut app, "R");
    assert_eq!(app.msg, "done (u to undo)");
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);

    // The cursor is on commit `a`, below a2. Add a branch there; accept the suggestion.
    keys(&mut app, "lb");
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
    keys(&mut app, "k ");
    let s = screen(&mut app);
    assert!(s.iter().any(|l| l.contains("M b.txt")), "{s:#?}");
    assert!(s.iter().any(|l| l.contains("+changed")), "{s:#?}");
    keys(&mut app, "s");
    assert_eq!(r.g(&["diff", "--cached", "--name-only"]), "b.txt");
    assert!(app.explorer.is_none(), "closes when nothing is left to stage");
    assert!(screen(&mut app).iter().any(|l| l.contains("● staged")));

    // A commit: timeline stays on top, diff below.
    keys(&mut app, "G ");
    let s = screen(&mut app);
    assert!(
        s.iter().any(|l| l.contains("A root.txt")) && s.iter().any(|l| l.contains("+root")),
        "{s:#?}"
    );
    keys(&mut app, "q");
    assert!(app.explorer.is_none() && !app.quit);
}

#[test]
fn moving_to_a_stale_branch_restacks_up_to_it() {
    let r = stack3("a");
    let mut seen = app(&r, Mode::Move); // tt knows the stack
    r.commit("a2.txt", "x\n", "a2");
    seen.tick();
    let c_before = r.g(&["rev-parse", "c"]);

    // Labels: c, b, (line), a. From `a`, one up is `b`.
    keys(&mut seen, "k\n");
    assert!(seen.quit, "{}", seen.msg);
    assert_eq!(r.git.current_branch().unwrap(), "b");
    assert_eq!(r.subjects("main..b"), ["a", "a2", "b"]);
    assert_eq!(r.g(&["rev-parse", "c"]), c_before, "branches above the target are left alone");

    // `c` is still above the line. Uncommitted changes are stashed around the
    // restack and come along to the branch, as with a plain checkout.
    r.write("b.txt", "dirty\n");
    r.write("root.txt", "staged\n");
    r.g(&["add", "root.txt"]);
    let mut again = app(&r, Mode::Move);
    assert!(screen(&mut again).iter().any(|l| l.contains("─(needs restack: R)─")));
    keys(&mut again, "k\n");
    assert_eq!(r.git.current_branch().unwrap(), "c");
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
    assert_eq!(r.g(&["status", "--porcelain"]), " M b.txt\nM  root.txt", "staged stays staged");
    assert_eq!(r.g(&["stash", "list"]), "");
}

#[test]
fn move_mode_explores_with_space_and_checks_out_with_enter() {
    let r = stack3("a");
    let mut app = app(&r, Mode::Move);
    // Rows: c, b, a, main; the cursor starts on `a`'s label. Look at commit `b`.
    keys(&mut app, "lk ");
    let s = screen(&mut app);
    assert!(
        s.iter().any(|l| l.contains("A b.txt")) && s.iter().any(|l| l.contains("+b")),
        "{s:#?}"
    );
    keys(&mut app, "q");
    assert!(app.explorer.is_none() && !app.quit, "q closes the explorer first");

    // Keys that change the stack do nothing here.
    keys(&mut app, "dy");
    assert_eq!(r.subjects("main..c"), ["a", "b", "c"]);

    // Enter on a commit checks that commit out and exits.
    let b = r.g(&["rev-parse", "b"]);
    keys(&mut app, "\n");
    assert!(app.quit);
    assert_eq!(r.git.current_branch(), None, "detached");
    assert_eq!(r.g(&["rev-parse", "HEAD"]), b);

    // Enter on a branch name checks the branch out and exits, also when already there.
    let mut again = App::new(r.git.clone(), Box::new(NoForge), Mode::Move);
    keys(&mut again, "gj\n");
    assert!(again.quit);
    assert_eq!(r.git.current_branch().unwrap(), "b");
    let mut same = App::new(r.git.clone(), Box::new(NoForge), Mode::Move);
    keys(&mut same, "\n");
    assert!(same.quit);

    // The screen is let go of before git runs, and never taken back.
    #[derive(Default)]
    struct Recording(Vec<&'static str>);
    impl Screen for Recording {
        fn suspend(&mut self) {
            self.0.push("suspend");
        }
        fn resume(&mut self) {
            self.0.push("resume");
        }
        fn leave(&mut self) {
            self.0.push("leave");
        }
    }
    let mut screen_log = Recording::default();
    let mut last = App::new(r.git.clone(), Box::new(NoForge), Mode::Move);
    last.key('k', &mut screen_log);
    last.key('\n', &mut screen_log);
    assert_eq!(r.git.current_branch().unwrap(), "c");
    assert_eq!(screen_log.0.first(), Some(&"leave"));

    // Enter on a row that cannot be checked out keeps tt open.
    r.write("c.txt", "dirty\n");
    let mut stay = App::new(r.git.clone(), Box::new(NoForge), Mode::Move);
    keys(&mut stay, "lk\n"); // the working copy row
    assert!(!stay.quit, "{}", stay.msg);
}

#[test]
fn exploring_a_branch_label_shows_everything_the_branch_adds() {
    let r = stack3("b");
    r.g(&["commit", "-q", "--allow-empty", "-m", "Second on b", "-m", "With a body line."]);
    r.commit("b2.txt", "more\n", "Third on b");
    let mut edit = app(&r, Mode::Edit);
    keys(&mut edit, "h ");
    let s = screen(&mut edit);
    let has = |text: &str| s.iter().any(|l| l.contains(text));
    assert!(has("Branch b: 3 commits") && has("Third on b") && has("Second on b"), "{s:#?}");
    assert!(has("A b.txt") && has("A b2.txt"), "{s:#?}");
    assert!(!has("a.txt"), "only this branch's changes: {s:#?}");
    let rule = s.iter().find(|l| l.starts_with("───")).unwrap();
    let below = &s[s.iter().position(|l| l == rule).unwrap() + 1];
    assert_eq!(
        rule.chars().position(|c| c == '┬'),
        below.chars().position(|c| c == '│'),
        "corner meets the separator"
    );

    // The message pane takes at most a third of the screen and scrolls.
    keys(&mut edit, "\t\tjjjjjj");
    assert!(screen(&mut edit).iter().any(|l| l.contains("With a body line.")));

    // A single commit shows its own message.
    keys(&mut edit, "qlj ");
    let s = screen(&mut edit);
    assert!(
        s.iter().any(|l| l.contains("Second on b")) && !s.iter().any(|l| l.contains("Third on b")),
        "{s:#?}"
    );

    // In `tt m`, Enter switches, so Space is the way to look.
    let mut mv = app(&r, Mode::Move);
    keys(&mut mv, " ");
    assert!(screen(&mut mv).iter().any(|l| l.contains("Branch b: 3 commits")));
    assert!(!mv.quit);
}

#[test]
fn m_in_edit_mode_checks_out_at_once_and_stays() {
    let r = stack3("a");
    let mut app = app(&r, Mode::Edit);
    // Rows: c, b, a, main. On the branch column, one up from `a` is `b`.
    keys(&mut app, "hkm");
    assert_eq!(r.git.current_branch().unwrap(), "b");
    assert!(!app.quit, "stays in tt e");

    // On the commit column it is the commit that is checked out.
    let a = r.g(&["rev-parse", "a"]);
    keys(&mut app, "ljm");
    assert_eq!(r.git.current_branch(), None);
    assert_eq!(r.g(&["rev-parse", "HEAD"]), a);
    assert!(app.msg.contains("detached"));

    // Enter does nothing in tt e; `c` is gone.
    keys(&mut app, "g\nc");
    assert!(app.explorer.is_none());
    assert_eq!(r.g(&["rev-parse", "HEAD"]), a);
}

#[test]
fn operations_restack_on_their_own_only_when_they_have_to() {
    let r = Repo::new();
    r.branch("a");
    r.commit("a2.txt", "x\n", "a2");
    r.branch("b");
    r.branch("c");
    r.g(&["checkout", "-q", "b"]);
    let mut app = app(&r, Mode::Edit);
    r.commit("b2.txt", "x\n", "b2"); // `c` is now above the restack line
    app.tick();
    let c_before = r.g(&["rev-parse", "c"]);

    // Rows: c, (line), b2, b, a2, a, main. Swap a2 and a: all below the line.
    keys(&mut app, "lGkK");
    assert_eq!(app.msg, "done (u to undo)");
    assert_eq!(r.subjects("main..b"), ["a2", "a", "b", "b2"]);
    assert_eq!(r.g(&["rev-parse", "c"]), c_before, "the stale branch was not touched");

    // Dropping `c`'s commit reaches above the line: restack first, then drop.
    keys(&mut app, "gdy");
    assert_eq!(app.msg, "done (u to undo)");
    assert_eq!(r.subjects("main..c"), ["a2", "a", "b", "b2"]);
    assert!(!screen(&mut app).iter().any(|l| l.contains("needs restack")));
}

#[test]
fn stack_commands_work_from_the_explorer() {
    let r = stack3("a");
    let mut app = app(&r, Mode::Edit);
    r.commit("a2.txt", "x\n", "a2");
    app.tick();
    keys(&mut app, "l "); // explore the commit under the cursor
    assert!(app.explorer.is_some());
    keys(&mut app, "R");
    assert_eq!(app.msg, "done (u to undo)");
    assert!(app.explorer.is_none(), "back on the timeline, where the result shows");
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);

    // Keys the explorer uses itself keep their meaning there: `d` pages, it does not drop.
    keys(&mut app, " ");
    let shown = screen(&mut app);
    assert!(app.explorer.is_some(), "msg={:?} cursor={:?} rows={shown:#?}", app.msg, app.cursor);
    keys(&mut app, "\td");
    assert!(app.explorer.is_some());
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
}

#[test]
fn capital_b_rebases_onto_trunk() {
    let r = stack3("a");
    let mut app = app(&r, Mode::Edit);
    r.g(&["checkout", "-q", "main"]);
    let theirs = r.commit("other.txt", "x\n", "someone else's change");
    r.g(&["checkout", "-q", "a"]);
    app.tick();
    assert!(
        !screen(&mut app).iter().any(|l| l.contains("needs rebase")),
        "trunk moving on does not ask for a rebase"
    );

    keys(&mut app, "R");
    assert_eq!(app.msg, "nothing to restack");
    // B shows the command and what it will replay, and waits for a yes.
    keys(&mut app, "B");
    let s = screen(&mut app);
    let has = |text: &str| s.iter().any(|l| l.contains(text));
    let onto: String = theirs.chars().take(7).collect();
    assert!(has(&format!("git rebase -i --empty=drop --onto {onto} {onto} c")), "{s:#?}");
    assert!(has("with this todo list (3 commits, 3 branches):"), "{s:#?}");
    assert!(
        has(" a") && has("update-ref refs/heads/a") && has("update-ref refs/heads/b"),
        "{s:#?}"
    );
    keys(&mut app, "n");
    assert!(!r.git.is_ancestor(&theirs, "a"), "declined: nothing happened");

    keys(&mut app, "By");
    assert_eq!(app.msg, "done (u to undo)");
    assert_eq!(r.subjects("main..c"), ["a", "b", "c"]);
    assert!(r.git.is_ancestor(&theirs, "a"));
}

#[test]
fn capital_b_does_not_fetch() {
    let r = stack3("a");
    let _origin = r.with_origin();
    // Someone pushes to main; this clone has not fetched it.
    let main_before = r.g(&["rev-parse", "main"]);
    r.g(&["checkout", "-q", "-b", "elsewhere", "main"]);
    let theirs = r.commit("other.txt", "x\n", "pushed by someone else");
    r.g(&["push", "-q", "origin", "elsewhere:main"]);
    r.g(&["checkout", "-q", "a"]);
    r.g(&["branch", "-q", "-D", "elsewhere"]);
    r.g(&["update-ref", "refs/remotes/origin/main", &main_before]); // pushing updated it; undo that

    let mut app = app(&r, Mode::Edit);
    keys(&mut app, "B");
    assert!(app.msg.contains("already on the tip of main"), "{}", app.msg);
    assert_eq!(r.g(&["rev-parse", "main"]), main_before, "B left trunk alone");
    assert_eq!(r.g(&["rev-parse", "origin/main"]), main_before, "and did not fetch");

    // Fetching is its own key; then B has something to do.
    keys(&mut app, "f");
    assert_eq!(r.g(&["rev-parse", "main"]), theirs);
    keys(&mut app, "By");
    assert_eq!(app.msg, "done (u to undo)");
    assert!(r.git.is_ancestor(&theirs, "a"));
    assert_eq!(r.subjects("main..c"), ["a", "b", "c"]);
}

#[test]
fn c_continues_a_stopped_rebase() {
    let r = stack3("b");
    r.g(&["config", "core.editor", "true"]); // accept commit messages as they are
    let mut app = app(&r, Mode::Edit);
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a.txt", "from a\n", "a2");
    app.tick();
    keys(&mut app, "c");
    assert_eq!(app.msg, "no rebase is in progress");

    keys(&mut app, "R");
    assert!(app.msg.contains("press c"), "{}", app.msg);
    assert!(screen(&mut app).iter().any(|l| l.contains("REBASE STOPPED: conflicts in a.txt")));

    // Nothing resolved yet: it stays stopped and says so.
    keys(&mut app, "c");
    assert!(app.view.rebase.is_some());
    assert!(app.msg.contains("still stopped"), "{}", app.msg);

    r.write("a.txt", "resolved\n");
    r.g(&["add", "a.txt"]);
    keys(&mut app, "c");
    assert_eq!(app.msg, "rebase finished");
    assert!(app.view.rebase.is_none());
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "b edits a", "c"]);
    assert_eq!(r.git.current_branch().unwrap(), "a", "back on the branch the restack started from");
}
