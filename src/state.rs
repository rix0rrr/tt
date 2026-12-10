//! tt's own state: `<git-common-dir>/tt/*.json`, and keeping it consistent with git.

use crate::forge::Forge;
use crate::git::{Git, Graph, Snapshot, read};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Branch {
    pub name: String,
    /// Commit this branch was last stacked on; its commits are `base..name`.
    pub base: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct Stack {
    pub trunk: String,
    /// Bottom to top.
    pub branches: Vec<Branch>,
}

impl Stack {
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.branches.iter().position(|b| b.name == name)
    }
    pub fn names(&self) -> Vec<String> {
        self.branches.iter().map(|b| b.name.clone()).collect()
    }
    /// Name of what branch `i` sits on.
    pub fn below(&self, i: usize) -> &str {
        if i == 0 { &self.trunk } else { &self.branches[i - 1].name }
    }
}

/// A stack whose branch list tt holds itself.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Stored {
    #[serde(flatten)]
    pub stack: Stack,
    /// Set when this is a copy of a forge-managed stack with unpublished
    /// structure changes: the forge's branch list the copy was made from.
    #[serde(default)]
    pub forge_names: Option<Vec<String>>,
}

/// `state.json`. Stacks the forge manages are not in here: they are read from
/// the forge on every load, so there is no copy that can go stale.
#[derive(Serialize, Deserialize, Default, Debug)]
pub struct State {
    pub version: u32,
    pub stacks: Vec<Stored>,
    /// Base commit per branch of forge-managed stacks. The forge's own base
    /// values lag behind what tt does; this holds no structure.
    #[serde(default)]
    pub bases: HashMap<String, String>,
}

/// Who holds a stack's branch list.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Managed {
    /// tt. The forge does not know this stack.
    #[default]
    Own,
    /// The forge. tt follows it.
    Forge,
    /// The forge, but tt holds a copy with structure changes not yet published.
    Pending,
    /// As `Pending`, and the forge's stack changed in the meantime.
    Conflict,
}

#[derive(Debug)]
pub struct Found {
    pub stack: Stack,
    pub managed: Managed,
    /// Must be saved even if reconcile changes nothing.
    pub fresh: bool,
}

/// Refs and state as they were before the last operation.
#[derive(Serialize, Deserialize, Debug)]
pub struct Undo {
    /// Branch name and sha; an empty sha means the branch did not exist.
    pub refs: Vec<(String, String)>,
    pub head: Option<String>,
    pub stack: Stack,
}

/// A tt-initiated rebase that has not finished yet.
#[derive(Serialize, Deserialize, Debug)]
pub struct PendingOp {
    pub original_branch: Option<String>,
    /// Branch to check out instead when the rebase completes.
    #[serde(default)]
    pub on_success: Option<String>,
    /// Sha of the stash holding the user's uncommitted changes, if tt made one.
    #[serde(default)]
    pub stash: Option<String>,
    pub rebased_branch: String,
    pub rebased_tip_before: String,
    pub prev: Stack,
    pub next: Stack,
}

fn file(git: &Git, name: &str) -> Result<PathBuf> {
    Ok(git.common_dir()?.join("tt").join(name))
}

pub fn load_json<T: DeserializeOwned>(git: &Git, name: &str) -> Result<Option<T>> {
    let path = file(git, name)?;
    match read(&path) {
        None => Ok(None),
        Some(s) => Ok(Some(
            serde_json::from_str(&s).with_context(|| format!("{} is corrupt", path.display()))?,
        )),
    }
}

