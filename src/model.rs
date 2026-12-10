//! What the timeline shows: rows built from the stack, git and rebase state.

use crate::forge::Forge;
use crate::git::Git;
use crate::ops::{LBranch, Layout};
use crate::rebase::{self, Item, RebaseState};
use crate::state::{self, Stack};
use anyhow::Result;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    WorkingCopy(usize),
    Staged(usize),
    Commit(Commit),
    /// A branch without commits of its own.
    EmptyBranch,
    Trunk(Commit),
    Note(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Done,
    Stopped,
    Todo,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Label {
    pub name: String,
    pub markers: String,
    pub current: bool,
    pub needs_restack: bool,
    /// Exists on a remote: its name is locked.
    pub pushed: bool,
    pub gone: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: Kind,
    pub label: Option<Label>,
    /// Index into `stack.branches` of the branch owning this row.
    pub branch: Option<usize>,
    pub phase: Option<Phase>,
}

impl Row {
    fn new(kind: Kind) -> Row {
        Row {
            kind,
            label: None,
            branch: None,
            phase: None,
        }
    }
    pub fn sha(&self) -> Option<&str> {
        match &self.kind {
            Kind::Commit(c) | Kind::Trunk(c) => Some(&c.sha),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct View {
    pub stack: Option<Stack>,
    pub layout: Option<Layout>,
    pub rows: Vec<Row>,
    pub head_branch: Option<String>,
    pub rebase: Option<RebaseState>,
    /// One-line facts shown above the timeline.
    pub notes: Vec<String>,
    /// Why the stack cannot be modified, if so.
    pub readonly: Option<String>,
}

fn log(git: &Git, range: &str) -> Vec<Commit> {
    git.run(&["log", "--format=%H%x09%s", range])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(sha, subject)| Commit {
            sha: sha.into(),
            subject: subject.into(),
        })
        .collect()
}

fn commit(git: &Git, rev: &str) -> Commit {
    log(git, &format!("{rev}^!")).pop().unwrap_or(Commit {
        sha: rev.into(),
        subject: String::new(),
    })
}

/// Commits and tips of every branch, bottom to top.
pub fn layout(git: &Git, stack: &Stack) -> Layout {
    Layout {
        onto: git.rev(&stack.trunk).unwrap_or_default(),
        branches: stack
            .branches
            .iter()
            .map(|b| {
                let mut commits: Vec<String> = match b.base.is_empty() {
                    true => vec![],
                    false => log(git, &format!("{}..refs/heads/{}", b.base, b.name))
                        .into_iter()
                        .map(|c| c.sha)
                        .collect(),
                };
                commits.reverse();
                LBranch {
                    name: b.name.clone(),
                    base: b.base.clone(),
                    tip: git.branch_tip(&b.name).unwrap_or_default(),
                    commits,
                }
            })
            .collect(),
    }
}

/// Remote state per local branch: (pushed, gone, ahead, behind).
fn remotes(git: &Git) -> HashMap<String, (bool, bool, usize, usize)> {
    let out = git
        .run(&[
            "for-each-ref",
            "--format=%(refname:short)%09%(upstream)%09%(upstream:track)",
            "refs/heads",
        ])
        .unwrap_or_default();
    let mut map = HashMap::new();
    for line in out.lines() {
        let mut f = line.split('\t');
        let (name, upstream, track) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
        // `gh stack` pushes without configuring an upstream, so fall back to origin/<name>.
        let tracked = upstream.starts_with("refs/remotes/");
        let remote = if tracked {
            upstream.to_string()
        } else {
            format!("refs/remotes/origin/{name}")
        };
        let gone = tracked && track.contains("gone");
        let mut info = (tracked, gone, 0, 0);
        if !gone && let Ok(counts) = git.run(&["rev-list", "--left-right", "--count", &format!("refs/heads/{name}...{remote}")]) {
            let mut n = counts.split_whitespace().map(|x| x.parse().unwrap_or(0));
            info = (true, false, n.next().unwrap_or(0), n.next().unwrap_or(0));
        }
        map.insert(name.to_string(), info);
    }
    map
}

fn markers(needs_restack: bool, (_, gone, ahead, behind): (bool, bool, usize, usize)) -> String {
    let mut m = vec![];
    if needs_restack {
        m.push("⟳".to_string());
    }
    match (gone, ahead, behind) {
        (true, ..) => m.push("✗".into()),
        (_, 0, 0) => {}
        (_, a, 0) => m.push(format!("↑{a}")),
        (_, 0, b) => m.push(format!("↓{b}")),
        _ => m.push("⇅".into()),
    }
    m.join(" ")
}

/// (unstaged incl. untracked, staged) file counts.
fn status_counts(git: &Git) -> (usize, usize) {
    let out = git.run(&["status", "--porcelain"]).unwrap_or_default();
    let (mut unstaged, mut staged) = (0, 0);
    for l in out.lines() {
        let b = l.as_bytes();
        if b.len() < 2 {
            continue;
        }
        if b[0] != b' ' && b[0] != b'?' {
            staged += 1;
        }
        if b[1] != b' ' {
            unstaged += 1;
        }
    }
    (unstaged, staged)
}

fn insert_worktree_rows(git: &Git, rows: &mut Vec<Row>, at: usize) {
    let (unstaged, staged) = status_counts(git);
    let branch = rows.get(at).and_then(|r| r.branch);
    let phase = rows.get(at).and_then(|r| r.phase);
    let mut add = |kind| {
        rows.insert(
            at,
            Row {
                kind,
                label: None,
                branch,
                phase,
            },
        )
    };
    if staged > 0 {
        add(Kind::Staged(staged));
    }
    if unstaged > 0 {
        add(Kind::WorkingCopy(unstaged));
    }
}

/// `notes` is None while rebasing: the working copy then belongs to the rebase rows.
fn stack_rows(git: &Git, stack: &Stack, layout: &Layout, head_branch: &Option<String>, notes: Option<&mut Vec<String>>) -> Vec<Row> {
    let remotes = remotes(git);
    let mut rows = vec![];
    for (i, b) in layout.branches.iter().enumerate().rev() {
        let below_tip = if i == 0 { &layout.onto } else { &layout.branches[i - 1].tip };
        let needs_restack = &b.base != below_tip;
        let remote = remotes.get(&b.name).copied().unwrap_or_default();
        let label = Label {
            name: b.name.clone(),
            markers: markers(needs_restack, remote),
            current: head_branch.as_deref() == Some(&b.name),
            needs_restack,
            pushed: remote.0,
            gone: remote.1,
        };
        let mut kinds: Vec<Kind> = log(git, &format!("{}..{}", b.base, b.tip)).into_iter().map(Kind::Commit).collect();
        if b.base.is_empty() || kinds.is_empty() {
            kinds = vec![Kind::EmptyBranch];
        }
        for (n, kind) in kinds.into_iter().enumerate() {
            rows.push(Row {
                kind,
                label: (n == 0).then(|| label.clone()),
                branch: Some(i),
                phase: None,
            });
        }
    }
    let on_trunk = head_branch.as_deref() == Some(&stack.trunk);
    rows.push(Row {
        label: Some(Label {
            name: stack.trunk.clone(),
            current: on_trunk,
            pushed: true,
            ..Default::default()
        }),
        ..Row::new(Kind::Trunk(commit(git, &layout.onto)))
    });

    let Some(notes) = notes else { return rows };
    let head = git.rev("HEAD").unwrap_or_default();
    let at = match head_branch {
        Some(b) => rows.iter().position(|r| r.label.as_ref().is_some_and(|l| &l.name == b)),
        None => rows.iter().position(|r| r.sha() == Some(&head)),
    };
    match at {
        Some(at) => insert_worktree_rows(git, &mut rows, at),
        None => notes.push(format!(
            "HEAD ({}) is outside this stack; working copy changes are not shown",
            head_branch.clone().unwrap_or_else(|| head.chars().take(7).collect())
        )),
    }
    rows
}

/// `below` are the rows of the stack as it was; the part under `onto` is shown as is.
fn rebase_rows(git: &Git, rb: &RebaseState, below: Vec<Row>) -> Vec<Row> {
    // Build in application order, then flip so the newest is on top.
    let mut rows: Vec<Row> = vec![];
    let done = rb.done.iter().map(|i| (i, Phase::Done));
    let todo = rb.todo.iter().map(|i| (i, Phase::Todo));
    for (item, phase) in done.chain(todo) {
        match item {
            Item::Commit { cmd, sha, subject } => {
                // tt's own todo files carry no subjects.
                let subject = if subject.is_empty() {
                    commit(git, sha).subject
                } else {
                    subject.clone()
                };
                let subject = if cmd.starts_with('p') {
                    subject.clone()
                } else {
                    format!("[{cmd}] {subject}")
                };
                rows.push(Row {
                    phase: Some(phase),
                    ..Row::new(Kind::Commit(Commit { sha: sha.clone(), subject }))
                });
            }
            Item::UpdateRef(name) => {
                let label = Some(Label {
                    name: name.clone(),
                    ..Default::default()
                });
                match rows.last_mut() {
                    Some(r) if r.label.is_none() => r.label = label,
                    _ => rows.push(Row {
                        label,
                        phase: Some(phase),
                        ..Row::new(Kind::EmptyBranch)
                    }),
                }
            }
            Item::Other(text) => rows.push(Row {
                phase: Some(phase),
                ..Row::new(Kind::Note(text.clone()))
            }),
        }
    }
    if let (Some(name), Some(top)) = (&rb.branch, rows.last_mut())
        && top.label.is_none()
    {
        top.label = Some(Label {
            name: name.clone(),
            current: true,
            ..Default::default()
        });
    }
    // The last done item is where git stopped. (rebase-apply has no todo files.)
    let stopped = rb.done.len().checked_sub(1).filter(|_| !rows.is_empty());
    if let Some(i) = stopped {
        rows[i].phase = Some(Phase::Stopped);
    }
    rows.reverse();
    match below.iter().position(|r| r.sha() == Some(&rb.onto)) {
        Some(i) => rows.extend(below.into_iter().skip(i)),
        None if !rb.onto.is_empty() => rows.push(Row {
            phase: Some(Phase::Done),
            ..Row::new(Kind::Trunk(commit(git, &rb.onto)))
        }),
        None => {}
    }
    if let Some(at) = rows.iter().position(|r| r.phase == Some(Phase::Stopped)) {
        insert_worktree_rows(git, &mut rows, at);
    }
    rows
}

pub fn load(git: &Git, forge: &dyn Forge) -> Result<View> {
    // Settle a rebase that tt started and the user finished elsewhere.
    let settled = crate::ops::finish_pending(git)?;
    let mut view = View {
        head_branch: git.current_branch(),
        ..Default::default()
    };
    view.notes.extend(settled.map(|m| format!("Last operation: {m}.")));
    view.stack = state::current_stack(git, forge)?;
    view.rebase = rebase::load(git);

    if let Some(rb) = &view.rebase {
        view.readonly = Some("a rebase is in progress; finish it in another terminal".into());
        view.notes.push(match rb.conflicts.is_empty() {
            true => "REBASE IN PROGRESS: run `git rebase --continue` in another terminal".into(),
            false => format!("REBASE STOPPED: conflicts in {}", rb.conflicts.join(", ")),
        });
        let below = view
            .stack
            .as_ref()
            .map(|s| stack_rows(git, s, &layout(git, s), &None, None))
            .unwrap_or_default();
        view.rows = rebase_rows(git, rb, below);
        return Ok(view);
    }
    let Some(stack) = &view.stack else {
        view.notes
            .push("No stack here. Check out a branch that is not trunk, or add branches with `tt e`.".into());
        return Ok(view);
    };
    let layout = layout(git, stack);
    view.rows = stack_rows(git, stack, &layout, &view.head_branch, Some(&mut view.notes));
    if let (Some(first), Some(last)) = (layout.branches.first(), layout.branches.last())
        && git
            .run(&["rev-list", "--merges", "--count", &format!("{}..{}", first.base, last.tip)])
            .is_ok_and(|n| n != "0")
    {
        view.readonly = Some("the stack contains merge commits; tt shows it read-only".into());
        view.notes.push("Merge commits in this stack: read-only.".into());
    }
    if let Some(theirs) = stack.names().iter().find_map(|n| forge.import(git, n).unwrap_or(None))
        && theirs.names() != stack.names()
    {
        view.notes
            .push("The forge's stack has different branches. S publishes tt's, I takes the forge's.".into());
    }
    view.layout = Some(layout);
    Ok(view)
}
