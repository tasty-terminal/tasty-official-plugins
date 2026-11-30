#!/usr/bin/env bash
# Runs the heavy hook checks that a hook delegate was asked for, in a fresh checkout of the
# target commit, and writes their exit codes to a result file. A delegate runs it from a
# copy of the checker commit (the HEAD of the work tree whose hook asked), with the target
# work tree as the current directory. The contract: docs/branching.md (Delegated hook checks).
#
#   hook-remote.sh --result <file> --checker <commit> pre-commit <nonce> <target> <tree> <fmt 0|1> <base|-> <release|->
#   hook-remote.sh --result <file> --checker <commit> pre-push   <nonce> <target> <tree> <before> <after> <release|->
#
# Before any check it confirms the work tree is exactly the target: HEAD, the index and the
# files, the git settings and attributes that could convert files, the release baseline,
# and the checker copy it runs from. It then runs the checks and writes one result.
# Exit code: 0 every requested check ran and the result is written (a check's own failure
# is only in its CHECK line), 2 wrong arguments, 89 the judge is not ready or dropped out
# of a version check, 97 the work tree is not the target, 98 the result cannot be written.
# A non-zero exit writes no CHECK line.
set -u -o pipefail

usage() { printf 'hook-remote: %s\n' "$*" >&2; exit 2; }
state_fail() { printf 'hook-remote: the work tree is not the requested target: %s\n' "$*" >&2; exit 97; }
judge_fail() { printf 'hook-remote: the judge is not ready: %s\n' "$*" >&2; exit 89; }

# Repository variables from a caller would point git at another repository.
for _v in $(git rev-parse --local-env-vars 2>/dev/null); do unset "$_v"; done
# Only the target's own settings and attributes may convert files: no system or global
# config, no system attributes and no global attributes file.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null GIT_ATTR_NOSYSTEM=1
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.attributesFile GIT_CONFIG_VALUE_0=/dev/null

RESULT=""; CHECKER_COMMIT=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --result) [ "$#" -ge 2 ] && [ -n "$2" ] || usage "--result needs a file"; RESULT=$2; shift 2 ;;
        --checker) [ "$#" -ge 2 ] && [ -n "$2" ] || usage "--checker needs a commit"; CHECKER_COMMIT=$2; shift 2 ;;
        *) break ;;
    esac
done
[ -n "$RESULT" ] || usage "give --result <file>"
# The result is a regular file or a path that does not exist yet: never a directory, which
# mv would fill instead, a link or anything else.
result_path_ok() { [ ! -L "$RESULT" ] && { [ ! -e "$RESULT" ] || [ -f "$RESULT" ]; }; }
result_path_ok || { printf 'hook-remote: the result path is not a regular file: %s\n' "$RESULT" >&2; exit 98; }
[ -n "$CHECKER_COMMIT" ] || usage "give --checker <commit>"
[ "$#" -eq 7 ] || usage "expected a hook name and six values, got $#"
HOOK=$1; NONCE=$2; TARGET=$3; TREE=$4
FMT=0; BASE=-; BEFORE=-; AFTER=-
case "$HOOK" in
    pre-commit) FMT=$5; BASE=$6; RELEASE=$7 ;;
    pre-push) BEFORE=$5; AFTER=$6; RELEASE=$7 ;;
    *) usage "unknown hook: $HOOK" ;;
esac

is_oid() { [[ "$1" =~ ^([0-9a-f]{40}|[0-9a-f]{64})$ ]]; }
[[ "$NONCE" =~ ^[0-9a-f]{32}$ ]] || usage "the nonce must be 32 hex digits: $NONCE"
for _v in "$TARGET" "$TREE" "$CHECKER_COMMIT"; do is_oid "$_v" || usage "not an object id: $_v"; done
for _v in "$BASE" "$BEFORE" "$AFTER" "$RELEASE"; do
    [ "$_v" = - ] || is_oid "$_v" || usage "not an object id or -: $_v"
done
case "$FMT" in 0|1) ;; *) usage "fmt must be 0 or 1: $FMT" ;; esac
if [ "$HOOK" = pre-push ]; then
    [ "$BEFORE" != - ] && [ "$AFTER" = "$TARGET" ] || usage "pre-push needs a before commit and after = target"
fi

CHECKER=$(cd "$(dirname "$0")/.." && pwd -P) || usage "cannot find the checker copy"
top=$(git rev-parse --show-toplevel) || state_fail "not in a git work tree"
cd "$top" || state_fail "cannot move to the work tree top"

# --- state ---
head=$(git rev-parse --verify --quiet 'HEAD^{commit}') || state_fail "no HEAD commit"
[ "$head" = "$TARGET" ] || state_fail "HEAD is $head, not $TARGET"
head_tree=$(git rev-parse --verify --quiet 'HEAD^{tree}') || state_fail "cannot read the HEAD tree"
[ "$head_tree" = "$TREE" ] || state_fail "the HEAD tree is $head_tree, not $TREE"
index_tree=$(git write-tree) || state_fail "cannot write the index tree"
[ "$index_tree" = "$TREE" ] || state_fail "the index tree is $index_tree, not $TREE"

