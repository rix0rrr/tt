//! `tt e` and `tt m`: event loop, key handling, prompts.

use super::explorer::Explorer;
use super::timeline::{self, Cursor};
use crate::diff::Source;
use crate::forge::{Forge, SubmitPlan};
use crate::git::Git;
use crate::model::{self, Kind, Label, Row, View};
use crate::ops::{self, Op, Outcome};
use crate::state::{self, Branch, Managed, Stack};
use anyhow::{Context, Result, bail};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Clear, Padding, Paragraph, Widget};
use std::io::IsTerminal;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    Edit,
    /// Pick a branch, check it out, exit.
    Move,
}

/// Hands the terminal to another program (editor, gh) and takes it back.
pub trait Screen {
    fn suspend(&mut self);
    fn resume(&mut self);
    /// While suspended: wait for Enter, so that what a command printed can be read.
    fn pause(&mut self) {}
    /// Give the terminal back for good: tt is about to exit.
    fn leave(&mut self) {}
}

enum Then {
    AddBranch(String),
    Rename(String),
}

enum Action {
    Op(Op),
    Submit(SubmitPlan),
    DeleteBranches(Vec<String>),
}

enum Prompt {
    Input {
        title: String,
        buf: String,
        then: Then,
    },
    Confirm {
        lines: Vec<String>,
        then: Action,
    },
    /// The forge's stack changed under unpublished changes: whose wins?
    Conflict,
    /// Choose an existing branch to insert into the stack at index `at`.
    Pick {
        items: Vec<String>,
        idx: usize,
        at: usize,
    },
    Help,
}

const HELP: &[&str] = &[
    "j k      move            h l     branch / commit column",
    "g G      top / bottom    Space   explore: a commit, or on a branch name",
    "                                 everything that branch adds",
    "m        check out the selected branch (restacking up to it if it is",
    "         above the restack line) or commit",
    "J K      move the selected commit or branch down / up",
    "[ ]      shift the selected branch label down / up",
    "R        restack: put stale branches back on the branches below them",
    "B        rebase: move the whole stack onto local trunk's tip, and restack;",
    "         shows the git command and the commits first, and asks",
    "         (does not fetch: f does that, and fast-forwards trunk)",
    "c        continue a stopped rebase (after resolving and `git add`)",
    "u        undo last operation",
    "s        squash commit into the one below",
    "w        reword commit   d       drop commit / remove branch from stack",
    "E        edit the whole stack in your editor (git rebase -i --update-refs)",
    "b        add branch at commit    a  add existing branch to stack",
    "n        rename branch   D       delete unpushed or gone branch",
    "f        fetch, fast-forward trunk, refresh pull request states, delete",
    "         local branches that are merged and gone upstream",
    "S        submit to forge",
    "I        drop unpublished structure changes",
    "r        reload          q Esc   quit / close",
    "",
    "Explorer: Tab focus, j k move, d u page, n N hunk, s stage/unstage.",
    "          R B S E f u I c work there too, and close it.",
    "",
    "Column after the branch name, compared with the pushed copy:",
    "  ↑n  n commits not pushed yet     ↓n  n commits on the remote you lack",
    "  ⇅   both: needs a force push     ?   the remote branch was deleted",
    "A gray label with (merged) inside the stack: merged on the forge, but its",
    "commits are still in your stack. Fetch (f) and rebase (B). Just above",
    "trunk: a finished branch that still exists locally; fetch (f) deletes it.",
    "[PR] after a title links to the pull request (in terminals with hyperlinks).",
    "Branches above the `needs restack` line are stale. An operation that",
    "reaches up there restacks first.",
    "`needs rebase` above trunk: trunk has moved and the stack still carries",
    "commits of a branch that was merged. (Trunk moving alone does not show it.)",
];

pub struct App {
    git: Git,
    forge: Box<dyn Forge>,
    mode: Mode,
    pub view: View,
    pub cursor: Cursor,
    pub explorer: Option<Explorer>,
    pub msg: String,
    prompt: Option<Prompt>,
    fingerprint: String,
    loaded_at: Instant,
    pub quit: bool,
    /// The terminal renders hyperlinks.
    pub links: bool,
}

impl App {
    pub fn new(git: Git, forge: Box<dyn Forge>, mode: Mode) -> App {
        let mut app = App {
            git,
            forge,
            mode,
            view: View::default(),
            cursor: Cursor {
                row: 0,
                on_branch: mode == Mode::Move,
            },
            explorer: None,
            msg: String::new(),
            prompt: None,
            fingerprint: String::new(),
            loaded_at: Instant::now(),
            quit: false,
            links: false,
        };
        app.reload();
        app.cursor.row = app
            .view
            .rows
            .iter()
            .position(|r| r.label.as_ref().is_some_and(|l| l.current))
            .unwrap_or(0);
        app
    }

    pub fn reload(&mut self) {
        match model::load(&self.git, self.forge.as_ref()) {
            Ok(v) => self.view = v,
            Err(e) => self.msg = e.to_string(),
        }
        self.cursor.row = self.cursor.row.min(self.view.rows.len().saturating_sub(1));
        // Rows can shift under the cursor. The restack line is not selectable.
        if self.row().is_some_and(|r| r.kind.is_line()) {
            self.cursor.row = (self.cursor.row + 1).min(self.view.rows.len().saturating_sub(1));
        }
        if let Some(ex) = &mut self.explorer
            && (ex.reload(&self.git).is_err() || (ex.can_stage() && ex.files.is_empty()))
        {
            self.explorer = None;
        }
        self.fingerprint = format!("{}{}", self.view.status, ref_stamps(&self.git));
        self.loaded_at = Instant::now();
        if self.view.managed == Managed::Conflict && self.prompt.is_none() && self.mode == Mode::Edit {
            self.prompt = Some(Prompt::Conflict);
        }
    }

