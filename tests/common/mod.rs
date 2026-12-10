//! A real git repository in a temp directory.
#![allow(dead_code)]

use std::path::Path;
use std::process::Command;
use tempfile::TempDir;
use tt::forge::{Forge, SubmitPlan};
use tt::git::Git;
use tt::state::Stack;

pub struct Repo {
    pub dir: TempDir,
    pub git: Git,
}

/// A forge that knows nothing, so tests never read `.git/gh-stack` or call `gh`.
pub struct NoForge;
impl Forge for NoForge {
    fn import(&self, _: &Git, _: &str) -> anyhow::Result<Option<Stack>> {
        Ok(None)
    }
    fn plan_submit(&self, _: &Git, _: &Stack) -> anyhow::Result<SubmitPlan> {
        unimplemented!()
    }
    fn submit(&self, _: &Git, _: &SubmitPlan) -> anyhow::Result<()> {
        unimplemented!()
    }
}

impl Repo {
    pub fn new() -> Repo {
        // Tests must not depend on the user's git config.
        unsafe { std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null") };
        unsafe { std::env::set_var("GIT_CONFIG_NOSYSTEM", "1") };
        let dir = TempDir::new().unwrap();
        let repo = Repo {
            git: Git::new(dir.path()),
            dir,
        };
        repo.g(&["init", "-q", "-b", "main"]);
        repo.g(&["config", "user.name", "t"]);
        repo.g(&["config", "user.email", "t@t"]);
        repo.commit("root.txt", "root\n", "root");
        repo
    }

    pub fn g(&self, args: &[&str]) -> String {
        self.git.run(args).unwrap_or_else(|e| panic!("{e}"))
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn write(&self, file: &str, content: &str) {
        std::fs::write(self.path().join(file), content).unwrap();
    }

    /// Write a file and commit it. Returns the sha.
    pub fn commit(&self, file: &str, content: &str, msg: &str) -> String {
        self.write(file, content);
        self.g(&["add", "-A"]);
        self.g(&["commit", "-q", "-m", msg]);
        self.g(&["rev-parse", "HEAD"])
    }

    /// New branch at HEAD with one commit touching `<name>.txt`.
    pub fn branch(&self, name: &str) -> String {
        self.g(&["checkout", "-q", "-b", name]);
        self.commit(&format!("{name}.txt"), &format!("{name}\n"), name)
    }

    /// Subjects of `range`, oldest first.
    pub fn subjects(&self, range: &str) -> Vec<String> {
        self.g(&["log", "--reverse", "--format=%s", range])
            .lines()
            .map(String::from)
            .collect()
    }

    /// Clone to a bare "origin" and push all branches there.
    pub fn with_origin(&self) -> TempDir {
        let origin = TempDir::new().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "-q", "--bare"])
                .arg(origin.path())
                .status()
                .unwrap()
                .success()
        );
        self.g(&["remote", "add", "origin", origin.path().to_str().unwrap()]);
        self.g(&["push", "-q", "-u", "origin", "--all"]);
        origin
    }
}
