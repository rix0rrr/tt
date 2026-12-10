//! Unified diff parsing, intra-line change spans, and one-hunk patches.

use crate::git::Git;
use anyhow::Result;
use similar::{Algorithm, DiffTag, capture_diff_slices};
use std::ops::Range;

#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// ' ', '+', '-' or '\\' ("No newline at end of file").
    pub kind: char,
    pub text: String,
    /// Byte ranges of `text` that differ from the paired line.
    pub spans: Vec<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hunk {
    pub header: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FileDiff {
    pub path: String,
    pub old_path: Option<String>,
    /// M, A, D, R, or ? for untracked.
    pub status: char,
    /// Lines before the first hunk, needed to build patches.
    pub header: Vec<String>,
    pub hunks: Vec<Hunk>,
    pub binary: bool,
}

pub fn parse(text: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = vec![];
    for l in text.lines() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            // `a/x b/x`; refined below by the ---/+++/rename lines.
            let path = rest.split_once(" b/").map(|(_, p)| p).unwrap_or(rest).to_string();
            files.push(FileDiff {
                path,
                status: 'M',
                header: vec![l.to_string()],
                ..Default::default()
            });
            continue;
        }
        let Some(f) = files.last_mut() else { continue };
        if l.starts_with("@@") {
            f.hunks.push(Hunk {
                header: l.to_string(),
                lines: vec![],
            });
        } else if let Some(h) = f.hunks.last_mut() {
            let kind = l.chars().next().unwrap_or(' ');
            h.lines.push(Line {
                kind,
                text: l.get(1..).unwrap_or("").to_string(),
                spans: vec![],
            });
        } else {
            f.header.push(l.to_string());
            if l.starts_with("new file mode") {
                f.status = 'A';
            } else if l.starts_with("deleted file mode") {
                f.status = 'D';
            } else if let Some(p) = l.strip_prefix("rename from ") {
                f.status = 'R';
                f.old_path = Some(p.to_string());
            } else if let Some(p) = l.strip_prefix("rename to ").or_else(|| l.strip_prefix("+++ b/")) {
                f.path = p.to_string();
            } else if let (Some(p), 'D') = (l.strip_prefix("--- a/"), f.status) {
                f.path = p.to_string();
            } else if l.starts_with("Binary files") || l.starts_with("GIT binary patch") {
                f.binary = true;
            }
        }
    }
    for h in files.iter_mut().flat_map(|f| &mut f.hunks) {
        mark_intraline(&mut h.lines);
    }
    files
}

/// Split into words, whitespace runs and single punctuation characters.
fn tokens(s: &str) -> Vec<&str> {
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut out = vec![];
    let mut start = 0;
    let mut prev: Option<char> = None;
    for (i, c) in s.char_indices() {
        if let Some(p) = prev
            && (class(p) != class(c) || class(c) == 2)
        {
            out.push(&s[start..i]);
            start = i;
        }
        prev = Some(c);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Byte ranges that changed in `old` and in `new`. Empty when the lines have
/// too little in common for highlighting to help.
pub fn intraline(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let (a, b) = (tokens(old), tokens(new));
    let offsets = |t: &[&str]| -> Vec<usize> {
        let mut o = vec![0];
        t.iter().for_each(|s| o.push(o.last().unwrap() + s.len()));
        o
    };
    let (oa, ob) = (offsets(&a), offsets(&b));
    let (mut ra, mut rb, mut same) = (vec![], vec![], 0);
    for op in capture_diff_slices(Algorithm::Myers, &a, &b) {
        let (tag, x, y) = op.as_tag_tuple();
        if tag == DiffTag::Equal {
            same += oa[x.end] - oa[x.start];
            continue;
        }
        if !x.is_empty() {
            ra.push(oa[x.start]..oa[x.end]);
        }
        if !y.is_empty() {
            rb.push(ob[y.start]..ob[y.end]);
        }
    }
    if same * 3 < old.len().max(new.len()) {
        return (vec![], vec![]);
    }
    (ra, rb)
}

/// Pair each run of removed lines with the added lines that follow it.
fn mark_intraline(lines: &mut [Line]) {
    let mut i = 0;
    while i < lines.len() {
        let minus = lines[i..].iter().take_while(|l| l.kind == '-').count();
        let plus = lines[i + minus..].iter().take_while(|l| l.kind == '+').count();
        for k in 0..minus.min(plus) {
            let (old, new) = intraline(&lines[i + k].text, &lines[i + minus + k].text);
            lines[i + k].spans = old;
            lines[i + minus + k].spans = new;
        }
        i += (minus + plus).max(1);
    }
}

impl FileDiff {
    /// A patch containing only hunk `i`, for `git apply --cached`.
    pub fn hunk_patch(&self, i: usize) -> String {
        let h = &self.hunks[i];
        let mut out = self.header.join("\n") + "\n" + &h.header + "\n";
        for l in &h.lines {
            out.push(l.kind);
            out += &l.text;
            out.push('\n');
        }
        out
    }
}

/// What the explorer is looking at.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Commit(String),
    /// Everything a branch adds on top of the one below it.
    Range {
        base: String,
        tip: String,
        name: String,
    },
    WorkingCopy,
    Staged,
}

/// A line of the explorer's description pane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MsgKind {
    /// Short id, author, date.
    Meta,
    Title,
    Body,
}