    /// Take in a fingerprint computed at `taken`: reload if the repository
    /// changed since the view was built. Fingerprints from before the last
    /// reload are stale and ignored.
    pub fn observe(&mut self, taken: Instant, fingerprint: &str) {
        if taken >= self.loaded_at && fingerprint != self.fingerprint {
            self.reload();
        }
    }

    /// Check for outside changes right now. The TUI does this on a background
    /// thread instead (see `run`), because `git status` can take a while.
    pub fn tick(&mut self) {
        let taken = Instant::now();
        self.observe(taken, &fingerprint(&self.git));
    }

    fn row(&self) -> Option<&Row> {
        self.view.rows.get(self.cursor.row)
    }

    fn sel_commit(&self) -> Result<String> {
        match self.row() {
            Some(Row {
                kind: Kind::Commit(c),
                phase: None,
                ..
            }) if !self.cursor.on_branch => Ok(c.sha.clone()),
            _ => bail!("select a commit first (l)"),
        }
    }

    fn sel_branch(&self) -> Result<Label> {
        match self.row() {
            Some(Row {
                label: Some(l),
                branch: Some(_),
                ..
            }) if self.cursor.on_branch && !l.merged => Ok(l.clone()),
            _ => bail!("select a branch first (h)"),
        }
    }

    fn label_rows(&self) -> Vec<usize> {
        self.view
            .rows
            .iter()
            .enumerate()
            // Merged branches are shown for orientation only.
            .filter(|(_, r)| r.label.as_ref().is_some_and(|l| !l.merged))
            .map(|(i, _)| i)
            .collect()
    }

    fn step(&mut self, down: bool) {
        let last = self.view.rows.len().saturating_sub(1);
        self.cursor.row = if self.cursor.on_branch {
            let labels = self.label_rows();
            let next = match down {
                true => labels.iter().find(|&&i| i > self.cursor.row),
                false => labels.iter().rev().find(|&&i| i < self.cursor.row),
            };
            *next.unwrap_or(&self.cursor.row)
        } else if down {
            (self.cursor.row + 1).min(last)
        } else {
            self.cursor.row.saturating_sub(1)
        };
        // The restack line is not selectable: step over it.
        let on_line = |app: &App| app.row().is_some_and(|r| r.kind.is_line());
        if on_line(self) {
            self.cursor.row = if down {
                (self.cursor.row + 1).min(last)
            } else {
                self.cursor.row.saturating_sub(1)
            };
        }
    }

    /// Check out a branch. One above the restack line is restacked first, up to
    /// and including itself, so that you never land on stale history.
    fn checkout(&mut self, name: String, screen: &mut dyn Screen) -> Result<()> {
        let stale = self.view.readonly.is_none()
            && match (&self.view.stack, &self.view.layout) {
                (Some(s), Some(l)) => matches!((s.index_of(&name), l.first_stale()), (Some(i), Some(first)) if i >= first),
                _ => false,
            };
        if stale {
            self.run_op(
                Op::Restack {
                    upto: Some(name.clone()),
                    trunk: false,
                },
                screen,
            );
            if self.msg.starts_with("done (") {
                self.msg = format!("restacked up to {name} (u to undo)");
            }
            return Ok(());
        }
        self.git_visible(&["checkout", &name], screen)?;
        self.reload();
        Ok(())
    }

    /// Check out what the cursor is on: a branch (restacking up to it if it
    /// is stale), or a single commit with a detached HEAD.
    fn checkout_selected(&mut self, screen: &mut dyn Screen) -> Result<()> {
        let row = self.row().context("nothing selected")?;
        match (&row.label, row.sha()) {
            (Some(l), _) if self.cursor.on_branch => self.checkout(l.name.clone(), screen),
            (_, Some(sha)) => {
                let sha = sha.to_string();
                self.git_visible(&["checkout", "--detach", &sha], screen)?;
                self.reload();
                self.msg = format!("checked out commit {}; HEAD is detached", &sha[..7.min(sha.len())]);
                Ok(())
            }
            _ => bail!("select a branch or a commit"),
        }
    }

    fn open_explorer(&mut self) {
        // On a branch label: everything the branch adds. Otherwise the one row.
        let is_branch = |r: &&Row| self.cursor.on_branch && r.label.as_ref().is_some_and(|l| !l.merged);
        let branch = self.row().filter(is_branch).and_then(|r| r.branch);
        let source = match (
            branch.and_then(|i| self.view.layout.as_ref()?.branches.get(i)),
            self.row().map(|r| &r.kind),
        ) {
            (Some(b), _) => Source::Range {
                base: b.base.clone(),
                tip: b.tip.clone(),
                name: b.name.clone(),
            },
            (_, Some(Kind::Commit(c))) | (_, Some(Kind::Trunk(c))) => Source::Commit(c.sha.clone()),
            (_, Some(Kind::WorkingCopy(_))) => Source::WorkingCopy,
            (_, Some(Kind::Staged(_))) => Source::Staged,
            _ => return,
        };
        match Explorer::open(&self.git, source) {
            Ok(e) => self.explorer = Some(e),
            Err(e) => self.msg = e.to_string(),
        }
    }

