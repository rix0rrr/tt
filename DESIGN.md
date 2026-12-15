# tt — design

`tt` is a terminal UI for git that visualizes a stack of PR branches and helps
with the stack operations that are fiddly to do by hand.

It is a **visualizer first** and an operation helper second. Commits, conflict
resolution and everyday git work happen in another terminal with plain git; `tt`
notices and redraws.

## 1. Commands

| Command | Behavior |
|---|---|
| `tt` | Print the current stack (same rendering as the timeline) and exit. |
| `tt e` / `tt edit` | Full TUI: explore and modify the stack. |
| `tt m` / `tt move` | Timeline starting on the branch column; Enter checks out the selected branch (restacking up to it if it is stale, §7) or commit and exits. Navigation and Space (explore) work as in `tt e`; keys that change the stack are off. |
| `tt r` / `tt restack` | Restack without the TUI: what `R` does (`ui/cli.rs`). git's own output shows the progress. Prints "Nothing to restack." when the branches already sit on each other. If the rebase stops on a conflict, it says so and exits with status 1; the rebase is left for you to finish. |
| `tt s` / `tt submit` | Publish the stack without the TUI: the same checks and plan as `S` in `tt e` (`ui/submit.rs`), printed, then a plain `[y/N]` prompt (only `y` or `yes` runs it; no answer means no). |
| `tt rs` | `tt restack`, then `tt submit`. Submit is not reached if the restack stops. |

"Current stack" is the stack containing the checked-out branch. One stack is
shown at a time. Stacks are strictly linear.

## 2. Technology

- **Rust**, single binary, fast startup (matters for bare `tt`).
- **ratatui** for the TUI, with the crossterm it re-exports.
- **git CLI via `std::process`** for everything. No libgit2/gix: their rebase
  support is weak, and the CLI gives exact git semantics (hooks, config,
  `rebase --update-refs` style todo files).
- **serde / serde_json** for state files, **similar** for intra-line diffs,
  **anyhow** for errors. `tempfile` as a dev-dependency.
- No clap (three subcommands), no syntax highlighter, no fs-watcher, no
  external diff tools.

**Few git calls.** A git process costs tens of milliseconds, so loading the
view makes four calls regardless of stack size (five for a stack the forge
manages: one `for-each-ref --merged <trunk>` to find finished branches): `rev-parse` (directories,
cached), `status --porcelain=v2 --branch` (HEAD, branch, change counts),
`for-each-ref` (all tips, upstreams, subjects) and one `git log --boundary
<tips> --not <trunk>`. Ancestry, commit ranges, ahead/behind counts and merge
detection are computed in memory from that log (`Graph` in `git.rs`); git is
asked again only for questions about trunk's own history. The first version
made 43 calls and took 4 s on the author's machine; this takes 0.2 s.

TypeScript (Ink / OpenTUI) was considered. It would work, but needs a Node or
Bun runtime, starts slower, and its TUI libraries are less mature for
overlapping, precisely laid-out widgets than ratatui.

## 3. Stack model

```
Stack  { trunk: String, branches: Vec<Branch> }      // bottom → top
Branch { name: String, base: String /* sha */ }
```

`base` is the commit the branch was last stacked on (the tip of the branch
below, or of trunk, at that time). It is the key to everything:

- **Commits of a branch** are `base..branch`. This stays correct after the
  branch below is amended or rewritten, when ancestry alone would show
  duplicates.
- **Needs restack** ⇔ `base != tip(branch below)`, for every branch but the
  bottom one. Restacking keeps the stack where it is and only puts its
  branches back on each other.
- **Behind trunk** ⇔ the bottom branch's `base` is not trunk's tip. `B`
  (rebase onto trunk) is available whenever that is so. It is a separate
  operation from restack, because moving onto a newer trunk pulls in other
  people's changes (and their conflicts) and is something to choose, not a
  side effect of tidying the stack.
- **Needs rebase** is narrower, because in a busy repository the stack is
  behind trunk nearly all the time without anything being wrong. The stack
  *needs* a rebase when it is behind trunk **and** still carries what trunk
  already has:
  - it sits on commits that are not in trunk, i.e. what is left of a branch
    that used to be under it and was merged and removed; or
  - commits of a branch the forge has merged are still inside it (the gray
    `(merged)` labels).
  Both are read from data already loaded; no git call is added. Whether a
  rebase would *conflict* is not checked: that would cost a trial merge on
  every refresh.
