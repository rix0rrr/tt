mod common;
use common::{NoForge, Repo};
use tt::model::{self, Kind, Phase, View};
use tt::ops::{self, Op, Outcome};

/// main <- a <- b <- c, one commit each, `on` checked out.
fn stack3(on: &str) -> Repo {
    let r = Repo::new();
    for b in ["a", "b", "c"] {
        r.branch(b);
    }
    r.g(&["checkout", "-q", on]);
    r
}

fn view(r: &Repo) -> View {
    model::load(&r.git, &NoForge).unwrap()
}

fn run(r: &Repo, op: Op) -> Outcome {
    let v = view(r);
    let stack = v.stack.unwrap();
    let plan = ops::plan(&stack, &v.layout.unwrap(), &op).unwrap_or_else(|e| panic!("{op:?}: {e}"));
    ops::execute(&r.git, &NoForge, &stack, &plan).unwrap()
}

fn sha_of(r: &Repo, subject: &str) -> String {
    r.g(&["log", "--all", "--format=%H", &format!("--grep=^{subject}$"), "-1"])
}

/// Branches above the "needs restack" line, top first.
fn stale(v: &View) -> Vec<String> {
    let line = v.rows.iter().position(|r| r.kind == Kind::RestackLine).unwrap_or(0);
    v.rows[..line]
        .iter()
        .filter_map(|r| r.label.as_ref())
        .map(|l| l.name.clone())
        .collect()
}

fn needs_rebase(v: &View) -> bool {
    v.rows.iter().any(|r| r.kind == Kind::RebaseLine)
}

fn labels(v: &View) -> Vec<(String, String)> {
    v.rows
        .iter()
        .filter_map(|r| r.label.as_ref())
        .map(|l| (l.name.clone(), l.markers.clone()))
        .collect()
}

#[test]
fn infers_the_stack_from_history_and_shows_worktree_rows_mid_stack() {
    let r = stack3("b");
    r.write("b.txt", "changed\n");
    r.write("new.txt", "x\n");
    r.g(&["add", "new.txt"]);
    let v = view(&r);
    assert_eq!(v.stack.as_ref().unwrap().names(), ["a", "b", "c"]);
    let kinds: Vec<String> = v
        .rows
        .iter()
        .map(|r| match &r.kind {
            Kind::WorkingCopy(n) => format!("wc{n}"),
            Kind::Staged(n) => format!("staged{n}"),
            Kind::Commit(c) | Kind::Trunk(c) => c.subject.clone(),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["c", "wc1", "staged1", "b", "a", "root"]);
    assert!(stale(&v).is_empty());
}

#[test]
fn commit_in_the_middle_marks_upper_branches_and_restack_fixes_them() {
    let r = stack3("a");
    r.commit("a2.txt", "x\n", "a2");
    assert_eq!(stale(&view(&r)), ["c", "b"]);

    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::Done);
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
    assert_eq!(r.subjects("main..b"), ["a", "a2", "b"]);
    assert_eq!(r.git.current_branch().unwrap(), "a", "returns to the original branch");
    assert!(stale(&view(&r)).is_empty());
}

#[test]
fn external_rebase_is_absorbed() {
    let r = stack3("a");
    r.commit("a2.txt", "x\n", "a2");
    view(&r);
    r.g(&["rebase", "-q", "--update-refs", "a", "c"]);
    assert!(stale(&view(&r)).is_empty());
}