pub fn save_json<T: Serialize>(git: &Git, name: &str, value: &T) -> Result<()> {
    let path = file(git, name)?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    // Write then rename, so a crash never leaves half a file.
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(value)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub fn remove(git: &Git, name: &str) {
    if let Ok(p) = file(git, name) {
        let _ = std::fs::remove_file(p);
    }
}

pub fn load(git: &Git) -> Result<State> {
    Ok(load_json(git, "state.json")?.unwrap_or(State {
        version: 2,
        ..Default::default()
    }))
}

fn forge_stack(git: &Git, forge: &dyn Forge, names: &[String]) -> Option<Stack> {
    names.iter().find_map(|n| forge.import(git, n).unwrap_or(None))
}

fn same_structure(a: &Stack, b: &Stack) -> bool {
    a.trunk == b.trunk && a.names() == b.names()
}

/// Save `stack`, replacing whatever shares a branch with it or with
/// `also_replacing`. This is the one place that decides where a stack lives:
/// if the forge has the same branch list, only base commits are kept and the
/// forge stays in charge; otherwise tt keeps the list.
pub fn save_stack(git: &Git, forge: &dyn Forge, stack: &Stack, also_replacing: &Stack) -> Result<()> {
    let mut st = load(git)?;
    let touched = |s: &Stored| {
        s.stack
            .branches
            .iter()
            .any(|b| stack.index_of(&b.name).is_some() || also_replacing.index_of(&b.name).is_some())
    };
    let copied_from = st.stacks.iter().find(|s| touched(s)).and_then(|s| s.forge_names.clone());
    st.stacks.retain(|s| !touched(s));
    let theirs = forge_stack(git, forge, &[stack.names(), also_replacing.names()].concat());
    match theirs {
        Some(t) if same_structure(&t, stack) => {
            let local = git.local_branches()?;
            st.bases.retain(|name, _| local.contains(name));
            st.bases.extend(stack.branches.iter().map(|b| (b.name.clone(), b.base.clone())));
        }
        _ if stack.branches.is_empty() => {}
        theirs => st.stacks.push(Stored {
            stack: stack.clone(),
            forge_names: theirs.map(|t| copied_from.unwrap_or(t.names())),
        }),
    }
    st.version = 2;
    save_json(git, "state.json", &st)
}

/// Keep tt's unpublished copy although the forge's stack changed: remember
/// the forge's current list, so the question is not asked again.
pub fn keep_mine(git: &Git, forge: &dyn Forge, stack: &Stack) -> Result<()> {
    let mut st = load(git)?;
    let theirs = forge_stack(git, forge, &stack.names()).map(|t| t.names());
    for s in st.stacks.iter_mut().filter(|s| same_structure(&s.stack, stack)) {
        s.forge_names = theirs.clone();
    }
    save_json(git, "state.json", &st)
}

/// Bring `stack` in line with git (DESIGN §3). Returns whether it changed.
pub fn reconcile(git: &Git, stack: &mut Stack, snap: &Snapshot, graph: &Graph) -> bool {
    let before = stack.clone();
    // The graph answers most questions; git is asked only about trunk's history.
    let is_ancestor = |a: &str, b: &str| graph.is_ancestor(a, b).unwrap_or_else(|| git.is_ancestor(a, b));
    stack.branches.retain(|b| snap.tip(&b.name).is_some());
    let mut below = snap.tip(&stack.trunk).unwrap_or_default().to_string();
    for b in &mut stack.branches {
        let tip = snap.tip(&b.name).unwrap();
        if b.base.is_empty() || !is_ancestor(&b.base, tip) {
            b.base = if is_ancestor(&below, tip) {
                below.clone()
            } else {
                git.run(&["merge-base", "--fork-point", &below, tip])
                    .ok()
                    .filter(|s| !s.is_empty())
                    .or_else(|| git.run(&["merge-base", &below, tip]).ok())
                    .unwrap_or_default()
            };
        } else if b.base != below && is_ancestor(&below, tip) && !is_ancestor(&below, &b.base) {
            // Never move a valid base backwards: an older parent tip would hand
            // the parent's removed commits to this branch.
            b.base = below.clone();
        }
        below = tip.to_string();
    }
    *stack != before
}

/// Default trunk branch name.
pub fn detect_trunk(git: &Git) -> String {
    if let Ok(t) = git.run(&["config", "tt.trunk"]) {
        return t;
    }
    if let Ok(r) = git.run(&["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        let name = r.trim_start_matches("origin/");
        if git.branch_tip(name).is_some() {
            return name.to_string();
        }
    }
    let fallback = if git.branch_tip("main").is_some() { "main" } else { "master" };
    fallback.to_string()
}

/// Guess a stack from history: branches below `branch` down to trunk, and a
/// single chain of branches above it.
pub fn infer(git: &Git, branch: &str) -> Option<Stack> {
    let trunk = detect_trunk(git);
    if branch == trunk || git.branch_tip(&trunk).is_none() {
        return None;
    }
    let list = |args: &[&str]| -> Vec<String> {
        let mut a = vec!["for-each-ref", "--format=%(refname:short)", "refs/heads"];
        a.extend(args);
        git.run(&a).map(|s| s.lines().map(String::from).collect()).unwrap_or_default()
    };
    let depth = |b: &String| -> usize {
        git.run(&["rev-list", "--count", &format!("{trunk}..{b}")])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0)
    };
    let mut lower = list(&["--merged", branch, "--no-merged", &trunk]);
    lower.retain(|b| b != branch);
    lower.sort_by_key(depth);
    // Above: branches that contain `branch`, or forked from an earlier tip of it
    // (the reflog remembers), so a commit added mid-stack does not hide them.
    let mut upper = list(&["--no-merged", branch]);
    upper.retain(|b| {
        *b != trunk
            && (git.is_ancestor(branch, b)
                || git
                    .run(&["merge-base", "--fork-point", branch, b])
                    .is_ok_and(|fp| !fp.is_empty() && !git.is_ancestor(&fp, &trunk)))
    });
    upper.sort_by_key(depth);
    let chain = upper.windows(2).all(|w| git.is_ancestor(&w[0], &w[1]));
    let mut names = lower;
    names.push(branch.to_string());
    if chain {
        names.extend(upper);
    }
    Some(Stack {
        trunk,
        branches: names.into_iter().map(|name| Branch { name, base: String::new() }).collect(),
    })
}

/// The branch to treat as current: the checked-out one, or the one being rebased.
pub fn effective_branch(git: &Git, snap: &Snapshot) -> Option<String> {
    snap.branch.clone().or_else(|| {
        let head_name = read(&git.rebase_dir()?.join("head-name"))?;
        head_name.trim().strip_prefix("refs/heads/").map(String::from)
    })
}

/// The current stack: tt's own (or its unpublished copy), else the forge's,
/// else inferred from history. Not yet reconciled with git.
pub fn find_stack(git: &Git, forge: &dyn Forge, snap: &Snapshot) -> Result<Option<Found>> {
    let mut st = load(git)?;
    if st.version < 2 {
        // Before version 2 tt copied forge stacks, and the copies went stale.
        st.stacks.retain(|s| forge_stack(git, forge, &s.stack.names()).is_none());
        st.version = 2;
        save_json(git, "state.json", &st)?;
    }
    let classify = |s: &Stored| -> Found {
        let managed = match forge_stack(git, forge, &s.stack.names()) {
            None => Managed::Own,
            Some(t) if same_structure(&t, &s.stack) => Managed::Forge,
            Some(t) if s.forge_names.as_ref() == Some(&t.names()) => Managed::Pending,
            Some(_) => Managed::Conflict,
        };
        // A copy that matches the forge again (after submit) is dropped by saving it.
        Found {
            stack: s.stack.clone(),
            managed,
            fresh: managed == Managed::Forge,
        }
    };
    let branch = effective_branch(git, snap);
    if let Some(own) = branch
        .as_ref()
        .and_then(|b| st.stacks.iter().find(|s| s.stack.index_of(b).is_some()))
    {
        return Ok(Some(classify(own)));
    }
    if let Some(mut theirs) = branch.as_ref().and_then(|b| forge.import(git, b).unwrap_or(None)) {
        for b in &mut theirs.branches {
            if let Some(base) = st.bases.get(&b.name) {
                b.base = base.clone();
            }
        }
        return Ok(Some(Found {
            stack: theirs,
            managed: Managed::Forge,
            fresh: false,
        }));
    }
    // Not on a stack branch: show the only stack there is.
    if let [only] = st.stacks.as_slice() {
        return Ok(Some(classify(only)));
    }
    Ok(branch.and_then(|b| infer(git, &b)).map(|stack| Found {
        stack,
        managed: Managed::Own,
        fresh: true,
    }))
}
