#!/usr/bin/env bash
# Checks with real merges in a throwaway repository that the hooks refuse every merge commit
# and let fast-forward merges pass. The repository gets this repository's pre-commit and
# pre-merge-commit. cargo and the version check that pre-commit also calls are replaced with
# stand-ins that always succeed.
# Usage: no-merge-commits.sh <repository root> <empty temporary folder>
# Ported from tasty scripts/tests/merge-policy.sh.
set -eu -o pipefail
root="$(cd "$1" && pwd -P)"
fixture="$(cd "$2" && pwd -P)"
local_vars="$(git rev-parse --local-env-vars)"
while IFS= read -r name; do
    [ -z "$name" ] || unset "$name"
done <<< "$local_vars"

failures=0
expect() {
    local want="$1" got="$2" what="$3"
    if [ "$want" = "$got" ]; then
        printf 'ok   %s (rc=%s)\n' "$what" "$got"
    else
        printf 'FAIL %s: rc=%s, expected %s\n' "$what" "$got" "$want" >&2
        failures=$((failures + 1))
    fi
}

# A throwaway repository with the hooks; the tools pre-commit also calls are stand-ins.
repo="$fixture/repo"
mkdir -p "$repo/.githooks" "$repo/scripts" "$fixture/bin"
git -C "$repo" init -q -b main
cp "$root/.githooks/pre-commit" "$root/.githooks/pre-merge-commit" "$repo/.githooks/"
chmod +x "$repo/.githooks/pre-commit" "$repo/.githooks/pre-merge-commit"
printf '#!/usr/bin/env bash\nexit 0\n' > "$repo/scripts/check-plugin-version-bump.sh"
printf '#!/usr/bin/env bash\nexit 0\n' > "$fixture/bin/cargo"
chmod +x "$fixture/bin/cargo"
export PATH="$fixture/bin:$PATH"
git -C "$repo" config core.hooksPath .githooks
git -C "$repo" config user.name fixture
git -C "$repo" config user.email fixture@example.invalid
git -C "$repo" config commit.gpgsign false
git -C "$repo" config merge.ff false
cd "$repo"

commit() {
    printf '%s\n' "$1" > "$1"
    git add "$1"
    git commit -qm "$1" >/dev/null 2>&1
}
merge() {
    local rc=0
    git merge -q --no-edit "$@" >/dev/null 2>&1 || rc=$?
    if [ "$rc" -ne 0 ] && git rev-parse -q --verify MERGE_HEAD >/dev/null; then
        git merge --abort
    fi
    printf '%s' "$rc"
}
# A merge the hook refused makes no commit: 1 when the merge failed and HEAD is still $1.
refused() {
    local before="$1" rc
    shift
    rc=$(merge "$@")
    if [ "$rc" -ne 0 ] && [ "$(git rev-parse HEAD)" = "$before" ]; then
        printf 1
    else
        printf 0
    fi
}
merge_count() { git rev-list --merges --count --all; }

git add .githooks scripts
git commit -qm base >/dev/null 2>&1
git branch develop
git branch release

# A commit that is not a merge passes the real pre-commit.
git switch -q develop
rc=0; commit d1 || rc=$?
expect 0 "$rc" "pre-commit: not a merge"

# A work branch: the merge commit is refused, the fast-forward passes.
git switch -q -c work/x
commit w1
git switch -q develop
expect 1 "$(refused "$(git rev-parse HEAD)" work/x)" "merge develop ← work/x"
expect 1 "$(refused "$(git rev-parse HEAD)" "$(git rev-parse work/x)")" "merge develop ← work/x by hash"
expect 0 "$(merge --ff-only work/x)" "fast-forward develop ← work/x"

# The long-lived branches fast-forward to a commit of develop.
git switch -q release
expect 0 "$(merge --ff-only develop~1)" "fast-forward release ← a past point of develop"
expect 0 "$(merge --ff-only develop)" "fast-forward release ← develop"
git switch -q main
expect 0 "$(merge --ff-only release)" "fast-forward main ← release"

# A merge commit between the long-lived branches is refused in every direction. Each branch
# gets a commit of its own so that they diverge (a state the rule itself never produces).
git switch -q develop
commit d2
commit d2b
git switch -q release
commit r1
git switch -q main
commit h1
for pair in develop:main develop:release release:main release:develop main:release main:develop; do
    current="${pair%%:*}"
    source="${pair##*:}"
    git switch -q "$current"
    expect 1 "$(refused "$(git rev-parse HEAD)" "$source")" "merge $current ← $source"
done
git switch -q release
expect 1 "$(refused "$(git rev-parse HEAD)" develop~1)" "merge release ← a past point of develop"

# Remote-tracking branches of origin, a detached HEAD and a merge of several commits at once
# are refused too.
git update-ref refs/remotes/origin/main "$(git rev-parse main)"
git update-ref refs/remotes/origin/develop "$(git rev-parse develop)"
git switch -q develop
expect 1 "$(refused "$(git rev-parse HEAD)" origin/main)" "merge develop ← origin/main"
git switch -q release
expect 1 "$(refused "$(git rev-parse HEAD)" origin/develop)" "merge release ← origin/develop"
git switch -q --detach release
expect 1 "$(refused "$(git rev-parse HEAD)" develop)" "merge detached ← develop"
git switch -q -c work/z develop
commit z1
git switch -q develop
commit d3
expect 1 "$(refused "$(git rev-parse HEAD)" main work/z)" "octopus develop ← main, work/z"

# A merge with a conflict is refused by the real pre-commit (M.1) on git commit.
conflict_commit() {
    local rc=0
    git merge -q --no-edit "$1" >/dev/null 2>&1 || true
    git rev-parse -q --verify MERGE_HEAD >/dev/null || { printf 'no-conflict'; return 0; }
    printf 'resolved\n' > clash
    git add clash
    git commit -q --no-edit >/dev/null 2>&1 || rc=$?
    if git rev-parse -q --verify MERGE_HEAD >/dev/null; then
        git merge --abort
    fi
    printf '%s' "$rc"
}
git switch -q develop
printf 'develop\n' > clash
git add clash
git commit -qm clash-develop >/dev/null 2>&1
git switch -q main
printf 'main\n' > clash
git add clash
git commit -qm clash-main >/dev/null 2>&1
git switch -q -c work/y develop~1
printf 'work\n' > clash
git add clash
git commit -qm clash-work >/dev/null 2>&1
git switch -q develop
expect 1 "$(conflict_commit work/y)" "pre-commit: resolved merge develop ← work/y"
expect 1 "$(conflict_commit main)" "pre-commit: resolved merge develop ← main"

# None of the attempts above left a merge commit.
expect 0 "$(merge_count)" "merge commits in the repository"

if [ "$failures" -ne 0 ]; then
    printf '%s failures\n' "$failures" >&2
    exit 1
fi
echo "no-merge-commits: all passed"