#[test]
fn stopped_rebase_is_shown_and_followed_to_the_end() {
    let r = stack3("b");
    view(&r); // tt has seen the stack before it diverges twice
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a.txt", "from a\n", "a2");
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::RebaseStopped);
    // The queue git shows carries the commit titles, not bare ids.
    let queue = std::fs::read_to_string(r.path().join(".git/rebase-merge/git-rebase-todo")).unwrap();
    assert!(queue.lines().any(|l| l.starts_with("pick ") && l.ends_with(" c")), "{queue}");

    let v = view(&r);
    let rb = v.rebase.as_ref().unwrap();
    assert_eq!(rb.conflicts, ["a.txt"]);
    let phases: Vec<(String, Phase)> = v
        .rows
        .iter()
        .filter_map(|r| Some((r.sha()?.to_string(), r.phase?)))
        .map(|(s, p)| (r.g(&["log", "-1", "--format=%s", &s]), p))
        .collect();
    assert_eq!(
        phases,
        [
            ("c".into(), Phase::Todo),
            ("b edits a".into(), Phase::Stopped),
            ("b".into(), Phase::Done)
        ]
    );
    let subjects: Vec<String> = v
        .rows
        .iter()
        .filter_map(|r| match &r.kind {
            Kind::Commit(c) | Kind::Trunk(c) => Some(c.subject.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        subjects,
        ["c", "b edits a", "b", "a2", "a", "root"],
        "queue on top, untouched stack below"
    );
    assert_eq!(
        labels(&v).iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
        ["c", "b", "a", "main"]
    );
    assert!(
        v.rows.iter().any(|r| r.label.as_ref().is_some_and(|l| l.name == "b")),
        "update-ref shows as a label"
    );
    assert!(v.readonly.is_some());

    // The user resolves it in another terminal.
    r.write("a.txt", "resolved\n");
    r.g(&["add", "a.txt"]);
    r.git.run_env(&["rebase", "--continue"], &[("GIT_EDITOR", "true")]).unwrap();
    let v = view(&r);
    assert!(v.rebase.is_none());
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "b edits a", "c"]);
    assert_eq!(r.git.current_branch().unwrap(), "a");
    assert!(stale(&v).is_empty());
}

#[test]
fn aborted_rebase_changes_nothing() {
    let r = stack3("b");
    view(&r); // tt has seen the stack before it diverges twice
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a.txt", "from a\n", "a2");
    let before = r.g(&["rev-parse", "c"]);
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::RebaseStopped);
    r.g(&["rebase", "--abort"]);
    let v = view(&r);
    assert_eq!(r.g(&["rev-parse", "c"]), before);
    assert_eq!(r.git.current_branch().unwrap(), "a");
    assert_eq!(stale(&v), ["c", "b"]);
}

#[test]
fn move_commit_branch_and_label() {
    let r = stack3("a");
    // Across a boundary: only the label moves.
    let c_before = r.g(&["rev-parse", "c"]);
    run(
        &r,
        Op::MoveCommit {
            sha: sha_of(&r, "a"),
            up: true,
        },
    );
    assert_eq!(r.g(&["rev-parse", "c"]), c_before);
    assert_eq!(r.subjects("main..a"), Vec::<String>::new());
    assert_eq!(r.subjects("main..b"), ["a", "b"]);
    assert_eq!(r.git.current_branch().unwrap(), "a");

    // Within a branch: reorder by rebase.
    run(
        &r,
        Op::MoveCommit {
            sha: sha_of(&r, "a"),
            up: true,
        },
    );
    assert_eq!(r.subjects("main..b"), ["b", "a"]);
    assert_eq!(r.subjects("main..c"), ["b", "a", "c"]);

    // Whole branch, including a change of top branch.
    run(
        &r,
        Op::MoveBranch {
            name: "c".into(),
            up: false,
        },
    );
    assert_eq!(view(&r).stack.unwrap().names(), ["a", "c", "b"]);
    assert_eq!(r.subjects("main..c"), ["c"]);
    assert_eq!(r.subjects("main..b"), ["c", "b", "a"]);

    run(
        &r,
        Op::ShiftLabel {
            name: "c".into(),
            up: true,
        },
    );
    assert_eq!(r.subjects("main..c"), ["c", "b"]);
    assert!(stale(&view(&r)).is_empty());
}

