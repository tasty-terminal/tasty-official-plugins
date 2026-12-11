# Branches

This repository uses the same three branches as tasty. The rules are defined in tasty's
[branch model](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/branching.md),
which is the reference. This page summarizes them and lists what differs here.

| Branch | Meaning | What goes in |
|---|---|---|
| `develop` | Version under development. The integration branch and the GitHub default branch | Work branches that pass CI, fast-forwarded. Back-merges from `release` and `main` |
| `release` | Release candidate | A commit chosen from `develop`. Verification on real runs, release fixes, and the version commit. Back-merges from `main` |
| `main` | Released version. Release tags (`v*`) go only on `main` commits | `release` at release time. Hotfixes |

The repository version is in `VERSION`. A release tag is `v` + `VERSION`, for example
`v0.1.0` for `0.1.0`.

Because `develop` is the default branch, a new clone checks it out, pull requests
target it, and a manual workflow run without `--ref` runs on it.

## Work branches

- Start work branches from `develop` and rebase them onto `develop`.
- Land them with `git merge --ff-only <work-branch>`. Do not merge a work branch with a
  merge commit.
- Pull requests target `develop`.

## Promoting to release

1. Before the move, on `develop`: set `min_tasty_version` in the nine plugin manifests
   to the supported minimum Tasty of this Release, and bump the patch version of the
   nine plugins. By default it is the Tasty release that will first bundle this
   Release, as the tasty maintainers name it; under the older-release exception it is
   that older release ([Minimum Tasty version](ci.md#minimum-tasty-version)). Every
   Release takes this step, a hotfix included. Do not make a new tag whose manifests
   have no value: the only such tags are the ones `UNVALUED_TAGS` in
   `scripts/release-promote.sh` lists.
2. Move `release` to a commit chosen from `develop`. If `release` is an ancestor of that
   commit, use `git merge --ff-only <commit>`. Otherwise (a release fix is not yet on
   `develop`) merge it with a merge commit.
3. Verify the candidate on `release`. Commit release fixes on `release`. Then check the
   [release run of the candidate](#release-run-of-the-candidate) with `--ref release`:
   it is the only run that builds Windows ARM64 and Linux ARM64 before the tag. After
   that run, only the version commit of step 4 may go on `release`. A release fix, or the
   back-merge of a `main` hotfix in step 1 of [Releasing to main](#releasing-to-main),
   makes a new candidate, which needs a new run.
4. When verification is done, make the version commit on `release`: it bumps `VERSION`,
   and its body is the release note. Check it before tagging, as the
   [release run of the candidate](#release-run-of-the-candidate) describes.
5. Back-merge the fixes and the version commit from `release` into `develop`. If
   `develop` is ahead, this is a merge commit.

`release` takes no new features: only verification, release fixes, and the version
commit.

## Releasing to main

1. Fast-forward `main` to `release` (`git merge --ff-only release`). The release notes
   are the body of the tag commit, so the tag goes on the version commit, not on a
   merge commit. If `main` has a hotfix that `release` lacks, back-merge `main` into
   `release` first and make the version commit on top of that merge.
2. Tag the version commit with `v` + `VERSION`: `git tag -a vX.Y.Z -m vX.Y.Z`.
3. Push `release`, `main`, and the tag together:
   `git push --atomic origin release main vX.Y.Z`.

The tag push starts `release.yml`, which checks that the tag commit is on `main` and
that the tag equals `v` + `VERSION`, then publishes the Release of the tag as a
pre-release, not as Latest ([CI and release workflows](ci.md#releases)). If
`create-release` fails, no Release is created. If a later job fails before the publish
request, the Release stays a draft. If the cause is outside the tag commit (a runner,
the network, fetching the advisory database), rerun the workflow for the same tag. If
the cause is inside the tag commit (a build failure, or a dependency with a valid
advisory), delete the draft, check a candidate with the fix, and tag the next patch
version; [Failures and reruns](ci.md#failures-and-reruns) has the details, including
when a failed advisory check may be rerun for the same tag. A failure after the publish request leaves the Release published, and a rerun
stops without changing it (a full rerun in `create-release`, a rerun of the failed jobs
in the upload step of `publish`); check the Release by hand as
[Failures and reruns](ci.md#failures-and-reruns) describes.

4. After a published Tasty release bundles the tag and the release is verified with it,
   promote it to Latest with `promote.yml` run from `main`
   ([Promotion](ci.md#promotion)). Until then it stays a pre-release.

## Hotfixes

1. Branch from `main`, fix, and land the fix on `main`.
2. Before the version commit, on `main`: set the minimum Tasty of the manifests and bump
   the plugins as step 1 of [Promoting to release](#promoting-to-release) describes.
   Then push this candidate to a hotfix branch on the remote and check the
   [release run of the candidate](#release-run-of-the-candidate) with `--ref` set to
   that branch. Only the version commit of step 3 may follow it on `main`.
3. On `main`, make the version commit: it bumps the patch number in `VERSION`, and its
   body is the release note. Check it before tagging, as the
   [release run of the candidate](#release-run-of-the-candidate) describes.
4. Tag the version commit (`git tag -a vX.Y.Z -m vX.Y.Z`) and push `main` with the tag
   only: `git push --atomic origin main vX.Y.Z`. `release` is not part of this push.
   The tag push publishes a pre-release, as for a release.
5. Back-merge `main` into `release` and `develop`. If the target is ahead, this is a
   merge commit.
6. Promote the hotfix Release to Latest with `promote.yml` after a published Tasty
   release bundles it, as in step 4 of [Releasing to main](#releasing-to-main).

A change of the promotion checks alone (`scripts/release-promote.sh`, its tests, and its
docs) goes to `main` without a version commit, tag, or Release, because `promote.yml` runs
the script of `main` ([Promotion](ci.md#promotion)): fast-forward `develop`, `release`,
and `main` to it, or, if `develop` or `release` holds other work, land it on `main` alone
and back-merge `main` as in step 5.

Do not back-merge with cherry-pick. A cherry-picked commit has a different hash, so the
next `release` to `main` promotion cannot fast-forward.

## Release run of the candidate

The push and pull request workflows do not build Windows ARM64 or Linux ARM64
([Platforms and runners](ci.md#platforms-and-runners)). A manual run of `release.yml`
on the candidate builds them before the tag. It runs `release-meta`, `audit`, and the
five `package` jobs and skips `create-release` and `publish`, so it checks the packaging,
the metadata, and the advisories of `Cargo.lock`, and creates no Release. A hotfix
candidate branch is not a push branch of `ci.yml`, so for a hotfix this run is the first
advisory check of the candidate ([Advisory check](ci.md#advisory-check)). The metadata check includes the tie of `epaint` to
the `epaint` row of tasty and the reading of each manifest's `min_tasty_version` as
promotion reads it, which run only in release runs ([Jobs](ci.md#jobs)), so this run is
the first to check them. Every step below that checks the run uses that one run, found
by its ID; a wait or a check on every run of the commit can count another run.

1. Push the candidate to the remote branch, note the commit (`S`) and the time, and
   request the run once: `gh workflow run release.yml --ref <branch>`. Do not send the
   request again if it fails; look for the run first.
2. Take the run ID from
   `gh run list --workflow release.yml --event workflow_dispatch --branch <branch> --json databaseId,headBranch,headSha,event,createdAt`:
   the one run with that branch, `headSha` equal to `S`, and `createdAt` after the
   request.
3. Wait on that ID only: `gh run watch <ID> --exit-status`. Then
   `gh run view <ID> --json headSha,status,conclusion,jobs` must show `S`, `completed`,
   and `success`, with the jobs `release-meta`, `cargo audit` (the `audit` job), and the
   five `package` jobs successful, by the names in `jobs`. In the jobs
   of `gh api repos/{owner}/{repo}/actions/runs/<ID>/jobs`, `package linux-arm64` must
   have the label `ubuntu-24.04-arm`, and the step "Inspect DLL imports with dumpbin
   (Windows)" must have succeeded in both Windows `package` jobs. A run of a workflow
   that lacks these jobs and steps does not count.
4. Check the files of that run as `publish` would. Download its six artifacts into an
   empty temporary folder with `gh run download <ID> --dir <folder>`. Run the run block
   of the step "Verify the release files" of the candidate's `release.yml` with
   `bash --noprofile --norc -eo pipefail`, the shell of the `publish` job. Run it from
   the root of a checkout of `S`, such as a new worktree of that commit: the block calls
   `scripts/release-check.sh` by a relative path, and it must be the script of the
   candidate. Set
   `ARTIFACTS` to that folder, `DIST` and `RUNNER_TEMP` to empty temporary folders,
   `PLATFORMS` and `PLUGIN_COUNT` to the values in the top `env` of `release.yml`,
   `TAG=unreleased`, and `COMMIT` to `S`. A manual run writes that tag and the checked
   out commit into `release-meta.toml`. The block only reads, and the check passes when
   it ends with `verified <n> release files`. Remove the folders afterwards.
5. On a machine with `claude` and `codex` on `PATH`, run the two tests of
   [External CLI contrast tests](ci.md#external-cli-contrast-tests) on a checkout of
   `S`; both must pass. No CI job runs them, because no runner has these CLIs. On a
   `claude` that carries bytecode without its source, two claude tests read their lists
   from the matching SDK release and from the public hooks reference
   ([External CLI contrast tests](ci.md#external-cli-contrast-tests)), so the machine
   needs network access.
6. Record the run ID, `S`, and the `claude` and `codex` versions of step 5. When the
   notification types were read from the hooks reference, record that, with the plugin
   types the test printed as not compared.
7. Before tagging, check the version commit: its parent is `S`, it changes only
   `VERSION`, and `scripts/release-check.sh tag vX.Y.Z "$(tr -d '\r\n' < VERSION)"`
   passes on it, the check that `create-release` runs. Any other change after `S` needs
   a new run on the new candidate.

Whether the tag commit is on `main` is checked only by `create-release` on the tag push.

## Merge commits

Merge commits are made only in these cases:

| Current branch | Source branch | Kind |
|---|---|---|
| `release` | `main` | back-merge |
| `develop` | `main` | back-merge |
| `develop` | `release` | back-merge |
| `release` | `develop` | promotion |
| `main` | `release` | promotion |

The `pre-merge-commit` and `pre-commit` hooks enforce this table. Install them with
`bash scripts/dev-setup.sh`, which sets `core.hooksPath` to `.githooks` and then runs
`cargo fetch --locked` for the plugin version check. The setting is shared by every
worktree of the clone, and each worktree runs the hooks of its own branch, unless a
worktree sets its own core.hooksPath with `git config --worktree` (`scripts/check.sh` then
warns there).

The merge commit rule is enforced only by the local hooks; CI does not check merge
commits. A clone without the hooks can push a merge commit outside this table, so
`scripts/check.sh` warns when `core.hooksPath` is not set (see the
[README](../README.md#local-commands)).

## Delegated hook checks

The delegation guards against accidental bypasses: a check that did not run, a check of
another tree, file state or baseline, a failed check that passed, and a failed delegation
read as a pass. A success faked on purpose is out of scope; CI runs the same checks again.

The hooks run cargo, rustfmt and the judge on the machine that commits. A clone can hand
these checks to another machine instead: the local setting `tasty.hookDelegate` of the
clone names a delegate command (an absolute path to an executable outside any tracked
file). Without the setting the hooks run every check where they are, as above.

- Only the local scope counts. A value in another scope (global, worktree, command line)
  is named and ignored. An empty, relative, missing or non-executable value, a path that
  resolves to a file a work tree of the clone does not ignore, or more than one local
  value stops the hook. The checks never fall back to the local machine.
- `pre-commit` asks once per commit for `cargo fmt --all --check` (when Rust files are
  staged) and the P.1 version check (as above, against a base commit), for a commit of
  the staged tree; a partial commit sends its own tree. The merge commit check (M.1) and
  the lane deferral stay local. `pre-push` asks once per existing ref for the B.9 range
  check between the peeled commits. Both send the committed HEAD of the work tree as the
  checker, so changes to the check scripts apply from the next commit on, and the release
  baseline (`origin/main`, else `main`) as a commit.
- The delegate runs `scripts/hook-remote.sh` of the checker commit in a fresh checkout of
  the target commit and returns a result file:

  ```
  <delegate> --request <nonce> --target <commit> --checker <commit> [--need <commit>]...
             --release <commit|-> --result <file> [--judge] [--crates] -- scripts/hook-remote.sh <arg>...
  ```

  The request repository shares objects only. Its work tree converts files only by the
  target's own `text` and `eol` attributes, the checker copy is the checker commit's
  `scripts/` byte for byte, and with `--judge` the judge comes from
  `scripts/install-judge.sh --for` the target. `scripts/hook-remote.sh` checks all of this
  before any check runs and documents its exit codes; `scripts/lib/hook-delegate.sh`
  documents how the hooks read the setting and the result.
- A hook passes only when the delegate exits 0, the result answers exactly this request
  (nonce, target, tree, checker, base, before, after, release) and every requested check
  exited 0. A refused check shows the same message as a local run; anything else fails as
  a delegation failure or an unusable result. The logs and results stay under
  `git rev-parse --git-path hook-logs`.
- `scripts/dev-setup.sh` skips `cargo fetch --locked` when a usable delegate is set.

CI does not use the delegate. It checks formatting and plugin versions of what is pushed
to the branches its workflows watch; staged commits, pushes to other branches and merge
commits are only checked by the hooks.

## What differs from tasty

- Releases are tagged with the repository's own semver, `v` + `VERSION`, starting at
  `v0.1.0`. The repository version in `VERSION` names the release and its tag only.
  Each plugin keeps its own version, the `version` in its crate's `Cargo.toml` and
  `tasty-plugin.toml`, which move in lockstep, and a release does not change it.
- Each plugin's patch version goes up in the commit that changes its build output,
  including a pin move that changes a tasty crate in its dependency closure and an update
  of a crates.io crate in that closure (one bump per release covers several such updates:
  a plugin already above its version at the tip of `origin/main` needs no other bump).
  Every plugin with an archive goes up, once per release in the same way, when an archive
  input outside the crates changes (the notice set, `.gitattributes`, the packaging code)
  or a build setting does (a profile in the chain of the release profile `dist`,
  `rust-toolchain.toml`, the repository cargo config). A `[patch]` entry is judged by
  what it changes in `Cargo.lock`;
  the `pre-commit` hook and the Plugin version check workflow check this. Lane worktrees
  may defer it with `git config --worktree tasty.pluginBump deferred`; the merge step runs
  `scripts/plugin-bump-fixup.sh` per commit and checks each commit again. The loop stops
  at the first commit that fails:

  ```
  git rebase --exec 'bash scripts/plugin-bump-fixup.sh' <base>
  for c in $(git rev-list --reverse <base>..HEAD); do bash scripts/check-plugin-version-bump.sh --range "$c^" "$c" || exit 1; done
  ```
- The git hooks are in `.githooks/`, as in tasty, with fewer checks: `pre-commit` checks
  merge commits, formatting, and plugin versions, `pre-merge-commit` blocks merge commits
  outside the table above, and `pre-push` compares the plugin versions of the commits to
  push with what the remote already has.
- A manual run of `release.yml` builds the release files as workflow artifacts with the
  tag `unreleased` in `release-meta.toml` and creates no Release.

## Branch protection

GitHub rulesets block deleting `main` and `release` and block force pushes to `main`.

## CI

The `CI` workflow runs the same jobs on pushes to `develop`, `release`, and `main` and on
pull requests that target them. See [CI and release workflows](ci.md).
