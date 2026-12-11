//! Publishing the stack: what `S` in `tt e` and `tt submit` have in common.

use crate::forge::{Forge, SubmitPlan};
use crate::git::Git;
use crate::model::{self, View};
use anyhow::{Context, Result, bail};
use std::io::{BufRead, Write};

/// Check that the stack can be published and work out the commands for it.
pub fn plan(git: &Git, forge: &dyn Forge, view: &View) -> Result<SubmitPlan> {
    if view.rebase.is_some() {
        bail!("a rebase is in progress; finish it first");
    }
    let stack = view.stack.as_ref().context("there is no stack here")?;
    let layout = view.layout.as_ref().context("there is no stack here")?;
    if layout.first_stale().is_some() {
        bail!("the stack needs a restack first (R in `tt e`)");
    }
    if let Some(b) = layout.branches.iter().find(|b| b.commits.is_empty()) {
        bail!("{} has no commits; the forge would close its pull request", b.name);
    }
    if !view.head_branch.as_ref().is_some_and(|b| stack.index_of(b).is_some()) {
        bail!("check out a branch of the stack first");
    }
    let plan = forge.plan_submit(git, stack)?;
    if plan.moves_checkout && !git.is_clean() {
        bail!("commit or stash your changes first: publishing moves the checkout");
    }
    Ok(plan)
}

/// The plan in words, for the confirmation.
pub fn describe(plan: &SubmitPlan) -> Vec<String> {
    let mut lines = vec!["Publish this stack? This will run:".to_string(), String::new()];
    lines.extend(plan.steps.iter().map(|s| format!("  {s}")));
    if plan.replaces_remote {
        lines.extend([
            String::new(),
            "The stack on the forge is deleted and recreated. Pull requests are kept.".into(),
        ]);
    }
    lines
}

/// Only an explicit yes counts; end of input does not.
fn confirmed(answer: &str) -> bool {
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// `tt submit`: show the plan, ask on the terminal, run it.
pub fn run_cli(git: &Git, forge: &dyn Forge) -> Result<()> {
    let view = model::load(git, forge)?;
    let plan = plan(git, forge, &view)?;
    for line in describe(&plan) {
        println!("{line}");
    }
    print!("\nRun these? [y/N] ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    if !confirmed(&answer) {
        println!("Not published.");
        return Ok(());
    }
    forge.submit(git, &plan)?;
    println!("\nPublished.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::confirmed;

    #[test]
    fn only_yes_confirms() {
        assert!(confirmed("y\n") && confirmed("Yes\n") && confirmed("  YES  "));
        assert!(!confirmed("\n") && !confirmed("") && !confirmed("n\n") && !confirmed("yep\n"));
    }
}
