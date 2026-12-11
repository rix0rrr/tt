//! Stacks that `gh stack` manages: tt follows `.git/gh-stack` instead of
//! keeping a copy. These tests write that file by hand; `gh` is never run.
mod common;
use common::Repo;
use tt::forge::{self, Forge};
use tt::model::{self, View};
use tt::ops::{self, Op};
use tt::state::{self, Managed};

/// Write `.git/gh-stack` listing `branches` (name, merged) on trunk `main`.
fn gh_stack(r: &Repo, branches: &[(&str, bool)]) {
    let mut below = r.g(&["rev-parse", "main"]);
    let entries: Vec<String> = branches
        .iter()
        .map(|(name, merged)| {
            let pr = if *merged {
                r#", "pullRequest": {"number": 1, "merged": true}"#
            } else {
                ""
            };
            let entry = format!(r#"{{"branch": "{name}", "base": "{below}"{pr}}}"#);
            // Like gh after a rebase: the next branch sits on the last unmerged one.
            if !merged {
                below = r.g(&["rev-parse", name]);
            }
            entry
        })
        .collect();
    let json = format!(
        r#"{{"schemaVersion": 1, "repository": "", "stacks": [{{"number": 7, "trunk": {{"branch": "main"}}, "branches": [{}]}}]}}"#,
        entries.join(", ")
    );
    std::fs::write(r.path().join(".git/gh-stack"), json).unwrap();
}

fn stack3(on: &str) -> Repo {
    let r = Repo::new();
    for b in ["a", "b", "c"] {
        r.branch(b);
    }
    r.g(&["checkout", "-q", on]);
    r
}

fn github() -> Box<dyn Forge> {
    forge::detect()
}

fn view(r: &Repo) -> View {
    model::load(&r.git, github().as_ref()).unwrap()
}

fn names(v: &View) -> Vec<String> {
    v.stack.as_ref().map(|s| s.names()).unwrap_or_default()
}

fn own_stacks(r: &Repo) -> usize {
    state::load(&r.git).unwrap().stacks.len()
}

fn run(r: &Repo, op: Op) {
    let v = view(r);
    let stack = v.stack.unwrap();
    let plan = ops::plan(&stack, &v.layout.unwrap(), &op).unwrap();
    ops::execute(&r.git, github().as_ref(), &stack, &plan).unwrap();
}

#[test]
fn follows_the_forge_without_keeping_a_copy() {
    let r = stack3("b");
    gh_stack(&r, &[("a", false), ("b", false)]);
    let v = view(&r);
    assert_eq!((names(&v), v.managed), (vec!["a".to_string(), "b".to_string()], Managed::Forge));
    assert_eq!(own_stacks(&r), 0);

    // gh adds a branch and marks one merged: tt shows it on the next load, unasked.
    gh_stack(&r, &[("a", true), ("b", false), ("c", false)]);
    let v = view(&r);
    assert_eq!(names(&v), ["b", "c"]);
    assert!(v.notes.is_empty(), "{:?}", v.notes);
    assert_eq!(own_stacks(&r), 0);

    // From trunk, the forge's only stack is shown.
    r.g(&["checkout", "-q", "main"]);
    assert_eq!(names(&view(&r)), ["b", "c"]);
}

#[test]
fn history_edits_stay_with_the_forge_and_keep_their_bases() {
    let r = stack3("c");
    gh_stack(&r, &[("a", false), ("b", false), ("c", false)]);
    // Moving `b`'s commit up into `c` moves the label only. gh's file still
    // says `c` starts at the old tip of `b`; tt has to remember better.
    let b_commit = r.g(&["rev-parse", "b"]);
    run(&r, Op::MoveCommit { sha: b_commit, up: true });
    let v = view(&r);
    assert_eq!(v.managed, Managed::Forge);
    assert_eq!(own_stacks(&r), 0);
    let layout = v.layout.unwrap();
    assert_eq!(layout.branches[1].commits.len(), 0, "b is empty now");
    assert_eq!(layout.branches[2].commits.len(), 2, "c took the commit");
    assert_eq!(layout.first_stale(), None);
}

#[test]
fn structure_edits_become_an_unpublished_copy_until_the_forge_matches() {
    let r = stack3("c");
    r.commit("c2.txt", "x\n", "c2");
    gh_stack(&r, &[("a", false), ("b", false), ("c", false)]);
    let c1 = r.g(&["rev-parse", "c~1"]);
    run(
        &r,
        Op::AddBranch {
            sha: c1,
            name: "c-1".into(),
        },
    );
    let v = view(&r);
    assert_eq!(
        (names(&v), v.managed),
        (vec!["a".into(), "b".into(), "c-1".into(), "c".into()], Managed::Pending)
    );
    assert!(v.notes.iter().any(|n| n.contains("Unpublished structure changes")));
    assert_eq!(own_stacks(&r), 1);

    // Undoing the edit goes back to following the forge.
    ops::undo(&r.git, github().as_ref()).unwrap();
    assert_eq!(view(&r).managed, Managed::Forge);
    assert_eq!(own_stacks(&r), 0);

    // Redo, then "submit": once gh's list matches, the copy is dropped.
    let c1 = r.g(&["rev-parse", "c~1"]);
    run(
        &r,
        Op::AddBranch {
            sha: c1,
            name: "c-1".into(),
        },
    );
    gh_stack(&r, &[("a", false), ("b", false), ("c-1", false), ("c", false)]);
    let v = view(&r);
    assert_eq!(v.managed, Managed::Forge);
    assert!(v.notes.is_empty());
    assert_eq!(own_stacks(&r), 0);
}

#[test]
fn forge_changing_under_unpublished_changes_is_a_conflict_to_resolve() {
    let r = stack3("b");
    gh_stack(&r, &[("a", false), ("b", false), ("c", false)]);
    run(&r, Op::Remove { name: "c".into() });
    assert_eq!(view(&r).managed, Managed::Pending);

    gh_stack(&r, &[("b", false), ("c", false)]); // e.g. `a` merged and gh dropped it
    let v = view(&r);
    assert_eq!((names(&v), v.managed), (vec!["a".to_string(), "b".to_string()], Managed::Conflict));

    // Keep mine: no longer a conflict, still unpublished.
    state::keep_mine(&r.git, github().as_ref(), v.stack.as_ref().unwrap()).unwrap();
    assert_eq!(view(&r).managed, Managed::Pending);

    // Take theirs.
    let mine = view(&r).stack.unwrap();
    let theirs = github().import(&r.git, "b").unwrap().unwrap();
    state::save_stack(&r.git, github().as_ref(), &theirs, &mine).unwrap();
    let v = view(&r);
    assert_eq!((names(&v), v.managed), (vec!["b".to_string(), "c".to_string()], Managed::Forge));
    assert_eq!(own_stacks(&r), 0);
}

#[test]
fn stale_copies_from_the_old_state_format_are_dropped() {
    let r = stack3("c");
    let old = r.g(&["rev-parse", "main"]);
    // What tt 0.1 left behind: a full copy, including a branch gh has since merged.
    std::fs::create_dir_all(r.path().join(".git/tt")).unwrap();
    let copy = format!(
        r#"{{"version": 1, "stacks": [{{"trunk": "main", "branches": [
            {{"name": "a", "base": "{old}"}}, {{"name": "b", "base": "{old}"}}, {{"name": "c", "base": "{old}"}}]}}]}}"#
    );
    std::fs::write(r.path().join(".git/tt/state.json"), copy).unwrap();
    gh_stack(&r, &[("a", true), ("b", false), ("c", false)]);
    let v = view(&r);
    assert_eq!((names(&v), v.managed), (vec!["b".to_string(), "c".to_string()], Managed::Forge));
    assert_eq!(own_stacks(&r), 0);
}

