//! The only place that spawns git.

use anyhow::{Context, Result, bail};
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Debug)]
pub struct Git {
    pub dir: PathBuf,
    /// (git dir, common dir), looked up once: every git call costs tens of milliseconds.
    dirs: OnceCell<(PathBuf, PathBuf)>,
}

impl Git {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        // Absolute, so every path derived from it is valid from any directory:
        // git runs the rebase sequence editor from the top of the work tree.
        let dir = dir.into();
        Git {
            dir: std::path::absolute(&dir).unwrap_or(dir),
            dirs: OnceCell::new(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        // Stable, parseable output regardless of user config.
        c.args(["-c", "core.quotePath=false", "-c", "color.ui=false"]);
        // tt polls `git status` in the background. Without this, status takes the
        // index lock to save its refresh, and can make the user's own git
        // command in another terminal fail with "index.lock exists".
        c.env("GIT_OPTIONAL_LOCKS", "0");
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

    /// Run git and call `tick` every 100 ms until it exits. Returns (exit code, stderr).
    pub fn raw_watched(&self, args: &[&str], env: &[(&str, &str)], tick: &mut dyn FnMut()) -> Result<(i32, String)> {
        use std::io::Read;
        let mut child = self
            .cmd(args)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run git")?;
        // Read stderr as it comes, so a chatty git never blocks on a full pipe.
        let mut pipe = child.stderr.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        });
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
            tick();
        };
        Ok((status.code().unwrap_or(-1), reader.join().unwrap_or_default()))
    }

    /// Run git and hand over each line it prints as it prints it: progress
    /// meters included, which git separates with carriage returns.
    pub fn run_streaming(&self, args: &[&str], on_output: &mut dyn FnMut(&str)) -> Result<()> {
        use std::io::Read;
        let mut child = self
            .cmd(args)
            // There is no terminal to answer a password prompt on: fail instead of hanging.
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run git")?;
        let mut pipe = child.stderr.take().unwrap();
        let (mut line, mut last, mut error) = (String::new(), String::new(), None);
        let mut emit = |line: &mut String| {
            let text = line.trim();
            if !text.is_empty() {
                on_output(text);
                last = text.to_string();
                if text.starts_with("error") || text.starts_with("fatal") {
                    error.get_or_insert(text.to_string());
                }
            }
            line.clear();
        };
        let mut buf = [0u8; 4096];
        loop {
            let n = pipe.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for ch in String::from_utf8_lossy(&buf[..n]).chars() {
                match ch {
                    '\n' | '\r' => emit(&mut line),
                    _ => line.push(ch),
                }
            }
        }
        emit(&mut line);
        if !child.wait()?.success() {
            bail!(
                "git {}: {}",
                args[0],
                error.unwrap_or(if last.is_empty() { "failed".into() } else { last })
            );
        }
        Ok(())
    }

    /// True when git exits 0.
    pub fn ok(&self, args: &[&str]) -> bool {
        matches!(self.raw(args, &[]), Ok((0, _, _)))
    }

    /// Run git with the terminal attached (editor, prompts). Returns whether it exited 0.
    pub fn interactive(&self, args: &[&str], env: &[(&str, &str)]) -> Result<bool> {
        Ok(self.cmd(args).envs(env.iter().copied()).status()?.success())
    }

    /// Open the user's git editor (`core.editor`, `$VISUAL`, `$EDITOR`) on a file.
    /// False if the editor exited with an error.
    pub fn edit(&self, path: &Path) -> Result<bool> {
        let editor = self.run(&["var", "GIT_EDITOR"])?;
        // The editor setting is a shell snippet, as git itself treats it.
        let status = Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(path)
            .current_dir(&self.dir)
            .status()?;
        Ok(status.success())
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

    fn dirs(&self) -> Result<&(PathBuf, PathBuf)> {
        if self.dirs.get().is_none() {
            let out = self.run(&["rev-parse", "--git-dir", "--git-common-dir"])?;
            let abs = |p: &str| {
                let joined = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    self.dir.join(p)
                };
                // Resolve `..`: in a subdirectory git answers `../../.git`.
                joined.canonicalize().unwrap_or(joined)
            };
            let mut lines = out.lines();
            let pair = (abs(lines.next().unwrap_or(".git")), abs(lines.next().unwrap_or(".git")));
            let _ = self.dirs.set(pair);
        }
        Ok(self.dirs.get().unwrap())
    }

    /// Shared across worktrees: where tt state and the forge files live.
    pub fn common_dir(&self) -> Result<PathBuf> {
        Ok(self.dirs()?.1.clone())
    }

    /// Per worktree: where rebase state lives.
    pub fn git_dir(&self) -> Result<PathBuf> {
        Ok(self.dirs()?.0.clone())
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

/// HEAD, working tree status and all branch refs, read with two git calls.
#[derive(Debug, Default)]
pub struct Snapshot {
    /// HEAD's sha; empty in a repository without commits.
    pub head: String,
    /// Checked-out branch; None when detached.
    pub branch: Option<String>,
    /// Files with unstaged changes, including untracked ones.
    pub unstaged: usize,
    pub staged: usize,
    /// The raw `git status` output this was read from.
    pub status: String,
    /// Full ref name to (sha, subject of its commit).
    pub refs: HashMap<String, (String, String)>,
    /// Local branch to the full name of its configured upstream.
    pub upstream: HashMap<String, String>,
}

impl Snapshot {
    pub fn load(git: &Git) -> Result<Snapshot> {
        let mut s = Snapshot {
            status: git.run(&["status", "--porcelain=v2", "--branch"])?,
            ..Default::default()
        };
        for l in s.status.clone().lines() {
            let b = l.as_bytes();
            if let Some(oid) = l.strip_prefix("# branch.oid ") {
                s.head = if oid == "(initial)" { String::new() } else { oid.to_string() };
            } else if let Some(name) = l.strip_prefix("# branch.head ") {
                s.branch = (name != "(detached)").then(|| name.to_string());
            } else if l.starts_with('?') {
                s.unstaged += 1;
            } else if matches!(b.first(), Some(b'1' | b'2' | b'u')) && b.len() > 3 {
                // `1 XY ...`: X is the index, Y the working tree, `.` unchanged.
                s.staged += (b[2] != b'.') as usize;
                s.unstaged += (b[3] != b'.') as usize;
            }
        }
        let format = "--format=%(refname)%09%(objectname)%09%(upstream)%09%(contents:subject)";
        for l in git.run(&["for-each-ref", format, "refs/heads", "refs/remotes"])?.lines() {
            let mut f = l.splitn(4, '\t');
            let (name, sha, upstream, subject) = (
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
            );
            s.refs.insert(name.to_string(), (sha.to_string(), subject.to_string()));
            if let (Some(branch), true) = (name.strip_prefix("refs/heads/"), upstream.starts_with("refs/remotes/")) {
                s.upstream.insert(branch.to_string(), upstream.to_string());
            }
        }
        Ok(s)
    }

    pub fn tip(&self, branch: &str) -> Option<&str> {
        self.refs.get(&format!("refs/heads/{branch}")).map(|(sha, _)| sha.as_str())
    }

    /// The remote counterpart of a branch: its upstream, else `origin/<branch>`
    /// (`gh stack` pushes without configuring an upstream). None if never pushed;
    /// Some(None) if the upstream was deleted.
    pub fn remote_tip(&self, branch: &str) -> Option<Option<&str>> {
        let tip = |r: &String| self.refs.get(r).map(|(sha, _)| sha.as_str());
        match self.upstream.get(branch) {
            Some(up) => Some(tip(up)),
            None => tip(&format!("refs/remotes/origin/{branch}")).map(Some),
        }
    }
}

/// The commits between trunk and a set of tips, read with one `git log`.
/// Ancestry questions inside it are answered without calling git.
#[derive(Debug, Default)]
pub struct Graph {
    parents: HashMap<String, Vec<String>>,
    subjects: HashMap<String, String>,
    /// Commits in trunk's history that the tips sit on. Not walked through.
    boundary: HashSet<String>,
    trunk_tip: String,
}

impl Graph {
    pub fn load(git: &Git, tips: &[&str], trunk_tip: &str) -> Graph {
        let mut g = Graph {
            trunk_tip: trunk_tip.to_string(),
            ..Default::default()
        };
        let mut args = vec!["log", "--format=%m%x09%H%x09%P%x09%s", "--boundary"];
        args.extend(tips.iter().filter(|t| !t.is_empty()));
        if args.len() == 3 {
            return g;
        }
        if !trunk_tip.is_empty() {
            args.extend(["--not", trunk_tip]);
        }
        for l in git.run(&args).unwrap_or_default().lines() {
            let mut f = l.splitn(4, '\t');
            let (mark, sha, parents, subject) = (
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
                f.next().unwrap_or(""),
            );
            if mark == "-" {
                g.boundary.insert(sha.to_string());
            }
            g.parents
                .insert(sha.to_string(), parents.split_whitespace().map(String::from).collect());
            g.subjects.insert(sha.to_string(), subject.to_string());
        }
        g
    }

    pub fn subject(&self, sha: &str) -> Option<&str> {
        self.subjects.get(sha).map(String::as_str)
    }

    /// Everything reachable from `from` above trunk, boundary commits included.
    fn reach(&self, from: &str) -> HashSet<&str> {
        let mut seen = HashSet::new();
        let mut todo = vec![from];
        while let Some(c) = todo.pop() {
            let Some((key, parents)) = self.parents.get_key_value(c) else {
                continue;
            };
            if seen.insert(key.as_str()) && !self.boundary.contains(c) {
                todo.extend(parents.iter().map(String::as_str));
            }
        }
        seen
    }

    /// None when the graph cannot tell (the answer lies in trunk's history).
    pub fn is_ancestor(&self, a: &str, b: &str) -> Option<bool> {
        if a == b {
            return Some(true);
        }
        if !self.parents.contains_key(b) {
            return None;
        }
        if self.reach(b).contains(a) {
            return Some(true);
        }
        // Not reached. That is conclusive for a commit above trunk, and for
        // trunk's tip (if reachable, it is always a boundary commit).
        let above_trunk = self.parents.contains_key(a) && !self.boundary.contains(a);
        (above_trunk || a == self.trunk_tip).then_some(false)
    }

    /// Commits of `base..tip`, newest first, with their parent counts.
    // shortcut: follows first parents only, so side branches of merge commits are
    // not listed; fix when stacks with merges stop being read-only.
    pub fn range(&self, base: &str, tip: &str) -> Vec<(&str, &str, usize)> {
        let below = self.reach(base);
        let mut out = vec![];
        let mut at = tip;
        while let Some((key, parents)) = self.parents.get_key_value(at) {
            if at == base || below.contains(at) || self.boundary.contains(at) {
                break;
            }
            out.push((key.as_str(), self.subject(at).unwrap_or(""), parents.len()));
            match parents.first() {
                Some(p) => at = p,
                None => break,
            }
        }
        out
    }

    /// How many commits `a` has that `b` lacks.
    pub fn ahead(&self, a: &str, b: &str) -> usize {
        let theirs = self.reach(b);
        self.reach(a)
            .iter()
            .filter(|c| !theirs.contains(*c) && !self.boundary.contains(**c))
            .count()
    }
}
