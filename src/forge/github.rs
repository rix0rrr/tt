//! GitHub stacked PRs through `gh stack`. See docs/gh-stack.md.
//!
//! `.git/gh-stack` is read here and never written: it changes only through
//! `gh stack` commands.

use super::{Forge, Merged, Step, SubmitPlan};
use crate::git::{Git, read};
use crate::state::{Branch, Stack};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashMap;
use std::process::Command;

#[derive(Default)]
pub struct GitHub {
    /// Local branches whose commits are all in trunk, and whether their
    /// upstream branch is gone. Worked out once per load (`refresh`).
    in_trunk: RefCell<Option<HashMap<String, bool>>>,
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    schema_version: u32,
    /// `host:owner/name`, as gh resolved it.
    #[serde(default)]
    repository: String,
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
    #[serde(default)]
    head: String,
    pull_request: Option<GhPr>,
}

#[derive(Deserialize, Debug, Clone, Default)]
#[serde(rename_all = "camelCase")]
struct GhPr {
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    merged_head: String,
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

/// A pull request that is open or was merged.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Pr {
    pub number: u64,
    /// `OPEN` or `MERGED`.
    pub state: String,
    pub head_ref_name: String,
    pub base_ref_name: String,
}

/// The repository on GitHub. Always passed to `gh` explicitly: with several
/// remotes and no `gh repo set-default`, gh refuses to guess.
#[derive(Debug, Clone, PartialEq)]
struct Repo {
    host: String,
    /// `owner/name`
    slug: String,
    /// The git remote that points at it.
    remote: String,
}

/// `git@github.com:o/r.git`, `https://github.com/o/r`, `ssh://git@host/o/r.git`,
/// or gh-stack's `host:o/r`.
fn parse_repo(url: &str) -> Option<Repo> {
    let rest = url.trim().trim_end_matches(".git").trim_end_matches('/');
    let rest = rest.split_once("://").map_or(rest, |(_, r)| r);
    let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    let (host, path) = rest.split_once([':', '/'])?;
    let mut parts = path.rsplit('/');
    let (name, owner) = (parts.next()?, parts.next()?);
    (!host.is_empty() && !owner.is_empty() && !name.is_empty()).then(|| Repo {
        host: host.to_string(),
        slug: format!("{owner}/{name}"),
        remote: "origin".into(),
    })
}

fn repo(git: &Git, catalog: Option<&Catalog>) -> Result<Repo> {
    let remote = git.run(&["config", "gh-stack.remote"]).unwrap_or_else(|_| "origin".into());
    if let Some(r) = catalog.and_then(|c| parse_repo(&c.repository)) {
        return Ok(Repo { remote, ..r });
    }
    let url = git
        .run(&["remote", "get-url", &remote])
        .with_context(|| format!("there is no remote named {remote}"))?;
    let parsed = parse_repo(&url).with_context(|| format!("cannot tell the GitHub repository from the remote url {url}"))?;
    Ok(Repo { remote, ..parsed })
}

fn parse(text: &str) -> Result<Catalog> {
    let c: Catalog = serde_json::from_str(text).context("cannot parse .git/gh-stack")?;
    if c.schema_version != 1 {
        bail!(".git/gh-stack has schema version {}; tt only knows version 1", c.schema_version);
    }
    Ok(c)
}

fn read_catalog(git: &Git) -> Result<Option<Catalog>> {
    match read(&git.common_dir()?.join("gh-stack")) {
        Some(text) => parse(&text).map(Some),
        None => Ok(None),
    }
}

impl GitHub {
    /// Local branches with nothing that trunk lacks, and whether their
    /// upstream is gone. One git call per trunk.
    fn in_trunk(&self, git: &Git, catalog: &Catalog) -> HashMap<String, bool> {
        if let Some(known) = self.in_trunk.borrow().as_ref() {
            return known.clone();
        }
        let mut trunks: Vec<&str> = catalog.stacks.iter().map(|s| s.trunk.branch.as_str()).collect();
        trunks.sort();
        trunks.dedup();
        let mut found = HashMap::new();
        for trunk in trunks {
            let merged = format!("refs/heads/{trunk}");
            let out = git.run(&[
                "for-each-ref",
                "--merged",
                &merged,
                "--format=%(refname:short)%09%(upstream:track)",
                "refs/heads",
            ]);
            for (name, track) in out.unwrap_or_default().lines().filter_map(|l| l.split_once('\t')) {
                found.insert(name.to_string(), track.contains("gone"));
            }
        }
        *self.in_trunk.borrow_mut() = Some(found.clone());
        found
    }

