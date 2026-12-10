//! Read an in-progress rebase from `.git/rebase-merge`. Observation only.

use crate::git::{Git, read};

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// A commit-carrying command (pick, squash, reword, ...).
    Commit {
        cmd: String,
        sha: String,
        subject: String,
    },
    UpdateRef(String),
    Other(String),
}

#[derive(Debug, Default)]
pub struct RebaseState {
    /// In application order. The last one is where the rebase stopped.
    pub done: Vec<Item>,
    /// Still to do, in application order.
    pub todo: Vec<Item>,
    pub onto: String,
    pub branch: Option<String>,
    pub conflicts: Vec<String>,
}

pub fn parse_todo(text: &str) -> Vec<Item> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (cmd, rest) = l.split_once(' ').unwrap_or((l, ""));
            match cmd {
                "update-ref" | "u" => Item::UpdateRef(rest.trim_start_matches("refs/heads/").to_string()),
                "pick" | "p" | "reword" | "r" | "edit" | "e" | "squash" | "s" | "fixup" | "f" | "drop" | "d" => {
                    // fixup may carry -C/-c before the sha.
                    let rest = rest.trim_start_matches("-C ").trim_start_matches("-c ");
                    let (sha, subject) = rest.split_once(' ').unwrap_or((rest, ""));
                    Item::Commit {
                        cmd: cmd.to_string(),
                        sha: sha.to_string(),
                        // Newer git writes `pick <sha> # subject`.
                        subject: subject.trim_start_matches("# ").to_string(),
                    }
                }
                _ => Item::Other(l.to_string()),
            }
        })
        .collect()
}

pub fn load(git: &Git) -> Option<RebaseState> {
    let dir = git.rebase_dir()?;
    let file = |name: &str| read(&dir.join(name)).unwrap_or_default();
    Some(RebaseState {
        done: parse_todo(&file("done")),
        todo: parse_todo(&file("git-rebase-todo")),
        onto: file("onto").trim().to_string(),
        branch: file("head-name").trim().strip_prefix("refs/heads/").map(String::from),
        conflicts: git
            .run(&["diff", "--name-only", "--diff-filter=U"])
            .map(|s| s.lines().map(String::from).collect())
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_old_and_new_todo_syntax() {
        let items = parse_todo("pick abc123 Add thing\npick def456 # Other thing\nupdate-ref refs/heads/feat-1\n\n# comment\nexec make\n");
        assert_eq!(
            items,
            [
                Item::Commit {
                    cmd: "pick".into(),
                    sha: "abc123".into(),
                    subject: "Add thing".into()
                },
                Item::Commit {
                    cmd: "pick".into(),
                    sha: "def456".into(),
                    subject: "Other thing".into()
                },
                Item::UpdateRef("feat-1".into()),
                Item::Other("exec make".into()),
            ]
        );
    }
}
