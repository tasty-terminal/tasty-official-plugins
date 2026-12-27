# Branches

This repository uses the same three branches as tasty. The rules are defined in tasty's
[branch model](https://github.com/tasty-terminal/tasty/blob/develop/docs/dev-guide/branching.md),
which is the reference. This page summarizes them and lists what differs here.

The history of the three branches is a single line. Every commit goes to `develop`
first, and `release` and `main` move only by fast-forward to a commit that is already on
`develop`. No merge commit is made (decided 2026-12-15).

| Branch | Meaning | How it moves |
|---|---|---|
| `develop` | Version under development. The integration branch and the GitHub default branch | Work branches that pass the local checks (the hooks and `scripts/check.sh`), fast-forwarded. Features, fixes, release fixes, and the version commit all land here first |
| `release` | Release candidate | Fast-forwarded to a commit chosen from `develop`. Nothing is committed on it directly |
| `main` | Released version. Release tags (`v*`) go only on `main` commits | Fast-forwarded to the `release` commit to release. Nothing is committed on it directly |

So `main` is always an ancestor of `release` or the same commit, and `release` is always
an ancestor of `develop` or the same commit.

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

1. Before the move, on `develop`: set `min_tasty_version` in the eleven plugin manifests
   to the supported minimum Tasty of this Release, and bump the patch version of the
   eleven plugins. By default it is the Tasty release that will first bundle this
   Release, as the tasty maintainers name it; under the older-release exception it is
   that older release ([Minimum Tasty version](ci.md#minimum-tasty-version)). Every
   Release takes this step, a hotfix included. Do not make a new tag whose manifests
   have no value: the only such tags are the ones `UNVALUED_TAGS` in
   `scripts/release-promote.sh` lists.
2. Fast-forward `release` to the candidate, a commit chosen from `develop`
   (`git merge --ff-only <commit>`), and push `develop` and `release`.
3. Verify the candidate on `release`. Commit release fixes on `develop`, not on
   `release`, and fast-forward `release` again to the commit that holds them. Then check
   the [release run of the candidate](#release-run-of-the-candidate) with
   `--ref release`: it is the only run that builds Windows ARM64 and Linux ARM64 before
   the tag. After that run, only the version commit of step 4 may follow the candidate.
   A release fix, or any other commit that lands on `develop` before the version commit,
   makes a new candidate, which needs a new run.
4. When verification is done, make the version commit on `develop`, on top of the
   candidate: it bumps `VERSION`, and its body is the release note. Fast-forward
   `release` to it. Check it before tagging, as the
   [release run of the candidate](#release-run-of-the-candidate) describes.

The version commit is made at the tip of `develop`, so a Release contains every commit
on `develop` up to its version commit, including commits that landed after the candidate
was first chosen. `release` takes no commit of its own: it only points at the candidate
and then at the version commit.

## Releasing to main

1. Fast-forward `main` to the version commit, the tip of `release`
   (`git merge --ff-only release`). The release notes are the body of the tag commit, so
   the tag goes on the version commit.
2. Tag the version commit with `v` + `VERSION`: `git tag -a vX.Y.Z -m vX.Y.Z`.
3. Push `develop`, `release`, `main`, and the tag together:
   `git push --atomic origin develop release main vX.Y.Z`.

After the push, `release` and `main` are the version commit and `develop` already
contains it. No step brings the branches back together after a release.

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

The tag push also starts `ci.yml` and `plugin-version-check.yml`. They do not hold back the
pre-release, so check that both passed before promoting it.

4. After a published Tasty release bundles the tag and the release is verified with it,
   promote it to Latest with `promote.yml` run from `main`
   ([Promotion](ci.md#promotion)). Until then it stays a pre-release.

## Hotfixes

An urgent fix of a released version goes out the same way as any release. There is no
separate path from `main` and no hotfix candidate branch.

1. Land the fix on `develop`.
2. Release from `develop`: every step of [Promoting to release](#promoting-to-release)
   and [Releasing to main](#releasing-to-main), with the patch number of `VERSION`
   bumped in the version commit.
3. Promote the hotfix Release to Latest with `promote.yml` after a published Tasty
   release bundles it, as in step 4 of [Releasing to main](#releasing-to-main).

A hotfix Release therefore contains not only the fix but every commit on `develop` up to
its version commit.

A change of the promotion checks alone (`scripts/release-promote.sh`, its tests, and its
docs) takes effect when it is on `main`, because `promote.yml` runs the script of `main`
([Promotion](ci.md#promotion)). It lands on `develop` first, like every commit, and
reaches `main` by fast-forward. If `develop` holds nothing else since `main`, fast-forward
`release` and `main` to it without a version commit, tag, or Release. If `develop` holds
other work, the change cannot reach `main` apart from that work: it reaches `main` with
the next Release of `develop`.

## Release run of the candidate

`ci.yml` does not build Windows ARM64 or Linux ARM64
([Platforms and runners](ci.md#platforms-and-runners)). A manual run of `release.yml`
on the candidate builds them before the tag. It runs `release-meta`, `audit`, and the
five `package` jobs and skips `create-release` and `publish`, so it checks the packaging,
the metadata, and the advisories of `Cargo.lock`, and creates no Release
([Advisory check](ci.md#advisory-check)). The metadata check includes the tie of `epaint` to
the `epaint` row of tasty and the reading of each manifest's `min_tasty_version` as
promotion reads it, which run only in release runs ([Jobs](ci.md#jobs)), so this run is
the first to check them. Every step below that checks the run uses that one run, found
by its ID; a wait or a check on every run of the commit can count another run.

1. Push `develop` and `release` with the candidate at the tip of `release`, note the
   commit (`S`) and the time, and request the run once:
   `gh workflow run release.yml --ref release`. Do not send the request again if it
   fails; look for the run first.
2. Take the run ID from
   `gh run list --workflow release.yml --event workflow_dispatch --branch release --json databaseId,headBranch,headSha,event,createdAt`:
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
   passes on it, the check that `create-release` runs. Any other change after `S`,
   including a commit that landed on `develop` in the meantime, needs a new run on the
   new candidate.

Whether the tag commit is on `main` is checked only by `create-release` on the tag push.

## No merge commits

No merge commit is made on `develop`, `release`, or `main`, and there is no exception.
A branch moves in one way only: by fast-forward (`git merge --ff-only`).

- When a work branch is behind `develop` and cannot fast-forward, rebase the work branch
  onto `develop`.
- When `release` or `main` cannot fast-forward, that branch holds a commit that
  `develop` lacks. Do not merge it. Stop the release and find out where the commit came
  from.
- Do not cherry-pick a commit onto `release` or `main`. A cherry-picked commit has a
  different hash, so the next fast-forward fails.

The `pre-merge-commit` hook and the M.1 check of `pre-commit` refuse every merge commit,
whatever the current branch and the merged branch are. Neither hook runs on a
fast-forward. Install them with
`bash scripts/dev-setup.sh`, which sets `core.hooksPath` to `.githooks` and then runs
`cargo fetch --locked` for the plugin version check. The setting is shared by every
worktree of the clone, and each worktree runs the hooks of its own branch, unless a
worktree sets its own core.hooksPath with `git config --worktree` (`scripts/check.sh` then
warns there).

The rule is enforced only by the local hooks; CI does not check merge commits. A clone
without the hooks can push a merge commit, so `scripts/check.sh` warns when
`core.hooksPath` is not set (see the [README](../README.md#local-commands)).

## Delegated hook checks

The delegation guards against accidental bypasses: a check that did not run, a check of
another tree, file state or baseline, a failed check that passed, and a failed delegation
read as a pass. A success faked on purpose is out of scope; CI runs the same checks again
only on a `v*` tag push.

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

CI does not use the delegate. It does not run on branch pushes, so commits and branch
pushes are only checked by the hooks. On a `v*` tag push it checks formatting and the
plugin versions since the previous tag; it never checks merge commits.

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
  the `pre-commit` hook and the Plugin version check workflow (on a `v*` tag push) check
  this. Lane worktrees may defer it with `git config --worktree tasty.pluginBump deferred`; the merge step runs
  `scripts/plugin-bump-fixup.sh` per commit and checks each commit again. The loop stops
  at the first commit that fails:

  ```
  git rebase --exec 'bash scripts/plugin-bump-fixup.sh' <base>
  for c in $(git rev-list --reverse <base>..HEAD); do bash scripts/check-plugin-version-bump.sh --range "$c^" "$c" || exit 1; done
  ```
- The git hooks are in `.githooks/`, as in tasty, with fewer checks: `pre-commit` checks
  merge commits, formatting, and plugin versions, `pre-merge-commit` blocks every merge
  commit, and `pre-push` compares the plugin versions of the commits to
  push with what the remote already has.
- A manual run of `release.yml` builds the release files as workflow artifacts with the
  tag `unreleased` in `release-meta.toml` and creates no Release.

## Branch protection

GitHub rulesets block deleting `main` and `release` and block force pushes to `main`.

## CI

The `CI` and `Plugin version check` workflows run on a `v*` tag push and by hand. Branch
pushes and pull requests start no workflow, so during development the local hooks and
`scripts/check.sh`, with the debug profile, are the only checks (decided 2026-12-27).
Before the tag, the release steps add the
[release run of the candidate](#release-run-of-the-candidate). See
[CI and release workflows](ci.md#workflows).