# Settings that convert or hide file content may not come from the repository either.
config=$(git config --show-scope --list) || state_fail "cannot read the git config"
bad=$(printf '%s\n' "$config" | awk -F '\t' '
    $1 != "command" {
        key = tolower($2); sub(/=.*/, "", key)
        if (key ~ /^filter\./ || key == "core.autocrlf" || key == "core.eol" ||
            key == "core.attributesfile" || key == "core.fsmonitor" || key == "core.ignorestat")
            print $1 " " key
    }')
[ -z "$bad" ] || state_fail "settings that change file content: $(printf '%s' "$bad" | tr '\n' ' ')"
info_attr=$(git rev-parse --git-path info/attributes) || state_fail "cannot find info/attributes"
[ ! -s "$info_attr" ] || state_fail "the repository has its own info/attributes"

# The target's own attributes may only set text and eol: no filter, ident or encoding.
conv=$(git ls-files -z | git check-attr -z --cached --stdin filter ident working-tree-encoding \
    | tr '\0' '\n' | awk 'NR % 3 == 0 && $0 != "unspecified" { n++ } END { print n + 0 }') \
    || state_fail "cannot read the attributes of the index"
[ "$conv" = 0 ] || state_fail "$conv attribute values convert files beyond text and eol"

flags=$(git ls-files -v) || state_fail "cannot list the index"
hidden=$(printf '%s\n' "$flags" | awk 'substr($0, 1, 1) ~ /[a-zS]/ { n++ } END { print n + 0 }')
[ "$hidden" = 0 ] || state_fail "$hidden index entries are assume-unchanged or skip-worktree"
status=$(git status --porcelain --untracked-files=all --ignored) || state_fail "git status failed"
[ -z "$status" ] || state_fail "the work tree has changes or extra files: $(printf '%s' "$status" | head -5 | tr '\n' ' ')"
git update-index -q --really-refresh || state_fail "the index does not match the files"
git diff-files --quiet || state_fail "the files differ from the index"

# Each file, converted as git would store it, is the blob in the index.
entries=$(git ls-files -s -z | tr '\0' '\n') || state_fail "cannot list the index"
want=""; paths=""; links=0
while IFS= read -r ent; do
    [ -n "$ent" ] || continue
    meta=${ent%%$'\t'*}; p=${ent#*$'\t'}
    mode=${meta%% *}; oid=${meta#* }; oid=${oid%% *}
    case "$mode" in
        100644|100755) want="$want$oid"$'\n'; paths="$paths$p"$'\n'
                       [ "$mode" = 100644 ] || [ -x "$p" ] || state_fail "$p lost its executable bit" ;;
        120000) [ -L "$p" ] || state_fail "$p is not a symbolic link"
                got=$(printf '%s' "$(readlink "$p")" | git hash-object --stdin) || state_fail "cannot hash $p"
                [ "$got" = "$oid" ] || state_fail "$p points elsewhere"
                links=$((links + 1)) ;;
        *) state_fail "$p has mode $mode, which this check does not cover" ;;
    esac
done <<EOF
$entries
EOF
if [ -n "$paths" ]; then
    got=$(printf '%s' "$paths" | git hash-object --stdin-paths) || state_fail "cannot hash the files"
    [ "$got"$'\n' = "$want" ] || state_fail "a file is not its blob after the allowed conversion"
fi

# The baseline of released versions is the requested one, or there is none at all.
release=$(git rev-parse --verify --quiet 'refs/remotes/origin/main^{commit}') || release=-
[ "$release" = "$RELEASE" ] || state_fail "origin/main is $release, not $RELEASE"
if [ "$RELEASE" = - ] && git rev-parse --verify --quiet 'refs/heads/main^{commit}' >/dev/null; then
    state_fail "there is a main branch but no requested release baseline"
fi
for _v in "$BASE" "$BEFORE"; do
    [ "$_v" = - ] && continue
    got=$(git rev-parse --verify --quiet "$_v^{commit}") || state_fail "the commit $_v is missing"
    [ "$got" = "$_v" ] || state_fail "$_v is not a commit"
done

# The copy this runs from is the checker commit's scripts/ byte for byte, with nothing more.
ctree=$(git ls-tree -r -z "$CHECKER_COMMIT" -- scripts/ | tr '\0' '\n') \
    || state_fail "cannot read scripts/ of the checker $CHECKER_COMMIT"
cwant=""; cpaths=""; ccount=0
while IFS= read -r ent; do
    [ -n "$ent" ] || continue
    meta=${ent%%$'\t'*}; p=${ent#*$'\t'}
    mode=${meta%% *}; oid=${meta##* }
    ccount=$((ccount + 1))
    case "$mode" in
        100644|100755) [ -f "$CHECKER/$p" ] && [ ! -L "$CHECKER/$p" ] || state_fail "the checker copy lacks $p"
                       [ "$mode" = 100644 ] || [ -x "$CHECKER/$p" ] || state_fail "the checker copy of $p is not executable"
                       cwant="$cwant$oid"$'\n'; cpaths="$cpaths$CHECKER/$p"$'\n' ;;
        *) state_fail "the checker has $p with mode $mode" ;;
    esac
