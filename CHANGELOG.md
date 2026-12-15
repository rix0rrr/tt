# Changelog

What changed in each release of `tt`, newest first. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

Add a line under **Unreleased** in the same change that makes a difference a
user would notice. The "Prepare release" workflow turns that section into the
section of the new version; its text becomes the release notes on GitHub.

## [Unreleased]

## [0.2.0] - 2026-12-15

- Branches whose pull request was merged no longer linger in the stack as
  empty rows when `gh stack` has not recorded the merge yet. They are shown
  gray with `(merged)` just above trunk for as long as the local branch
  exists.
- Fetch (`f`) also refreshes which pull requests are merged, and deletes
  local branches that are merged and gone upstream (asking first for those
  that hold commits not in trunk).
- A deleted remote branch is marked with a yellow `?` instead of a red `✗`.
- Rebase onto trunk (`B`) shows the git command and the commits first and
  asks. It no longer replays commits of merged branches, which caused
  conflicts.
- Publishing only pushes when no pull request has to be created or linked.

## [0.1.1] - 2026-12-14

First release.

- `tt` prints the current stack of pull request branches as one timeline:
  commits per branch, working copy and staged changes where `HEAD` is, what
  is pushed, what is merged, and links to pull requests.
- `tt e` explores and edits the stack: restack (`R`), rebase onto trunk
  (`B`), move commits and branches, squash, reword, drop, add and rename
  branches, edit the whole stack with `git rebase -i --update-refs` (`E`),
  undo, and continue a stopped rebase (`c`). The explorer shows commit
  messages, changed files and diffs, and stages files and hunks.
- `tt m` picks a branch or commit and checks it out, restacking up to it
  first if needed.
- `tt r`, `tt s` and `tt rs` restack and publish from the command line.
- Publishing drives GitHub's `gh stack`: it pushes, creates pull requests
  from your commit messages after you have edited them, and links the stack.
  Stacks that `gh stack` tracks are followed, never copied.