#[test]
fn squash_drop_and_add_branch() {
    unsafe { std::env::set_var("GIT_EDITOR", "true") };
    let r = stack3("c");
    r.commit("c2.txt", "x\n", "c2");
    run(
        &r,
        Op::AddBranch {
            sha: sha_of(&r, "c"),
            name: "c-1".into(),
        },
    );
    assert_eq!(view(&r).stack.unwrap().names(), ["a", "b", "c-1", "c"]);
    assert_eq!(r.subjects("b..c-1"), ["c"]);

    run(&r, Op::Squash { sha: sha_of(&r, "c2") });
    assert_eq!(r.subjects("main..c"), ["a", "b", "c"]);
    assert!(r.path().join("c2.txt").exists());
    assert_eq!(
        r.g(&["rev-parse", "c"]),
        r.g(&["rev-parse", "c-1"]),
        "squashed into the lower branch"
    );

    run(&r, Op::Drop { sha: sha_of(&r, "b") });
    assert_eq!(r.subjects("main..c"), ["a", "c"]);
    assert_eq!(r.g(&["rev-parse", "a"]), r.g(&["rev-parse", "b"]), "b is now empty");
    let v = view(&r);
    assert!(v.rows.iter().any(|row| row.kind == Kind::EmptyBranch));
}

#[test]
fn deleted_bottom_branch_is_dropped_by_a_rebase_onto_trunk() {
    let r = stack3("c");
    // As if `a` was squash-merged: trunk has its content, the branch is gone.
    r.g(&["checkout", "-q", "main"]);
    r.commit("a.txt", "a\n", "a (squashed)");
    r.g(&["checkout", "-q", "c"]);
    view(&r);
    run(&r, Op::DeleteGone { name: "a".into() });
    let v = view(&r);
    assert!(stale(&v).is_empty(), "the remaining branches still sit on each other");
    assert!(needs_rebase(&v));
    run(&r, Op::Restack { upto: None, trunk: true });
    assert_eq!(r.subjects("main..c"), ["b", "c"]);
    assert!(!needs_rebase(&view(&r)));
}

#[test]
fn rebase_onto_trunk_starts_at_the_remembered_base() {
    let r = Repo::new();
    r.branch("a");
    r.commit("a.txt", "a\nmore\n", "a: second thought");
    r.branch("b");
    r.branch("c");
    // `a` was squash-merged: one commit on main with both of its changes.
    r.g(&["checkout", "-q", "main"]);
    r.commit("a.txt", "a\nmore\n", "a (squashed)");
    r.g(&["checkout", "-q", "c"]);
    view(&r);
    run(&r, Op::DeleteGone { name: "a".into() });
    let v = view(&r);
    assert!(needs_rebase(&v));
    assert_eq!(
        v.layout.as_ref().unwrap().left_behind.len(),
        2,
        "what was under `b` is listed as left behind"
    );

    // Only `b` and `c` are replayed, from where `b` started. Replaying `a`'s
    // commits onto their own squashed result would conflict.
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: true }), Outcome::Done);
    assert_eq!(r.subjects("main..c"), ["b", "c"]);
    assert_eq!(r.subjects("main..b"), ["b"]);
}

#[test]
fn restack_and_rebase_onto_trunk_are_separate() {
    let r = stack3("a");
    view(&r);
    r.commit("a2.txt", "x\n", "a2"); // b and c are now stale
    r.g(&["checkout", "-q", "main"]);
    let trunk = r.commit("other.txt", "x\n", "someone else's change");
    r.g(&["checkout", "-q", "a"]);
    let v = view(&r);
    assert_eq!(stale(&v), ["c", "b"]);
    assert!(!needs_rebase(&v), "trunk moving on is not, by itself, a reason to rebase");

    // R only puts the branches back on each other. The stack stays where it was.
    run(&r, Op::Restack { upto: None, trunk: false });
    assert_eq!(r.subjects("main~1..c"), ["a", "a2", "b", "c"]);
    assert!(!r.git.is_ancestor(&trunk, "c"), "not moved onto the new trunk");
    let v = view(&r);
    assert!(stale(&v).is_empty());
    let plan = ops::plan(
        v.stack.as_ref().unwrap(),
        v.layout.as_ref().unwrap(),
        &Op::Restack { upto: None, trunk: false },
    );
    assert!(plan.is_err(), "nothing left for R to do");

    // B moves the whole stack onto trunk's tip.
    run(&r, Op::Restack { upto: None, trunk: true });
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
    assert!(r.git.is_ancestor(&trunk, "a"));
    assert!(!needs_rebase(&view(&r)));
}

