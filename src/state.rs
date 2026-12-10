//! tt's own state: `<git-common-dir>/tt/*.json`, and keeping it consistent with git.

use crate::forge::Forge;
use crate::git::{Git, read};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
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

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct State {
    pub version: u32,
    pub stacks: Vec<Stack>,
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
        version: 1,
        stacks: vec![],
    }))
}

/// Replace the stack that shares a branch with `stack` (or add it) and save.
pub fn save_stack(git: &Git, stack: &Stack, also_replacing: &Stack) -> Result<()> {
    let mut st = load(git)?;
    st.stacks.retain(|s| {
        !s.branches
            .iter()
            .any(|b| stack.index_of(&b.name).is_some() || also_replacing.index_of(&b.name).is_some())
    });
    if !stack.branches.is_empty() {
        st.stacks.push(stack.clone());
    }
    save_json(git, "state.json", &st)
}

/// Bring `stack` in line with git (DESIGN §3). Returns whether it changed.
pub fn reconcile(git: &Git, stack: &mut Stack) -> bool {
    let before = stack.clone();
    stack.branches.retain(|b| git.branch_tip(&b.name).is_some());
    let mut below = git.rev(&stack.trunk).unwrap_or_default();
    for b in &mut stack.branches {
        let tip = git.branch_tip(&b.name).unwrap();
        let on_below = git.is_ancestor(&below, &tip);
        if !b.base.is_empty() && git.is_ancestor(&b.base, &tip) {
            // Never move a valid base backwards: an older parent tip would hand
            // the parent's removed commits to this branch.
            if b.base != below && on_below && !git.is_ancestor(&below, &b.base) {
                b.base = below.clone();
            }
        } else if on_below {
            b.base = below.clone();
        } else {
            b.base = git
                .run(&["merge-base", "--fork-point", &below, &tip])
                .ok()
                .filter(|s| !s.is_empty())
                .or_else(|| git.run(&["merge-base", &below, &tip]).ok())
                .unwrap_or_default();
        }
        below = tip;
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
pub fn effective_branch(git: &Git) -> Option<String> {
    git.current_branch().or_else(|| {
        let head_name = read(&git.rebase_dir()?.join("head-name"))?;
        head_name.trim().strip_prefix("refs/heads/").map(String::from)
    })
}

/// The current stack: from state, else the forge, else inferred. Reconciled
/// and saved unless a rebase is in progress.
pub fn current_stack(git: &Git, forge: &dyn Forge) -> Result<Option<Stack>> {
    let st = load(git)?;
    let branch = effective_branch(git);
    let found = branch
        .as_ref()
        .and_then(|b| st.stacks.iter().find(|s| s.index_of(b).is_some()))
        // Not on a stack branch (e.g. on trunk): show the only stack there is.
        .or(if st.stacks.len() == 1 { st.stacks.first() } else { None })
        .cloned();
    let (mut stack, fresh) = match (found, branch) {
        (Some(s), _) => (s, false),
        (None, Some(b)) => match forge.import(git, &b).unwrap_or(None).or_else(|| infer(git, &b)) {
            Some(s) => (s, true),
            None => return Ok(None),
        },
        (None, None) => return Ok(None),
    };
    if git.rebase_dir().is_some() {
        return Ok(Some(stack));
    }
    let before = stack.clone();
    if reconcile(git, &mut stack) || fresh {
        save_stack(git, &stack, &before)?;
    }
    Ok(if stack.branches.is_empty() { None } else { Some(stack) })
}
