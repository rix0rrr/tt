//! GitHub stacked PRs through `gh stack`. See docs/gh-stack.md.
//!
//! `.git/gh-stack` is read here and never written: it changes only through
//! `gh stack` commands.

use super::{Forge, Step, SubmitPlan};
use crate::git::{Git, read};
use crate::state::{Branch, Stack};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::HashMap;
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
    #[serde(default)]
    url: String,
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

fn request_urls(catalog: &Catalog) -> HashMap<String, String> {
    let branches = catalog.stacks.iter().flat_map(|s| &s.branches);
    branches
        .filter_map(|b| {
            Some((
                b.branch.clone(),
                b.pull_request.as_ref().filter(|p| !p.merged && !p.url.is_empty())?.url.clone(),
            ))
        })
        .collect()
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
    // Every sequence ends the same way: push, create the missing pull requests
    // with the user's own text, then let gh fix bases and link the stack.
    // (`gh stack submit` would fill new PRs with the repository's template and
    // ignore the commit messages; it leaves existing PRs' text alone.)
    let publish = |before: Vec<Vec<String>>| -> Vec<Step> {
        let pairs = t.iter().enumerate().map(|(i, b)| (b.clone(), stack.below(i).to_string())).collect();
        let mut steps: Vec<Step> = before.into_iter().map(Step::Run).collect();
        steps.extend([
            Step::Run(argv(&["gh", "stack", "push"])),
            Step::CreateRequests(pairs),
            Step::Run(argv(&["gh", "stack", "submit"])),
        ]);
        steps
    };
    let back = argv(&["git", "checkout", current]);
    let mut init = argv(&["gh", "stack", "init", "--base", &stack.trunk]);
    init.extend(t.iter().cloned());

    let Some(g) = overlapping.first() else {
        return Ok(SubmitPlan {
            steps: publish(vec![init, back]),
            replaces_remote: false,
            moves_checkout: true,
        });
    };
    let g_names: Vec<String> = g.active().iter().map(|b| b.branch.clone()).collect();
    if g.trunk.branch == stack.trunk && g_names == t {
        return Ok(SubmitPlan {
            steps: publish(vec![]),
            ..Default::default()
        });
    }
    if g.trunk.branch == stack.trunk && !g_names.is_empty() && t.starts_with(&g_names) {
        let mut commands = vec![argv(&["git", "checkout", g_names.last().unwrap()])];
        commands.extend(t[g_names.len()..].iter().map(|b| argv(&["gh", "stack", "add", b])));
        commands.push(back);
        return Ok(SubmitPlan {
            steps: publish(commands),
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
    commands.extend([init, back]);
    Ok(SubmitPlan {
        steps: publish(commands),
        replaces_remote: g.number != 0,
        moves_checkout: true,
    })
}

impl Forge for GitHub {
    fn import(&self, git: &Git, branch: &str) -> Result<Option<Stack>> {
        Ok(catalog(git)?.and_then(|c| import(&c, branch)))
    }

    fn request_urls(&self, git: &Git) -> HashMap<String, String> {
        catalog(git).ok().flatten().map(|c| request_urls(&c)).unwrap_or_default()
    }

    fn merged_branches(&self, git: &Git) -> Vec<String> {
        let merged = |b: &&GhBranch| b.pull_request.as_ref().is_some_and(|p| p.merged);
        let catalog = catalog(git).ok().flatten();
        catalog
            .iter()
            .flat_map(|c| &c.stacks)
            .flat_map(|s| &s.branches)
            .filter(merged)
            .map(|b| b.branch.clone())
            .collect()
    }

    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan> {
        let catalog = catalog(git)?;
        let current = git.current_branch().context("check out a branch of the stack first")?;
        let first = plan(catalog.as_ref(), stack, &current, &[])?;
        if !first.replaces_remote {
            return Ok(first);
        }
        let prs = open_prs(git)?;
        plan(catalog.as_ref(), stack, &current, &prs)
    }

    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()> {
        for (i, step) in plan.steps.iter().enumerate() {
            println!("\n$ {step}");
            let result = match step {
                Step::Run(c) => match Command::new(&c[0]).args(&c[1..]).current_dir(&git.dir).status()?.success() {
                    true => Ok(()),
                    false => Err(anyhow::anyhow!("`{step}` failed")),
                },
                Step::CreateRequests(pairs) => create_prs(git, pairs),
            };
            if let Err(e) = result {
                let rest: Vec<String> = plan.steps[i + 1..].iter().map(|s| s.to_string()).collect();
                bail!("{e}; not run: {}", if rest.is_empty() { "nothing".into() } else { rest.join("; ") });
            }
        }
        Ok(())
    }
}

fn open_prs(git: &Git) -> Result<Vec<Pr>> {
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
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Proposed pull request text from a branch's commits (subject, body), oldest
/// first. The first line is the title.
fn pr_text(commits: &[(String, String)]) -> String {
    match commits {
        [] => String::new(),
        [(subject, body)] => format!("{subject}\n\n{}\n", body.trim()),
        [(first, _), ..] => {
            let all: Vec<String> = commits
                .iter()
                .map(|(s, b)| format!("{s}\n\n{}", b.trim()).trim().to_string())
                .collect();
            format!("{first}\n\n{}\n", all.join("\n\n"))
        }
    }
}

/// Lines with this prefix are instructions to the user, not text. Not `#` as
/// in git: descriptions are Markdown, where `#` starts a heading.
const NOTE: &str = "TT:";

/// Instructions appended to the proposed text.
fn instructions(branch: &str, base: &str) -> String {
    [
        "",
        &format!("{NOTE} Pull request for {branch}, to be merged into {base}."),
        &format!("{NOTE} The first line is the title. Everything after it is the description."),
        &format!("{NOTE} Lines starting with \"{NOTE}\" are left out. Markdown headings (#) are kept."),
        &format!("{NOTE} To stop the submit, delete the title and save."),
        "",
    ]
    .join("\n")
}

/// Title (first line) and body (the rest) of edited pull request text.
/// Instruction lines are dropped, as are blank lines around title and body.
/// None if there is no title.
fn parse_pr_text(text: &str) -> Option<(String, String)> {
    let text: String = text.lines().filter(|l| !l.starts_with(NOTE)).collect::<Vec<_>>().join("\n");
    let (title, body) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
    let newlines = |c| c == '\n' || c == '\r';
    (!title.trim().is_empty()).then(|| (title.trim().to_string(), body.trim_matches(newlines).to_string()))
}

/// For each branch without an open pull request: propose text from its
/// commits, let the user edit it, create the pull request as a draft.
fn create_prs(git: &Git, pairs: &[(String, String)]) -> Result<()> {
    let open = open_prs(git)?;
    let dir = git.common_dir()?.join("tt");
    std::fs::create_dir_all(&dir)?;
    let (text_file, body_file) = (dir.join("PR_EDITMSG"), dir.join("PR_BODY"));
    for (branch, base) in pairs.iter().filter(|(b, _)| !open.iter().any(|p| &p.head_ref_name == b)) {
        let log = git.run(&[
            "log",
            "--reverse",
            "--format=%s%x1f%b%x1e",
            &format!("refs/heads/{base}..refs/heads/{branch}"),
        ])?;
        let commits: Vec<(String, String)> = log
            .split('\x1e')
            .filter_map(|c| c.trim_matches('\n').split_once('\x1f'))
            .map(|(s, b)| (s.to_string(), b.to_string()))
            .collect();
        std::fs::write(&text_file, pr_text(&commits) + &instructions(branch, base))?;
        println!("Opening your editor for the pull request of {branch}…");
        if !git.edit(&text_file)? {
            bail!("the editor failed; no pull request created for {branch}");
        }
        let Some((title, body)) = parse_pr_text(&std::fs::read_to_string(&text_file)?) else {
            bail!("empty text: no pull request created for {branch}");
        };
        std::fs::write(&body_file, body)?;
        let created = Command::new("gh")
            .args([
                "pr",
                "create",
                "--draft",
                "--head",
                branch,
                "--base",
                base,
                "--title",
                &title,
                "--body-file",
            ])
            .arg(&body_file)
            .current_dir(&git.dir)
            .status()?
            .success();
        if !created {
            bail!("gh pr create failed for {branch}");
        }
    }
    let _ = std::fs::remove_file(text_file);
    let _ = std::fs::remove_file(body_file);
    Ok(())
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
        p.steps
            .iter()
            .filter_map(|s| match s {
                Step::Run(c) => Some(c.join(" ")),
                Step::CreateRequests(_) => None,
            })
            .collect()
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
    fn request_urls_cover_open_pull_requests_only() {
        let urls = request_urls(&parse(SUBMITTED).unwrap());
        assert_eq!(
            urls,
            HashMap::from([("a".to_string(), "u".to_string())]),
            "b has no url, m is merged"
        );
    }

    #[test]
    fn unknown_schema_is_refused() {
        assert!(parse(r#"{"schemaVersion":2,"stacks":[]}"#).is_err());
    }

    #[test]
    fn no_gh_stack_inits() {
        let p = plan(None, &stack(&["a", "b"]), "a", &[]).unwrap();
        assert_eq!(
            cmds(&p),
            [
                "gh stack init --base main a b",
                "git checkout a",
                "gh stack push",
                "gh stack submit"
            ]
        );
        assert!(p.moves_checkout && !p.replaces_remote);
    }

    #[test]
    fn same_branches_just_submit() {
        let c = parse(SUBMITTED).unwrap();
        let p = plan(Some(&c), &stack(&["a", "b"]), "a", &[]).unwrap();
        assert_eq!(cmds(&p), ["gh stack push", "gh stack submit"]);
        let pairs = vec![("a".to_string(), "main".to_string()), ("b".to_string(), "a".to_string())];
        assert_eq!(p.steps[1], Step::CreateRequests(pairs), "between push and submit");
        assert!(!p.moves_checkout);
    }

    #[test]
    fn append_uses_add() {
        let c = parse(SUBMITTED).unwrap();
        let p = plan(Some(&c), &stack(&["a", "b", "c"]), "a", &[]).unwrap();
        assert_eq!(
            cmds(&p),
            [
                "git checkout b",
                "gh stack add c",
                "git checkout a",
                "gh stack push",
                "gh stack submit"
            ]
        );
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
                "gh stack push",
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

    #[test]
    fn pr_text_comes_from_the_commits() {
        let c = |s: &str, b: &str| (s.to_string(), b.to_string());
        assert_eq!(
            pr_text(&[c("Add login", "Because.\n\nMore.\n")]),
            "Add login\n\nBecause.\n\nMore.\n"
        );
        assert_eq!(
            pr_text(&[c("Add login", "Why."), c("Fix typo", "")]),
            "Add login\n\nAdd login\n\nWhy.\n\nFix typo\n"
        );
    }

    #[test]
    fn edited_text_splits_into_title_and_body() {
        assert_eq!(
            parse_pr_text("\n\n  My title \n\n\nBody line 1\n\nBody line 2\n\n\n"),
            Some(("My title".into(), "Body line 1\n\nBody line 2".into()))
        );
        assert_eq!(parse_pr_text("Only a title\n"), Some(("Only a title".into(), String::new())));
        assert_eq!(parse_pr_text("\n \n"), None);
    }

    #[test]
    fn instructions_are_left_out_but_markdown_headings_stay() {
        let proposed = pr_text(&[("Add login".into(), "Why.".into())]) + &instructions("feat-2", "feat-1");
        assert!(proposed.contains("TT: Pull request for feat-2, to be merged into feat-1."));
        assert_eq!(
            parse_pr_text(&proposed),
            Some(("Add login".into(), "Why.".into())),
            "unedited text round-trips"
        );

        let edited = "TT: note above\nNew title\n\n## Summary\n\nText\nTT: note inside\n# Not a comment\n";
        assert_eq!(
            parse_pr_text(edited),
            Some(("New title".into(), "## Summary\n\nText\n# Not a comment".into()))
        );
        // Deleting the title leaves only instructions: that stops the submit.
        assert_eq!(parse_pr_text(&instructions("b", "a")), None);
    }
}