    /// Plan `op` against the stack on screen and run it.
    fn execute(&self, op: &Op, screen: &mut dyn Screen) -> Result<Outcome> {
        let stack = self.view.stack.as_ref().context("there is no stack")?;
        let plan = ops::plan(stack, self.view.layout.as_ref().context("there is no stack")?, op)?;
        // A rebase gets the terminal: git shows its own progress and, when it
        // stops, says why.
        let takes_terminal = plan.rebase.is_some();
        if takes_terminal {
            screen.suspend();
        }
        let outcome = ops::execute(&self.git, self.forge.as_ref(), stack, &plan);
        if takes_terminal {
            if matches!(outcome, Ok(Outcome::RebaseStopped)) {
                screen.pause();
            }
            screen.resume();
        }
        outcome
    }

    fn run_op(&mut self, mut op: Op, screen: &mut dyn Screen) {
        let mut restack_stopped = false;
        let result = (|| -> Result<Outcome> {
            if let Some(why) = &self.view.readonly {
                bail!("{why}");
            }
            // An operation that reaches above the restack line needs the stack
            // in order first. Do that for the user rather than send them away.
            let in_the_way = match (&self.view.stack, &self.view.layout) {
                (Some(stack), Some(layout)) => ops::needs_restack_first(stack, layout, &op),
                _ => false,
            };
            if in_the_way {
                if !self.git.is_clean() {
                    bail!("this needs a restack first, and then a clean working tree: commit or stash your changes");
                }
                // Restacking rewrites commits. Each branch keeps its commits in
                // order, so the one meant is found again by its position.
                let layout = self.view.layout.as_ref();
                let position = op.sha_mut().and_then(|sha| layout?.position(sha));
                if self.execute(&Op::Restack { upto: None, trunk: false }, screen)? == Outcome::RebaseStopped {
                    restack_stopped = true;
                    return Ok(Outcome::RebaseStopped);
                }
                self.reload();
                if let (Some(sha), Some(position)) = (op.sha_mut(), position) {
                    *sha = self
                        .view
                        .layout
                        .as_ref()
                        .and_then(|l| l.at(&position))
                        .context("lost track of the commit while restacking")?
                        .clone();
                }
            }
            self.execute(&op, screen)
        })();
        self.reload();
        self.msg = match result {
            Ok(Outcome::Done) => "done (u to undo)".into(),
            Ok(Outcome::RebaseStopped) if restack_stopped => {
                "the stack had to be restacked first, and that stopped: resolve the conflicts, press c, then repeat".into()
            }
            Ok(Outcome::RebaseStopped) => "rebase stopped: resolve the conflicts and `git add` them, then press c to continue".into(),
            Err(e) => e.to_string(),
        };
        // Keep the cursor on the branch that was acted on.
        let name = match &op {
            Op::MoveBranch { name, .. } | Op::ShiftLabel { name, .. } | Op::AddBranch { name, .. } | Op::Rename { to: name, .. } => name,
            _ => return,
        };
        if let Some(i) = self
            .view
            .rows
            .iter()
            .position(|r| r.label.as_ref().is_some_and(|l| &l.name == name))
        {
            self.cursor = Cursor { row: i, on_branch: true };
        }
    }

    fn try_or_msg(&mut self, f: impl FnOnce(&mut App) -> Result<()>) {
        if let Err(e) = f(self) {
            self.msg = e.to_string();
        }
    }

    fn confirm(&mut self, question: String, op: Op) {
        self.prompt = Some(Prompt::Confirm {
            lines: vec![question, String::new(), "y: yes    any other key: cancel".into()],
            then: Action::Op(op),
        });
    }