done <<EOF
$ctree
EOF
[ "$ccount" -gt 0 ] || state_fail "the checker $CHECKER_COMMIT has no scripts/"
got=$(printf '%s' "$cpaths" | git hash-object --no-filters --stdin-paths) || state_fail "cannot hash the checker copy"
[ "$got"$'\n' = "$cwant" ] || state_fail "the checker copy is not the checker commit"
extra=$(find "$CHECKER/scripts" ! -type d | awk 'END { print NR }')
[ "$extra" = "$ccount" ] || state_fail "the checker copy has $extra files, the commit $ccount"

# --- judge ---
JUDGE_LOG=""
if [ "$BASE" != - ] || [ "$HOOK" = pre-push ]; then
    # shellcheck source=scripts/lib/judge-bin.sh
    . "$CHECKER/scripts/lib/judge-bin.sh"
    resolve_judge strip-cfg-test TASTY_STRIP_CFG_TEST_BIN "$PWD"
    [ -n "$JUDGE_BIN" ] || judge_fail "the version check would compare test-only code too"
    # The version check resolves the judge again. A wrapper records each freshness answer
    # so that a judge that drops out there fails the run instead of widening the check.
    JUDGE_DIR=$(mktemp -d "${TMPDIR:-/tmp}/hook-remote.XXXXXX") || judge_fail "no temporary folder"
    trap 'rm -rf "${JUDGE_DIR:?}"' EXIT
    JUDGE_LOG="$JUDGE_DIR/fresh"
    # shellcheck disable=SC2016  # the wrapper's own variables expand when it runs.
    printf '#!/usr/bin/env bash\nif [ "${1:-}" = --check-fresh ]; then\n    rc=0; %q "$@" || rc=$?\n    printf "%%s\\n" "$rc" >> %q\n    exit "$rc"\nfi\nexec %q "$@"\n' \
        "$JUDGE_BIN" "$JUDGE_LOG" "$JUDGE_BIN" > "$JUDGE_DIR/strip-cfg-test" || judge_fail "cannot write the judge wrapper"
    chmod +x "$JUDGE_DIR/strip-cfg-test" || judge_fail "cannot write the judge wrapper"
    export TASTY_STRIP_CFG_TEST_BIN="$JUDGE_DIR/strip-cfg-test"
fi

# Runs one version check. A run that did not get a fresh judge fails, unless it stopped as
# undecidable before it looked for one.
version_check() {
    local rc=0 answers
    : > "$JUDGE_LOG" || judge_fail "cannot reset the judge record"
    bash "$CHECKER/scripts/check-plugin-version-bump.sh" "$@" || rc=$?
    answers=$(cat "$JUDGE_LOG") || judge_fail "cannot read the judge record"
    local answer
    while IFS= read -r answer; do
        case $answer in
            0 | 3 | '') ;;
            *) judge_fail "the version check found the judge stale or broken ($(printf '%s' "$answers" | tr '\n' ' '))" ;;
        esac
    done <<< "$answers"
    if [ -z "$answers" ] && [ "$rc" -le 1 ]; then
        judge_fail "the version check ran without the judge"
    fi
    VERSION_RC=$rc
}

# --- checks ---
LINES=""
if [ "$FMT" = 1 ]; then
    rc=0; cargo fmt --all --check || rc=$?
    LINES="${LINES}CHECK A.2 rc=$rc"$'\n'
fi
if [ "$BASE" != - ]; then
    version_check --staged --base "$BASE"
    LINES="${LINES}CHECK P.1 rc=$VERSION_RC"$'\n'
fi
if [ "$HOOK" = pre-push ]; then
    version_check --range "$BEFORE" "$AFTER"
    LINES="${LINES}CHECK B.9 rc=$VERSION_RC"$'\n'
fi
[ -n "$LINES" ] || usage "no check was requested"

# --- result ---
if ! result_path_ok || ! {
    printf 'HOOK_RESULT v1 %s\n' "$NONCE"
    printf 'REQ hook=%s target=%s tree=%s checker=%s base=%s before=%s after=%s release=%s\n' \
        "$HOOK" "$head" "$index_tree" "$CHECKER_COMMIT" "$BASE" "$BEFORE" "$AFTER" "$release"
    printf '%s' "$LINES"
    printf 'END %s\n' "$NONCE"
} > "$RESULT.tmp" || ! mv -f "$RESULT.tmp" "$RESULT"; then
    printf 'hook-remote: cannot write the result file %s\n' "$RESULT" >&2
    exit 98
fi
printf 'hook-remote: %s' "$LINES"
exit 0
