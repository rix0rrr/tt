# tt — deferred ideas

Not in v1. Do not build these without being asked.

- **Amend staged changes into a lower commit** (fixup + autosquash), from
  the staged row.
- **Batched operations**: collect moves/squashes into a pending plan, preview
  it, apply as one rebase.
- **Fixup** (squash without message edit) and **split commit**.
- **Merge commits inside a stack** (v1: warn and show the stack read-only).
- **More control over a stopped rebase from tt**: skip, abort, open
  `$EDITOR` on a conflicted file, built-in conflict resolver. (Continue is
  there: `c`.)
- **Autostash for operations other than restack** (move, squash, drop, …).
  Restack already stashes and pops.
- **Tree-shaped stacks** and showing several stacks at once.
- **Worktrees** and coexistence with Graphite, git-branchless, jj.
- **Other forges** (GitLab, …) behind the `Forge` trait; PR and CI status in
  the timeline.
- **PR numbers and links** in the timeline (already in `.git/gh-stack`).
- **Syntax highlighting** and side-by-side diffs.
- **Line-level staging**.
- **Mouse support**.
- **Multi-level undo**.