    /// Before rebasing onto trunk: show the git command and the commits it
    /// will replay, and ask.
    fn prepare_rebase(&mut self) -> Result<()> {
        if let Some(why) = &self.view.readonly {
            bail!("{why}");
        }
        let op = Op::Restack { upto: None, trunk: true };
        let stack = self.view.stack.as_ref().context("there is no stack")?;
        let plan = ops::plan(stack, self.view.layout.as_ref().context("there is no stack")?, &op)?;
        let Some(rb) = &plan.rebase else {
            // Nothing to replay (only empty branches): no question to ask.
            self.prompt = Some(Prompt::Confirm {
                lines: vec![
                    format!("Move the stack onto {}? It has no commits to replay.", stack.trunk),
                    String::new(),
                    "y: yes    any other key: cancel".into(),
                ],
                then: Action::Op(op),
            });
            return Ok(());
        };
        let short = |sha: &str| sha.chars().take(7).collect::<String>();
        let commits: Vec<&str> = rb.todo.lines().filter_map(|l| l.strip_prefix("pick ")).collect();
        let layout = self.view.layout.as_ref().context("there is no stack")?;
        // Only when the stack actually moves onto trunk are these left behind.
        let left_out: &[String] = if rb.onto == layout.onto { &layout.left_behind } else { &[] };
        let wanted: Vec<&str> = commits.iter().copied().chain(left_out.iter().map(String::as_str)).collect();
        let listing = self
            .git
            .run(&[&["log", "--no-walk=unsorted", "--format=%H%x09%s"][..], &wanted[..]].concat())
            .unwrap_or_default();
        let subjects: std::collections::HashMap<&str, &str> = listing.lines().filter_map(|l| l.split_once('\t')).collect();
        let todo: Vec<String> = rb
            .todo
            .lines()
            .map(|l| match l.strip_prefix("pick ") {
                Some(sha) => format!("  pick {} {}", short(sha), subjects.get(sha).copied().unwrap_or("")),
                None => format!("  {l}"),
            })
            .collect();
        let branches = todo.len() - commits.len() + 1;
        let mut lines = vec![
            format!("Rebase the stack onto {}? This will run:", stack.trunk),
            String::new(),
            format!("  git rebase -i --empty=drop --onto {0} {0} {1}", short(&rb.onto), rb.branch),
            String::new(),
            format!(
                "with this todo list ({} commit{}, {} branch{}):",
                commits.len(),
                if commits.len() == 1 { "" } else { "s" },
                branches,
                if branches == 1 { "" } else { "es" }
            ),
            String::new(),
        ];
        // A tall stack does not fit: show both ends.
        const HEAD: usize = 10;
        const TAIL: usize = 3;
        if todo.len() > HEAD + TAIL + 1 {
            lines.extend(todo[..HEAD].iter().cloned());
            lines.push(format!("  … {} more lines …", todo.len() - HEAD - TAIL));
            lines.extend(todo[todo.len() - TAIL..].iter().cloned());
        } else {
            lines.extend(todo);
        }
        if !left_out.is_empty() {
            // Shown newest first, like the timeline. These are dropped, so
            // anything here that was never merged would be lost: let it be seen.
            let n = left_out.len();
            lines.extend([
                String::new(),
                format!(
                    "Not replayed: {n} commit{} of branches that are merged or were removed from under the stack:",
                    if n == 1 { "" } else { "s" }
                ),
                String::new(),
            ]);
            const SHOWN: usize = 8;
            for sha in left_out.iter().rev().take(SHOWN) {
                lines.push(format!("  {} {}", short(sha), subjects.get(sha.as_str()).copied().unwrap_or("")));
            }
            if n > SHOWN {
                lines.push(format!("  … {} more …", n - SHOWN));
            }
        }
        lines.extend([
            String::new(),
            format!("Commits whose change {} already contains are left out.", stack.trunk),
            String::new(),
            "y: run    any other key: cancel".into(),
        ]);
        self.prompt = Some(Prompt::Confirm {
            lines,
            then: Action::Op(op),
        });
        Ok(())
    }

    fn prepare_submit(&mut self) -> Result<()> {
        let plan = super::submit::plan(&self.git, self.forge.as_ref(), &self.view)?;
        let mut lines = super::submit::describe(&plan);
        lines.extend([String::new(), "y: run    any other key: cancel".into()]);
        self.prompt = Some(Prompt::Confirm {
            lines,
            then: Action::Submit(plan),
        });
        Ok(())
    }

    fn submit(&mut self, plan: &SubmitPlan, screen: &mut dyn Screen) {
        screen.suspend();
        let result = self.forge.submit(&self.git, plan);
        println!(
            "\n{}\nPress Enter to return to tt.",
            match &result {
                Ok(()) => "Published.".to_string(),
                Err(e) => format!("Failed: {e}"),
            }
        );
        let _ = std::io::stdin().read_line(&mut String::new());
        screen.resume();
        self.reload();
        self.msg = result.map(|()| "published".to_string()).unwrap_or_else(|e| e.to_string());
    }

    /// Run a git command that can take a while, with the terminal handed to
    /// git as for `gh stack`. If it fails, wait so that the reason can be read.
    fn git_visible(&self, args: &[&str], screen: &mut dyn Screen) -> Result<()> {
        screen.suspend();
        let result = self.git.visible(args, &[]);
        if !matches!(result, Ok((true, _))) {
            screen.pause();
        }
        screen.resume();
        match result? {
            (true, _) => Ok(()),
            (false, err) => bail!(
                "git {} failed{}",
                args[0],
                err.lines().next().map(|l| format!(": {l}")).unwrap_or_default()
            ),
        }
    }

    /// Continue the rebase that is stopped, with the terminal handed over:
    /// git may open the editor for a commit message, and says what is still
    /// unresolved if it cannot go on.
    fn continue_rebase(&mut self, screen: &mut dyn Screen) -> Result<()> {
        if self.view.rebase.is_none() {
            bail!("no rebase is in progress");
        }
        screen.suspend();
        let ran = match self.forge.continue_command(&self.git) {
            // Started by the forge's tool: it has more to do than git knows.
            Some(argv) => std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .current_dir(&self.git.dir)
                .status()
                .map(|s| s.success())
                .map_err(Into::into),
            None => self.git.visible(&["rebase", "--continue"], &[]).map(|(ok, _)| ok),
        };
        if !matches!(ran, Ok(true)) {
            screen.pause();
        }
        screen.resume();
        self.reload();
        ran?;
        self.msg = match &self.view.rebase {
            None => "rebase finished".into(),
            Some(rb) if rb.conflicts.is_empty() => "the rebase is not finished yet: press c again".into(),
            Some(_) => "still stopped: resolve the conflicts and `git add` them, then press c".into(),
        };
        Ok(())
    }

