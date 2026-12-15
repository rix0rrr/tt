# How `gh stack` works (and how tt uses it)

Findings from reading the source of `github/gh-stack` and from experiments
against a scratch repository. Checked with **gh-stack v0.3.0**, gh 2.70.0,
git 2.54. Everything here is an implementation detail of a tool in preview:
re-check after a `gh stack` upgrade.

Each claim is marked **[src]** (read in source), **[exp]** (observed in an
experiment) or both.

## 1. Local files

All in git's common directory (`git rev-parse --git-common-dir`). [src]

| File | Purpose |
|---|---|
| `gh-stack` | The catalog: every locally tracked stack. JSON. |
| `gh-stack.lock` | Lock held only while the catalog is written. |
| `gh-stack-operation.lock` | Lock held for the whole of a mutating command. |
| `gh-stack-modify-state` | Recovery state of `gh stack modify`. |
| `gh-stack-rebase-state` | Recovery state of `gh stack rebase`. |
| `gh-stack-migration` | Present during a schema migration. |

Git config keys: `gh-stack.remote`, `gh-stack.rerere-declined`. `init`
offers to enable `rerere` (a prompt, once, in interactive terminals). [src]

### Catalog format [src][exp]

```json
{
  "schemaVersion": 1,
  "repository": "github.com:owner/repo",
  "stacks": [
    {
      "id": "4936227",            // GitHub stack id; absent until submitted
      "number": 4,                // GitHub stack number; absent until submitted
      "trunk": { "branch": "main", "head": "<sha>" },
      "branches": [               // bottom → top
        {
          "branch": "feature-1",
          "head": "<sha>",        // branch tip at last submit/sync; absent after init
          "base": "<sha>",        // see below
          "pullRequest": {        // absent until a PR is known
            "number": 1, "id": "PR_…", "url": "https://…",
            "merged": true, "mergedHead": "<sha>"   // only once merged
          }
        }
      ]
    }
  ]
}
```

- **`base`** is the tip of the branch below (or trunk) that this branch was
  last stacked on. gh uses it as the cutoff for "commits unique to this
  branch". `init` and `add` set it to `merge-base(branch, parent)`.
- gh only advances `base` to the parent's current tip when the branch
  actually contains that tip, so an amended parent does not corrupt it.
- Trunk is a **local branch name**. A trunk branch may be shared by several
  stacks; any other branch may be in only one stack.
- Merged branches stay in the list, flagged `pullRequest.merged`.
- A file with a `schemaVersion` above 1 is refused by gh.
- Writes are atomic (temp file + rename) and guarded by a checksum taken at
  load time: gh refuses to save if the file changed underneath it. Reading
  needs no lock.

## 2. What the commands do

| Command | Catalog | Git | GitHub |
|---|---|---|---|
| `init [--base T] b1 b2 …` | Adds a stack. Existing branches are adopted, missing ones created. Finds open PRs for adopted branches. Fails if any branch is already in a stack. | **Checks out the top branch.** | — |
| `add b` | Appends `b` (existing branches are adopted). Only allowed while on the top branch. | **Checks out `b`.** | — |
| `view --json` | Refreshes PR states (merged, queued) and saves, best effort. Nothing else. [src: `syncStackPRs` + `SaveNonBlocking`] | — | Reads PR state. |
| `submit [--auto]` | Refreshes `head`, `base`, PR refs, `id`, `number`. | Force-pushes (with lease) all unmerged branches, atomically. Keeps the checked-out branch. | Creates missing PRs, fixes PR base branches, creates the stack or appends to it. |
| `push` | Refreshes PR states (merged, queued) and `head`/`base`, and saves. | Force-pushes (with lease) all unmerged branches, atomically. | Reads PR state. Creates and changes nothing. |
| `unstack [N] [--local]` | Removes the stack. | — | Deletes stack `N` unless `--local`. PRs stay open. |
| `link b1 b2 …` | **Not touched.** | Pushes **without force**. | Creates PRs, fixes bases, creates or appends to a stack. |
| `rebase`, `sync`, `modify` | Rewrite it. | Rebase and move branches. | `sync` also pushes. |

