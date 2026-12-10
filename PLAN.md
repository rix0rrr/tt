# tt — implementation plan

Read `DESIGN.md` first, and `docs/gh-stack.md` before touching `src/forge/`. Each milestone leaves a working, tested binary. Do
them in order; tick the boxes as you go.

## Source layout

```
src/main.rs         argument parsing, dispatch to print / edit / move
src/git.rs          the ONLY place that spawns git; typed helpers
src/state.rs        .git/tt/*.json load/save, reconcile, undo snapshot, op.json
src/model.rs        Stack, Branch, Commit; build the row list for rendering
src/ops.rs          pure planning (Stack, Op) -> Plan, and the executor
src/rebase.rs       read an in-progress rebase from .git/rebase-merge
src/diff.rs         unified diff parser, intra-line spans, one-hunk patches
src/forge/mod.rs    Forge trait
src/forge/github.rs read .git/gh-stack; plan and run `gh stack` commands
src/ui/print.rs     `tt` (plain output)
src/ui/timeline.rs  timeline widget (shared by all three commands)
src/ui/explorer.rs  file tree + diff
src/ui/app.rs       event loop, key handling, refresh polling
tests/              integration tests against temporary git repos
```

## M0 — Scaffolding

- [ ] `git init`, `cargo init --name tt`, dependencies from DESIGN §2.
- [ ] `git.rs`: `run(args) -> Result<String>` with stderr in the error, plus
      `git_dir()`.
- [ ] `tests/common.rs`: builder for a temp repo (commit, branch, checkout,
      set upstream against a second bare repo).

## M1 — Model, state and `tt`

- [ ] Trunk detection.
- [ ] `state.rs`: load/save `state.json`; reconcile (DESIGN §3).
- [ ] `forge/github.rs` import; inference from history (DESIGN §4).
- [ ] `model.rs`: rows for commits, labels, working copy and staged rows,
      markers (needs restack, ahead/behind, diverged, gone).
- [ ] `ui/print.rs`: colored when stdout is a TTY.
- [ ] Tests: reconcile cases (clean stack, amended middle branch, external
      rebase, deleted branch); row list for HEAD mid-stack with a dirty tree.

## M2 — `tt m`

- [ ] `ui/timeline.rs` on ratatui, including left-ellipsis truncation and
      the overlapping full name for the selected branch.
- [ ] Branch-only cursor, Enter runs `git checkout` and exits.
- [ ] Test: render to `TestBackend`, assert truncation and overlap.

## M3 — `tt e`, read-only

- [ ] `ui/app.rs`: event loop, cell cursor (`h j k l`), help overlay.
- [ ] Refresh polling by fingerprint.
- [ ] `rebase.rs` and the rebase-in-progress timeline.
- [ ] Tests: parse `done` / `git-rebase-todo` (including `update-ref`) from
      a real conflicted rebase in a temp repo.

## M4 — Commit explorer

- [ ] `diff.rs`: parse unified diffs (renames, binary, new/deleted files).
- [ ] Intra-line spans with `similar`.
- [ ] File tree of changed files; diff pane with scrolling; small timeline.
- [ ] Tests: parser on fixture diffs; intra-line spans for a one-word edit.

## M5 — Staging

- [ ] File stage/unstage, including untracked files.
- [ ] Hunk stage/unstage via `git apply --cached [-R]`.
- [ ] Tests: stage one of two hunks, assert `git diff --cached`.

## M6 — Operations

Do these one at a time, each with tests on `ops.rs` planning (pure) and one
end-to-end test in a temp repo.

- [ ] Executor: preconditions, `undo.json`, `op.json`, sequence-editor
      rebase, return to original branch, finish/abort detection.
- [ ] Undo.
- [ ] Restack (including after a removed branch below).
- [ ] Move commit, including the branch-boundary case (label move only).
- [ ] Move branch; shift label.
- [ ] Squash, reword (TUI suspend/resume), drop.
- [ ] Add branch at commit with name suggestion; add existing branch;
      remove from stack.
- [ ] Rename/delete unpushed branch; remove gone branch; fetch.

## M7 — Forge

- [ ] `Forge::plan_submit`: pure function from (tt branch list, parsed
      `.git/gh-stack`, open PRs with their bases) to a command list; the
      four sequences of `docs/gh-stack.md` §4.
- [ ] Submit preconditions (restacked, no empty branch, current branch in
      stack, clean tree where gh moves the checkout).
- [ ] `Forge::submit`: confirmation screen listing the commands, TUI
      suspend, run, restore checkout. Stop at the first failing command and
      show which ones did not run.
- [ ] PR retargeting with `gh api -X PATCH …/pulls/N -f base=<trunk>` (not
      `gh pr edit`, which fails on gh 2.70).
- [ ] "Forge stack differs" header marker and re-import (`I`).
- [ ] Tests: `plan_submit` for each sequence against fixture catalogs
      (never submitted, submitted, with a merged branch); refusal on an
      unknown `schemaVersion`. No test calls `gh`.
- [ ] Manual check against a scratch GitHub repository for the cases
      `docs/gh-stack.md` lists as not tested: never-submitted stack with a
      structural change, removing a branch, renaming a branch, a merged
      bottom PR. Record the results in `docs/gh-stack.md`.

## To verify while implementing

- That `update-ref` in a rebase todo works for every stack branch when the
  rebased branch is the top one (git ≥ 2.38 required; fail early with a
  clear message on older git).