- **Restack** is `rebase --onto tip(below) base branch`. This also handles
  a squash-merged, removed branch below.

A branch may be empty (`base == tip`); it renders as a label-only row.

### Trunk

Trunk is a **local branch**, as in `gh stack`: `git config tt.trunk` if set,
else the trunk of the imported forge stack, else the branch `origin/HEAD`
points at (e.g. `main`), else `main`, else `master`. Fetch (§7)
fast-forwards it, so restacking onto trunk picks up remote changes.

### Reconcile (runs on every load and refresh)

For each branch, bottom to top:

1. Local ref missing → drop the branch from the stack. The branch above
   keeps its `base`, so restacking drops the removed branch's commits.
2. Stored `base` is still an ancestor of the branch → keep it, unless
   `tip(below)` is also an ancestor and is newer than `base`; then
   `base = tip(below)`. This absorbs rebases done outside `tt`. A base never
   moves backwards: if the branch below was reset to an older commit, the
   commits it lost must not silently become this branch's.
3. Stored `base` is empty or no longer an ancestor (history rewritten
   outside) → `tip(below)` if that is an ancestor, else
   `merge-base --fork-point`, else `merge-base`.

Reconcile is pure with respect to git: it only rewrites `tt` state. It does
not run while a rebase is in progress.

### Gone branches

A branch whose upstream is gone (`[gone]` after `git fetch --prune`) gets a
marker. A key removes it from the stack and deletes the local branch. The
branch above keeps its `base`, the removed branch's old tip, so the next
restack (or, if the removed branch was the bottom one, the next rebase onto
trunk) replays only its own commits and the removed branch's commits drop
out.

## 4. State and the forge boundary

**A stack's branch list lives in exactly one place.** Either the forge
manages it, and `tt` reads it from the forge on every load and keeps no copy;
or `tt` holds it. There is never a copy that can drift from the forge
unnoticed. (An earlier version copied the forge's stack on first import;
after `gh stack` merged and rebased branches, `tt` kept showing the stale
copy.)

| A stack is… | Branch list held by | When |
|---|---|---|
| **Own** | `tt` (`state.json`) | The forge does not know these branches. |
| **Forge** | the forge | The forge has a stack for the current branch. Trunk, names, order and merged flags are read each load; merged branches are left out. |
| **Pending** | `tt`, as a copy | You changed the *structure* of a forge stack in `tt` (add, remove, rename, delete or reorder branches) and have not published it. A note says so: `S` publishes, `I` discards. |
| **Conflict** | `tt`, as a copy | As Pending, and the forge's stack changed since the copy was made. `tt e` asks whose wins; plain `tt` prints a warning. |

Rules, all implemented in `state::save_stack` and `state::find_stack`:

