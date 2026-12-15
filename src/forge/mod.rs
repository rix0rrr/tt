//! Everything forge-specific sits behind this trait. Nothing outside this
//! module knows about GitHub.

use crate::git::Git;
use crate::state::Stack;
use anyhow::Result;
use std::collections::HashMap;

pub mod github;

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// A command, as argv.
    Run(Vec<String>),
    /// Create a pull request for each (branch, base branch), after the user
    /// has edited its title and description.
    CreateRequests(Vec<(String, String)>),
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Step::Run(argv) => write!(f, "{}", argv.join(" ")),
            Step::CreateRequests(pairs) => {
                let names: Vec<&str> = pairs.iter().map(|(branch, _)| branch.as_str()).collect();
                write!(f, "(open your editor, then create a pull request) for: {}", names.join(", "))
            }
        }
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct SubmitPlan {
    /// What to do, in order.
    pub steps: Vec<Step>,
    /// The stack on the forge is deleted and recreated.
    pub replaces_remote: bool,
    /// The commands move the checkout, so the working tree must be clean.
    pub moves_checkout: bool,
}

/// A branch whose pull request was merged.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Merged {
    pub branch: String,
    /// The commit that was merged (the pull request's head at that moment),
    /// if the forge recorded it.
    pub merged_head: Option<String>,
    /// The branch's local tip when the forge's tool last saw it, if recorded.
    /// Lets a branch be recognized after it was deleted locally.
    pub last_tip: Option<String>,
    /// The local branch still exists and everything on it is in trunk.
    pub in_trunk: bool,
}

pub trait Forge {
    /// The forge's stack containing `branch`, if any. Read-only.
    fn import(&self, git: &Git, branch: &str) -> Result<Option<Stack>>;
    /// Web address of the open pull request of each branch that has one.
    fn request_urls(&self, _git: &Git) -> HashMap<String, String> {
        HashMap::new()
    }
    /// Called at the start of every load: forget anything remembered about
    /// the repository.
    fn refresh(&self, _git: &Git) {}
    /// After a fetch: let the forge's tool bring its own record of pull
    /// request states up to date. Best effort.
    fn sync(&self, _git: &Git) {}
    /// Branches whose pull request the forge has merged.
    fn merged(&self, _git: &Git) -> Vec<Merged> {
        Vec::new()
    }
    /// The command that continues the rebase in progress, if it was started by
    /// the forge's own tool and has to be continued through it.
    fn continue_command(&self, _git: &Git) -> Option<Vec<String>> {
        None
    }
    /// Commands that publish `stack`, for display and confirmation.
    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan>;
    /// Run the plan with the terminal handed over to the forge tool.
    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()>;
}

pub fn detect() -> Box<dyn Forge> {
    Box::new(github::GitHub::default())
}
