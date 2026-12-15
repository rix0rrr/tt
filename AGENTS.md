# AGENTS.md

`tt` is a Rust TUI for visualizing and manipulating stacks of git branches
(stacked PRs).

## Read first

- `DESIGN.md` — what the tool does and why. The source of truth for behavior.
- `PLAN.md` — milestones and source layout. Work on the first unticked item;
  tick it when its tests pass.
- `docs/gh-stack.md` — how `gh stack` behaves, verified by experiment. Read
  it before changing `src/forge/`, and update it when you learn something
  new about `gh stack`.
- `FUTURE.md` — things deliberately left out. Do not implement them unless
  the user asks.

If the code and `DESIGN.md` disagree, ask the user, then fix whichever is
wrong. A behavior change always updates `DESIGN.md` in the same commit.

## Commands

```
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt
```

All four must be clean before a commit.

- **Build the binary before saying a change is usable.** The user runs
  `target/debug/tt` (through a symlink). `cargo test` and `cargo clippy` do
  not refresh it; `cargo build` does. After building, check that the new
  behaviour is in that binary.
- **Never run `cargo package` or `cargo publish --dry-run` against the
  normal target directory.** Its verification build writes build records
  into `target/debug` that point at the packaged copy of the sources; from
  then on `cargo build` reports "Fresh" and keeps producing the binary from
  that snapshot, whatever changes in `src/`. Use
  `--target-dir "$(mktemp -d)"`. If it happened: `rm -rf target/package &&
  cargo clean -p tt-stack`.

## Rules

- **git is called only from `src/git.rs`**, by spawning the `git` CLI. No
  libgit2, no gix.
- **Nothing outside `src/forge/` knows about GitHub**, `gh`, or
  `.git/gh-stack`. Talk to the `Forge` trait.
- **Never copy a forge-managed stack into tt's state.** Its branch list is
  read from the forge on every load (DESIGN §4). All saving goes through
  `state::save_stack`, which decides where a stack lives; do not write
  `state.json` stacks any other way.
- **Never write `.git/gh-stack` or any other `gh-stack*` file.** Read it;
  change it only by running `gh stack` commands. If a workflow seems to
  need a direct write, stop and ask the user.
- **Loading the view costs four git calls, five with a forge stack** (DESIGN §2). Do not add per-branch
  or per-commit git calls to `model.rs` or `state::reconcile`; get the answer
  from `Snapshot` or `Graph`. Operations may call git, but not once per
  branch or per commit: ask for all of them in one call.
- **Key handling never waits for git** unless the key asks for something
  (an operation, a reload, opening the explorer). Change detection runs on a
  background thread (`ui::app::run`).
- **`tt` state lives in `<git-common-dir>/tt/`** and nowhere else. No config
  files in the work tree, no git notes, no custom refs.
- **Planning is pure.** `ops.rs` turns `(Stack, Op)` into a plan (rebase
  todo, ref updates, new state) without touching git; a separate executor
  runs it. Test the planning as plain functions.
- **Every history-rewriting operation goes through the one executor**:
  precondition check, undo snapshot, `op.json`, single rebase, return to the
  original branch. Do not add a second code path that rewrites history.
- **Never lose user work.** No `reset --hard`, `checkout -f`, `clean`,
  `stash drop` or force-push outside the executor's undo path. Refuse an
  operation rather than guess.
- **A stopped rebase is the user's.** `tt` continues it only when the user
  presses `c`, and never skips or aborts one.
- Dependencies are listed in `DESIGN.md` §2. Ask before adding one.

## Testing

- Integration tests build real repositories in temp directories with the
  helper in `tests/common.rs`. Do not mock git.
- Tests must not depend on the user's git config: the helper sets
  `user.name`, `user.email`, `init.defaultBranch` and
  `GIT_CONFIG_GLOBAL=/dev/null`.
- UI tests render into a ratatui `Buffer` and assert on its text. `App::key`
  takes plain chars and a `Screen`, so tests drive it without a terminal.
- A test that needs the stack to be known before history diverges calls
  `view()` first, as a user would have run `tt` once.
- Tests never call `gh` or the network. Forge-managed stacks are tested by
  writing a `.git/gh-stack` file into the temp repo (`tests/pointer.rs`). Experiments against GitHub are
  manual, use a scratch repository, and clean up after themselves. `forge/github.rs` is tested against
  fixture files.

## Changelog and releases

- A change a user would notice gets a line under **Unreleased** in
  `CHANGELOG.md`, in the same commit. Write it for users: what they can now
  do or what behaves differently, not what was refactored.
- Do not edit the version in `Cargo.toml` or rename changelog sections by
  hand. The "Prepare release" workflow does both and opens a pull request;
  merging it publishes to crates.io, tags the commit `v<version>` and creates
  the GitHub release from that changelog section (`.github/workflows/`,
  `.github/scripts/release.py`).

## Screenshots

The README images are generated, not captured: after a visible UI change run
`cargo test --test screenshots -- --ignored` and commit the new SVGs.

## Style

- Timeline orientation: top of stack at the top, trunk at the bottom. In
  data structures `branches` is ordered bottom → top.
- Keys are vim-style and listed in `DESIGN.md` §8; add new ones there.
- Errors shown to the user are one line and say what to do next.
