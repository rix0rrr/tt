# tt

A terminal UI for git that shows a stack of pull request branches as one
timeline, and does the fiddly stack operations for you: restacking after a
change in the middle, moving commits between branches, reordering branches.

`tt` is a viewer first. You keep committing, resolving conflicts and running
git in another terminal; `tt` notices and redraws.

![The timeline: four stacked branches, a commit added in the middle, and the line above which branches need a restack](docs/screenshot-timeline.svg)

What the picture shows:

- One row per commit, branch names on the left on the row of their latest
  commit. The checked-out branch is bright.
- The **working copy** and **staged** rows sit where `HEAD` is, here in the
  middle of the stack.
- A commit was added to the bottom branch, so everything above the
  **(needs restack: R)** line is stale. `R` restacks it.
- `↑1`: one commit not pushed yet. `?`: the remote branch was deleted. `⇅`: local and pushed copies have
  diverged, so the next push is a force push.
- `[PR]` is a link to the branch's pull request (in terminals that support
  links).

Opening a commit, a branch or the working copy shows its message, the files
it changes and the diff:

![The explorer: commit message on top, changed files on the left, diff on the right with the changed part of a line highlighted](docs/screenshot-explorer.svg)

Both images are generated from the real UI by `tests/screenshots.rs`.

## Install

Needs Rust and git 2.38 or newer.

```
cargo install tt-stack
```

The crate is called `tt-stack`; the command it installs is `tt`. From a
checkout of this repository, `cargo install --path .` does the same.

For pull requests, `tt` drives GitHub's [`gh stack`](https://github.com/github/gh-stack)
extension, so that needs to be installed too. Without it, everything except
submitting works.

## Use

| Command | What it does |
|---|---|
| `tt` | Print the current stack and exit. |
| `tt e` | Explore and edit the stack. |
| `tt m` | Pick a branch (or commit) of the stack, Enter checks it out, exit. |
| `tt r` | Restack, like `R` in `tt e`. |
| `tt s` | Publish the stack: shows the commands, asks `[y/N]`, runs them. Same as `S` in `tt e`. |
| `tt rs` | Restack, then publish. |

Run it anywhere inside a repository, on a branch of your stack. If
`gh stack` already tracks the stack, `tt` follows that. Otherwise it works
the stack out from history: the branches between your branch and trunk, and
the branches built on top of it.

The main keys in `tt e` (`?` lists all of them):

| Key | |
|---|---|
| `j` `k` / `h` `l` | Move the cursor / switch between the branch and commit columns |
| `Space` | Explore: a commit, or on a branch name everything that branch adds |
| `J` `K` | Move the selected commit or branch down / up the stack |
| `[` `]` | Move a branch label down / up by one commit |
| `R` | Restack: put stale branches back on the branches below them |
| `B` | Rebase: move the whole stack onto trunk's tip, and restack |
| `f` | Fetch, fast-forward local trunk, delete local branches that are merged and gone upstream |
| `s` `w` `d` | Squash into the commit below, reword, drop |
| `b` | Put a new branch on a commit (the name is suggested) |
| `m` | Check out the selected branch (restacking up to it first if it is stale) or commit |
| `E` | Edit the whole stack in your editor (`git rebase -i --update-refs`) |
| `S` | Publish: push, create missing pull requests, link the stack |
| `c` | Continue a stopped rebase |
| `u` | Undo the last operation |

In the explorer, on the working copy and staged rows, `s` stages or unstages
the selected file or hunk.

## Things worth knowing

- **Restack** stashes uncommitted changes and brings them back afterwards.
  The other history-rewriting operations ask for a clean working tree.
- **Restack and rebase are separate.** `R` never moves the stack onto a
  newer trunk; `B` does, onto your local trunk (`f` fetches and
  fast-forwards it). A **(needs rebase: B)** line shows above trunk only
  when the stack still carries commits of a branch that has been merged, not
  every time trunk moves. Rebasing leaves the commits of merged branches
  behind and replays the rest; it shows you both lists and asks first.
- **Stale branches** (above the line) do not get in the way of changes below
  the line. An operation that does reach up there restacks first, by itself.
- **Conflicts.** If a rebase stops, `tt` shows where it stopped and what is
  still queued. Resolve the conflicts and `git add` the files, then press
  `c` to continue. Or run `git rebase --continue` (or `--abort`) in another
  terminal; `tt` picks up from there.
- **Pull requests.** `S` shows the commands it will run and asks first. New
  pull requests get their title and description from your commit messages,
  after you have edited them in your editor. They are created ready for
  review, not as drafts.
- **`gh stack` stays in charge of its stacks.** `tt` reads `.git/gh-stack`
  and never writes it. If you change which branches are in a stack, `tt`
  keeps that as an unpublished change until you publish or discard it.
- **Undo** is one level: it puts every branch of the stack back where it was
  before the last operation. The reflog has the rest.

## Limits

- Stacks are linear; a branch has one branch on top of it.
- A stack containing merge commits is shown read-only.
- GitHub is the only forge.
- Publishing has been exercised step by step against a test repository, not
  yet as one run from inside `tt`. Read the plan it shows before confirming.

## More

- [`DESIGN.md`](DESIGN.md): how it works and why.
- [`docs/gh-stack.md`](docs/gh-stack.md): how `gh stack` behaves, from its
  source and from experiments.
- [`FUTURE.md`](FUTURE.md): ideas that were left out.
- [`AGENTS.md`](AGENTS.md): rules for working on the code.