#[test]
fn the_tui_asks_whose_stack_wins() {
    use ratatui::{buffer::Buffer, layout::Rect};
    use tt::ui::app::{App, Mode, Screen};
    struct NoScreen;
    impl Screen for NoScreen {
        fn suspend(&mut self) {}
        fn resume(&mut self) {}
    }
    let r = stack3("b");
    gh_stack(&r, &[("a", false), ("b", false), ("c", false)]);
    run(&r, Op::Remove { name: "c".into() });
    gh_stack(&r, &[("b", false), ("c", false)]);

    let mut app = App::new(r.git.clone(), github(), Mode::Edit);
    let area = Rect::new(0, 0, 90, 24);
    let mut buf = Buffer::empty(area);
    app.render(area, &mut buf);
    let text: String = (0..24)
        .flat_map(|y| (0..90).map(move |x| (x, y)))
        .map(|p| buf[p].symbol())
        .collect();
    assert!(
        text.contains("The forge's stack changed") && text.contains("y: take the forge's stack"),
        "{text}"
    );

    app.key('y', &mut NoScreen);
    assert_eq!(app.view.managed, Managed::Forge);
    assert_eq!(names(&app.view), ["b", "c"]);
}

#[test]
fn merged_branch_whose_commits_are_still_here_is_shown_grayed() {
    use tt::model::{Kind, Phase};
    let r = stack3("c");
    // `a` was merged on GitHub, but local main was fetched just before.
    gh_stack(&r, &[("a", true), ("b", false), ("c", false)]);
    let v = view(&r);
    assert_eq!(names(&v), ["b", "c"]);
    let labels: Vec<(String, String, bool)> = v
        .rows
        .iter()
        .filter_map(|r| r.label.as_ref())
        .map(|l| (l.name.clone(), l.markers.clone(), l.merged))
        .collect();
    assert_eq!(
        labels,
        [
            ("c".into(), "".into(), false),
            ("b".into(), "".into(), false),
            ("a".into(), "".into(), true),
            ("main".into(), "".into(), false)
        ]
    );
    let a_row = v.rows.iter().find(|r| r.label.as_ref().is_some_and(|l| l.merged)).unwrap();
    assert!(matches!(&a_row.kind, Kind::Commit(c) if c.subject == "a"));
    assert_eq!(a_row.phase, Some(Phase::Done), "grayed, not operable");

    // Once the branch is gone locally (or its commits left the stack), nothing is shown.
    r.g(&["branch", "-D", "a"]);
    assert!(view(&r).rows.iter().all(|r| r.label.as_ref().is_none_or(|l| !l.merged)));
}

