# tt — implementation plan

Read `DESIGN.md` first, and `docs/gh-stack.md` before touching `src/forge/`. Each milestone leaves a working, tested binary. Do
them in order; tick the boxes as you go.

## Source layout

```
src/lib.rs          module list (the binary is a thin `main.rs` on top)
src/main.rs         argument parsing, dispatch to print / edit / move
src/git.rs          the ONLY place that spawns git; `Snapshot` and `Graph`
                    (batched reads, in-memory ancestry)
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
src/ui/submit.rs    publish checks and plan text, shared by `S` and `tt submit`
src/ui/cli.rs       operations run from the command line (`tt restack`)
src/ui/app.rs       event loop, key handling, prompts, refresh polling
tests/common/       temp-repo builder and a forge stub
tests/stack.rs      model, reconcile and operations end to end
tests/staging.rs    file and hunk staging
tests/app.rs        key sequences against `App`, rendered to a buffer
tests/pointer.rs    forge-managed stacks: follow `.git/gh-stack`, pending copies, conflicts
```

## M0 — Scaffolding

- [x] `git init`, `cargo init --name tt`, dependencies from DESIGN §2
      (`rustfmt.toml`: `max_width = 140`).
- [x] `git.rs`: `run(args) -> Result<String>` with stderr in the error, plus
      `git_dir()`.
- [x] `tests/common.rs`: builder for a temp repo (commit, branch, checkout,
      set upstream against a second bare repo).

## M1 — Model, state and `tt`

- [x] Trunk detection.
- [x] `state.rs`: load/save `state.json`; reconcile (DESIGN §3).
- [x] `forge/github.rs` import; inference from history (DESIGN §4).
- [x] `model.rs`: rows for commits, labels, working copy and staged rows,
      markers (ahead/behind, diverged, gone), `needs restack` line.
- [x] `ui/print.rs`: colored when stdout is a TTY.
- [x] Tests: reconcile cases (clean stack, amended middle branch, external
      rebase, deleted branch); row list for HEAD mid-stack with a dirty tree.

## M2 — `tt m`

- [x] `ui/timeline.rs` on ratatui, including left-ellipsis truncation and
      the overlapping full name for the selected branch.
- [x] Branch-only cursor, Enter runs `git checkout` and exits.
- [x] Test: render to `TestBackend`, assert truncation and overlap.

## M3 — `tt e`, read-only

- [x] `ui/app.rs`: event loop, cell cursor (`h j k l`), help overlay.
- [x] Refresh polling by fingerprint.
- [x] `rebase.rs` and the rebase-in-progress timeline.
- [x] Tests: parse `done` / `git-rebase-todo` (including `update-ref`) from
      a real conflicted rebase in a temp repo.

## M4 — Commit explorer

- [x] `diff.rs`: parse unified diffs (renames, binary, new/deleted files).
- [x] Intra-line spans with `similar`.
- [x] File tree of changed files; diff pane with scrolling; small timeline.
- [x] Tests: parser on fixture diffs; intra-line spans for a one-word edit.

## M5 — Staging

- [x] File stage/unstage, including untracked files.
- [x] Hunk stage/unstage via `git apply --cached [-R]`.
- [x] Tests: stage one of two hunks, assert `git diff --cached`.

## M6 — Operations

Do these one at a time, each with tests on `ops.rs` planning (pure) and one
end-to-end test in a temp repo.

- [x] Executor: preconditions, `undo.json`, `op.json`, sequence-editor
      rebase, return to original branch, finish/abort detection.
- [x] Undo.
- [x] Restack (including after a removed branch below).
- [x] Move commit, including the branch-boundary case (label move only).
- [x] Move branch; shift label.
- [x] Squash, reword (TUI suspend/resume), drop.
- [x] Add branch at commit with name suggestion; add existing branch;
      remove from stack.
- [x] Rename/delete unpushed branch; remove gone branch; fetch.

## M7 — Forge

- [x] `Forge::plan_submit`: pure function from (tt branch list, parsed
      `.git/gh-stack`, open PRs with their bases) to a command list; the
      four sequences of `docs/gh-stack.md` §4.
- [x] Submit preconditions (restacked, no empty branch, current branch in
      stack, clean tree where gh moves the checkout).
- [x] `Forge::submit`: confirmation screen listing the commands, TUI
      suspend, run, restore checkout. Stop at the first failing command and
      show which ones did not run.
- [x] PR retargeting with `gh api -X PATCH …/pulls/N -f base=<trunk>` (not
      `gh pr edit`, which fails on gh 2.70).
- [x] "Forge stack differs" header marker and re-import (`I`).
- [x] Tests: `plan_submit` for each sequence against fixture catalogs
      (never submitted, submitted, with a merged branch); refusal on an
      unknown `schemaVersion`. No test calls `gh`.
- [ ] Manual check against a scratch GitHub repository for the cases
      `docs/gh-stack.md` lists as not tested: never-submitted stack with a
      structural change, removing a branch, renaming a branch, a merged
      bottom PR. Record the results in `docs/gh-stack.md`.

## M8 — Pull request text

- [x] `gh stack push`, PR creation from commit messages via the git editor,
      then `gh stack submit` (`docs/gh-stack.md` §5).
- [x] Tests: proposed text, title/body split, editor invocation.

## Still to verify

- Run the open M7 item: `S` against a scratch GitHub repository. The command
  sequences were tried by hand (`docs/gh-stack.md`), but `Forge::submit`
  itself has only been exercised through `plan_submit` unit tests.
