//! What the timeline shows: rows built from the stack, git and rebase state.

use crate::forge::{Forge, Merged};
use crate::git::{Git, Graph, Snapshot};
use crate::ops::{LBranch, Layout};
use crate::rebase::{self, Item, RebaseState};
use crate::state::{self, Managed, Stack};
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
    /// Everything above this row needs a restack.
    RestackLine,
    /// The stack does not sit on trunk's tip: it needs a rebase onto trunk.
    RebaseLine,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// Already applied (in a rebase), or merged on the forge: shown gray, not operable.
    Done,
    Stopped,
    Todo,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Label {
    pub name: String,
    pub markers: String,
    pub current: bool,
    /// Exists on a remote: its name is locked.
    pub pushed: bool,
    /// Web address of the branch's pull request, if the forge knows one.
    pub url: Option<String>,
    /// Merged on the forge and no longer in the stack, but its commits are
    /// still here because local trunk does not contain the merge yet.
    pub merged: bool,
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

impl Kind {
    /// A divider, not something to select.
    pub fn is_line(&self) -> bool {
        matches!(self, Kind::RestackLine | Kind::RebaseLine)
    }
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
    /// Who holds the stack's branch list.
    pub managed: Managed,
    /// Raw `git status` output the view was built from, for change detection.
    pub status: String,
    /// Local branches that are done with: merged on the forge and their
    /// upstream branch deleted. With each: whether everything on it is in
    /// trunk (if not, it holds commits that exist nowhere else, as after a
    /// squash merge). The checked-out branch is never listed.
    pub finished: Vec<(String, bool)>,
}

/// What the forge knows about branches, beyond the stack itself.
struct ForgeInfo {
    urls: HashMap<String, String>,
    merged: Vec<Merged>,
}

fn short(sha: &str) -> String {
    sha.chars().take(7).collect()
}

/// A commit by sha: from what was already read, else one git call.
fn commit(git: &Git, snap: &Snapshot, graph: &Graph, sha: &str) -> Commit {
    let known = graph
        .subject(sha)
        .or_else(|| snap.refs.values().find(|(s, _)| s == sha).map(|(_, subject)| subject.as_str()));
    let subject = match known {
        Some(s) => s.to_string(),
        None => git.run(&["log", "-1", "--format=%s", sha]).unwrap_or_default(),
    };
    Commit { sha: sha.into(), subject }
}

/// Commits and tips of every branch, bottom to top.
pub fn layout(stack: &Stack, snap: &Snapshot, graph: &Graph, merged: &[Merged]) -> Layout {
    let branches: Vec<LBranch> = stack
        .branches
        .iter()
        .map(|b| {
            let tip = snap.tip(&b.name).unwrap_or_default().to_string();
            let mut commits: Vec<String> = match b.base.is_empty() {
                true => vec![],
                false => graph.range(&b.base, &tip).into_iter().map(|(sha, ..)| sha.to_string()).collect(),
            };
            commits.reverse();
            LBranch {
                name: b.name.clone(),
                base: b.base.clone(),
                tip,
                commits,
            }
        })
        .collect();

    // What sits between trunk and the bottom branch, bottom to top.
    let bottom_base = stack.branches.first().map(|b| b.base.as_str()).filter(|b| !b.is_empty());
    let mut under: Vec<String> = bottom_base
        .map(|base| graph.range("", base).into_iter().map(|(sha, ..)| sha.to_string()).collect())
        .unwrap_or_default();
    under.reverse();

    // Commits of branches the forge has merged can be under the bottom branch
    // (it still sits on the merged branch) or inside it (it was rebased onto
    // trunk before trunk had the merge). Look at both stretches as one line.
    let line: Vec<&String> = under.iter().chain(branches.first().into_iter().flat_map(|b| &b.commits)).collect();
    let at = |sha: &str| line.iter().position(|c| c.as_str() == sha);
    // Each merged branch covers the stretch from the end of the one below it
    // up to its own tip. If the exact commit that was merged is in there,
    // only that much is covered: what is above it was added locally later.
    let mut tips: Vec<(usize, Option<usize>)> = merged
        .iter()
        .filter_map(|m| {
            let known = [snap.tip(&m.branch), m.last_tip.as_deref(), m.merged_head.as_deref()];
            let tip = known.into_iter().flatten().filter_map(at).max()?;
            Some((tip, m.merged_head.as_deref().and_then(at)))
        })
        .collect();
    tips.sort();
    // By default: what is under the bottom branch is left behind (the stack
    // is replayed from the base that was remembered for the bottom branch),
    // and the bottom branch's own commits are replayed.
    let mut replayed: Vec<bool> = (0..line.len()).map(|i| i >= under.len()).collect();
    let mut from = 0;
    for (tip, merged_head) in tips {
        let covered_to = merged_head.filter(|h| *h >= from).unwrap_or(tip);
        for (i, r) in replayed.iter_mut().enumerate().take(tip + 1).skip(from) {
            *r = i > covered_to;
        }
        from = from.max(tip + 1);
    }
    let picked = |want: bool| {
        line.iter()
            .zip(&replayed)
            .filter(move |(_, r)| **r == want)
            .map(|(c, _)| c.to_string())
    };
    let left_behind: Vec<String> = picked(false).collect();
    let leftovers = picked(true).filter(|c| under.contains(c)).collect();
    Layout {
        leftovers,
        left_behind,
        onto: snap.tip(&stack.trunk).unwrap_or_default().to_string(),
        branches,
    }
}

fn markers(gone: bool, ahead: usize, behind: usize) -> String {
    match (gone, ahead, behind) {
        (true, ..) => "?".into(),
        (_, 0, 0) => String::new(),
        (_, a, 0) => format!("↑{a}"),
        (_, 0, b) => format!("↓{b}"),
        _ => "⇅".into(),
    }
}

fn insert_worktree_rows(snap: &Snapshot, rows: &mut Vec<Row>, at: usize) {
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
    if snap.staged > 0 {
        add(Kind::Staged(snap.staged));
    }
    if snap.unstaged > 0 {
        add(Kind::WorkingCopy(snap.unstaged));
    }
}

/// `notes` is None while rebasing: the working copy then belongs to the rebase rows.
fn stack_rows(
    git: &Git,
    snap: &Snapshot,
    graph: &Graph,
    stack: &Stack,
    layout: &Layout,
    forge: &ForgeInfo,
    notes: Option<&mut Vec<String>>,
) -> Vec<Row> {
    let mut rows = vec![];
    for (i, b) in layout.branches.iter().enumerate().rev() {
        let remote = snap.remote_tip(&b.name);
        let (gone, ahead, behind) = match remote {
            Some(Some(r)) => (false, graph.ahead(&b.tip, r), graph.ahead(r, &b.tip)),
            Some(None) => (true, 0, 0),
            None => (false, 0, 0),
        };
        let label = Label {
            name: b.name.clone(),
            markers: markers(gone, ahead, behind),
            current: snap.branch.as_deref() == Some(&b.name),
            pushed: remote.is_some(),
            gone,
            url: forge.urls.get(&b.name).cloned(),
            merged: false,
        };
        let mut kinds: Vec<Kind> = graph
            .range(&b.base, &b.tip)
            .into_iter()
            .map(|(sha, subject, _)| {
                Kind::Commit(Commit {
                    sha: sha.into(),
                    subject: subject.into(),
                })
            })
            .collect();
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
    // A branch merged on the forge leaves the stack. If local trunk has not
    // caught up, its commits are still in the branch above; label them, so it
    // is clear what they are. They are grayed and cannot be operated on.
    for name in forge.merged.iter().map(|m| &m.branch) {
        let Some(at) = snap
            .tip(name)
            .and_then(|tip| rows.iter().position(|r| r.label.is_none() && r.sha() == Some(tip)))
        else {
            continue;
        };
        rows[at].label = Some(Label {
            name: name.clone(),
            current: snap.branch.as_ref() == Some(name),
            pushed: true,
            merged: true,
            ..Default::default()
        });
        let owner = rows[at].branch;
        for r in rows[at..]
            .iter_mut()
            .take_while(|r| r.branch == owner && r.label.as_ref().is_none_or(|l| l.merged))
        {
            r.phase = Some(Phase::Done);
        }
    }
    // Merged branches that are still around locally, with nothing trunk
    // lacks: finished. They get a gray row of their own just above trunk.
    let floor = rows.len();
    for m in forge.merged.iter().rev().filter(|m| m.in_trunk && snap.tip(&m.branch).is_some()) {
        let shown = rows.iter().any(|r| r.label.as_ref().is_some_and(|l| l.name == m.branch));
        if !shown {
            rows.push(Row {
                label: Some(Label {
                    name: m.branch.clone(),
                    current: snap.branch.as_ref() == Some(&m.branch),
                    pushed: true,
                    merged: true,
                    ..Default::default()
                }),
                phase: Some(Phase::Done),
                ..Row::new(Kind::EmptyBranch)
            });
        }
    }
    let on_trunk = snap.branch.as_deref() == Some(&stack.trunk);
    rows.push(Row {
        label: Some(Label {
            name: stack.trunk.clone(),
            current: on_trunk,
            pushed: true,
            ..Default::default()
        }),
        ..Row::new(Kind::Trunk(commit(git, snap, graph, &layout.onto)))
    });

    // Trunk moving on is no reason to rebase by itself. The stack needs it
    // when it carries what trunk already has: it sits on commits that are not
    // in trunk (what is left of a merged branch that was under it), or
    // commits of a merged branch are still inside it.
    let on_leftovers = layout.branches.first().is_some_and(|b| graph.above_trunk(&b.base));
    let carries_merged = rows[..floor].iter().any(|r| r.label.as_ref().is_some_and(|l| l.merged));
    if layout.behind_trunk() && (on_leftovers || carries_merged) {
        rows.insert(floor, Row::new(Kind::RebaseLine));
    }
    // Restacking replays the lowest stale branch and everything above it.
    if let Some(first) = layout.first_stale() {
        let below = first.checked_sub(1);
        let at = rows.iter().position(|r| r.branch == below).unwrap_or(rows.len());
        rows.insert(at, Row::new(Kind::RestackLine));
    }

    let Some(notes) = notes else { return rows };
    let at = match &snap.branch {
        Some(b) => rows.iter().position(|r| r.label.as_ref().is_some_and(|l| &l.name == b)),
        None => rows.iter().position(|r| r.sha() == Some(&snap.head)),
    };
    match at {
        Some(at) => insert_worktree_rows(snap, &mut rows, at),
        None => notes.push(format!(
            "HEAD ({}) is outside this stack; working copy changes are not shown",
            snap.branch.clone().unwrap_or_else(|| short(&snap.head))
        )),
    }
    rows
}

/// `below` are the rows of the stack as it was; the part under `onto` is shown as is.
fn rebase_rows(git: &Git, snap: &Snapshot, graph: &Graph, rb: &RebaseState, below: Vec<Row>) -> Vec<Row> {
    // Build in application order, then flip so the newest is on top.
    let mut rows: Vec<Row> = vec![];
    let done = rb.done.iter().map(|i| (i, Phase::Done));
    let todo = rb.todo.iter().map(|i| (i, Phase::Todo));
    for (item, phase) in done.chain(todo) {
        match item {
            Item::Commit { cmd, sha, subject } => {
                let subject = if subject.is_empty() {
                    commit(git, snap, graph, sha).subject
                } else {
                    subject.clone()
                };
                let subject = if cmd.starts_with('p') {
                    subject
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
            ..Row::new(Kind::Trunk(commit(git, snap, graph, &rb.onto)))
        }),
        None => {}
    }
    if let Some(at) = rows.iter().position(|r| r.phase == Some(Phase::Stopped)) {
        insert_worktree_rows(snap, &mut rows, at);
    }
    rows
}

pub fn load(git: &Git, forge: &dyn Forge) -> Result<View> {
    // Settle a rebase that tt started and the user finished elsewhere.
    forge.refresh(git);
    let settled = crate::ops::finish_pending(git, forge)?;
    let snap = Snapshot::load(git)?;
    let mut view = View {
        head_branch: snap.branch.clone(),
        status: snap.status.clone(),
        ..Default::default()
    };
    view.notes.extend(settled.map(|m| format!("Last operation: {m}.")));
    view.rebase = rebase::load(git);
    let info = ForgeInfo {
        urls: forge.request_urls(git),
        merged: forge.merged(git),
    };

    let gone = |name: &str| snap.tip(name).is_some() && snap.upstream.contains_key(name) && snap.remote_tip(name) == Some(None);
    view.finished = info
        .merged
        .iter()
        .filter(|m| gone(&m.branch) && snap.branch.as_ref() != Some(&m.branch))
        .map(|m| (m.branch.clone(), m.in_trunk))
        .collect();

    // One `git log` covers the stack's branches, their remote counterparts and HEAD.
    let found = state::find_stack(git, forge, &snap)?;
    let mut tips: Vec<&str> = vec![&snap.head];
    for b in found.iter().flat_map(|f| &f.stack.branches) {
        tips.extend(snap.tip(&b.name));
        tips.extend(snap.remote_tip(&b.name).flatten());
    }
    let trunk_tip = found.as_ref().and_then(|f| snap.tip(&f.stack.trunk)).unwrap_or_default();
    let graph = Graph::load(git, &tips, trunk_tip);

    if let Some(state::Found { mut stack, managed, fresh }) = found {
        let before = stack.clone();
        if view.rebase.is_none() && (state::reconcile(git, &mut stack, &snap, &graph) || fresh) {
            state::save_stack(git, forge, &stack, &before)?;
        }
        view.managed = managed;
        view.stack = (!stack.branches.is_empty()).then_some(stack);
    }

    if let Some(rb) = &view.rebase {
        view.readonly = Some("a rebase is in progress: resolve the conflicts, then press c to continue".into());
        view.notes.push(match rb.conflicts.is_empty() {
            true => "REBASE IN PROGRESS: nothing left to resolve. c continues it.".into(),
            false => format!(
                "REBASE STOPPED: conflicts in {}. Resolve and `git add` them, then c continues.",
                rb.conflicts.join(", ")
            ),
        });
        if state::load_json::<state::PendingOp>(git, "op.json")?.is_some_and(|op| op.stash.is_some()) {
            view.notes
                .push("Your uncommitted changes are stashed; tt restores them when the rebase ends.".into());
        }
        let below = view
            .stack
            .as_ref()
            .map(|s| stack_rows(git, &snap, &graph, s, &layout(s, &snap, &graph, &info.merged), &info, None))
            .unwrap_or_default();
        view.rows = rebase_rows(git, &snap, &graph, rb, below);
        return Ok(view);
    }
    let Some(stack) = &view.stack else {
        view.notes
            .push("No stack here. Check out a branch that is not trunk, or add branches with `tt e`.".into());
        return Ok(view);
    };
    let layout = layout(stack, &snap, &graph, &info.merged);
    view.rows = stack_rows(git, &snap, &graph, stack, &layout, &info, Some(&mut view.notes));
    let has_merge = layout
        .branches
        .iter()
        .any(|b| graph.range(&b.base, &b.tip).iter().any(|(.., parents)| *parents > 1));
    if has_merge {
        view.readonly = Some("the stack contains merge commits; tt shows it read-only".into());
        view.notes.push("Merge commits in this stack: read-only.".into());
    }
    match view.managed {
        Managed::Pending => view.notes.push("Unpublished structure changes: S publishes them, I discards them.".into()),
        Managed::Conflict => view.notes.push(
            "The forge's stack changed while you have unpublished structure changes. Choose in `tt e`: I takes the forge's, S publishes yours."
                .into(),
        ),
        Managed::Own | Managed::Forge => {}
    }
    view.layout = Some(layout);
    Ok(view)
}
