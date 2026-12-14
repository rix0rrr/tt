//! Stack operations: pure planning (`plan`) and the one executor (`execute`).

use crate::forge::Forge;
use crate::git::Git;
use crate::state::{self, Branch, PendingOp, Stack, Undo};
use anyhow::{Context, Result, bail};
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Default)]
pub struct LBranch {
    pub name: String,
    pub base: String,
    pub tip: String,
    /// Commits `base..tip`, bottom to top.
    pub commits: Vec<String>,
}

/// The stack as it is in git right now.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Layout {
    /// Tip of trunk.
    pub onto: String,
    pub branches: Vec<LBranch>,
    /// Commits under the bottom branch that a rebase onto trunk replays all
    /// the same: they were added to a merged branch after the commit that
    /// was merged, so trunk cannot have them. Bottom to top. Usually empty.
    pub leftovers: Vec<String>,
    /// Commits a rebase onto trunk leaves behind, bottom to top: everything
    /// else under the bottom branch (the branches that were there are merged
    /// or removed; the stack is replayed from the bottom branch's base), and
    /// commits of merged branches inside the bottom branch.
    pub left_behind: Vec<String>,
}

impl Layout {
    /// Lowest branch that does not sit on the tip of the branch below it.
    /// The bottom branch is never stale in this sense: where it sits relative
    /// to trunk is a separate question (`behind_trunk`).
    pub fn first_stale(&self) -> Option<usize> {
        (1..self.branches.len()).find(|&i| self.branches[i].base != self.branches[i - 1].tip)
    }

    /// The bottom branch does not sit on trunk's tip: trunk has moved on, or a
    /// merged branch below it was removed.
    pub fn behind_trunk(&self) -> bool {
        self.branches.first().is_some_and(|b| b.base != self.onto)
    }

    /// What the bottom branch sits on. Operations keep the stack there; only
    /// a rebase onto trunk moves it.
    fn floor(&self) -> String {
        self.branches.first().map_or(self.onto.clone(), |b| b.base.clone())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// Replay stale branches onto their parents: all of them, or only up to and
    /// including `upto`, which is then checked out. With `trunk`, the whole
    /// stack is first moved onto trunk's tip.
    Restack {
        upto: Option<String>,
        trunk: bool,
    },
    MoveCommit {
        sha: String,
        up: bool,
    },
    MoveBranch {
        name: String,
        up: bool,
    },
    ShiftLabel {
        name: String,
        up: bool,
    },
    Squash {
        sha: String,
    },
    Reword {
        sha: String,
    },
    Drop {
        sha: String,
    },
    AddBranch {
        sha: String,
        name: String,
    },
    /// Put an existing branch into the stack at index `at`.
    AddExisting {
        name: String,
        at: usize,
    },
    /// Take a branch out of the stack; the branch above absorbs its commits.
    Remove {
        name: String,
    },
    /// Delete the git branch; the branch above absorbs its commits.
    Delete {
        name: String,
    },
    /// Delete a branch that was merged upstream; restack will drop its commits.
    DeleteGone {
        name: String,
    },
    Rename {
        name: String,
        to: String,
    },
    /// Hand the whole stack to `git rebase -i --update-refs` in the user's editor.
    Edit,
}

impl Op {
    /// The commit the operation is about, if it is about one.
    pub fn sha_mut(&mut self) -> Option<&mut String> {
        match self {
            Op::MoveCommit { sha, .. } | Op::Squash { sha } | Op::Reword { sha } | Op::Drop { sha } | Op::AddBranch { sha, .. } => {
                Some(sha)
            }
            _ => None,
        }
    }
}

impl Layout {
    /// Where a commit is: (branch name, index among the branch's commits).
    pub fn position(&self, sha: &str) -> Option<(String, usize)> {
        self.branches
            .iter()
            .find_map(|b| Some((b.name.clone(), b.commits.iter().position(|c| c == sha)?)))
    }

