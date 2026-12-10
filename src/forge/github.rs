//! GitHub stacked PRs through `gh stack`. See docs/gh-stack.md.
//!
//! `.git/gh-stack` is read here and never written: it changes only through
//! `gh stack` commands.

use super::{Forge, SubmitPlan};
use crate::git::{Git, read};
use crate::state::{Branch, Stack};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::process::Command;

pub struct GitHub;

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    schema_version: u32,
    #[serde(default)]
    stacks: Vec<GhStack>,
}

#[derive(Deserialize, Debug, Clone)]
struct GhStack {
    #[serde(default)]
    number: u64,
    trunk: GhBranch,
    #[serde(default)]
    branches: Vec<GhBranch>,
}

#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
struct GhBranch {
    branch: String,
    #[serde(default)]
    base: String,
    pull_request: Option<GhPr>,
}

#[derive(Deserialize, Debug, Clone)]
struct GhPr {
    #[serde(default)]
    merged: bool,
}

impl GhStack {
    /// gh keeps merged branches in its list; tt drops them.
    fn active(&self) -> Vec<&GhBranch> {
        self.branches
            .iter()
            .filter(|b| !b.pull_request.as_ref().is_some_and(|p| p.merged))
            .collect()
    }
}

/// An open pull request.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub number: u64,
    pub head_ref_name: String,
    pub base_ref_name: String,
}

fn parse(text: &str) -> Result<Catalog> {
    let c: Catalog = serde_json::from_str(text).context("cannot parse .git/gh-stack")?;
    if c.schema_version != 1 {
        bail!(".git/gh-stack has schema version {}; tt only knows version 1", c.schema_version);
    }
    Ok(c)
}

fn catalog(git: &Git) -> Result<Option<Catalog>> {
    match read(&git.common_dir()?.join("gh-stack")) {
        Some(text) => parse(&text).map(Some),
        None => Ok(None),
    }
}

fn import(catalog: &Catalog, branch: &str) -> Option<Stack> {
    // A trunk can carry several stacks; it only identifies one if it is the only one.
    let on_trunk: Vec<&GhStack> = catalog.stacks.iter().filter(|s| s.trunk.branch == branch).collect();
    let s = catalog
        .stacks
        .iter()
        .find(|s| s.branches.iter().any(|b| b.branch == branch))
        .or(if on_trunk.len() == 1 { on_trunk.first().copied() } else { None })?;
    Some(Stack {
        trunk: s.trunk.branch.clone(),
        branches: s
            .active()
            .iter()
            .map(|b| Branch {
                name: b.branch.clone(),
                base: b.base.clone(),
            })
            .collect(),
    })
}