#[test]
fn undo_restores_refs_and_state() {
    let r = stack3("a");
    let before: Vec<String> = ["a", "b", "c"].iter().map(|b| r.g(&["rev-parse", b])).collect();
    run(
        &r,
        Op::MoveBranch {
            name: "a".into(),
            up: true,
        },
    );
    assert_ne!(r.g(&["rev-parse", "c"]), before[2]);
    ops::undo(&r.git, &NoForge).unwrap();
    let after: Vec<String> = ["a", "b", "c"].iter().map(|b| r.g(&["rev-parse", b])).collect();
    assert_eq!(after, before);
    assert_eq!(view(&r).stack.unwrap().names(), ["a", "b", "c"]);
    assert_eq!(r.git.current_branch().unwrap(), "a");

    let v = view(&r);
    let stack = v.stack.unwrap();
    let rename = ops::plan(
        &stack,
        &v.layout.unwrap(),
        &Op::Rename {
            name: "a".into(),
            to: "b".into(),
        },
    )
    .unwrap();
    assert!(
        ops::execute(&r.git, &NoForge, &stack, &rename).is_err(),
        "cannot rename onto an existing branch"
    );
}

#[test]
fn remote_markers() {
    let r = stack3("c");
    let _origin = r.with_origin();
    r.commit("c2.txt", "x\n", "c2");
    r.g(&["checkout", "-q", "a"]);
    r.g(&["commit", "-q", "--amend", "-m", "a amended"]);
    let l = labels(&view(&r));
    assert_eq!(l[0], ("c".into(), "↑1".into()));
    assert_eq!(l[1], ("b".into(), "".into()));
    assert_eq!(stale(&view(&r)), ["c", "b"]);
    assert_eq!(l[2], ("a".into(), "⇅".into()));
    assert!(view(&r).rows.iter().filter_map(|r| r.label.as_ref()).all(|l| l.pushed));
}

#[test]
fn dirty_tree_blocks_rewrites_but_restack_stashes() {
    let r = stack3("a");
    view(&r);
    r.write("a.txt", "dirty\n");
    let v = view(&r);
    let stack = v.stack.unwrap();
    let plan = ops::plan(
        &stack,
        &v.layout.unwrap(),
        &Op::MoveBranch {
            name: "a".into(),
            up: true,
        },
    )
    .unwrap();
    assert!(
        ops::execute(&r.git, &NoForge, &stack, &plan)
            .unwrap_err()
            .to_string()
            .contains("commit or stash")
    );

    // A restack that stops keeps the changes stashed until the rebase ends.
    r.g(&["checkout", "-q", "a.txt"]);
    r.g(&["checkout", "-q", "b"]);
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a.txt", "from a\n", "a2");
    r.write("root.txt", "dirty\n");
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::RebaseStopped);
    let v = view(&r);
    assert!(v.notes.iter().any(|n| n.contains("stashed")), "{:?}", v.notes);
    r.write("a.txt", "resolved\n");
    r.g(&["add", "a.txt"]);
    r.git.run_env(&["rebase", "--continue"], &[("GIT_EDITOR", "true")]).unwrap();
    view(&r);
    assert_eq!(r.git.current_branch().unwrap(), "a");
    assert_eq!(std::fs::read_to_string(r.path().join("root.txt")).unwrap(), "dirty\n");
    assert_eq!(r.g(&["stash", "list"]), "");
}