    fn fetch(&mut self, screen: &mut dyn Screen) -> Result<()> {
        let remotes = self.git.run(&["remote"])?;
        let remote = remotes
            .lines()
            .find(|r| *r == "origin")
            .or(remotes.lines().next())
            .context("there is no remote")?
            .to_string();
        self.git_visible(&["fetch", "--prune", &remote], screen)?;
        // Merges on the forge delete remote branches; let the forge's tool
        // record which pull requests are merged, so finished branches leave
        // the stack.
        self.forge.sync(&self.git);
        self.msg = "fetched".into();
        // Fast-forward trunk so that restacking picks up what was merged.
        if let Some(trunk) = self.view.stack.as_ref().map(|s| s.trunk.clone()) {
            let forwarded = match self.view.head_branch.as_ref() == Some(&trunk) {
                true => self.git_visible(&["merge", "--ff-only", &format!("{remote}/{trunk}")], screen),
                false => self.git_visible(&["fetch", &remote, &format!("{trunk}:{trunk}")], screen),
            };
            if forwarded.is_err() {
                self.msg = format!("fetched; {trunk} could not be fast-forwarded");
            }
        }
        self.reload();
        self.prune_finished()
    }

    fn delete_branches(&mut self, names: &[String]) -> Result<usize> {
        if names.is_empty() {
            return Ok(0);
        }
        let mut args = vec!["branch", "-D"];
        args.extend(names.iter().map(String::as_str));
        self.git.run(&args)?;
        self.reload();
        Ok(names.len())
    }

    /// After a fetch: delete local branches that are merged on the forge and
    /// gone upstream. Those with nothing trunk lacks go without asking; the
    /// others hold commits that exist nowhere else, so they are listed first.
    fn prune_finished(&mut self) -> Result<()> {
        let (empty, holding): (Vec<_>, Vec<_>) = self.view.finished.iter().cloned().partition(|(_, in_trunk)| *in_trunk);
        let empty: Vec<String> = empty.into_iter().map(|(name, _)| name).collect();
        let n = self.delete_branches(&empty)?;
        if n > 0 {
            self.msg = format!("{}; deleted {n} merged branch{}", self.msg, if n == 1 { "" } else { "es" });
        }
        if holding.is_empty() {
            return Ok(());
        }
        let names: Vec<String> = holding.into_iter().map(|(name, _)| name).collect();
        let mut lines = vec![
            format!(
                "Delete {} more local branch{}?",
                names.len(),
                if names.len() == 1 { "" } else { "es" }
            ),
            String::new(),
            "Their pull requests are merged and their remote branches are gone, but".into(),
            "they hold commits that are not in trunk as such (normal after a squash".into(),
            "merge). A local commit that never made it into the pull request would".into(),
            "be lost with them.".into(),
            String::new(),
        ];
        const SHOWN: usize = 12;
        lines.extend(names.iter().take(SHOWN).map(|n| format!("  {n}")));
        if names.len() > SHOWN {
            lines.push(format!("  … {} more …", names.len() - SHOWN));
        }
        lines.extend([String::new(), "y: delete    any other key: keep".into()]);
        self.prompt = Some(Prompt::Confirm {
            lines,
            then: Action::DeleteBranches(names),
        });
        Ok(())
    }

    /// Drop tt's unpublished copy and follow the forge's stack again.
    fn import(&mut self) -> Result<()> {
        if self.view.managed == Managed::Forge {
            bail!("already following the forge's stack");
        }
        let mut names = self.view.stack.as_ref().map(|s| s.names()).unwrap_or_default();
        names.extend(self.view.head_branch.clone());
        let theirs = names
            .iter()
            .find_map(|n| self.forge.import(&self.git, n).unwrap_or(None))
            .context("the forge has no stack for these branches")?;
        let mine = self.view.stack.clone().unwrap_or_default();
        state::save_stack(&self.git, self.forge.as_ref(), &theirs, &mine)?;
        self.reload();
        self.msg = "following the forge's stack".into();
        Ok(())
    }

    fn pick_existing(&mut self) -> Result<()> {
        let stack = self.view.stack.clone().unwrap_or_else(|| Stack {
            trunk: state::detect_trunk(&self.git),
            branches: vec![],
        });
        let items: Vec<String> = self
            .git
            .local_branches()?
            .into_iter()
            .filter(|b| *b != stack.trunk && stack.index_of(b).is_none())
            .collect();
        if items.is_empty() {
            bail!("every local branch is already in the stack");
        }
        // Insert above the branch under the cursor (above trunk: at the bottom).
        let at = self.row().and_then(|r| r.branch).map_or(0, |i| i + 1);
        self.prompt = Some(Prompt::Pick { items, idx: 0, at });
        Ok(())
    }

    fn add_existing(&mut self, name: String, at: usize, screen: &mut dyn Screen) -> Result<()> {
        if self.view.stack.is_some() {
            self.run_op(Op::AddExisting { name, at }, screen);
            return Ok(());
        }
        let stack = Stack {
            trunk: state::detect_trunk(&self.git),
            branches: vec![Branch { name, base: String::new() }],
        };
        state::save_stack(&self.git, self.forge.as_ref(), &stack, &Stack::default())?;
        self.reload();
        Ok(())
    }