fn argv(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// Choose the command sequence that publishes `stack` (docs/gh-stack.md §4).
/// `prs` is only consulted when the stack on GitHub has to be replaced.
fn plan(catalog: Option<&Catalog>, stack: &Stack, current: &str, prs: &[Pr]) -> Result<SubmitPlan> {
    let t = stack.names();
    let overlapping: Vec<&GhStack> = catalog
        .map(|c| {
            c.stacks
                .iter()
                .filter(|s| s.branches.iter().any(|b| t.contains(&b.branch)))
                .collect()
        })
        .unwrap_or_default();
    if overlapping.len() > 1 {
        bail!("these branches are spread over several gh stacks; fix that with `gh stack unstack` first");
    }
    let submit = argv(&["gh", "stack", "submit"]);
    let back = argv(&["git", "checkout", current]);
    let mut init = argv(&["gh", "stack", "init", "--base", &stack.trunk]);
    init.extend(t.iter().cloned());

    let Some(g) = overlapping.first() else {
        return Ok(SubmitPlan {
            commands: vec![init, back, submit],
            replaces_remote: false,
            moves_checkout: true,
        });
    };
    let g_names: Vec<String> = g.active().iter().map(|b| b.branch.clone()).collect();
    if g.trunk.branch == stack.trunk && g_names == t {
        return Ok(SubmitPlan {
            commands: vec![submit],
            ..Default::default()
        });
    }
    if g.trunk.branch == stack.trunk && !g_names.is_empty() && t.starts_with(&g_names) {
        let mut commands = vec![argv(&["git", "checkout", g_names.last().unwrap()])];
        commands.extend(t[g_names.len()..].iter().map(|b| argv(&["gh", "stack", "add", b])));
        commands.extend([back, submit]);
        return Ok(SubmitPlan {
            commands,
            replaces_remote: false,
            moves_checkout: true,
        });
    }

    let mut commands = vec![];
    if g.number != 0 {
        commands.push(argv(&["gh", "stack", "unstack", &g.number.to_string()]));
    } else {
        // Never submitted: gh can only drop it while one of its branches is checked out.
        let member = g.branches.iter().find(|b| t.contains(&b.branch)).unwrap();
        commands.push(argv(&["git", "checkout", &member.branch]));
        commands.push(argv(&["gh", "stack", "unstack"]));
    }
    // A push that makes a PR's base contain its head makes GitHub mark the PR
    // as merged. Park every PR with a changed base on trunk; submit sets the real one.
    for pr in prs {
        if let Some(i) = stack.index_of(&pr.head_ref_name)
            && pr.base_ref_name != stack.below(i)
            && pr.base_ref_name != stack.trunk
        {
            let path = format!("repos/{{owner}}/{{repo}}/pulls/{}", pr.number);
            commands.push(argv(&[
                "gh",
                "api",
                "-X",
                "PATCH",
                &path,
                "-f",
                &format!("base={}", stack.trunk),
                "--silent",
            ]));
        }
    }
    commands.extend([init, back, submit]);
    Ok(SubmitPlan {
        commands,
        replaces_remote: g.number != 0,
        moves_checkout: true,
    })
}

impl Forge for GitHub {
    fn import(&self, git: &Git, branch: &str) -> Result<Option<Stack>> {
        Ok(catalog(git)?.and_then(|c| import(&c, branch)))
    }

    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan> {
        let catalog = catalog(git)?;
        let current = git.current_branch().context("check out a branch of the stack first")?;
        let first = plan(catalog.as_ref(), stack, &current, &[])?;
        if !first.replaces_remote {
            return Ok(first);
        }
        let out = Command::new("gh")
            .args([
                "pr",
                "list",
                "--state",
                "open",
                "--limit",
                "200",
                "--json",
                "number,headRefName,baseRefName",
            ])
            .current_dir(&git.dir)
            .output()
            .context("could not run gh")?;
        if !out.status.success() {
            bail!("gh pr list: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        let prs: Vec<Pr> = serde_json::from_slice(&out.stdout)?;
        plan(catalog.as_ref(), stack, &current, &prs)
    }

    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()> {
        for (i, c) in plan.commands.iter().enumerate() {
            println!("\n$ {}", c.join(" "));
            let ok = Command::new(&c[0]).args(&c[1..]).current_dir(&git.dir).status()?.success();
            if !ok {
                let rest: Vec<String> = plan.commands[i + 1..].iter().map(|c| c.join(" ")).collect();
                bail!(
                    "`{}` failed; not run: {}",
                    c.join(" "),
                    if rest.is_empty() { "nothing".into() } else { rest.join("; ") }
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUBMITTED: &str = r#"{"schemaVersion":1,"repository":"github.com:o/r","stacks":[{"id":"9","number":4,
      "trunk":{"branch":"main","head":"t"},"branches":[
        {"branch":"m","base":"t","pullRequest":{"number":9,"merged":true,"mergedHead":"x"}},
        {"branch":"a","head":"1","base":"t","pullRequest":{"number":1,"id":"x","url":"u"}},
        {"branch":"b","head":"2","base":"1","pullRequest":{"number":2}}]}]}"#;
    const LOCAL_ONLY: &str = r#"{"schemaVersion":1,"repository":"","stacks":[{"trunk":{"branch":"main","head":"t"},
      "branches":[{"branch":"a","base":"t"},{"branch":"b","base":"1"}]}]}"#;

    fn stack(names: &[&str]) -> Stack {
        Stack {
            trunk: "main".into(),
            branches: names
                .iter()
                .map(|n| Branch {
                    name: n.to_string(),
                    base: String::new(),
                })
                .collect(),
        }
    }
    fn cmds(p: &SubmitPlan) -> Vec<String> {
        p.commands.iter().map(|c| c.join(" ")).collect()
    }

    #[test]
    fn import_skips_merged_branches() {
        let s = import(&parse(SUBMITTED).unwrap(), "b").unwrap();
        assert_eq!(s.names(), ["a", "b"]);
        assert_eq!(s.branches[1].base, "1");
        assert_eq!(s.trunk, "main");
    }

    #[test]
    fn import_from_trunk_when_it_carries_one_stack() {
        assert_eq!(import(&parse(SUBMITTED).unwrap(), "main").unwrap().names(), ["a", "b"]);
        assert!(import(&parse(SUBMITTED).unwrap(), "other").is_none());
    }

    #[test]
    fn unknown_schema_is_refused() {
        assert!(parse(r#"{"schemaVersion":2,"stacks":[]}"#).is_err());
    }

    #[test]
    fn no_gh_stack_inits() {
        let p = plan(None, &stack(&["a", "b"]), "a", &[]).unwrap();
        assert_eq!(cmds(&p), ["gh stack init --base main a b", "git checkout a", "gh stack submit"]);
        assert!(p.moves_checkout && !p.replaces_remote);
    }

    #[test]
    fn same_branches_just_submit() {
        let c = parse(SUBMITTED).unwrap();
        let p = plan(Some(&c), &stack(&["a", "b"]), "a", &[]).unwrap();
        assert_eq!(cmds(&p), ["gh stack submit"]);
        assert!(!p.moves_checkout);
    }

    #[test]
    fn append_uses_add() {
        let c = parse(SUBMITTED).unwrap();
        let p = plan(Some(&c), &stack(&["a", "b", "c"]), "a", &[]).unwrap();
        assert_eq!(cmds(&p), ["git checkout b", "gh stack add c", "git checkout a", "gh stack submit"]);
    }

    #[test]
    fn reorder_replaces_stack_and_parks_prs_on_trunk() {
        let c = parse(SUBMITTED).unwrap();
        let prs = [
            Pr {
                number: 1,
                head_ref_name: "a".into(),
                base_ref_name: "main".into(),
            },
            Pr {
                number: 2,
                head_ref_name: "b".into(),
                base_ref_name: "a".into(),
            },
        ];
        let p = plan(Some(&c), &stack(&["b", "a"]), "a", &prs).unwrap();
        assert!(p.replaces_remote);
        assert_eq!(
            cmds(&p),
            [
                "gh stack unstack 4",
                "gh api -X PATCH repos/{owner}/{repo}/pulls/2 -f base=main --silent",
                "gh stack init --base main b a",
                "git checkout a",
                "gh stack submit"
            ]
        );
    }

    #[test]
    fn structural_change_to_unsubmitted_stack_unstacks_locally() {
        let c = parse(LOCAL_ONLY).unwrap();
        let p = plan(Some(&c), &stack(&["a", "x", "b"]), "x", &[]).unwrap();
        assert!(!p.replaces_remote);
        assert_eq!(
            cmds(&p)[..3],
            ["git checkout a", "gh stack unstack", "gh stack init --base main a x b"]
        );
    }
}