#[test]
fn rename_delete_remove_and_add_existing() {
    let r = stack3("c");
    run(
        &r,
        Op::Rename {
            name: "b".into(),
            to: "bee".into(),
        },
    );
    assert_eq!(view(&r).stack.unwrap().names(), ["a", "bee", "c"]);
    assert!(r.git.branch_tip("b").is_none());

    // Deleting hands the commits to the branch above.
    run(&r, Op::Delete { name: "bee".into() });
    assert!(r.git.branch_tip("bee").is_none());
    assert_eq!(view(&r).stack.unwrap().names(), ["a", "c"]);
    assert_eq!(r.subjects("a..c"), ["b", "c"]);
    assert!(stale(&view(&r)).is_empty());

    // Removing keeps the git branch.
    run(&r, Op::Remove { name: "a".into() });
    assert!(r.git.branch_tip("a").is_some());
    let v = view(&r);
    assert_eq!(v.stack.as_ref().unwrap().names(), ["c"]);
    assert_eq!(v.layout.unwrap().branches[0].commits.len(), 3);

    // A branch that is not stacked in git history can still join; it then needs a restack.
    r.g(&["checkout", "-q", "-b", "side", "main"]);
    r.commit("side.txt", "s\n", "side");
    r.g(&["checkout", "-q", "c"]);
    run(
        &r,
        Op::AddExisting {
            name: "side".into(),
            at: 1,
        },
    );
    assert_eq!(stale(&view(&r)), ["side"]);
    run(&r, Op::Restack { upto: None, trunk: false });
    assert_eq!(r.subjects("main..side"), ["a", "b", "c", "side"]);
}

#[test]
fn stash_that_no_longer_applies_is_kept() {
    let r = stack3("b");
    view(&r);
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a2.txt", "x\n", "a2");
    r.write("a.txt", "dirty\n");

    // Landing on `b`, where a.txt changed underneath the uncommitted edit.
    let v = view(&r);
    let stack = v.stack.unwrap();
    let plan = ops::plan(
        &stack,
        &v.layout.unwrap(),
        &Op::Restack {
            upto: Some("b".into()),
            trunk: false,
        },
    )
    .unwrap();
    let err = ops::execute(&r.git, &NoForge, &stack, &plan).unwrap_err().to_string();
    assert!(err.contains("still in `git stash`"), "{err}");
    assert_eq!(r.git.current_branch().unwrap(), "b");
    assert_eq!(
        r.subjects("main..b"),
        ["a", "a2", "b", "b edits a"],
        "the restack itself went through"
    );
    assert_eq!(r.g(&["stash", "list"]).lines().count(), 1, "the changes are not lost");
}

#[test]
fn works_from_a_subdirectory() {
    let r = stack3("a");
    view(&r);
    r.commit("a2.txt", "x\n", "a2");
    std::fs::create_dir_all(r.path().join("deep/er")).unwrap();
    // As when tt is started inside a package of a monorepo.
    let git = tt::git::Git::new(r.path().join("deep/er"));
    assert!(
        !git.common_dir().unwrap().components().any(|c| c.as_os_str() == ".."),
        "paths handed to git must not be relative"
    );

    let v = model::load(&git, &NoForge).unwrap();
    let stack = v.stack.unwrap();
    let plan = ops::plan(&stack, &v.layout.unwrap(), &Op::Restack { upto: None, trunk: false }).unwrap();
    assert_eq!(ops::execute(&git, &NoForge, &stack, &plan).unwrap(), Outcome::Done);
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
}

#[test]
fn relative_start_directory_is_made_absolute() {
    assert!(tt::git::Git::new(".").dir.is_absolute());
}

#[test]
fn edit_runs_an_interactive_rebase_over_the_whole_stack() {
    let r = stack3("b");
    view(&r);
    // The "editor": drop the first commit of the todo list (commit `a`).
    r.g(&["config", "sequence.editor", "sed -i.bak '1s/^pick/drop/'"]);
    assert_eq!(run(&r, Op::Edit), Outcome::Done);
    assert_eq!(r.subjects("main..c"), ["b", "c"]);
    assert_eq!(
        r.g(&["rev-parse", "a"]),
        r.g(&["rev-parse", "main"]),
        "labels followed through --update-refs"
    );
    assert_eq!(r.subjects("main..b"), ["b"]);
    assert_eq!(r.git.current_branch().unwrap(), "b", "back on the branch it started from");
    let v = view(&r);
    assert!(stale(&v).is_empty());
    assert_eq!(v.stack.unwrap().names(), ["a", "b", "c"]);

    ops::undo(&r.git, &NoForge).unwrap();
    assert_eq!(r.subjects("main..c"), ["a", "b", "c"]);
}