    fn timeline_key(&mut self, c: char, screen: &mut dyn Screen) -> Result<()> {
        match c {
            'j' => self.step(true),
            'k' => self.step(false),
            'g' => self.cursor.row = 0,
            'G' => self.cursor.row = self.view.rows.len().saturating_sub(1),
            'l' => self.cursor.on_branch = false,
            'h' => {
                // Go to the label of the branch this row belongs to.
                let labels = self.label_rows();
                let own = labels
                    .iter()
                    .rev()
                    .find(|&&i| i <= self.cursor.row)
                    .or(labels.first())
                    .context("no branches")?;
                self.cursor = Cursor {
                    row: *own,
                    on_branch: true,
                };
            }
            ' ' => self.open_explorer(),
            'r' => self.reload(),
            '?' => self.prompt = Some(Prompt::Help),
            'q' | '\x1b' => self.quit = true,
            'm' => self.checkout_selected(screen)?,
            'E' => self.run_op(Op::Edit, screen),
            'J' | 'K' => {
                let up = c == 'K';
                let op = match self.cursor.on_branch {
                    true => Op::MoveBranch {
                        name: self.sel_branch()?.name,
                        up,
                    },
                    false => Op::MoveCommit {
                        sha: self.sel_commit()?,
                        up,
                    },
                };
                // Follow a moved commit: one row over, where its subject now is.
                let moved = match (self.cursor.on_branch, self.row().map(|r| &r.kind)) {
                    (false, Some(Kind::Commit(c))) => Some(c.subject.clone()),
                    _ => None,
                };
                let before = self.cursor.row;
                self.run_op(op, screen);
                let target = if up { before.saturating_sub(1) } else { before + 1 };
                if let (Some(subject), Some(Kind::Commit(c))) = (moved, self.view.rows.get(target).map(|r| &r.kind))
                    && c.subject == subject
                {
                    self.cursor.row = target;
                }
            }
            '[' | ']' => self.run_op(
                Op::ShiftLabel {
                    name: self.sel_branch()?.name,
                    up: c == ']',
                },
                screen,
            ),
            'c' => self.continue_rebase(screen)?,
            'R' => self.run_op(Op::Restack { upto: None, trunk: false }, screen),
            'B' => self.prepare_rebase()?,
            's' => self.run_op(Op::Squash { sha: self.sel_commit()? }, screen),
            'w' => self.run_op(Op::Reword { sha: self.sel_commit()? }, screen),
            'u' => {
                ops::undo(&self.git, self.forge.as_ref())?;
                self.reload();
                self.msg = "undone".into();
            }
            'd' if self.cursor.on_branch => {
                let name = self.sel_branch()?.name;
                self.confirm(
                    format!("Remove {name} from the stack? The git branch is kept."),
                    Op::Remove { name },
                );
            }
            'd' => {
                let sha = self.sel_commit()?;
                self.confirm(format!("Drop commit {}?", &sha[..7.min(sha.len())]), Op::Drop { sha });
            }
            'D' => {
                let l = self.sel_branch()?;
                match (l.gone, l.pushed) {
                    (true, _) => self.confirm(
                        format!(
                            "{} is gone upstream. Delete it? Restacking (R), or for the bottom branch rebasing (B), then drops its commits from the branches above.",
                            l.name
                        ),
                        Op::DeleteGone { name: l.name },
                    ),
                    (_, false) => self.confirm(
                        format!(
                            "Delete branch {}? Its commits go to the branch above; on the top branch they are left unreferenced.",
                            l.name
                        ),
                        Op::Delete { name: l.name },
                    ),
                    _ => bail!("{} is pushed; delete it with git if you mean to", l.name),
                }
            }
            'b' => {
                let sha = self.sel_commit()?;
                let stack = self.view.stack.as_ref().context("there is no stack")?;
                let stem = self.view.head_branch.clone().or(stack.names().pop()).unwrap_or_default();
                let buf = ops::suggest_name(&stem, &self.git.local_branches()?);
                self.prompt = Some(Prompt::Input {
                    title: "New branch at this commit".into(),
                    buf,
                    then: Then::AddBranch(sha),
                });
            }
            'n' => {
                let l = self.sel_branch()?;
                if l.pushed {
                    bail!("{} is pushed; its name is locked", l.name);
                }
                self.prompt = Some(Prompt::Input {
                    title: format!("Rename {}", l.name),
                    buf: l.name.clone(),
                    then: Then::Rename(l.name),
                });
            }
            'a' => self.pick_existing()?,
            'f' => self.fetch(screen)?,
            'S' => self.prepare_submit()?,
            'I' => self.import()?,
            _ => {}
        }
        Ok(())
    }