Details that matter:

- `submit` without `--auto` opens a full-screen editor for PR titles and
  bodies when there are branches without a PR. With `--auto`, new PRs are
  drafts with generated titles. [src][exp]
- `submit` and `unstack` (without a number) need the **current branch to be
  in the gh stack**; otherwise they fail with "not part of a stack". [exp]
- `view --json` reports the *stored* `head` and `base`, which can be stale.
  Only `needsRebase` is computed live (parent tip is not an ancestor). [exp]
- `link` is the stateless entry point for other tools, but it cannot
  force-push, so it fails after any rebase. Not usable for tt. [src]

## 3. GitHub-side rules

- A stack needs at least two PRs, and each PR's base must be the head branch
  of the PR below it. [src]
- **A stack on GitHub can only be appended to at the top.** There is no API
  for inserting, reordering or removing. The only way is to delete the
  stack and create a new one (new stack number; PRs are kept). `gh stack
  modify` does exactly that. [src][exp]
- A PR's base cannot be edited while it is in a stack; unstack first. [src]
- **PRs cannot be removed one at a time.** The REST reference
  (`docs.github.com/en/rest/pulls/stacks`, API version 2026-03-10) lists
  five operations: list, get, create, add, and "Remove pull requests from a
  pull request stack". That last one is `POST …/stacks/{n}/unstack`. It
  takes no body and removes *all* unmerged PRs; when none remain the stack
  is dissolved. A body naming one PR is ignored: on a stack of three,
  `{"pull_requests": [<top>]}` returned 204 and the whole stack was gone.
  `…/stacks/{n}/remove` and `…/stacks/{n}/pull_requests/{pr}` do not exist
  (404). [exp] So "peel PRs off the top, insert, put them back" is not
  possible; an insert always means a new stack.
- **Indirect merge hazard.** If a push makes a PR's *base* branch contain the
  PR's *head*, GitHub marks that PR as merged, permanently. This happens
  when two branches swap places and the old bases are still set. [exp: PR
  was closed as MERGED and gh created a replacement PR]. It is avoided by
  retargeting such PRs to trunk *before* pushing [exp]. gh does this itself
  only inside `modify`.
- `gh pr edit --base` fails on gh 2.70 with a "Projects (classic)" GraphQL
  error. `gh api -X PATCH repos/{owner}/{repo}/pulls/N -f base=…` works. [exp]
- When the bottom PR is merged, GitHub rebases and retargets the remaining
  PRs **on the server**, so local branches diverge from their upstreams.
  `gh stack sync` reconciles that. [docs, not tested]

## 4. What tt can do without writing the catalog

The key observation: **gh repairs its own `head`/`base` values**, so plain-git
history rewriting needs no catalog update. [exp: amended the bottom branch,
restacked with `git rebase --update-refs`, then `gh stack submit` pushed all
branches, reported the PRs up to date, and rewrote the bases itself.]

So tt never writes `.git/gh-stack`. It reads it, and changes it only by
running gh commands. With `T` = tt's branch list and `G` = the unmerged
branches of the gh stack that shares branches with `T`:

| Situation | Commands | Verified |
|---|---|---|
| `G` does not exist | `gh stack init --base <trunk> T…`, restore checkout, *publish* | [exp] |
| `G == T` (restack, moved commits, shifted labels), stack on GitHub, every branch has its PR | `gh stack push` | [src]; see below |
| `G == T`, but a PR is missing or the stack was never submitted | *publish* | [exp] |
| `T` is `G` plus branches on top | check out top of `G`, `gh stack add b` for each, restore checkout, *publish* (appends to the same GitHub stack) | [exp] |
| A branch inserted or removed, nothing swapping places, `G` on GitHub | 1. `git push --force-with-lease --atomic <remote> T…` 2. create the missing PRs (§5) 3. `gh stack unstack <number>` 4. `gh stack init --base <trunk> T…`, restore checkout 5. `gh stack submit` | insert [exp]; remove not tested |
| Branches swapping places (reorder), `G` on GitHub | 1. `gh stack unstack <number>` 2. point at trunk every open PR whose base branch is now above it 3. `gh stack init --base <trunk> T…`, restore checkout 4. *publish* | [exp] |
| Any structural change, `G` never submitted | `gh stack unstack` from a branch of `G`, `gh stack init --base <trunk> T…`, restore checkout, *publish* | not tested |

