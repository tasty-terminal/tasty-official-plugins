# Lets the git hooks hand their heavy checks to a delegate command named by the local
# setting tasty.hookDelegate of this clone. Sourced by .githooks/pre-commit, .githooks/pre-push
# and scripts/dev-setup.sh. The contract: docs/branching.md (Delegated hook checks).
# shellcheck shell=bash

# Prints a path with every symbolic link resolved. Returns 1 when it does not exist.
hook_delegate_realpath() {
    local p=$1 link n=0 dir
    while [ -L "$p" ]; do
        n=$((n + 1))
        [ "$n" -le 40 ] || return 1
        link=$(readlink "$p") || return 1
        case "$link" in /*) p=$link ;; *) p="$(dirname "$p")/$link" ;; esac
    done
    [ -e "$p" ] || return 1
    dir=$(cd -P "$(dirname "$p")" 2>/dev/null && pwd -P) || return 1
    printf '%s/%s\n' "$dir" "$(basename "$p")"
}

# Prints the delegate command of this clone.
# Returns 0 with the command, 1 when there is none (the hooks run the checks here), and 2
# for a setting that cannot be used (the hook fails; it does not fall back to local checks).
# Only the local scope counts. Values in other scopes are named and ignored.
hook_delegate_path() {
    local tmp rc=0 scope value chosen="" count=0 real wt wreal rel refuse=""
    # Without any value the hook runs as it did before the setting existed: no temporary file.
    git config --get-all tasty.hookDelegate >/dev/null 2>&1 || rc=$?
    [ "$rc" -ne 1 ] || return 1
    rc=0
    tmp=$(mktemp "${TMPDIR:-/tmp}/hook-delegate.XXXXXX") || {
        echo "[hook] cannot make a temporary file to read tasty.hookDelegate" >&2
        return 2
    }
    git config -z --show-scope --get-all tasty.hookDelegate > "$tmp" || rc=$?
    if [ "$rc" -ne 0 ] && [ "$rc" -ne 1 ]; then
        rm -f "$tmp"
        echo "[hook] cannot read tasty.hookDelegate (git config exit code $rc)" >&2
        return 2
    fi
    while IFS= read -r -d '' scope && IFS= read -r -d '' value; do
        if [ "$scope" = local ]; then
            count=$((count + 1))
            chosen=$value
        else
            echo "[hook] ignoring tasty.hookDelegate in the $scope scope: only the local setting of this clone counts" >&2
        fi
    done < "$tmp"
    rm -f "$tmp"
    [ "$count" -gt 0 ] || return 1
    if [ "$count" -gt 1 ]; then
        echo "[hook] tasty.hookDelegate has $count local values; keep exactly one" >&2
        return 2
    fi
    case "$chosen" in
        /*) ;;
        '') echo "[hook] tasty.hookDelegate is empty" >&2; return 2 ;;
        *) echo "[hook] tasty.hookDelegate must be an absolute path: $chosen" >&2; return 2 ;;
    esac
    real=$(hook_delegate_realpath "$chosen") || {
        echo "[hook] tasty.hookDelegate does not exist: $chosen" >&2
        return 2
    }
    if [ ! -f "$real" ] || [ ! -x "$real" ]; then
        echo "[hook] tasty.hookDelegate is not an executable file: $chosen" >&2
        return 2
    fi
    # A delegate inside a work tree of this clone must be an ignored file, never one that a
    # commit could carry. The list is NUL separated, so that any path git allows is read whole.
    tmp=$(mktemp "${TMPDIR:-/tmp}/hook-delegate.XXXXXX") || {
        echo "[hook] cannot make a temporary file to list the worktrees" >&2
        return 2
    }
    git worktree list --porcelain -z > "$tmp" || {
        rm -f "$tmp"
        echo "[hook] cannot list the worktrees to check tasty.hookDelegate" >&2
        return 2
    }
    while IFS= read -r -d '' wt; do
        case "$wt" in "worktree "*) wt=${wt#worktree } ;; *) continue ;; esac
        # The x keeps a newline at the end of the path, which $(...) would drop.
        if ! wreal=$(cd -P "$wt" 2>/dev/null && pwd -P && printf x); then
            # A worktree whose directory is gone holds no file. One that exists but cannot be
            # read cannot be checked.
            if [ -e "$wt" ] || [ -L "$wt" ]; then
                refuse="cannot enter the worktree $wt to check tasty.hookDelegate"
                break
            fi
            continue
        fi
        wreal=${wreal%x}; wreal=${wreal%$'\n'}
        case "$real" in "$wreal"/*) ;; *) continue ;; esac
        rel=${real#"$wreal"/}
        rc=0
        # The hook's repository variables would point check-ignore at this tree instead.
        (
            for name in $(git rev-parse --local-env-vars); do unset "$name"; done
            git -C "$wreal" check-ignore -q -- "$rel"
        ) || rc=$?
        if [ "$rc" -ne 0 ]; then
            refuse="tasty.hookDelegate resolves to $rel in the worktree $wreal, which is not an ignored file"
            break
        fi
    done < "$tmp"
    rm -f "$tmp"
    if [ -n "$refuse" ]; then
        echo "[hook] $refuse" >&2
        return 2
    fi
    printf '%s\n' "$chosen"
}

# Runs the delegate once. The request comes from these variables, which the caller sets:
#   HD_HOOK (pre-commit|pre-push), HD_TARGET, HD_TREE, HD_CHECKER, HD_RELEASE (commit or -),
#   HD_FMT (0|1), HD_BASE, HD_BEFORE, HD_AFTER (commit or -).
# Sets HD_NONCE, HD_LOG, HD_RESULT and HD_RC (the delegate's exit code). Compute the target
# tree before: the delegate runs without the repository variables that git gave the hook.
hook_delegate_run() {
    local delegate=$1 logs names prep=() need=() remote=()
    HD_NONCE=$(od -An -N16 -tx1 /dev/urandom | tr -d ' \n')
    if ! [[ "$HD_NONCE" =~ ^[0-9a-f]{32}$ ]]; then
        echo "[hook] cannot make a request nonce" >&2
        HD_RC=90
        return 0
    fi
    logs=$(git rev-parse --git-path hook-logs) || { HD_RC=90; return 0; }
    case "$logs" in /*) ;; *) logs="$PWD/$logs" ;; esac
    mkdir -p "$logs" || { HD_RC=90; return 0; }
    HD_LOG="$logs/$HD_NONCE.log"
    HD_RESULT="$logs/$HD_NONCE.result"
    if [ "$HD_HOOK" = pre-push ] || [ "$HD_BASE" != - ]; then prep=(--judge --crates); fi
    [ "$HD_BASE" = - ] || need+=(--need "$HD_BASE")
    [ "$HD_BEFORE" = - ] || need+=(--need "$HD_BEFORE")
    if [ "$HD_HOOK" = pre-push ]; then
        remote=(pre-push "$HD_NONCE" "$HD_TARGET" "$HD_TREE" "$HD_BEFORE" "$HD_AFTER" "$HD_RELEASE")
    else
        remote=(pre-commit "$HD_NONCE" "$HD_TARGET" "$HD_TREE" "$HD_FMT" "$HD_BASE" "$HD_RELEASE")
    fi
    names=$(git rev-parse --local-env-vars)
    echo "[hook] delegating the checks (request $HD_NONCE). Log: $HD_LOG"
    if (
        while IFS= read -r name; do
            [ -z "$name" ] || unset "$name"
        done <<EOF
$names
EOF
        exec "$delegate" --request "$HD_NONCE" --target "$HD_TARGET" --checker "$HD_CHECKER" \
            ${need[@]+"${need[@]}"} --release "$HD_RELEASE" --result "$HD_RESULT" \
            ${prep[@]+"${prep[@]}"} -- scripts/hook-remote.sh "${remote[@]}"
    ) > "$HD_LOG" 2>&1 < /dev/null; then
        HD_RC=0
    else
        HD_RC=$?
    fi
}

# Shows the end of the delegate log.
hook_delegate_show_log() {
    [ -f "${HD_LOG:-}" ] || return 0
    echo "--- last 60 lines of $HD_LOG ---" >&2
    tail -60 "$HD_LOG" >&2
    echo "--- end ---" >&2
}

# Decides on the result of hook_delegate_run.
# Returns 0 when the delegate succeeded and its result answers this request; the exit codes
# of the checks are then in HD_RC_A2, HD_RC_P1 and HD_RC_B9 (empty when not requested).
# Returns 1 when the delegate failed and 2 when the result cannot be trusted. Both print why.
# shellcheck disable=SC2034  # the HD_RC_* values are read by the hook that sources this file.
hook_delegate_result() {
    local want_req want=" " seen=" " line n=0 last="" reqs=0 id rc
    HD_RC_A2=""; HD_RC_P1=""; HD_RC_B9=""
    if [ "${HD_RC:-90}" -ne 0 ]; then
        echo "[hook] the delegate failed (exit code $HD_RC); the checks did not pass" >&2
        hook_delegate_show_log
        return 1
    fi
    [ "$HD_FMT" = 1 ] && want="${want}A.2 "
    [ "$HD_BASE" = - ] || want="${want}P.1 "
    [ "$HD_HOOK" = pre-push ] && want="${want}B.9 "
    want_req="REQ hook=$HD_HOOK target=$HD_TARGET tree=$HD_TREE checker=$HD_CHECKER base=$HD_BASE before=$HD_BEFORE after=$HD_AFTER release=$HD_RELEASE"
    undecided() {
        echo "[hook] cannot use the delegate result $HD_RESULT: $*" >&2
        hook_delegate_show_log
    }
    if [ ! -f "$HD_RESULT" ]; then undecided "there is no result file"; return 2; fi
    while IFS= read -r line || [ -n "$line" ]; do
        n=$((n + 1))
        last=$line
        if [ "$n" -eq 1 ]; then
            [ "$line" = "HOOK_RESULT v1 $HD_NONCE" ] || { undecided "the first line is not this request"; return 2; }
            continue
        fi
        case "$line" in
            "REQ "*)
                reqs=$((reqs + 1))
                [ "$line" = "$want_req" ] || { undecided "the request line differs: $line"; return 2; } ;;
            "CHECK "*)
                if ! [[ "$line" =~ ^CHECK\ (A\.2|P\.1|B\.9)\ rc=(0|[1-9][0-9]{0,2})$ ]]; then
                    undecided "a malformed check line: $line"; return 2
                fi
                id=${BASH_REMATCH[1]}; rc=${BASH_REMATCH[2]}
                [ "$rc" -le 255 ] || { undecided "an exit code out of range: $line"; return 2; }
                case "$want" in *" $id "*) ;; *) undecided "a check that was not requested: $id"; return 2 ;; esac
                case "$seen" in *" $id "*) undecided "$id is reported twice"; return 2 ;; esac
                seen="$seen$id "
                case "$id" in A.2) HD_RC_A2=$rc ;; P.1) HD_RC_P1=$rc ;; B.9) HD_RC_B9=$rc ;; esac ;;
            "END $HD_NONCE") ;;
            *) undecided "an unexpected line: $line"; return 2 ;;
        esac
        if [ "$line" = "END $HD_NONCE" ]; then break; fi
    done < "$HD_RESULT"
    if [ "$last" != "END $HD_NONCE" ]; then undecided "the result does not end with this request"; return 2; fi
    if [ -n "$(sed -n "$((n + 1)),\$p" "$HD_RESULT")" ]; then undecided "lines follow the end line"; return 2; fi
    [ "$reqs" -eq 1 ] || { undecided "$reqs request lines"; return 2; }
    for id in $want; do
        case "$seen" in *" $id "*) ;; *) undecided "no result for $id"; return 2 ;; esac
    done
    return 0
}