    fn prompt_key(&mut self, c: char, screen: &mut dyn Screen) {
        match self.prompt.take() {
            Some(Prompt::Input { title, mut buf, then }) => match c {
                '\x1b' => {}
                '\n' if !buf.is_empty() => match then {
                    Then::AddBranch(sha) => self.run_op(Op::AddBranch { sha, name: buf }, screen),
                    Then::Rename(name) if name != buf => self.run_op(Op::Rename { name, to: buf }, screen),
                    Then::Rename(_) => {}
                },
                _ => {
                    match c {
                        '\x08' => drop(buf.pop()),
                        c if !c.is_control() && !c.is_whitespace() => buf.push(c),
                        _ => {}
                    }
                    self.prompt = Some(Prompt::Input { title, buf, then });
                }
            },
            Some(Prompt::Confirm { then, .. }) if c == 'y' => match then {
                Action::Op(op) => self.run_op(op, screen),
                Action::Submit(plan) => self.submit(&plan, screen),
                Action::DeleteBranches(names) => self.try_or_msg(|app| {
                    let n = app.delete_branches(&names)?;
                    app.msg = format!("deleted {n} merged branch{}", if n == 1 { "" } else { "es" });
                    Ok(())
                }),
            },
            Some(Prompt::Conflict) => match c {
                'y' => self.try_or_msg(|app| app.import()),
                'n' => self.try_or_msg(|app| {
                    state::keep_mine(&app.git, app.forge.as_ref(), app.view.stack.as_ref().context("there is no stack")?)?;
                    app.reload();
                    app.msg = "kept your changes; S publishes them".into();
                    Ok(())
                }),
                // Decide later: the note stays, and I / S still work.
                '\x1b' => {}
                _ => self.prompt = Some(Prompt::Conflict),
            },
            Some(Prompt::Pick { items, idx, at }) => match c {
                '\x1b' | 'q' => {}
                '\n' => {
                    let name = items[idx].clone();
                    self.try_or_msg(|app| app.add_existing(name, at, screen));
                }
                _ => {
                    let idx = match c {
                        'j' => (idx + 1).min(items.len() - 1),
                        'k' => idx.saturating_sub(1),
                        _ => idx,
                    };
                    self.prompt = Some(Prompt::Pick { items, idx, at });
                }
            },
            _ => {}
        }
    }

    /// Keys arrive as chars: Enter is '\n', Esc '\x1b', Tab '\t', Backspace '\x08'.
    pub fn key(&mut self, c: char, screen: &mut dyn Screen) {
        if self.prompt.is_some() {
            return self.prompt_key(c, screen);
        }
        self.msg.clear();
        // `tt m` is for switching: Enter on a branch checks it out and exits.
        // Looking around works as in `tt e`; nothing else does.
        if self.mode == Mode::Move && self.explorer.is_none() {
            match c {
                '\n' => self.try_or_msg(|app| {
                    let row = app.row().context("nothing selected")?;
                    if !(app.cursor.on_branch && row.label.is_some()) && row.sha().is_none() {
                        bail!("select a branch or a commit");
                    }
                    // This is the last thing `tt m` does: let go of the screen
                    // first, so git works in the plain terminal and tt just exits.
                    screen.leave();
                    app.quit = true;
                    app.checkout_selected(screen)
                }),
                'j' | 'k' | 'g' | 'G' | 'h' | 'l' | ' ' | 'r' | '?' | 'q' | '\x1b' => self.try_or_msg(|app| app.timeline_key(c, screen)),
                _ => {}
            }
            return;
        }
        if self.explorer.is_none() {
            return self.try_or_msg(|app| app.timeline_key(c, screen));
        }
        match c {
            'q' | '\x1b' => self.explorer = None,
            // Commands for the whole stack work from here too. They change what
            // is on display, so the explorer closes.
            'R' | 'B' | 'S' | 'E' | 'f' | 'u' | 'I' | 'c' if self.mode == Mode::Edit => {
                self.explorer = None;
                self.try_or_msg(|app| app.timeline_key(c, screen));
            }
            '?' => self.prompt = Some(Prompt::Help),
            'r' => self.reload(),
            _ => {
                let git = self.git.clone();
                match self.explorer.as_mut().unwrap().key(&git, c) {
                    Ok(true) => self.reload(),
                    Ok(false) => {}
                    Err(e) => self.msg = e.to_string(),
                }
            }
        }
    }

    pub fn render(&mut self, area: Rect, buf: &mut Buffer) {
        let notes = self.view.notes.len() as u16;
        for (i, n) in self.view.notes.iter().enumerate() {
            buf.set_stringn(area.x, area.y + i as u16, n, area.width as usize, Style::new().fg(Color::Yellow));
        }
        let body = Rect {
            y: area.y + notes,
            height: area.height.saturating_sub(notes + 1),
            ..area
        };
        let dim = super::timeline::dim();
        match &mut self.explorer {
            None => timeline::render(&self.view, Some(self.cursor), self.links, body, buf),
            Some(ex) => ex.render(body, buf),
        }
        let hints = match (self.mode, &self.explorer) {
            (Mode::Move, None) => "j/k select   Enter check out   Space explore   h/l branch/commit   ? help   q quit",
            (_, Some(ex)) if ex.can_stage() => "Tab focus   j/k move   s stage/unstage   n/N hunk   R restack   q close   ? help",
            (_, Some(_)) => "Tab focus   j/k move   n/N hunk   R restack   q close   ? help",
            _ => "j/k move   h/l branch/commit   Space explore   m check out   J/K move   R restack   B rebase   ? help   q quit",
        };
        let (text, style) = if self.msg.is_empty() {
            (hints, dim)
        } else {
            (self.msg.as_str(), Style::new().fg(Color::Yellow))
        };
        buf.set_stringn(area.x, area.y + area.height.saturating_sub(1), text, area.width as usize, style);

        let (title, lines): (&str, Vec<String>) = match &self.prompt {
            None => return,
            Some(Prompt::Help) => ("Keys", HELP.iter().map(|s| s.to_string()).collect()),
            Some(Prompt::Conflict) => (
                "The forge's stack changed",
                [
                    "You have structure changes that are not published, and the",
                    "forge's stack has changed since you made them.",
                    "",
                    "y: take the forge's stack (your structure changes are dropped;",
                    "   branches and commits are untouched)",
                    "n: keep yours (S will publish it, replacing the forge's)",
                    "Esc: decide later",
                ]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ),
            Some(Prompt::Confirm { lines, .. }) => ("Confirm", lines.clone()),
            Some(Prompt::Input { title, buf, .. }) => (
                title.as_str(),
                vec![format!("{buf}█"), String::new(), "Enter: ok    Esc: cancel".into()],
            ),
            Some(Prompt::Pick { items, idx, .. }) => (
                "Add branch to stack",
                items
                    .iter()
                    .enumerate()
                    .map(|(i, b)| format!("{} {b}", if i == *idx { ">" } else { " " }))
                    .collect(),
            ),
        };
        // Border, then breathing room: three columns left and right, a line
        // above and below. On a small screen the text matters more than the air.
        let text_w = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0).max(title.len() + 2) as u16;
        let pad_x = if text_w + 2 + 6 <= area.width { 3 } else { 0 };
        let pad_y = if lines.len() as u16 + 2 + 2 <= area.height { 1 } else { 0 };
        let w = (text_w + 2 + 2 * pad_x).min(area.width);
        let h = (lines.len() as u16 + 2 + 2 * pad_y).min(area.height);
        let popup = Rect {
            x: area.x + (area.width - w) / 2,
            y: area.y + (area.height - h) / 2,
            width: w,
            height: h,
        };
        Clear.render(popup, buf);
        Paragraph::new(lines.join("\n"))
            .block(
                Block::bordered()
                    .title(format!(" {title} "))
                    .padding(Padding::symmetric(pad_x, pad_y)),
            )
            .render(popup, buf);
    }
}