Why a push is enough when nothing about the stack's make-up changed. [src,
`cmd/push.go` and `cmd/submit.go` at v0.3.0] `push` and `submit` share their
first half: check the stack's base, refresh PR states from GitHub, fetch,
force-push with lease. `push` then updates `head`/`base` in the catalog and
saves it. `submit` goes on to, for each branch: create the PR if there is
none; if there is one, change its base branch if it is wrong (which it
refuses to do while the PR is in a stack: "cannot update while stacked");
then create the stack on GitHub or append new PRs to it; then update
`head`/`base` and save, as `push` does. With the stack on GitHub and a PR
recorded for every branch, each of those extra steps finds nothing to do:
the output is "PR #n … is up to date" per branch and "Stack on GitHub is up
to date" [exp, §4 experiment above]. The one thing `submit` does that `push`
does not, in that state, is switch off auto-merge on a PR that has it
enabled.

tt uses the short form only when the catalog shows a stack number and a PR
for every unmerged branch, and its own lookup (§5) finds no branch without a
PR. Otherwise it runs the full *publish*.

Why two sequences for a stack that is on GitHub. The stack has to be replaced
either way (§3), which gives it a new number, but how long it is gone and
what else happens differs:

- **Insert or remove.** No PR's base ends up above its head, so pushing is
  safe while the old stack is intact, and a new PR can be created next to
  it. All the slow work (the push, writing PR text in the editor) happens
  first; the stack is then missing only between `unstack` and `submit`,
  seconds apart. `submit` points the PR above an inserted branch straight at
  it ("Updated base branch for PR #16 to tti-mid"); no PR is pointed at
  trunk in between, which in a repository with code owners and CI on trunk
  would request reviews and start builds. [exp: stack #18 [15,16,17], branch
  inserted after 15, new PR #19 created while #18 still existed, result
  stack #20 [15,19,16,17], all PRs open]
- **Reorder.** Pushing first would make a PR's base contain its head, and
  GitHub would mark it merged. Its base has to be moved away before the
  push, and bases can only be changed once the stack is dissolved. So here
  the stack is dissolved first.

tt keeps no copy of a stack that gh manages: it reads the catalog on every
load (trunk, unmerged branches in order). See `DESIGN.md` §4.

*publish* is always the same three steps: `gh stack push`, create the missing
PRs (§5), `gh stack submit`. In the experiments for this table the last step
was a bare `gh stack submit`; the three-step form was tried separately (§5).

Consequences for tt:

- The current branch must be in the stack when `submit` runs, and `init` /
  `add` move the checkout, so tt restores the original branch afterwards.
  The paths that use `init` or `add` therefore need a clean working tree.
- The last path replaces the stack on GitHub (new stack number). tt asks
  for confirmation first.
- A branch with a PR must not be empty and must not be pushed while its
  base contains it: tt refuses to submit a stack with an empty branch.
- tt cannot see a stack on GitHub that is not in the local catalog. After
  cloning, run `gh stack checkout <pr>` once.

### Merges gh has not recorded

gh marks a branch merged only when one of its commands next refreshes PR
state. Until then the catalog lists a merged branch as open. [seen in use:
14 branches merged on GitHub over a day, remote branches deleted, catalog
untouched since before the first of them] tt therefore also treats a branch
as merged when its upstream is gone and all its commits are in trunk, and
after a fetch runs `gh stack view --json` so that gh catches up.

### Rebasing above merged branches

How `gh stack rebase` decides where a branch's own commits start when the
branch below it was merged (`resolveMergedRebaseOldBase`, v0.3.0): [src]

1. If the PR head that was merged (`mergedHead`) is in the branch's history,
   cut there. Local commits above it are kept.
2. Otherwise, if the merged branch's local tip is in the branch's history,
   cut there: everything of the merged branch is dropped.
3. Otherwise the recorded base or the fork point.

Case 2 is the common one after the first merge in a stack: GitHub rebases
the remaining PRs on the server when a PR below lands, so their merged heads
are commits a local clone never had. [seen in use: of six merged branches in
one stack, only the bottom one had a `mergedHead` equal to the local tip;
the other five were not in the repository at all]

Replaying the merged branch's commits and relying on git to notice they are
already upstream does not work: trunk has the branch as one squashed commit.
[seen in use: 18 commits of six merged branches replayed onto trunk; the
first one conflicted. The five commits of the two open branches applied
cleanly in a trial merge.] tt follows gh's rule and lists what it leaves
behind.

## 5. Pull request text

How `submit` fills a **new** PR (v0.3.0): [src]

- **Body.** If the repository has a pull request template, the template is
  the whole body and the commit message is discarded. Only without a
  template is the commit body used (plus a "created with GitHub Stacks CLI"
  footer).
- **Title.** The commit subject if the branch has exactly one commit,
  otherwise the branch name with `-` and `_` turned into spaces.
- No flag, environment variable or config key changes this. The interactive
  editor lets you retype each one by hand.

`submit` never touches the title or body of a PR that already exists. So tt
creates the PRs itself, from the commit messages, before `submit` runs:

1. `gh stack push` pushes every branch gh tracks; it works before any PR
   exists. [exp]
2. `gh pr create --head <branch> --base <branch below> --title …
   --body-file …`, bottom to top. (`gh pr create` works on gh 2.70, unlike
   `gh pr edit`.) [exp, with `--draft`; tt now creates them ready for review]
3. `gh stack submit`.

**No second `gh stack init` is needed.** `submit` looks up the open PR for
each branch by branch name at the moment it runs, records it in the catalog
and links the stack. Tried in both situations: [exp]

- A stack never submitted: `init`, `push`, two PRs created with `gh pr
  create`, then `submit --auto`. Output: "PR #11 … is up to date", "PR #12 …
  is up to date", "Stack created on GitHub with 2 PRs". Titles and bodies
  were kept. The catalog had no `pullRequest` entries before and had both
  after.
- A stack already on GitHub: `add` a third branch, `push`, `gh pr create`,
  `submit --auto`. Output: "Stack updated on GitHub with 3 PRs" (same stack
  number).

Not tried: the interactive `submit` (without `--auto`) in this situation.
The source skips its editor when no branch lacks a PR, which is the case
after step 2.

### Which branches get a new PR

Before showing the plan, tt asks GitHub, in one GraphQL request, for the
newest **open or merged** PR of every branch in the stack. A branch gets a
new PR only if it has neither. Looking at open PRs alone is wrong twice over:

- A branch whose PR was merged has no open PR, so tt would offer to create a
  second one. gh's catalog only learns about a merge when a gh command next
  syncs, so tt cannot rely on the catalog's `merged` flag here. [seen in use]
- `gh pr list` returns at most the first N open PRs of the repository; in a
  busy repository the stack's own PRs can be missing from that list.

If no branch needs a PR, the step is not in the plan at all.

### Naming the repository

`gh pr …` and `gh api repos/{owner}/{repo}/…` make gh work out the repository
from the git remotes. With several remotes and no `gh repo set-default`, gh
refuses when it is not attached to a terminal: "No default remote repository
has been set". [seen in use] `gh stack` itself does not have this problem;
it records the repository in the catalog (`"repository":
"github.com:owner/name"`).

tt therefore always names the repository: it takes it from the catalog, else
from the url of the remote in `git config gh-stack.remote`, else `origin`;
and passes it as `-R host/owner/name` to `gh pr create`, as `--hostname` plus
literal `repos/owner/name/…` paths to `gh api`, and as variables to `gh api
graphql`.

## 6. Not covered

Not tested: merging (and the server-side rebase that follows), merge queues,
`gh stack sync` with diverged stacks, retargeted stacks, worktrees, forks
and multiple remotes, repositories where stacked PRs are not enabled
(`submit` then offers plain PRs).