#[test]
fn needs_rebase_shows_once_trunk_has_what_a_merged_branch_carried() {
    use tt::model::Kind;
    let needs_rebase = |v: &View| v.rows.iter().any(|r| r.kind == Kind::RebaseLine);
    let r = stack3("c");
    // `a` has a second commit that never made it into its pull request.
    r.g(&["checkout", "-q", "a"]);
    r.commit("extra.txt", "x\n", "a-extra");
    r.g(&["rebase", "-q", "--update-refs", "a", "c"]);
    // The pull request of `a` was squash-merged; gh knows, local main does not yet.
    gh_stack(&r, &[("a", true), ("b", false), ("c", false)]);
    let v = view(&r);
    assert_eq!(names(&v), ["b", "c"]);
    assert!(!needs_rebase(&v), "nothing to rebase onto yet");

    // Trunk catches up (as after a fetch).
    r.g(&["checkout", "-q", "main"]);
    r.commit("a.txt", "a\n", "a (#1)");
    r.g(&["checkout", "-q", "c"]);
    let v = view(&r);
    assert!(needs_rebase(&v));

    let stack = v.stack.unwrap();
    let plan = ops::plan(&stack, &v.layout.unwrap(), &Op::Restack { upto: None, trunk: true }).unwrap();
    ops::execute(&r.git, github().as_ref(), &stack, &plan).unwrap();
    // The merged commit is gone because trunk has it; the one that was never merged stays.
    assert_eq!(r.subjects("main..c"), ["a-extra", "b", "c"]);
    let v = view(&r);
    assert!(!needs_rebase(&v));
    assert!(v.rows.iter().all(|r| r.label.as_ref().is_none_or(|l| !l.merged)));
}

#[test]
fn submit_checks_the_stack_before_planning() {
    use tt::ui::submit;
    let r = stack3("b");
    gh_stack(&r, &[("a", false), ("b", false), ("c", false)]);
    let v = view(&r);
    // Same branches as gh has, and they all have open pull requests: push and submit.
    r.g(&["remote", "add", "origin", "git@github.com:o/r.git"]);
    let steps = |v: &View| submit::plan(&r.git, &OpenPrs, v).map(|p| p.steps.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(steps(&v).unwrap(), ["gh stack push", "gh stack submit"]);
    assert!(submit::describe(&submit::plan(&r.git, &OpenPrs, &v).unwrap())[0].starts_with("Publish this stack?"));

    // A stale stack is refused before anything is planned.
    r.commit("b2.txt", "x\n", "b2");
    let err = steps(&view(&r)).unwrap_err().to_string();
    assert!(err.contains("needs a restack first"), "{err}");

    // So is being on a branch outside the stack.
    r.g(&["rebase", "-q", "--update-refs", "b", "c"]);
    r.g(&["checkout", "-q", "main"]);
    let err = steps(&view(&r)).unwrap_err().to_string();
    assert!(err.contains("check out a branch of the stack"), "{err}");
}

/// The GitHub forge's reading of `.git/gh-stack`, with a plan that needs no network.
struct OpenPrs;
impl Forge for OpenPrs {
    fn import(&self, git: &tt::git::Git, branch: &str) -> anyhow::Result<Option<tt::state::Stack>> {
        github().import(git, branch)
    }
    fn plan_submit(&self, _: &tt::git::Git, _: &tt::state::Stack) -> anyhow::Result<forge::SubmitPlan> {
        let run = |cmd: &str| forge::Step::Run(cmd.split(' ').map(String::from).collect());
        Ok(forge::SubmitPlan {
            steps: vec![run("gh stack push"), run("gh stack submit")],
            ..Default::default()
        })
    }
    fn submit(&self, _: &tt::git::Git, _: &forge::SubmitPlan) -> anyhow::Result<()> {
        unimplemented!()
    }
}
