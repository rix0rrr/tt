//! The only place that spawns git.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Git {
    pub dir: PathBuf,
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git { dir: dir.into() }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        // Stable, parseable output regardless of user config.
        c.args(["-c", "core.quotePath=false", "-c", "color.ui=false"]);
        c.args(args).current_dir(&self.dir);
        c
    }

    /// Run git, return stdout without the trailing newline. Fails with stderr on non-zero exit.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        self.run_env(args, &[])
    }

    pub fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Result<String> {
        let (code, out, err) = self.raw(args, env)?;
        if code != 0 {
            bail!("git {}: {}", args.join(" "), first_line(err.trim(), out.trim()));
        }
        Ok(out)
    }

    /// Run git, return (exit code, stdout, stderr). For commands where non-zero is not an error.
    pub fn raw(&self, args: &[&str], env: &[(&str, &str)]) -> Result<(i32, String, String)> {
        let out = self
            .cmd(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .output()
            .context("could not run git")?;
        let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if stdout.ends_with('\n') {
            stdout.pop();
        }
        Ok((
            out.status.code().unwrap_or(-1),
            stdout,
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    /// True when git exits 0.
    pub fn ok(&self, args: &[&str]) -> bool {
        matches!(self.raw(args, &[]), Ok((0, _, _)))
    }

    /// Run git with the terminal attached (editor, prompts). Returns whether it exited 0.
    pub fn interactive(&self, args: &[&str], env: &[(&str, &str)]) -> Result<bool> {
        Ok(self.cmd(args).envs(env.iter().copied()).status()?.success())
    }

    /// Feed `input` to git on stdin.
    pub fn run_stdin(&self, args: &[&str], input: &str) -> Result<String> {
        use std::io::Write;
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(input.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn path(&self, flag: &str) -> Result<PathBuf> {
        let p = PathBuf::from(self.run(&["rev-parse", flag])?);
        Ok(if p.is_absolute() { p } else { self.dir.join(p) })
    }

    /// Shared across worktrees: where tt state and the forge files live.
    pub fn common_dir(&self) -> Result<PathBuf> {
        self.path("--git-common-dir")
    }

    /// Per worktree: where rebase state lives.
    pub fn git_dir(&self) -> Result<PathBuf> {
        self.path("--git-dir")
    }

    pub fn rev(&self, r: &str) -> Option<String> {
        self.run(&["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]).ok()
    }

    pub fn branch_tip(&self, name: &str) -> Option<String> {
        self.rev(&format!("refs/heads/{name}"))
    }

    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.ok(&["merge-base", "--is-ancestor", a, b])
    }

    /// Checked-out branch, or None when detached.
    pub fn current_branch(&self) -> Option<String> {
        self.run(&["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()
    }

    pub fn local_branches(&self) -> Result<Vec<String>> {
        Ok(self
            .run(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])?
            .lines()
            .map(String::from)
            .collect())
    }

    /// No staged or unstaged changes to tracked files.
    pub fn is_clean(&self) -> bool {
        matches!(self.run(&["status", "--porcelain", "--untracked-files=no"]), Ok(s) if s.is_empty())
    }

    pub fn rebase_dir(&self) -> Option<PathBuf> {
        let d = self.git_dir().ok()?;
        ["rebase-merge", "rebase-apply"].iter().map(|n| d.join(n)).find(|p| p.exists())
    }
}

fn first_line<'a>(a: &'a str, b: &'a str) -> &'a str {
    let s = if a.is_empty() { b } else { a };
    s.lines().find(|l| !l.trim().is_empty()).unwrap_or("failed")
}

pub fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}
