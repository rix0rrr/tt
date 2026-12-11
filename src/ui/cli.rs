//! Operations run straight from the command line, without the TUI.

use crate::forge::Forge;
use crate::git::Git;
use crate::model;
use crate::ops::{self, Op, Outcome};
use anyhow::{Context, Result, bail};

#[derive(Debug, PartialEq)]
pub enum Restacked {
    /// The branches already sat on each other.
    Nothing,
    Done,
    /// git stopped on a conflict; the rebase is the user's to finish.
    Stopped,
}

/// `tt restack`: what `R` does in `tt e`.
pub fn restack(git: &Git, forge: &dyn Forge) -> Result<Restacked> {
    let view = model::load(git, forge)?;
    if let Some(why) = &view.readonly {
        bail!("{why}");
    }
    let stack = view.stack.as_ref().context("there is no stack here")?;
    let layout = view.layout.as_ref().context("there is no stack here")?;
    if layout.first_stale().is_none() {
        return Ok(Restacked::Nothing);
    }
    let plan = ops::plan(stack, layout, &Op::Restack { upto: None, trunk: false })?;
    Ok(match ops::execute(git, forge, stack, &plan)? {
        Outcome::Done => Restacked::Done,
        Outcome::RebaseStopped => Restacked::Stopped,
    })
}