/// Modification times of everything outside the working tree that the view
/// depends on: refs, rebase progress, the forge's file, tt's state.
fn ref_stamps(git: &Git) -> String {
    fn stamp(path: &std::path::Path, out: &mut String) {
        let Ok(meta) = std::fs::metadata(path) else { return };
        out.push_str(&format!("\n{}:{:?}", path.display(), meta.modified().ok()));
        if meta.is_dir() {
            std::fs::read_dir(path)
                .into_iter()
                .flatten()
                .flatten()
                .for_each(|e| stamp(&e.path(), out));
        }
    }
    let mut out = String::new();
    for dir in [git.common_dir(), git.git_dir()].into_iter().flatten() {
        for name in ["refs", "packed-refs", "rebase-merge/done", "gh-stack", "tt/state.json"] {
            stamp(&dir.join(name), &mut out);
        }
    }
    out
}

/// Summary of everything the view depends on: `git status` (HEAD, index,
/// working tree) plus `ref_stamps`. Slow in a big repository: keep it off the
/// thread that handles keys.
fn fingerprint(git: &Git) -> String {
    format!(
        "{}{}",
        git.run(&["status", "--porcelain=v2", "--branch"]).unwrap_or_default(),
        ref_stamps(git)
    )
}

/// The terminal, and whether the full-screen view was left for good.
struct Terminal(ratatui::DefaultTerminal, bool);

impl Screen for Terminal {
    fn suspend(&mut self) {
        if !self.1 {
            ratatui::restore();
        }
    }
    fn resume(&mut self) {
        if !self.1 {
            self.0 = ratatui::init();
        }
    }
    fn pause(&mut self) {
        // Nothing to come back to: the output simply stays on screen.
        if !self.1 {
            println!("\nPress Enter to return to tt.");
            let _ = std::io::stdin().read_line(&mut String::new());
        }
    }
    fn leave(&mut self) {
        self.suspend();
        self.1 = true;
    }
}

pub fn run(mut git: Git, forge: Box<dyn Forge>, mode: Mode) -> Result<()> {
    git.show_output = true;
    let mut app = App::new(git, forge, mode);
    app.links = super::hyperlinks_supported(|k| std::env::var(k).ok(), std::io::stdout().is_terminal());
    // Watch for changes made in other terminals, once a second, without ever
    // making a key press wait for git.
    let (tx, changes) = std::sync::mpsc::channel();
    let watched = app.git.clone();
    std::thread::spawn(move || {
        loop {
            let taken = Instant::now();
            if tx.send((taken, fingerprint(&watched))).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    let mut term = Terminal(ratatui::init(), false);
    let result = (|| -> Result<()> {
        while !app.quit {
            term.0.draw(|f| app.render(f.area(), f.buffer_mut()))?;
            while let Ok((taken, fingerprint)) = changes.try_recv() {
                app.observe(taken, &fingerprint);
            }
            if !event::poll(Duration::from_millis(150))? {
                continue;
            }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind != KeyEventKind::Press {
                continue;
            }
            let c = match k.code {
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => break,
                KeyCode::Char(c) => c,
                KeyCode::Enter => '\n',
                KeyCode::Esc => '\x1b',
                KeyCode::Tab => '\t',
                KeyCode::Backspace => '\x08',
                KeyCode::Down => 'j',
                KeyCode::Up => 'k',
                KeyCode::Left => 'h',
                KeyCode::Right => 'l',
                _ => continue,
            };
            app.key(c, &mut term);
        }
        Ok(())
    })();
    term.leave();
    // `tt m` exits right after acting: say what happened where it can be read.
    if mode == Mode::Move && !app.msg.is_empty() {
        eprintln!("tt: {}", app.msg);
    }
    result
}