#[test]
fn commits_added_to_several_branches_restack_in_one_rebase() {
    let r = stack3("a");
    view(&r); // tt knows the stack
    let a_tip = r.commit("a2.txt", "x\n", "a2");
    r.g(&["checkout", "-q", "b"]);
    r.commit("b2.txt", "x\n", "b2");
    r.g(&["commit", "-q", "--amend", "-m", "b2 amended"]);
    r.g(&["checkout", "-q", "c"]);
    r.commit("c2.txt", "x\n", "c2");
    assert_eq!(stale(&view(&r)), ["c", "b"]);

    let rebases = |r: &Repo| {
        r.g(&["reflog", "--format=%gs"])
            .lines()
            .filter(|l| l.starts_with("rebase (start)"))
            .count()
    };
    let before = rebases(&r);
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::Done);
    assert_eq!(rebases(&r) - before, 1, "one rebase for everything");
    assert_eq!(
        r.subjects("main..c"),
        ["a", "a2", "b", "b2 amended", "c", "c2"],
        "every commit once, none lost, none doubled"
    );
    assert_eq!(r.subjects("main..b"), ["a", "a2", "b", "b2 amended"]);
    assert_eq!(r.g(&["rev-parse", "a"]), a_tip, "the lowest changed branch is not rewritten");
    assert!(stale(&view(&r)).is_empty());
}

#[test]
fn committing_on_a_stale_branch_with_plain_git_is_understood() {
    let r = stack3("a");
    view(&r);
    r.commit("a2.txt", "x\n", "a2"); // b and c are now above the restack line
    // Plain git, not `tt m`: no restack happens on the way.
    r.g(&["checkout", "-q", "c"]);
    r.commit("c2.txt", "x\n", "c2");
    r.write("c2.txt", "work in progress\n");

    let v = view(&r);
    assert_eq!(stale(&v), ["c", "b"]);
    let layout = v.layout.as_ref().unwrap();
    assert_eq!(layout.branches[2].commits.len(), 2, "c owns its old commit and the new one");
    assert_eq!(layout.branches[1].commits.len(), 1, "b is unchanged");
    // The working copy row sits on c, above the line.
    let wc = v.rows.iter().position(|row| matches!(row.kind, Kind::WorkingCopy(_))).unwrap();
    let line = v.rows.iter().position(|row| row.kind == Kind::RestackLine).unwrap();
    assert!(wc < line);

    // Restack: one rebase, everything in order, the uncommitted change comes back.
    assert_eq!(run(&r, Op::Restack { upto: None, trunk: false }), Outcome::Done);
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c", "c2"]);
    assert_eq!(r.git.current_branch().unwrap(), "c");
    assert_eq!(std::fs::read_to_string(r.path().join("c2.txt")).unwrap(), "work in progress\n");
    assert!(stale(&view(&r)).is_empty());
}

#[test]
fn restack_from_the_command_line() {
    use tt::ui::cli::{self, Restacked};
    let r = stack3("a");
    view(&r);
    assert_eq!(cli::restack(&r.git, &NoForge).unwrap(), Restacked::Nothing);
    r.commit("a2.txt", "x\n", "a2");
    assert_eq!(cli::restack(&r.git, &NoForge).unwrap(), Restacked::Done);
    assert_eq!(r.subjects("main..c"), ["a", "a2", "b", "c"]);
    assert_eq!(r.git.current_branch().unwrap(), "a");

    // A conflict leaves the rebase stopped, and says so.
    r.g(&["checkout", "-q", "b"]);
    r.commit("a.txt", "from b\n", "b edits a");
    r.g(&["checkout", "-q", "a"]);
    r.commit("a.txt", "from a\n", "a3");
    assert_eq!(cli::restack(&r.git, &NoForge).unwrap(), Restacked::Stopped);
    let err = cli::restack(&r.git, &NoForge).unwrap_err().to_string();
    assert!(err.contains("a rebase is in progress"), "{err}");
}