/// What `source` is, in words: commit messages for commits and branches.
pub fn describe(git: &Git, source: &Source) -> Vec<(MsgKind, String)> {
    let messages = |revs: &[&str]| -> Vec<Vec<(MsgKind, String)>> {
        let format = ["log", "--date=short", "--format=%x01%h  %an, %ad%n%B"];
        let out = git.run(&[&format[..], revs].concat()).unwrap_or_default();
        out.split('\x01')
            .filter(|c| !c.trim().is_empty())
            .map(|c| {
                let kinds = [MsgKind::Meta, MsgKind::Title].into_iter().chain(std::iter::repeat(MsgKind::Body));
                kinds.zip(c.trim_end().lines().map(String::from)).collect()
            })
            .collect()
    };
    match source {
        Source::WorkingCopy => vec![(MsgKind::Title, "Working copy: changes that are not staged".into())],
        Source::Staged => vec![(MsgKind::Title, "Staged: what the next commit will contain".into())],
        Source::Commit(sha) => messages(&["-1", sha]).concat(),
        Source::Range { base, tip, name } => {
            let commits = messages(&[&format!("{base}..{tip}")]);
            let n = commits.len();
            let mut out = vec![(
                MsgKind::Title,
                format!("Branch {name}: {n} commit{}", if n == 1 { "" } else { "s" }),
            )];
            for c in commits {
                out.push((MsgKind::Body, String::new()));
                out.extend(c);
            }
            out
        }
    }
}

pub fn load(git: &Git, source: &Source) -> Result<Vec<FileDiff>> {
    let common = ["--no-color", "--no-ext-diff", "-M", "--patch"];
    let text = match source {
        Source::Commit(sha) => git.run(&[&["show", "--format="], &common[..], &[sha]].concat())?,
        Source::Range { base, tip, .. } => git.run(&[&["diff"], &common[..], &[base, tip]].concat())?,
        Source::Staged => git.run(&[&["diff", "--cached"], &common[..]].concat())?,
        Source::WorkingCopy => git.run(&[&["diff"], &common[..]].concat())?,
    };
    let mut files = parse(&text);
    if *source == Source::WorkingCopy {
        for path in git.run(&["ls-files", "--others", "--exclude-standard"])?.lines() {
            // Exit code 1 just means "there is a difference".
            let (_, out, _) = git.raw(&["diff", "--no-index", "--no-color", "--", "/dev/null", path], &[])?;
            let mut f = parse(&out).pop().unwrap_or_default();
            f.path = path.to_string();
            f.status = '?';
            files.push(f);
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// Stage (from the working copy) or unstage (from the index) a whole file.
pub fn toggle_file(git: &Git, source: &Source, f: &FileDiff) -> Result<()> {
    match source {
        Source::WorkingCopy => git.run(&["add", "-A", "--", &f.path])?,
        Source::Staged => {
            let mut args = vec!["reset", "-q", "--", f.path.as_str()];
            args.extend(f.old_path.as_deref());
            git.run(&args)?
        }
        _ => anyhow::bail!("commits cannot be staged"),
    };
    Ok(())
}

/// Stage or unstage one hunk.
pub fn toggle_hunk(git: &Git, source: &Source, f: &FileDiff, hunk: usize) -> Result<()> {
    if f.status == '?' || f.binary || f.hunks.is_empty() {
        return toggle_file(git, source, f);
    }
    let patch = f.hunk_patch(hunk);
    match source {
        Source::WorkingCopy => git.run_stdin(&["apply", "--cached", "-"], &patch)?,
        Source::Staged => git.run_stdin(&["apply", "--cached", "-R", "-"], &patch)?,
        _ => anyhow::bail!("commits cannot be staged"),
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,3 +1,3 @@
 fn main() {
-    let total = compute(1, 2);
+    let total = compute(1, 3);
 }
@@ -10,2 +10,3 @@
 x
+y
 z
diff --git a/old.txt b/new name.txt
similarity index 90%
rename from old.txt
rename to new name.txt
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
index 111..000
--- a/gone.txt
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git a/img.png b/img.png
new file mode 100644
Binary files /dev/null and b/img.png differ
";

    #[test]
    fn parses_files_statuses_and_hunks() {
        let files = parse(DIFF);
        let summary: Vec<(&str, char, usize)> = files.iter().map(|f| (f.path.as_str(), f.status, f.hunks.len())).collect();
        assert_eq!(
            summary,
            [
                ("src/a.rs", 'M', 2),
                ("new name.txt", 'R', 0),
                ("gone.txt", 'D', 1),
                ("img.png", 'A', 0)
            ]
        );
        assert_eq!(files[1].old_path.as_deref(), Some("old.txt"));
        assert!(files[3].binary);
    }

    #[test]
    fn one_word_edit_highlights_only_that_word() {
        let lines = &parse(DIFF)[0].hunks[0].lines;
        let (old, new) = (&lines[1], &lines[2]);
        assert_eq!(old.spans.iter().map(|r| &old.text[r.clone()]).collect::<Vec<_>>(), ["2"]);
        assert_eq!(new.spans.iter().map(|r| &new.text[r.clone()]).collect::<Vec<_>>(), ["3"]);
    }

    #[test]
    fn unrelated_lines_get_no_highlight() {
        assert_eq!(intraline("let a = 1;", "return compute_everything();"), (vec![], vec![]));
    }

    #[test]
    fn hunk_patch_keeps_header_and_one_hunk() {
        let p = parse(DIFF)[0].hunk_patch(1);
        assert!(p.starts_with("diff --git a/src/a.rs b/src/a.rs\nindex"));
        assert!(p.ends_with("@@ -10,2 +10,3 @@\n x\n+y\n z\n"));
        assert!(!p.contains("total"));
    }
}