    pub fn at(&self, (branch, index): &(String, usize)) -> Option<&String> {
        self.branches.iter().find(|b| &b.name == branch)?.commits.get(*index)
    }
}

/// The message `plan` fails with when the stale part of the stack is in the way.
pub const RESTACK_FIRST: &str = "restack first (R)";

/// The operation cannot run until the stack has been restacked. (Operations
/// that only touch branches below the restack line do not need that.)
pub fn needs_restack_first(stack: &Stack, layout: &Layout, op: &Op) -> bool {
    plan(stack, layout, op).is_err_and(|e| e.to_string() == RESTACK_FIRST)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RebasePlan {
    pub onto: String,
    /// The branch git rebases; all others move through `update-ref` lines.
    pub branch: String,
    /// The todo list tt wrote. Empty: git writes its own with `--update-refs`
    /// and the user edits it.
    pub todo: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Plan {
    /// Branch and its new sha; None deletes the branch.
    pub refs: Vec<(String, Option<String>)>,
    pub rename: Option<(String, String)>,
    pub rebase: Option<RebasePlan>,
    /// State once the plan has run. An empty base is filled in by reconcile.
    pub stack: Stack,
    /// git will open the user's editor.
    pub interactive: bool,
    /// Branch to end on instead of the one checked out before.
    pub checkout: Option<String>,
    /// Stash uncommitted changes around the operation instead of refusing.
    pub autostash: bool,
}

/// Branch name and its (todo command, sha) lines, bottom to top.
type Seq = Vec<(String, Vec<(&'static str, String)>)>;

fn find(seq: &Seq, sha: &str) -> Result<(usize, usize)> {
    seq.iter()
        .enumerate()
        .find_map(|(bi, (_, cs))| cs.iter().position(|(_, s)| s == sha).map(|ci| (bi, ci)))
        .context("that commit is not in the stack")
}

fn branch_index(seq: &Seq, name: &str) -> Result<usize> {
    seq.iter().position(|(n, _)| n == name).context("that branch is not in the stack")
}

/// Turn the wanted sequence into ref updates (same commits, labels moved) or one rebase.
fn emit(stack: &Stack, layout: &Layout, new: Seq, interactive: bool) -> Plan {
    let old_flat: Vec<&String> = layout.branches.iter().flat_map(|b| &b.commits).collect();
    let new_flat: Vec<&String> = new.iter().flat_map(|(_, cs)| cs.iter().map(|(_, s)| s)).collect();
    let special = new.iter().any(|(_, cs)| cs.iter().any(|(c, _)| *c != "pick"));
    let old_tip = |name: &str| layout.branches.iter().find(|b| b.name == name).map(|b| b.tip.clone());
    let mut plan = Plan {
        stack: Stack {
            trunk: stack.trunk.clone(),
            branches: vec![],
        },
        interactive,
        ..Default::default()
    };

    if old_flat == new_flat && !special {
        let mut below = layout.floor();
        for (name, cs) in &new {
            let tip = cs.last().map(|(_, s)| s.clone()).unwrap_or(below.clone());
            if old_tip(name).as_ref() != Some(&tip) {
                plan.refs.push((name.clone(), Some(tip.clone())));
            }
            plan.stack.branches.push(Branch {
                name: name.clone(),
                base: below,
            });
            below = tip;
        }
        return plan;
    }

    // Everything below the first changed branch stays as it is.
    let unchanged = |i: usize| {
        layout.branches.get(i).is_some_and(|o| {
            o.name == new[i].0 && new[i].1.iter().all(|(c, _)| *c == "pick") && new[i].1.iter().map(|(_, s)| s).eq(o.commits.iter())
        })
    };
    let first = (0..new.len()).find(|&i| !unchanged(i)).unwrap_or(0);
    let onto = if first == 0 {
        layout.floor()
    } else {
        layout.branches[first - 1].tip.clone()
    };
    let mut todo = String::new();
    for (i, (name, cs)) in new.iter().enumerate() {
        if i < first {
            plan.stack.branches.push(stack.branches[i].clone());
            continue;
        }
        plan.stack.branches.push(Branch {
            name: name.clone(),
            base: String::new(),
        });
        for (cmd, sha) in cs {
            todo += &format!("{cmd} {sha}\n");
        }
        if i + 1 < new.len() {
            todo += &format!("update-ref refs/heads/{name}\n");
        }
    }
    if new[first..].iter().all(|(_, cs)| cs.is_empty()) {
        // Nothing left to replay: the branches simply collapse onto `onto`.
        plan.refs = new[first..].iter().map(|(n, _)| (n.clone(), Some(onto.clone()))).collect();
        return plan;
    }
    plan.rebase = Some(RebasePlan {
        onto,
        branch: new.last().unwrap().0.clone(),
        todo,
    });
    plan
}

pub fn plan(stack: &Stack, layout: &Layout, op: &Op) -> Result<Plan> {
    let mut seq: Seq = layout
        .branches
        .iter()
        .map(|b| (b.name.clone(), b.commits.iter().map(|c| ("pick", c.clone())).collect()))
        .collect();
    let n = seq.len();
    let state_only = |f: &dyn Fn(&mut Stack) -> Result<()>| -> Result<Plan> {
        let mut s = stack.clone();
        f(&mut s)?;
        Ok(Plan {
            stack: s,
            ..Default::default()
        })
    };
    // Hand the removed branch's commits to the branch above it.
    let absorb = |s: &mut Stack, name: &str| -> Result<()> {
        let i = s.index_of(name).context("that branch is not in the stack")?;
        let removed = s.branches.remove(i);
        if let Some(above) = s.branches.get_mut(i) {
            above.base = removed.base;
        }
        Ok(())
    };

    match op {
        Op::AddExisting { name, at } => {
            return state_only(&|s| {
                if s.index_of(name).is_some() || name == &s.trunk {
                    bail!("{name} is already in the stack");
                }
                s.branches.insert(
                    (*at).min(s.branches.len()),
                    Branch {
                        name: name.clone(),
                        base: String::new(),
                    },
                );
                Ok(())
            });
        }
        Op::Remove { name } => return state_only(&|s| absorb(s, name)),
        Op::Delete { name } => {
            let mut p = state_only(&|s| absorb(s, name))?;
            p.refs.push((name.clone(), None));
            return Ok(p);
        }
        Op::DeleteGone { name } => {
            let mut p = state_only(&|s| {
                s.branches.retain(|b| &b.name != name);
                Ok(())
            })?;
            p.refs.push((name.clone(), None));
            return Ok(p);
        }
        Op::Rename { name, to } => {
            let mut p = state_only(&|s| {
                let i = s.index_of(name).context("that branch is not in the stack")?;
                s.branches[i].name = to.clone();
                Ok(())
            })?;
            p.rename = Some((name.clone(), to.clone()));
            return Ok(p);
        }
        Op::Restack { upto, trunk } => {
            let first = match (*trunk && layout.behind_trunk(), layout.first_stale()) {
                (true, _) => 0,
                (false, Some(first)) => first,
                (false, None) if *trunk => bail!("already on the tip of {} and restacked", stack.trunk),
                (false, None) => bail!("nothing to restack"),
            };
            let end = match upto {
                Some(name) => branch_index(&seq, name)? + 1,
                None => n,
            };
            if end <= first {
                bail!("that branch does not need a restack");
            }
            // Replay each branch's own commits; stale history below them is left
            // behind. Branches from `end` up keep their base and stay stale.
            let onto = if first == 0 {
                layout.onto.clone()
            } else {
                layout.branches[first - 1].tip.clone()
            };
            let mut p = Plan {
                stack: stack.clone(),
                checkout: upto.clone(),
                autostash: true,
                ..Default::default()
            };
            let mut todo = String::new();
            if *trunk && first == 0 {
                // Moving onto trunk: the stack is replayed from the bottom
                // branch's base, so what is under it stays behind. The
                // exception is `leftovers` (see `Layout`).
                layout.leftovers.iter().for_each(|sha| todo += &format!("pick {sha}\n"));
            }
            // Merged commits can also sit inside the bottom branch.
            let stays_behind = |sha: &String| *trunk && first == 0 && layout.left_behind.contains(sha);
            for (i, (name, cs)) in seq.iter().enumerate().take(end).skip(first) {
                p.stack.branches[i].base = String::new();
                cs.iter()
                    .filter(|(_, sha)| !stays_behind(sha))
                    .for_each(|(_, sha)| todo += &format!("pick {sha}\n"));
                if i + 1 < end {
                    todo += &format!("update-ref refs/heads/{name}\n");
                }
            }
            if todo.lines().any(|l| l.starts_with("pick")) {
                p.rebase = Some(RebasePlan {
                    onto,
                    branch: seq[end - 1].0.clone(),
                    todo,
                });
            } else {
                p.refs = seq[first..end].iter().map(|(name, _)| (name.clone(), Some(onto.clone()))).collect();
            }
            return Ok(p);
        }
        _ => {}
    }

    if let Op::Edit = op {
        if layout.first_stale().is_some() {
            bail!(RESTACK_FIRST);
        }
        let (bottom, top) = (
            layout.branches.first().context("there is no stack")?,
            layout.branches.last().unwrap(),
        );
        // History may come out any way the user likes: let reconcile find the bases.
        let branches = stack
            .branches
            .iter()
            .map(|b| Branch {
                name: b.name.clone(),
                base: String::new(),
            })
            .collect();
        return Ok(Plan {
            rebase: Some(RebasePlan {
                onto: bottom.base.clone(),
                branch: top.name.clone(),
                todo: String::new(),
            }),
            stack: Stack {
                trunk: stack.trunk.clone(),
                branches,
            },
            interactive: true,
            ..Default::default()
        });
    }
    if let Some(first) = layout.first_stale() {
        // Below the restack line the stack is in order. An operation that
        // stays there can run as it is; the stale branches are left alone.
        let lower_stack = Stack {
            trunk: stack.trunk.clone(),
            branches: stack.branches[..first].to_vec(),
        };
        let lower_layout = Layout {
            onto: layout.onto.clone(),
            branches: layout.branches[..first].to_vec(),
            leftovers: layout.leftovers.clone(),
            left_behind: layout.left_behind.clone(),
        };
        let Ok(mut p) = plan(&lower_stack, &lower_layout, op) else {
            bail!(RESTACK_FIRST);
        };
        p.stack.branches.extend(stack.branches[first..].iter().cloned());
        return Ok(p);
    }
    let mut interactive = false;
    match op {
        Op::MoveCommit { sha, up } => {
            let (bi, ci) = find(&seq, sha)?;
            let len = seq[bi].1.len();
            match *up {
                true if ci + 1 < len => seq[bi].1.swap(ci, ci + 1),
                true if bi + 1 < n => {
                    let c = seq[bi].1.pop().unwrap();
                    seq[bi + 1].1.insert(0, c);
                }
                true => bail!("already at the top"),
                false if ci > 0 => seq[bi].1.swap(ci, ci - 1),
                false if bi > 0 => {
                    let c = seq[bi].1.remove(0);
                    seq[bi - 1].1.push(c);
                }
                false => bail!("already at the bottom"),
            }
        }
        Op::ShiftLabel { name, up } => {
            let bi = branch_index(&seq, name)?;
            if bi + 1 == n {
                bail!("the top branch's label cannot move: commits would be left without a branch");
            }
            if *up {
                if seq[bi + 1].1.is_empty() {
                    bail!("no commit above to take");
                }
                let c = seq[bi + 1].1.remove(0);
                seq[bi].1.push(c);
            } else {
                let c = seq[bi].1.pop().context("the branch has no commits to give")?;
                seq[bi + 1].1.insert(0, c);
            }
        }
        Op::MoveBranch { name, up } => {
            let bi = branch_index(&seq, name)?;
            match *up {
                true if bi + 1 < n => seq.swap(bi, bi + 1),
                true => bail!("already at the top"),
                false if bi > 0 => seq.swap(bi, bi - 1),
                false => bail!("already at the bottom"),
            }
        }
        Op::Squash { sha } => {
            let (bi, ci) = find(&seq, sha)?;
            interactive = true;
            if ci > 0 {
                seq[bi].1[ci].0 = "squash";
            } else {
                // The commit below belongs to a lower branch: the result lands there.
                let target = (0..bi)
                    .rev()
                    .find(|&j| !seq[j].1.is_empty())
                    .context("there is no commit below to squash into")?;
                let (_, sha) = seq[bi].1.remove(0);
                seq[target].1.push(("squash", sha));
            }
        }
        Op::Reword { sha } => {
            let (bi, ci) = find(&seq, sha)?;
            seq[bi].1[ci].0 = "reword";
            interactive = true;
        }
        Op::Drop { sha } => {
            let (bi, ci) = find(&seq, sha)?;
            seq[bi].1.remove(ci);
        }
        Op::AddBranch { sha, name } => {
            if stack.index_of(name).is_some() || name == &stack.trunk {
                bail!("{name} is already in the stack");
            }
            let (bi, ci) = find(&seq, sha)?;
            if ci + 1 == seq[bi].1.len() {
                bail!("that commit already carries the branch {}", seq[bi].0);
            }
            let lower: Vec<_> = seq[bi].1.drain(..=ci).collect();
            seq.insert(bi, (name.clone(), lower));
        }
        Op::Edit
        | Op::Restack { .. }
        | Op::AddExisting { .. }
        | Op::Remove { .. }
        | Op::Delete { .. }
        | Op::DeleteGone { .. }
        | Op::Rename { .. } => {
            unreachable!("handled above")
        }
    }
    Ok(emit(stack, layout, seq, interactive))
}

/// `<stem>-<n>` with the smallest free n, where stem is `current` without a trailing counter.
pub fn suggest_name(current: &str, existing: &[String]) -> String {
    let stem = match current.rsplit_once('-') {
        Some((s, digits)) if !s.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => s,
        _ => current,
    };
    (1..).map(|n| format!("{stem}-{n}")).find(|c| !existing.contains(c)).unwrap()
}

/// `update-ref` in rebase todo lists arrived in git 2.38.
fn supports_update_ref(version: &str) -> bool {
    let mut n = version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .map(|p| p.parse::<u32>().unwrap_or(0));
    (n.next().unwrap_or(0), n.next().unwrap_or(0)) >= (2, 38)
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Done,
    /// git stopped (conflict); the user finishes the rebase elsewhere.
    RebaseStopped,
}

/// Run a plan. `prev` is the stack before the operation.
pub fn execute(git: &Git, forge: &dyn Forge, prev: &Stack, plan: &Plan) -> Result<Outcome> {
    if git.rebase_dir().is_some() {
        bail!("a rebase is in progress; finish it first");
    }
    if plan.rebase.is_some() && !supports_update_ref(&git.run(&["--version"])?) {
        bail!("tt needs git 2.38 or newer to rewrite a stack");
    }
    let current = git.current_branch();
    let is_current = |name: &String| current.as_ref() == Some(name);
    if plan.refs.iter().any(|(n, sha)| sha.is_none() && is_current(n)) {
        bail!("check out another branch before deleting this one");
    }
    let moves_current = plan.refs.iter().any(|(n, _)| is_current(n));
    let dirty = (plan.rebase.is_some() || moves_current) && !git.is_clean();
    if dirty && !plan.autostash {
        bail!("commit or stash your changes first");
    }
    if let Some((_, to)) = &plan.rename
        && (!git.ok(&["check-ref-format", "--branch", to]) || git.branch_tip(to).is_some())
    {
        bail!("{to} is not a free, valid branch name");
    }
    for (name, sha) in &plan.refs {
        if sha.is_some() && !git.ok(&["check-ref-format", "--branch", name]) {
            bail!("{name} is not a valid branch name");
        }
        if sha.is_some() && prev.index_of(name).is_none() && git.branch_tip(name).is_some() {
            bail!("a branch named {name} already exists");
        }
    }

    // Uncommitted changes ride along in a stash and come back at the end.
    let stash = match dirty {
        true => {
            git.run(&["stash", "push", "--quiet", "-m", "tt: uncommitted changes during restack"])?;
            Some(git.run(&["rev-parse", "refs/stash"])?)
        }
        false => None,
    };
    let result = apply(git, forge, prev, plan, current, &stash);
    // If it failed before the rebase took over, the stash is still ours to restore.
    if let (Err(_), Some(sha)) = (&result, &stash)
        && state::load_json::<PendingOp>(git, "op.json")?.is_none()
    {
        pop_stash(git, sha);
    }
    result
}

const STASH_CONFLICT: &str = "your uncommitted changes did not apply cleanly; they are still in `git stash`";

/// Restore a stash made by tt, wherever it now is in the stash list.
/// False if it did not apply cleanly; git then keeps it in the list.
fn pop_stash(git: &Git, sha: &str) -> bool {
    let list = git.run(&["stash", "list", "--format=%H"]).unwrap_or_default();
    let Some(i) = list.lines().position(|l| l == sha) else {
        return true;
    };
    let entry = format!("stash@{{{i}}}");
    // With the index if possible, so staged changes stay staged.
    git.ok(&["stash", "pop", "--quiet", "--index", &entry]) || git.ok(&["stash", "pop", "--quiet", &entry])
}

fn apply(git: &Git, forge: &dyn Forge, prev: &Stack, plan: &Plan, current: Option<String>, stash: &Option<String>) -> Result<Outcome> {
    let moves_current = plan.refs.iter().any(|(n, _)| current.as_ref() == Some(n));
    // Snapshot every branch this plan can touch.
    let mut names = prev.names();
    names.extend(plan.stack.names());
    names.extend(plan.refs.iter().map(|(n, _)| n.clone()));
    names.extend(plan.rename.iter().flat_map(|(a, b)| [a.clone(), b.clone()]));
    names.sort();
    names.dedup();
    // One git call for all of them: a call per branch is what made operations
    // on a tall stack slow.
    let tips: HashMap<String, String> = git
        .run(&["for-each-ref", "--format=%(refname:short)%09%(objectname)", "refs/heads"])?
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(name, sha)| (name.to_string(), sha.to_string()))
        .collect();
    let refs = names
        .into_iter()
        .map(|n| (tips.get(&n).cloned().unwrap_or_default(), n))
        .map(|(sha, n)| (n, sha))
        .collect();
    state::save_json(
        git,
        "undo.json",
        &Undo {
            refs,
            head: current.clone(),
            stack: prev.clone(),
        },
    )?;

    if moves_current {
        git.run(&["checkout", "--quiet", "--detach"])?;
    }
    for (name, sha) in &plan.refs {
        match sha {
            Some(sha) => git.run(&["update-ref", &format!("refs/heads/{name}"), sha])?,
            None => git.run(&["branch", "-D", name])?,
        };
    }
    if let (true, Some(c)) = (moves_current, &current) {
        git.run(&["checkout", "--quiet", c])?;
    }
    if let Some((from, to)) = &plan.rename {
        git.run(&["branch", "-m", from, to])?;
    }

    let Some(rb) = &plan.rebase else {
        state::save_stack(git, forge, &plan.stack, prev)?;
        if let Some(b) = &plan.checkout {
            git.run(&["checkout", "--quiet", b])?;
        }
        if stash.as_ref().is_some_and(|sha| !pop_stash(git, sha)) {
            bail!("done, but {STASH_CONFLICT}");
        }
        return Ok(Outcome::Done);
    };
    let todo = git.common_dir()?.join("tt").join("todo");
    if !rb.todo.is_empty() {
        // Add subjects, so the queue reads well in `git status` and in tt's
        // rebase view. One git call for all commits, not one each.
        let commits: Vec<&str> = rb
            .todo
            .lines()
            .filter_map(|l| l.split_once(' '))
            .filter(|(cmd, _)| *cmd != "update-ref")
            .map(|(_, sha)| sha)
            .collect();
        let listing = git
            .run(&[&["log", "--no-walk=unsorted", "--format=%H%x09%s"][..], &commits[..]].concat())
            .unwrap_or_default();
        let subjects: HashMap<&str, &str> = listing.lines().filter_map(|l| l.split_once('\t')).collect();
        let mut annotated = String::new();
        for l in rb.todo.lines() {
            let subject = l.split_once(' ').and_then(|(_, sha)| subjects.get(sha)).copied().unwrap_or("");
            annotated += &format!("{l} {subject}\n").replace(" \n", "\n");
        }
        std::fs::write(&todo, annotated)?;
    }
    state::save_json(
        git,
        "op.json",
        &PendingOp {
            original_branch: current,
            on_success: plan.checkout.clone(),
            stash: stash.clone(),
            rebased_tip_before: git.branch_tip(&rb.branch).unwrap_or_default(),
            rebased_branch: rb.branch.clone(),
            prev: prev.clone(),
            next: plan.stack.clone(),
        },
    )?;
    // git appends the todo file's path to this command.
    let editor = format!("cp '{}'", todo.display().to_string().replace('\'', r"'\''"));
    // `--empty=drop`: a commit whose change trunk already has (a squash-merged
    // branch being replayed) is left out. Interactive rebases stop on those
    // by default.
    let args = ["rebase", "-i", "--empty=drop", "--onto", &rb.onto, &rb.onto, &rb.branch];
    let sequence = ("GIT_SEQUENCE_EDITOR", editor.as_str());
    let (ok, err) = if rb.todo.is_empty() {
        // The user's own editor, on git's own todo list for the whole stack.
        // Start from the top branch: `--update-refs` leaves out a branch that
        // is checked out when the list is written, and it must not be one
        // from the middle of the stack.
        git.run(&["checkout", "--quiet", &rb.branch])?;
        (
            git.interactive(&["rebase", "-i", "--update-refs", "--onto", &rb.onto, &rb.onto], &[])?,
            String::new(),
        )
    } else if plan.interactive {
        (git.interactive(&args, &[sequence])?, String::new())
    } else {
        git.visible(&args, &[sequence, ("GIT_EDITOR", "true")])?
    };
    let failure = (!ok).then(|| {
        let reason = err.lines().find(|l| l.starts_with("error") || l.starts_with("fatal"));
        reason.unwrap_or("git rebase failed").to_string()
    });
    if git.rebase_dir().is_some() {
        return Ok(Outcome::RebaseStopped);
    }
    let stash_ok = settle(git, forge)?.is_none_or(|(_, stash_ok)| stash_ok);
    match (failure, stash_ok) {
        (Some(msg), _) => bail!(msg),
        (None, false) => bail!("done, but {STASH_CONFLICT}"),
        (None, true) => Ok(Outcome::Done),
    }
}

/// Settle a tt-initiated rebase once git is done with it: save the state,
/// go to the right branch, restore stashed changes.
/// Returns (aborted, stash restored cleanly), or None if there was nothing to settle.
fn settle(git: &Git, forge: &dyn Forge) -> Result<Option<(bool, bool)>> {
    if git.rebase_dir().is_some() {
        return Ok(None);
    }
    let Some(op) = state::load_json::<PendingOp>(git, "op.json")? else {
        return Ok(None);
    };
    let aborted = git.branch_tip(&op.rebased_branch).unwrap_or_default() == op.rebased_tip_before;
    if !aborted {
        state::save_stack(git, forge, &op.next, &op.prev)?;
    }
    let land_on = match (&op.on_success, aborted) {
        (Some(b), false) => Some(b),
        _ => op.original_branch.as_ref(),
    };
    if let Some(b) = land_on
        && git.current_branch().as_ref() != Some(b)
        && git.branch_tip(b).is_some()
    {
        // Best effort: uncommitted changes made since may be in the way.
        let _ = git.run(&["checkout", "--quiet", b]);
    }
    let stash_ok = op.stash.as_ref().is_none_or(|sha| pop_stash(git, sha));
    state::remove(git, "op.json");
    state::remove(git, "todo");
    Ok(Some((aborted, stash_ok)))
}

/// `settle`, described in words for the user.
pub fn finish_pending(git: &Git, forge: &dyn Forge) -> Result<Option<String>> {
    Ok(settle(git, forge)?.map(|(aborted, stash_ok)| {
        let what = if aborted {
            "rebase aborted; nothing changed"
        } else {
            "rebase finished"
        };
        if stash_ok {
            what.to_string()
        } else {
            format!("{what}, but {STASH_CONFLICT}")
        }
    }))
}

pub fn undo(git: &Git, forge: &dyn Forge) -> Result<()> {
    let u: Undo = state::load_json(git, "undo.json")?.context("nothing to undo")?;
    if git.rebase_dir().is_some() {
        bail!("a rebase is in progress; finish or abort it first");
    }
    if !git.is_clean() {
        bail!("commit or stash your changes first");
    }
    git.run(&["checkout", "--quiet", "--detach"])?;
    for (name, sha) in &u.refs {
        if !sha.is_empty() {
            git.run(&["update-ref", &format!("refs/heads/{name}"), sha])?;
        } else if git.branch_tip(name).is_some() {
            git.run(&["branch", "-D", name])?;
        }
    }
    if let Some(h) = &u.head {
        git.run(&["checkout", "--quiet", h])?;
    }
    let touched = Stack {
        trunk: String::new(),
        branches: u
            .refs
            .iter()
            .map(|(n, _)| Branch {
                name: n.clone(),
                base: String::new(),
            })
            .collect(),
    };
    state::save_stack(git, forge, &u.stack, &touched)?;
    state::remove(git, "undo.json");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// main(t) <- a: [a1 a2] <- b: [b1 b2]
    fn fixture() -> (Stack, Layout) {
        let b = |name: &str, base: &str, commits: &[&str]| LBranch {
            name: name.into(),
            base: base.into(),
            tip: commits.last().unwrap_or(&base).to_string(),
            commits: commits.iter().map(|s| s.to_string()).collect(),
        };
        let layout = Layout {
            onto: "t".into(),
            branches: vec![b("a", "t", &["a1", "a2"]), b("b", "a2", &["b1", "b2"])],
            leftovers: vec![],
            left_behind: vec![],
        };
        let stack = Stack {
            trunk: "main".into(),
            branches: layout
                .branches
                .iter()
                .map(|b| Branch {
                    name: b.name.clone(),
                    base: b.base.clone(),
                })
                .collect(),
        };
        (stack, layout)
    }
    fn run(op: Op) -> Plan {
        let (s, l) = fixture();
        plan(&s, &l, &op).unwrap()
    }
    fn refs(p: &Plan) -> Vec<(&str, Option<&str>)> {
        p.refs.iter().map(|(n, s)| (n.as_str(), s.as_deref())).collect()
    }

    #[test]
    fn moving_a_commit_across_a_boundary_only_moves_the_label() {
        let p = run(Op::MoveCommit {
            sha: "a2".into(),
            up: true,
        });
        assert_eq!(p.rebase, None);
        assert_eq!(refs(&p), [("a", Some("a1"))]);
        assert_eq!(p.stack.branches[1].base, "a1");

        let p = run(Op::MoveCommit {
            sha: "b1".into(),
            up: false,
        });
        assert_eq!(refs(&p), [("a", Some("b1"))]);
    }

    #[test]
    fn moving_a_commit_within_a_branch_rebases_from_that_branch() {
        let p = run(Op::MoveCommit {
            sha: "b1".into(),
            up: true,
        });
        let rb = p.rebase.unwrap();
        assert_eq!((rb.onto.as_str(), rb.branch.as_str()), ("a2", "b"));
        assert_eq!(rb.todo, "pick b2\npick b1\n");
        assert_eq!(p.stack.branches[0].base, "t");

        let rb = run(Op::MoveCommit {
            sha: "a1".into(),
            up: true,
        })
        .rebase
        .unwrap();
        assert_eq!(rb.onto, "t");
        assert_eq!(rb.todo, "pick a2\npick a1\nupdate-ref refs/heads/a\npick b1\npick b2\n");
    }

    #[test]
    fn move_limits() {
        let (s, l) = fixture();
        assert!(
            plan(
                &s,
                &l,
                &Op::MoveCommit {
                    sha: "b2".into(),
                    up: true
                }
            )
            .is_err()
        );
        assert!(
            plan(
                &s,
                &l,
                &Op::MoveCommit {
                    sha: "a1".into(),
                    up: false
                }
            )
            .is_err()
        );
        assert!(
            plan(
                &s,
                &l,
                &Op::ShiftLabel {
                    name: "b".into(),
                    up: false
                }
            )
            .is_err()
        );
    }

    #[test]
    fn moving_a_branch_swaps_it_with_its_commits() {
        let p = run(Op::MoveBranch {
            name: "a".into(),
            up: true,
        });
        let rb = p.rebase.unwrap();
        assert_eq!(rb.branch, "a");
        assert_eq!(rb.todo, "pick b1\npick b2\nupdate-ref refs/heads/b\npick a1\npick a2\n");
        assert_eq!(p.stack.names(), ["b", "a"]);
    }

    #[test]
    fn squash_reword_drop() {
        let rb = run(Op::Squash { sha: "b1".into() }).rebase.unwrap();
        assert_eq!(rb.todo, "pick a1\npick a2\nsquash b1\nupdate-ref refs/heads/a\npick b2\n");
        let p = run(Op::Reword { sha: "b2".into() });
        assert!(p.interactive);
        assert_eq!(p.rebase.unwrap().todo, "pick b1\nreword b2\n");
        assert_eq!(
            run(Op::Drop { sha: "a2".into() }).rebase.unwrap().todo,
            "pick a1\nupdate-ref refs/heads/a\npick b1\npick b2\n"
        );
    }

    #[test]
    fn add_branch_splits_and_needs_no_rebase() {
        let p = run(Op::AddBranch {
            sha: "b1".into(),
            name: "n".into(),
        });
        assert_eq!(p.rebase, None);
        assert_eq!(refs(&p), [("n", Some("b1"))]);
        assert_eq!(p.stack.names(), ["a", "n", "b"]);
        assert_eq!(p.stack.branches[2].base, "b1");
        let (s, l) = fixture();
        assert!(
            plan(
                &s,
                &l,
                &Op::AddBranch {
                    sha: "b2".into(),
                    name: "n".into()
                }
            )
            .is_err()
        );
    }

    #[test]
    fn restack_replays_only_each_branchs_own_commits() {
        let (s, mut l) = fixture();
        l.branches[0].tip = "a2x".into(); // `a` was amended; `b` still sits on a2
        let p = plan(&s, &l, &Op::Restack { upto: None, trunk: false }).unwrap();
        let rb = p.rebase.unwrap();
        assert_eq!((rb.onto.as_str(), rb.todo.as_str()), ("a2x", "pick b1\npick b2\n"));
        assert_eq!(p.stack.branches[0].base, "t");
        assert!(
            plan(&s, &l, &Op::Drop { sha: "b1".into() }).is_err(),
            "other ops need a restacked stack"
        );
    }

    #[test]
    fn restack_up_to_a_branch_leaves_the_rest_stale() {
        let (mut s, mut l) = fixture();
        s.branches.push(Branch {
            name: "c".into(),
            base: "b2".into(),
        });
        l.branches.push(LBranch {
            name: "c".into(),
            base: "b2".into(),
            tip: "c1".into(),
            commits: vec!["c1".into()],
        });
        l.branches[0].tip = "a2x".into();
        let p = plan(
            &s,
            &l,
            &Op::Restack {
                upto: Some("b".into()),
                trunk: false,
            },
        )
        .unwrap();
        let rb = p.rebase.unwrap();
        assert_eq!((rb.branch.as_str(), rb.todo.as_str()), ("b", "pick b1\npick b2\n"));
        assert_eq!(p.checkout.as_deref(), Some("b"));
        assert_eq!(p.stack.branches[2].base, "b2", "c keeps its old base and stays stale");
        assert!(
            plan(
                &s,
                &l,
                &Op::Restack {
                    upto: Some("a".into()),
                    trunk: false
                }
            )
            .is_err()
        );
    }

    #[test]
    fn operations_below_the_restack_line_need_no_restack() {
        let (mut s, mut l) = fixture();
        s.branches.push(Branch {
            name: "c".into(),
            base: "b2old".into(),
        });
        l.branches.push(LBranch {
            name: "c".into(),
            base: "b2old".into(),
            tip: "c1".into(),
            commits: vec!["c1".into()],
        });
        // `c` is stale; `a` and `b` are fine.
        let p = plan(
            &s,
            &l,
            &Op::MoveCommit {
                sha: "a1".into(),
                up: true,
            },
        )
        .unwrap();
        let rb = p.rebase.unwrap();
        assert_eq!(
            (rb.branch.as_str(), rb.todo.as_str()),
            ("b", "pick a2\npick a1\nupdate-ref refs/heads/a\npick b1\npick b2\n")
        );
        assert_eq!(p.stack.names(), ["a", "b", "c"]);
        assert_eq!(p.stack.branches[2].base, "b2old", "the stale branch is left exactly as it was");

        // Anything that reaches into the stale part has to wait for a restack.
        for op in [
            Op::Drop { sha: "c1".into() },
            Op::MoveCommit {
                sha: "b2".into(),
                up: true,
            },
            Op::Edit,
        ] {
            assert!(needs_restack_first(&s, &l, &op), "{op:?}");
        }
    }

    #[test]
    fn edit_hands_the_whole_stack_to_git() {
        let p = run(Op::Edit);
        let rb = p.rebase.unwrap();
        assert_eq!((rb.onto.as_str(), rb.branch.as_str(), rb.todo.as_str()), ("t", "b", ""));
        assert!(p.interactive);
    }

    #[test]
    fn trunk_moving_on_is_not_a_restack() {
        let (s, mut l) = fixture();
        l.onto = "t2".into(); // trunk has new commits; the stack still sits on `t`
        assert_eq!(l.first_stale(), None);
        assert!(l.behind_trunk());
        assert!(
            plan(&s, &l, &Op::Restack { upto: None, trunk: false }).is_err(),
            "R leaves the stack where it is"
        );

        // Other operations keep the stack on its old base too.
        let rb = plan(
            &s,
            &l,
            &Op::MoveCommit {
                sha: "a1".into(),
                up: true,
            },
        )
        .unwrap()
        .rebase
        .unwrap();
        assert_eq!(rb.onto, "t");

        // B moves everything onto the new trunk, in one rebase.
        let p = plan(&s, &l, &Op::Restack { upto: None, trunk: true }).unwrap();
        let rb = p.rebase.unwrap();
        assert_eq!((rb.onto.as_str(), rb.branch.as_str()), ("t2", "b"));
        assert_eq!(rb.todo, "pick a1\npick a2\nupdate-ref refs/heads/a\npick b1\npick b2\n");

        // With nothing to do, it says so.
        let (s, l) = fixture();
        assert!(plan(&s, &l, &Op::Restack { upto: None, trunk: true }).is_err());

        // A stack sitting on what is left of a removed branch is replayed from
        // its own base: what is under it stays behind.
        let (s, mut l) = fixture();
        l.onto = "t2".into();
        l.branches[0].base = "gone2".into();
        l.left_behind = vec!["gone1".into(), "gone2".into()];
        let rb = plan(&s, &l, &Op::Restack { upto: None, trunk: true }).unwrap().rebase.unwrap();
        assert!(rb.todo.starts_with("pick a1\npick a2\n"), "{}", rb.todo);

        // Two refinements: a commit under the stack known to be newer than
        // what was merged is replayed, and merged commits inside the bottom
        // branch are not.
        l.leftovers = vec!["gone2".into()];
        l.left_behind = vec!["gone1".into(), "a1".into()];
        let rb = plan(&s, &l, &Op::Restack { upto: None, trunk: true }).unwrap().rebase.unwrap();
        assert!(rb.todo.starts_with("pick gone2\npick a2\nupdate-ref refs/heads/a\n"), "{}", rb.todo);
    }

    #[test]
    fn removal_variants() {
        let p = run(Op::Remove { name: "a".into() });
        assert_eq!(
            (p.stack.names(), p.stack.branches[0].base.as_str(), p.refs.len()),
            (vec!["b".to_string()], "t", 0)
        );
        let p = run(Op::DeleteGone { name: "a".into() });
        assert_eq!(p.stack.branches[0].base, "a2", "restack must drop a's commits");
        assert_eq!(refs(&p), [("a", None)]);
    }

    #[test]
    fn git_version_check() {
        assert!(supports_update_ref("git version 2.54.0 (Apple Git-157)"));
        assert!(supports_update_ref("git version 3.0.1"));
        assert!(!supports_update_ref("git version 2.37.9"));
    }

    #[test]
    fn name_suggestion() {
        let have = ["feat-1".to_string(), "feat-2".to_string()];
        assert_eq!(suggest_name("feat", &have), "feat-3");
        assert_eq!(suggest_name("feat-2", &have), "feat-3");
        assert_eq!(suggest_name("x", &[]), "x-1");
    }
}