    /// gh's catalog, corrected for what gh has not heard yet: a branch whose
    /// upstream is gone and whose commits are all in trunk is finished. gh
    /// only records a merge when one of its own commands next runs.
    fn catalog(&self, git: &Git) -> Result<Option<Catalog>> {
        let Some(mut catalog) = read_catalog(git)? else { return Ok(None) };
        let in_trunk = self.in_trunk(git, &catalog);
        for stack in &mut catalog.stacks {
            let trunk = stack.trunk.branch.clone();
            for b in stack
                .branches
                .iter_mut()
                .filter(|b| b.branch != trunk && in_trunk.get(&b.branch) == Some(&true))
            {
                b.pull_request.get_or_insert_with(GhPr::default).merged = true;
            }
        }
        Ok(Some(catalog))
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
/// `prs` are the open and merged pull requests of the stack's branches.
fn plan(catalog: Option<&Catalog>, stack: &Stack, current: &str, prs: &[Pr], repo: &Repo) -> Result<SubmitPlan> {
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
    // A branch needs a pull request if it has none that is open, and none
    // that was merged: a merged branch is finished, even where gh's catalog
    // has not heard of the merge yet.
    let has_pr = |b: &String| prs.iter().any(|p| &p.head_ref_name == b);
    let pairs: Vec<(String, String)> = t
        .iter()
        .enumerate()
        .filter(|(_, b)| !has_pr(b))
        .map(|(i, b)| (b.clone(), stack.below(i).to_string()))
        .collect();
    let submit = Step::Run(argv(&["gh", "stack", "submit"]));
    let publish = |before: Vec<Vec<String>>| -> Vec<Step> {
        let mut steps: Vec<Step> = before.into_iter().map(Step::Run).collect();
        steps.push(Step::Run(argv(&["gh", "stack", "push"])));
        if !pairs.is_empty() {
            steps.push(Step::CreateRequests(pairs.clone()));
        }
        steps.push(submit.clone());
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
        // Nothing about the stack's make-up changed. If it is on GitHub and
        // every branch already has its pull request, `gh stack push` is all
        // there is to do: it pushes, and refreshes gh's own record (PR
        // states, head and base commits). `gh stack submit` would push the
        // same way and then find nothing to create, retarget or link
        // (docs/gh-stack.md §4).
        let complete = g.number != 0 && pairs.is_empty() && g.active().iter().all(|b| b.pull_request.is_some());
        let steps = if complete {
            vec![Step::Run(argv(&["gh", "stack", "push"]))]
        } else {
            publish(vec![])
        };
        return Ok(SubmitPlan {
            steps,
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

    // The stack on GitHub cannot be edited in the middle: it has to be
    // dissolved and created again (docs/gh-stack.md §3).
    //
    // A push that makes a PR's base contain its head makes GitHub mark the PR
    // as merged. That happens when branches swap places: a PR whose base is
    // now above it has to be parked on trunk before the push, and a PR's base
    // can only be changed once the stack is dissolved.
    let parked: Vec<&Pr> = prs
        .iter()
        .filter(|p| p.state == "OPEN")
        .filter(|p| matches!((stack.index_of(&p.head_ref_name), stack.index_of(&p.base_ref_name)), (Some(head), Some(base)) if base > head))
        .collect();

    if g.number != 0 && parked.is_empty() {
        // Nothing swaps places (a branch was inserted or removed). Do all the
        // slow work while the old stack is still up: push, and let the user
        // write the new pull requests. Then dissolve and recreate in one go;
        // `gh stack submit` points each PR at its new base directly.
        let mut push = argv(&["git", "push", "--force-with-lease", "--atomic", &repo.remote]);
        push.extend(t.iter().cloned());
        let mut steps = vec![Step::Run(push)];
        if !pairs.is_empty() {
            steps.push(Step::CreateRequests(pairs.clone()));
        }
        steps.extend([argv(&["gh", "stack", "unstack", &g.number.to_string()]), init, back].map(Step::Run));
        steps.push(submit);
        return Ok(SubmitPlan {
            steps,
            replaces_remote: true,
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
    for pr in parked {
        let path = format!("repos/{}/pulls/{}", repo.slug, pr.number);
        let base = format!("base={}", stack.trunk);
        commands.push(argv(&[
            "gh",
            "api",
            "--hostname",
            &repo.host,
            "-X",
            "PATCH",
            &path,
            "-f",
            &base,
            "--silent",
        ]));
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
        Ok(self.catalog(git)?.and_then(|c| import(&c, branch)))
    }

    fn request_urls(&self, git: &Git) -> HashMap<String, String> {
        self.catalog(git).ok().flatten().map(|c| request_urls(&c)).unwrap_or_default()
    }

    fn refresh(&self, _git: &Git) {
        *self.in_trunk.borrow_mut() = None;
    }

    fn sync(&self, git: &Git) {
        // `gh stack view` refreshes pull request states (merged, queued) in
        // gh's catalog and touches nothing else (docs/gh-stack.md §2). It
        // fails when the current branch is in no gh stack; that is fine.
        // Nothing to ask when gh knows no repository on GitHub for the catalog.
        let on_github = read_catalog(git)
            .ok()
            .flatten()
            .is_some_and(|c| parse_repo(&c.repository).is_some());
        if !on_github {
            return;
        }
        let _ = Command::new("gh")
            .args(["stack", "view", "--json"])
            .current_dir(&git.dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }

    fn merged(&self, git: &Git) -> Vec<Merged> {
        let some = |s: &String| (!s.is_empty()).then(|| s.clone());
        let catalog = self.catalog(git).ok().flatten();
        let in_trunk = catalog.as_ref().map(|c| self.in_trunk(git, c)).unwrap_or_default();
        let branches = catalog.iter().flat_map(|c| &c.stacks).flat_map(|s| &s.branches);
        branches
            .filter_map(|b| {
                let pr = b.pull_request.as_ref().filter(|p| p.merged)?;
                Some(Merged {
                    branch: b.branch.clone(),
                    merged_head: some(&pr.merged_head),
                    last_tip: some(&b.head),
                    in_trunk: in_trunk.contains_key(&b.branch),
                })
            })
            .collect()
    }

    fn continue_command(&self, git: &Git) -> Option<Vec<String>> {
        // gh keeps a journal while its own cascading rebase or modify is under
        // way. Continuing with plain git would leave that journal behind and
        // the rest of gh's cascade undone.
        let dir = git.common_dir().ok()?;
        ["rebase", "modify"]
            .into_iter()
            .find(|kind| dir.join(format!("gh-stack-{kind}-state")).exists())
            .map(|kind| argv(&["gh", "stack", kind, "--continue"]))
    }

    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan> {
        let catalog = self.catalog(git)?;
        let current = git.current_branch().context("check out a branch of the stack first")?;
        let repo = repo(git, catalog.as_ref())?;
        let prs = pull_requests(git, &repo, &stack.names())?;
        plan(catalog.as_ref(), stack, &current, &prs, &repo)
    }

    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()> {
        for (i, step) in plan.steps.iter().enumerate() {
            println!("\n$ {step}");
            let result = match step {
                Step::Run(c) => match Command::new(&c[0]).args(&c[1..]).current_dir(&git.dir).status()?.success() {
                    true => Ok(()),
                    false => Err(anyhow::anyhow!("`{step}` failed")),
                },
                Step::CreateRequests(pairs) => repo(git, self.catalog(git)?.as_ref()).and_then(|r| create_prs(git, &r, pairs)),
            };
            if let Err(e) = result {
                let rest: Vec<String> = plan.steps[i + 1..].iter().map(|s| s.to_string()).collect();
                bail!("{e}; not run: {}", if rest.is_empty() { "nothing".into() } else { rest.join("; ") });
            }
        }
        Ok(())
    }
}

/// The GraphQL query for the newest open or merged pull request of each branch.
fn pr_query(branches: &[String]) -> String {
    let per_branch: Vec<String> = branches
        .iter()
        .enumerate()
        // A JSON string literal is also a valid GraphQL one.
        .map(|(i, b)| {
            let name = serde_json::to_string(b).unwrap_or_default();
            format!("b{i}: pullRequests(headRefName: {name}, states: [OPEN, MERGED], first: 5, orderBy: {{field: CREATED_AT, direction: DESC}}) {{ nodes {{ number state headRefName baseRefName }} }}")
        })
        .collect();
    format!(
        "query($owner: String!, $name: String!) {{ repository(owner: $owner, name: $name) {{ {} }} }}",
        per_branch.join(" ")
    )
}

/// Per branch at most one pull request: the open one, else the latest merged one.
fn parse_pr_response(json: &str) -> Result<Vec<Pr>> {
    let v: serde_json::Value = serde_json::from_str(json).context("unexpected answer from GitHub")?;
    let repo = v["data"]["repository"]
        .as_object()
        .context("GitHub did not return the repository")?;
    let mut out = vec![];
    for found in repo.values() {
        let prs: Vec<Pr> = serde_json::from_value(found["nodes"].clone()).unwrap_or_default();
        out.extend(prs.iter().find(|p| p.state == "OPEN").or(prs.first()).cloned());
    }
    Ok(out)
}

/// Open and merged pull requests of `branches`, in one request.
fn pull_requests(git: &Git, repo: &Repo, branches: &[String]) -> Result<Vec<Pr>> {
    if branches.is_empty() {
        return Ok(vec![]);
    }
    let (owner, name) = repo.slug.split_once('/').context("bad repository name")?;
    let out = Command::new("gh")
        .args([
            "api",
            "graphql",
            "--hostname",
            &repo.host,
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
            "-f",
        ])
        .arg(format!("query={}", pr_query(branches)))
        .current_dir(&git.dir)
        .output()
        .context("could not run gh")?;
    if !out.status.success() {
        bail!(
            "asking GitHub for pull requests failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_pr_response(&String::from_utf8_lossy(&out.stdout))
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

/// For each (branch, base): propose text from the branch's commits, let the
/// user edit it, create the pull request (ready for review, not a draft).
fn create_prs(git: &Git, repo: &Repo, pairs: &[(String, String)]) -> Result<()> {
    let dir = git.common_dir()?.join("tt");
    std::fs::create_dir_all(&dir)?;
    let (text_file, body_file) = (dir.join("PR_EDITMSG"), dir.join("PR_BODY"));
    for (branch, base) in pairs {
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
                "-R",
                &format!("{}/{}", repo.host, repo.slug),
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
    fn repo() -> Repo {
        parse_repo("github.com:o/r").unwrap()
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
        let p = plan(None, &stack(&["a", "b"]), "a", &[], &repo()).unwrap();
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
    fn same_branches_only_push_when_nothing_is_missing() {
        let c = parse(SUBMITTED).unwrap();
        let pr = |n, head: &str| Pr {
            number: n,
            state: "OPEN".into(),
            head_ref_name: head.into(),
            base_ref_name: "main".into(),
        };
        // On GitHub, every branch has its pull request: a push is the whole job.
        let p = plan(Some(&c), &stack(&["a", "b"]), "a", &[pr(1, "a"), pr(2, "b")], &repo()).unwrap();
        assert_eq!(p.steps, [Step::Run(argv(&["gh", "stack", "push"]))]);
        assert!(!p.moves_checkout && !p.replaces_remote);

        // A pull request is missing: create it, and submit to link it into the stack.
        let p = plan(Some(&c), &stack(&["a", "b"]), "a", &[pr(1, "a")], &repo()).unwrap();
        assert_eq!(cmds(&p), ["gh stack push", "gh stack submit"]);
        assert_eq!(
            p.steps[1],
            Step::CreateRequests(vec![("b".to_string(), "a".to_string())]),
            "between push and submit"
        );

        // Never submitted (no stack on GitHub yet): submit has to create it.
        let local = parse(LOCAL_ONLY).unwrap();
        let p = plan(Some(&local), &stack(&["a", "b"]), "a", &[pr(1, "a"), pr(2, "b")], &repo()).unwrap();
        assert_eq!(cmds(&p), ["gh stack push", "gh stack submit"]);
    }

    #[test]
    fn append_uses_add() {
        let c = parse(SUBMITTED).unwrap();
        let p = plan(Some(&c), &stack(&["a", "b", "c"]), "a", &[], &repo()).unwrap();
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
                state: "OPEN".into(),
                head_ref_name: "a".into(),
                base_ref_name: "main".into(),
            },
            Pr {
                number: 2,
                state: "OPEN".into(),
                head_ref_name: "b".into(),
                base_ref_name: "a".into(),
            },
        ];
        let p = plan(Some(&c), &stack(&["b", "a"]), "a", &prs, &repo()).unwrap();
        assert!(p.replaces_remote);
        assert_eq!(
            cmds(&p),
            [
                "gh stack unstack 4",
                "gh api --hostname github.com -X PATCH repos/o/r/pulls/2 -f base=main --silent",
                "gh stack init --base main b a",
                "git checkout a",
                "gh stack push",
                "gh stack submit"
            ]
        );
    }

    #[test]
    fn insert_keeps_the_old_stack_up_until_everything_else_is_done() {
        let c = parse(SUBMITTED).unwrap();
        let pr = |n, head: &str, base: &str| Pr {
            number: n,
            state: "OPEN".into(),
            head_ref_name: head.into(),
            base_ref_name: base.into(),
        };
        let prs = [pr(1, "a", "main"), pr(2, "b", "a")];
        let p = plan(Some(&c), &stack(&["a", "x", "b"]), "x", &prs, &repo()).unwrap();
        assert!(p.replaces_remote);
        let steps: Vec<String> = p.steps.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            steps,
            [
                "git push --force-with-lease --atomic origin a x b",
                "(open your editor, then create a pull request) for: x",
                "gh stack unstack 4",
                "gh stack init --base main a x b",
                "git checkout x",
                "gh stack submit",
            ]
        );
        assert!(
            !steps.iter().any(|s| s.contains("PATCH")),
            "no pull request is pointed at trunk for an insert"
        );
    }

    #[test]
    fn structural_change_to_unsubmitted_stack_unstacks_locally() {
        let c = parse(LOCAL_ONLY).unwrap();
        let p = plan(Some(&c), &stack(&["a", "x", "b"]), "x", &[], &repo()).unwrap();
        assert!(!p.replaces_remote);
        assert_eq!(
            cmds(&p)[..3],
            ["git checkout a", "gh stack unstack", "gh stack init --base main a x b"]
        );
    }

    #[test]
    fn only_branches_without_an_open_or_merged_pull_request_get_one() {
        let c = parse(SUBMITTED).unwrap();
        let pr = |n, state: &str, head: &str| Pr {
            number: n,
            state: state.into(),
            head_ref_name: head.into(),
            base_ref_name: "main".into(),
        };
        // `a` was merged on GitHub (gh's catalog does not know yet), `b` is open, `c` is new.
        let p = plan(
            Some(&c),
            &stack(&["a", "b", "c"]),
            "b",
            &[pr(1, "MERGED", "a"), pr(2, "OPEN", "b")],
            &repo(),
        )
        .unwrap();
        let creates: Vec<&Step> = p.steps.iter().filter(|s| matches!(s, Step::CreateRequests(_))).collect();
        assert_eq!(creates, [&Step::CreateRequests(vec![("c".into(), "b".into())])]);
        assert!(creates[0].to_string().contains("for: c"));

        // Nothing to create: the step is not there at all.
        let p = plan(
            Some(&c),
            &stack(&["a", "b"]),
            "b",
            &[pr(1, "MERGED", "a"), pr(2, "OPEN", "b")],
            &repo(),
        )
        .unwrap();
        assert_eq!(cmds(&p), ["gh stack push"]);
        assert_eq!(p.steps.len(), 1);
    }

    #[test]
    fn repository_is_read_from_gh_or_the_remote_url() {
        let r = |host: &str, slug: &str| {
            Some(Repo {
                host: host.into(),
                slug: slug.into(),
                remote: "origin".into(),
            })
        };
        assert_eq!(parse_repo("github.com:aws/aws-cdk"), r("github.com", "aws/aws-cdk"));
        assert_eq!(parse_repo("git@github.com:aws/aws-cdk.git\n"), r("github.com", "aws/aws-cdk"));
        assert_eq!(parse_repo("https://github.com/aws/aws-cdk"), r("github.com", "aws/aws-cdk"));
        assert_eq!(
            parse_repo("ssh://git@ghe.example.com/team/tool.git"),
            r("ghe.example.com", "team/tool")
        );
        assert_eq!(parse_repo(""), None);
        assert_eq!(parse_repo("/local/path"), None);
    }

    #[test]
    fn pull_request_lookup_prefers_open_and_knows_merged() {
        let q = pr_query(&["feat/a".to_string(), "we\"ird".to_string()]);
        assert!(
            q.contains(r#"b0: pullRequests(headRefName: "feat/a", states: [OPEN, MERGED]"#) && q.contains(r#"headRefName: "we\"ird""#),
            "{q}"
        );
        let answer = r#"{"data":{"repository":{
            "b0":{"nodes":[{"number":9,"state":"MERGED","baseRefName":"main","headRefName":"a"},{"number":3,"state":"OPEN","baseRefName":"main","headRefName":"a"}]},
            "b1":{"nodes":[{"number":4,"state":"MERGED","baseRefName":"main","headRefName":"b"}]},
            "b2":{"nodes":[]}}}}"#;
        let prs = parse_pr_response(answer).unwrap();
        let found: Vec<(u64, &str)> = prs.iter().map(|p| (p.number, p.state.as_str())).collect();
        assert_eq!(found, [(3, "OPEN"), (4, "MERGED")]);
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