- Saving a stack whose trunk and branch names equal the forge's stores
  nothing but base commits. So operations that keep the branch list
  (restack, move commit, shift label, squash, reword, drop) leave a forge
  stack with the forge, and undoing a structure change or publishing it
  (after which the forge's list matches) drops the copy automatically.
- Saving a different branch list stores a copy, remembering the forge's
  branch list it was made from. That is how Conflict is detected.
- From trunk, the forge's stack is shown if trunk carries exactly one.

**Base cache.** For forge stacks `tt` keeps one thing: `bases`, a map from
branch to base commit. The forge's own base values are refreshed only by its
own commands and never move backwards, so they cannot describe, for example,
a commit moved from one branch into the one above. The cache holds no
structure: it cannot disagree with the forge about which branches exist, and
reconcile (§3) repairs a cached base that no longer fits.

Files live in `$(git rev-parse --git-common-dir)/tt/`:

| File | Content |
|---|---|
| `state.json` | `{ version: 2, stacks: [own and pending stacks], bases: {branch: sha} }`. Version 1 files are migrated: copies of forge stacks are dropped. |
| `undo.json` | Snapshot taken before the last operation (§7). |
| `op.json` | Present only while a `tt`-initiated rebase is unfinished (§7). |

Everything forge-specific sits behind one trait in `src/forge/`:

```rust
trait Forge {
    /// The forge's stack containing `branch`, if any. Read-only.
    fn import(&self, git: &Git, branch: &str) -> Result<Option<Stack>>;
    /// Web address of the open pull request of each branch that has one.
    fn request_urls(&self, git: &Git) -> HashMap<String, String>;
    /// Commands that publish `stack`, for display and confirmation.
    fn plan_submit(&self, git: &Git, stack: &Stack) -> Result<SubmitPlan>;
    /// Run the plan with the terminal handed over to the forge tool.
    fn submit(&self, git: &Git, plan: &SubmitPlan) -> Result<()>;
}
```

The rest of the code never mentions GitHub. The only implementation is
`forge/github.rs`, built on `gh stack`. How `gh stack` behaves, and the
experiments behind the choices below, are in `docs/gh-stack.md`.

**tt never writes `.git/gh-stack`.** It reads the file and changes it only
by running `gh stack` commands.

- **import** reads `.git/gh-stack`: trunk, unmerged branches in order, and
  each branch's `base`. It refuses an unknown `schemaVersion`.
- **plan_submit** compares tt's branch list `T` with the gh stack `G` and
  picks one of four command sequences (`docs/gh-stack.md` §4):
  1. no `G`: `gh stack init`, then `gh stack submit`;
  2. `G == T`: history rewrites need no change to gh's record, because gh
     repairs its own base shas. If the stack is on GitHub and every branch
     has its pull request, `gh stack push` alone; `gh stack submit` would
     find nothing more to do. Otherwise the full publish steps;
  3. `T` extends `G` at the top: `gh stack add` for each new branch, then
     `gh stack submit`;
  4. otherwise the stack on GitHub has to be replaced, because GitHub can
     only append to a stack. This needs confirmation. For an inserted or
     removed branch: push, create the new pull requests, and only then
     `gh stack unstack`, `gh stack init`, `gh stack submit`, so that the
     stack is gone for seconds and no pull request is pointed at trunk on
     the way. For branches that swap places: `gh stack unstack` first, point
     the affected pull requests at trunk, then `gh stack init` and publish.
  Apart from the push-only case, each sequence ends with the same three
  steps: `gh stack push`, create the missing pull requests, `gh stack
  submit`.
- **Which branches get a new pull request** is decided when the plan is
  made, so the confirmation lists them by name: those with no open and no
  merged pull request on GitHub (one request for the whole stack). The
  repository is always named explicitly to `gh`. See `docs/gh-stack.md` §5.
- **New pull requests get their text from the commits**, because `gh stack
  submit` would fill them with the repository's template and drop the commit
  messages (`docs/gh-stack.md` §5). For each branch without an open PR, tt
  proposes text (one commit: its subject and body; several: the first
  subject as title, then every commit's subject and body), opens the git
  editor on it, and creates the PR, ready for review (not a draft). The
  first line is the title, the
  rest the body, with blank lines around either removed. Below the proposed
  text the file carries instructions on lines starting with `TT:`; those
  lines are left out when the file is read back. (`#`, git's comment
  character, would also eat Markdown headings in the description.) Saving
  without a title stops the submit; nothing after that step runs.
- **submit** suspends the TUI, runs the commands with inherited stdio (gh
  shows its own PR editor), restores the checked-out branch, resumes.

Submit preconditions: the stack is fully restacked (it need not be on
trunk's tip), no branch is empty, the
current branch is in the stack, and for sequences 1, 3 and 4 the working
tree is clean (gh moves the checkout).


### Where a stack comes from

In this order:

1. An own or pending stack in `state.json` containing the current branch.
2. The forge's stack for the current branch (`Forge::import`).
3. If not on a stack branch: the only stack in `state.json`, if there is
   exactly one.
4. Inferred from history, and saved as an own stack. Below: local branches
   that are ancestors of the current branch and not of trunk. Above: branches
   that contain the current branch or forked from an earlier tip of it
   (`merge-base --fork-point`, so a commit added mid-stack does not hide
   them), if they form a single chain. Order by distance from trunk.
5. Otherwise there is no stack: `tt` says so; in `tt e` the user can start
   one by adding branches.

## 5. Timeline view

Top of the stack is at the top of the screen, trunk at the bottom.

```
 …ture/login-3 ↑2  a1b2c3d Add login form validation
                   d4e5f6a Wire up form
 …ture/login-2     0a9b8c7 Add session store
───────────────────(needs restack: R)───────────
                   ○ working copy     3 files
                   ● staged           1 file
 …ture/login-1     5566778 Fix found during review
                   1122334 Add user model
 main              99aabbc (trunk)
```

- One row per commit. A branch label sits on the row of its tip commit.
- The **working copy** and **staged** rows appear directly above the `HEAD`
  commit, wherever that is in the stack, and only when non-empty.
- The branch column has a fixed maximum width; long names are truncated with
  an ellipsis **on the left**. The selected branch is drawn in full,
  overlapping the commit column, without shifting any layout, followed by
  one blank cell to set it apart from the commit text it covers.
- A gray **`(needs rebase: B)`** rule is drawn directly above trunk when the
  stack needs a rebase in the sense of §3 (not merely because trunk moved).
- A gray **`(needs restack: R)`** rule is drawn under the lowest stale branch,
  with the words starting at the commit column.
  Restacking replays that branch and everything above it, so the whole part
  above the line is stale, and nothing below it is. The line is not
  selectable.
- Branch labels are yellow (the checked-out one bright yellow and bold),
  commit ids cyan.
  Secondary text (trunk, file counts, applied commits, hints) is an explicit
  mid gray rather than the terminal's "dim", which is often too close to white.
- **`[PR]` tag.** If the forge knows an open pull request for a branch
  (`Forge::request_urls`; for GitHub, the url in `.git/gh-stack`), a `[PR]`
  tag follows the title of the branch's latest commit and is a terminal
  hyperlink (OSC 8) to it. The title is cut if needed to keep the tag on
  screen. The tag is shown only when the terminal supports hyperlinks. A
  terminal cannot be asked, so `ui::hyperlinks_supported` goes by what
  terminals announce in the environment (iTerm2, WezTerm, kitty, Ghostty,
  Alacritty, foot, VS Code, Windows Terminal, Konsole, VTE-based ones, and
  a few more); not inside tmux or screen, not when output is not a
  terminal. `FORCE_HYPERLINK=1` or `=0` overrides the guess.
- **Merged branches.** A branch the forge has merged is not part of the
  stack. But if local trunk was fetched before the merge, its commits are
  still in the branch above it. As long as the local branch exists and its
  tip is among the stack's commits, the label is shown in gray with
  `(merged)`, and its commits are gray too. This is display only: the label
  cannot be selected as a branch and the commits cannot be operated on. It
  disappears once trunk has the merge and the stack is restacked.
- **Finished branches.** A branch of a forge-managed stack whose upstream
  branch is gone and whose commits are all in trunk is treated as merged,
  whether or not the forge's tool has recorded the merge yet (it only does
  when one of its commands runs). It leaves the stack. While the local
  branch exists it is shown on a gray row of its own just above trunk, with
  `(merged)`; the next fetch (`f`) deletes the branch.
- **Remote status column.** Between the branch column and the commits, in
  gray: `↑n` the branch has n commits its remote copy lacks (push needed),
  `↓n` the remote has n commits the branch lacks, `⇅` both (a force push is
  needed), `?` (yellow) the upstream branch was deleted. Empty for a branch
  that was never pushed. It is not part of the branch name, so it is not
  highlighted or drawn over when the name is selected (a long selected name
  does cover it). The column is omitted when no branch has a status.
- The cursor is on one cell: a branch label or a commit.

### Rebase in progress

When `.git/rebase-merge/` exists (whoever started the rebase), the timeline
shows the rebase instead of branch tips: commits already applied (from
`done`), the **stopped** commit highlighted with its conflicted files, and
the upcoming queue (from `git-rebase-todo`), with `update-ref` lines drawn as
branch labels. The working copy and staged rows sit on the stopped commit.
Below the rebase, the untouched lower part of the stack is shown as usual.
Every commit is explorable. Keys that change the stack are disabled. The
user resolves the conflicts (and `git add`s the files) in an editor or
another terminal; then either continues there, and `tt` follows, or presses
`c`. `c` hands the terminal to `git rebase --continue`, or, if the rebase
was started by the forge's own tool (`gh stack rebase`, `gh stack modify`),
to that tool's continue command, because it has more steps queued than git
knows about (`Forge::continue_command`). `tt` does not skip or abort a
rebase.

### Refresh

A background thread computes a fingerprint once a second: the output of
`git status --porcelain=v2 --branch`, plus modification times of the ref
files, the rebase progress file, tt's state and the forge's file. The UI
thread only compares it with the fingerprint of the view on screen and
reloads when they differ. `git status` takes over half a second in a large
repository; run on the UI thread, it made key presses stutter. `r` forces a
reload.

Moving the cursor never calls git. Reloading does (four calls, §2), and so
does opening the explorer.

All git calls run with `GIT_OPTIONAL_LOCKS=0`, so the background `git status`
never holds the index lock while you run git in another terminal.

## 6. Commit explorer

Space opens the explorer on the selected cell, in `tt e` and `tt m` alike;
`q`/`Esc` closes it.

- On a **commit**: that commit.
- On a **branch label**: everything the branch adds, i.e. the diff from its
  `base` to its tip, not just its last commit.
- On the **working copy** or **staged** row: those changes.

```
 Branch login-2: 2 commits                          ← messages (scrolls)
 0a9b8c7  Rico, 2026-12-10
 Add session store
─────────────────┬──────────────────────────────────
A README.md      │ @@ -10,6 +10,7 @@
  src/           │  unchanged
M   auth.rs      │ -old line
M   main.rs      │ +new line
```

- The top pane describes what is shown: for a commit its id, author, date,
  title and message; for a branch a count and then the same for each of its
  commits, newest first. It takes at most a third of the height and scrolls
  when it has focus. The timeline is not shown while exploring.
- The rule under it joins the pane separator with a `┬`.
- The file tree shows only files changed in that commit.
- The diff comes from git (`git show` / `git diff` / `git diff --cached`),
  parsed from unified format. Rendering is built in.
- Added lines have a very dark green background, with the changed part of
  the line in brighter green; removed lines the same in red. Unchanged
  context lines are gray. Intra-line spans
  come from pairing adjacent removed/added lines and diffing them with
  `similar`.
- On the working copy and staged rows, `s` stages or unstages the selected
  **file** when the file pane has focus (`git add -A -- <file>` /
  `git reset -- <file>`) or the **hunk** under the cursor when the diff pane
  has focus (`git apply --cached [-R]` with a one-hunk patch). Untracked and
  binary files are staged whole. The explorer closes when nothing is left.

## 7. Operations

Operations run immediately; there is no pending plan.

**Preconditions.** History-rewriting operations need a clean working tree
(restack excepted, see below) and no rebase in progress. Otherwise the key
shows a one-line reason.

**The restack line and other operations.** Below the line the stack is in
order, so an operation that stays there runs as it is: the plan is made for
the lower branches only and the stale branches are not touched. An operation
that reaches above the line (a commit or branch up there, a move across the
line, or `E`) needs the whole stack in order: `tt` restacks first, on its
own, and then runs the operation. Restacking rewrites the commits above the
line, so the commit the operation is about is found again by its position
(branch and index). If that restack stops on a conflict, the operation is
not run; finish the rebase and repeat it. Undo then only undoes the
operation, not the restack before it.

**Rebase and merged branches.** `B` replays the stack **from the base that
was remembered for its bottom branch**: `rebase --onto <trunk> <base>`. What
is under that base is left behind. Commits are only ever under the bottom
branch because a branch that used to be there was merged, deleted or removed
as gone, so trunk has that work, as one squashed commit per branch. Replaying
those commits onto trunk instead, and counting on git to notice they are
already there, does not work: it conflicts as soon as a merged branch had
more than one commit or was rewritten on the forge before merging.

Two refinements, both from what the forge knows about merged branches:

- **Merged commits inside the bottom branch are left behind as well.** After
  `gh stack rebase` runs before local trunk has a merge, the bottom branch
  sits on trunk and still contains the merged branch's commits. A merged
  branch covers the commits from the end of the branch below it up to its
  own tip (the local branch; if that was deleted, the tip the forge's tool
  last recorded).
- **Commits made after the merged commit are replayed.** If the exact commit
  that was merged is in local history, only the commits up to it are left
  behind; what is above it on that branch was added locally later and trunk
  cannot have it. Usually the merged commit is not in local history (the
  forge rewrites the remaining pull requests when a lower one lands), and
  then a commit that was added to a merged branch and never pushed is left
  behind with the rest.

The confirmation lists every commit that is left behind. This is also what
`gh stack rebase` does (`docs/gh-stack.md`).

**Restack stashes.** Restack (`R`, and the restack that a checkout triggers)
does not refuse a dirty tree: it runs `git stash push`, restacks, goes to the
branch it ends on, and pops the stash there, staged changes still staged. If
the rebase stops, the stash waits (its sha is in `op.json`, and the rebase
view says so) and is popped when the rebase ends, whether finished or
aborted. If the pop conflicts, git keeps the stash entry and `tt` says the
changes are still in `git stash`. Untracked files are left where they are.

**One engine.** Each rewriting operation is a pure function from
`(Stack, Op)` to a rebase todo for the affected range: `pick`, `squash`,
`reword` and `drop` lines plus an `update-ref refs/heads/<branch>` after each
branch's last commit. `tt` then runs a single

```
GIT_SEQUENCE_EDITOR="cp <todo>" git rebase -i --onto <base> <base> <top-branch>
```

and checks the original branch out again. It is **one rebase for the whole
affected part of the stack**, never one per branch. `<top-branch>` is the top of the
stack *after* the operation; every other branch moves through its
`update-ref` line. Everything below the first changed branch is left alone.
Because the todo may pick arbitrary commits, restacking diverged branches
uses exactly the same path. The rebase runs with `--empty=drop`: a commit
whose change trunk already contains (a squash-merged branch being replayed)
is left out, where an interactive rebase would otherwise stop on it; a commit
that was never merged is kept. (Plain `git rebase --update-refs --onto` would
do for a stack that is stale in one place. Stale in two places, the range
it replays also contains the outdated copies of the lower commits; tt's list
names each branch's own commits and nothing else.) Requires git 2.38.

| Operation | Effect |
|---|---|
| Restack (`R`) | Todo of every branch's `base..tip` from the lowest stale branch up. The bottom branch is never moved: the stack stays on the trunk commit it was on. |
| Rebase (`B`) | One rebase that moves the whole stack onto local trunk's tip and restacks it in the same go. It does not fetch: fetching (`f`, which also fast-forwards local trunk) is a separate operation. Before running, `tt` shows the exact `git rebase` command, the todo list (both ends of it for a tall stack) and the commits it will leave behind, and asks for confirmation. What is replayed and what is not is described under "Rebase and merged branches" below. |
| Check out (`m`; Enter in `tt m`) | On a branch name: plain `git checkout` below the line. A branch above the line is first restacked **up to and including itself** (branches above it stay stale and the line moves up), then checked out; if that rebase stops, you land on the branch once you finish it, or back where you were if you abort. Uncommitted changes come along, as with a plain checkout (see "Restack stashes"). On a commit: `git checkout --detach`. |
| Edit the stack (`E`) | `git rebase -i --update-refs` over the whole stack, from the bottom branch's base to the top, in your editor, with git's own todo list. `tt` checks out the top branch first, because `--update-refs` leaves out whichever branch is checked out when the list is written. Afterwards you are back on the branch you started from, and undo restores every branch. |
| Move commit up/down | Swap with its neighbor. If the neighbor is a branch boundary, the commit changes branch: that is a plain `update-ref` of the label, no rebase. |
| Move branch up/down | Swap two adjacent branches, each with all its commits. |
| Shift label up/down | Move only the label by one commit (`update-ref`). |
| Squash | Into the commit below; git opens `$EDITOR` for the message. |
| Reword | git opens `$EDITOR`. |
| Drop | After confirmation. |
| Add branch at commit | Creates a label there, splitting the containing branch. |
| Add existing branch | Pick a local branch not in the stack; insert above the cursor (will usually show "needs restack"). |
| Remove branch from stack | State only; the git branch is kept. The branch above takes over its commits. |
| Rename / delete branch | Only for branches that are not on a remote. Deleting hands the commits to the branch above. |
| Delete gone branch | See §3: the branch above keeps its `base`, so restack drops the commits. |
| Fetch | `git fetch --prune`, then fast-forward trunk (`git fetch <remote> <trunk>:<trunk>`, or `merge --ff-only` when trunk is checked out), then `Forge::sync`: the forge's tool refreshes its record of pull request states (for GitHub `gh stack view --json`, which changes nothing else). Finally it deletes local branches that are finished: merged on the forge with their upstream branch gone (never the checked-out one). Those with nothing that trunk lacks are deleted without asking. The others hold commits that exist nowhere else, as after a squash merge, where a commit that never reached the pull request would be lost: they are listed and deleted only on confirmation. |
| Submit | Show the `Forge::plan_submit` commands, confirm, `Forge::submit`. |
| Discard structure changes | Drop the pending copy and follow the forge's stack again. |
| Undo | Restore `undo.json`. |

**Git gets the terminal.** For `fetch`, `checkout` and every rebase (restack
included), `tt` steps aside the way it does for `gh stack`: it leaves the
full-screen view, lets git print its own progress and messages and ask its
own questions, and comes back when git returns. If the command fails, or a
rebase stops on a conflict, `tt` waits for Enter first, so that what git
said can be read. `tt` does not capture or re-display git's output.
In `tt m`, Enter is the last thing `tt` does, so it leaves the full-screen
view for good before git runs and simply exits afterwards; what git printed
stays on screen, followed by one line from `tt` if there is something to
say.

**Paths.** `tt` is often started in a subdirectory, where git reports its
directory as `../../.git`. Every path `tt` hands to git is made absolute
first: git runs the sequence editor from the top of the work tree, where a
relative path points somewhere else.

**Suggested branch name.** Stem = current branch name without a trailing
`-<digits>`; suggestion = `<stem>-<n>` with the smallest unused `n ≥ 1`. The
name is editable before confirming.

**Undo.** Before each operation `tt` writes `undo.json`: every stack ref and
its sha, the checked-out branch and the `Stack`. Undo restores the refs with
`git update-ref`, checks the branch out, and restores the state. One level;
the reflog covers the rest.

**Rebase stops on a conflict.** `tt` writes `op.json` (original branch, state
before and after) before starting and switches to the rebase view. The next
time any `tt` command (including plain `tt`) loads the stack and the rebase
directory is gone: if the rebased branch moved, the new state is saved; if it
did not (aborted), the old state stays. The original branch is checked out
again (best effort) and `op.json` is deleted.

## 8. Keys (`tt e`)

| Key | Timeline | Explorer |
|---|---|---|
| `j` `k` | Row down/up | Move within the focused pane |
| `g` `G` | Top / bottom | Top / bottom of the diff |
| `h` `l` | Branch column / commit column | Focus files / diff |
| `d` `u` | (see below) | Half a page down / up in the diff |
| `n` `N` | (see below) | Next / previous hunk |
| `Tab` | — | Cycle focus: files, diff, messages |
| `Space` | Open explorer | — |
| `Enter` | Nothing in `tt e`; in `tt m`: check out and exit | In the file pane: go to the diff |
| `q` `Esc` | Quit | Close explorer |
| `J` `K` | Move selected commit or branch down/up | — |
| `[` `]` | Shift selected branch label down/up | — |
| `c` | Continue a stopped rebase | Same (closes the explorer) |
| `R` | Restack | Restack (closes the explorer) |
| `B` | Rebase the stack onto local trunk's tip, and restack | Same (closes the explorer) |
| `s` | Squash commit into the one below | Stage/unstage file or hunk |
| `w` | Reword | — |
| `d` | Drop commit / remove branch from stack | — |
| `D` | Delete unpushed branch or gone branch | — |
| `b` | Add branch at commit | — |
| `a` | Add existing branch to stack | — |
| `n` | Rename unpushed branch | — |
| `m` | Check out the selected branch (restacking up to it if needed) or commit | — |
| `E` | Edit the whole stack with `git rebase -i --update-refs` | — |
| `f` | Fetch | — |
| `S` | Submit | — |
| `I` | Discard unpublished structure changes | — |
| `u` | Undo | — |
| `r` | Reload | Reload |
| `?` | Help | Help |

`R`, `B`, `S`, `E`, `f`, `u`, `I` and `c` act on the whole stack, so they also work
while the explorer is open; it closes, because they change what is on
display. Keys that act on the selected row do not work there: the timeline
cursor is not visible.

## 9. Out of scope

See `FUTURE.md`. Notably: merge commits inside a stack (the stack is shown
read-only with a warning), other worktrees, tree-shaped stacks, driving a
stopped rebase from inside `tt`.
