//! Everything forge-specific sits behind this trait. Nothing outside this
//! module knows about GitHub.

use crate::git::Git;
use crate::state::Stack;
use anyhow::Result;

pub mod github;

#[derive(Debug, Default, PartialEq)]
pub struct SubmitPlan {
    /// Commands to run in order, as argv.
    pub commands: Vec<Vec<String>>,
    /// The stack on the forge is deleted and recreated.
    pub replaces_remote: bool,
    /// The commands move the checkout, so the working tree must be clean.
    pub moves_checkout: bool,
}

pub trait Forge {
    /// The forge's stack containing `branch`, if any. Read-only.
    fn import(&self, git: &Git, branch: &str) -> Result<Option<Stack>>;
    /// Commands that publish `stack`, for display and confirmation.
    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan>;
    /// Run the plan with the terminal handed over to the forge tool.
    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()>;
}

pub fn detect() -> Box<dyn Forge> {
    Box::new(github::GitHub)
}
