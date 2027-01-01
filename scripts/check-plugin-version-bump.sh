#!/usr/bin/env bash
# Decides whether a plugin version must go up by comparing the content of each plugin and of
# the path dependencies in this repository that it links. Rust is compared without test-only
# code, without comments and after rustfmt. Files that are copied into the archive as they
# are (lang/, assets/NOTICE.md, .gitattributes) are compared by file mode and blob id. The inputs outside the crates that decide every archive (the
# notice set, .gitattributes, and the packaging code, listed in scripts/lib/archive-inputs.txt)
# ask every plugin with an archive for a bump, once per release. A git dependency that moves
# is compared as git stores it, not as git archive writes it (restore_blobs). When a
# Cargo.toml or Cargo.lock changes, the features that the release build turns on for each
# plugin's dependencies, unified over every plugin it builds together, are compared too
# (judge_feature_unification).
# Comments (line, block and doc comments) do not change what is built, so strip_comments
# takes them out, as the tokens of RUST_SCAN_AWK give them: a // or /* inside a string is
# content. So are a #[doc = ...] attribute and a file read with include_str! or
# include_bytes!, also a Rust file (read_as_text, include_paths) and one read through a link
# (include_targets). Where the path of such a call is built by a macro and may name a Rust
# file (opaque_includes), no Rust file that it could read loses its comments. Doc comments are left out too because no macro puts them
# into a binary here: neither the crates of this repository nor the git dependencies use one
# that reads them (clap derive makes help text of them). The repo-gates test
# doc_comment_readers fails when a known one comes in; then doc comments must be compared
# again. A comment still counts where it cannot be left out for
# sure: in a file whose tokens cannot be read to the end, and in one with an ident marker,
# whose bytes are compared (id_mark).
# --staged [--base rev] compares the index with base (default HEAD); --range before after
# compares two commits. --violations-out <file> writes the plugin directories whose version
# must go up, one per line. This does not build and compare binaries.
# Exit code: pass 0, violation 1, undecidable 2.
#
# Ported from tasty scripts/check-plugin-version-bump.sh. Leaving comments out was added here.

set -uo pipefail

die() { printf 'undecidable: %s\n' "$*" >&2; exit 2; }

git rev-parse --git-dir >/dev/null 2>&1 || die "not a git repository (a release tarball?)."
ROOT="$(git rev-parse --show-toplevel)" || die "cannot find the repository root."
CALLER_DIR="$(pwd)"
cd "$ROOT" || die "cannot move to the repository root."

command -v rustfmt >/dev/null 2>&1 \
    || die "rustfmt is missing, so formatting changes cannot be told from real ones. rustup component add rustfmt"

# Read the judge lookup next to this script so synthetic repositories can use it too. No Cargo build here.
# shellcheck source=scripts/lib/judge-bin.sh
. "$(cd "$(dirname "$0")" && pwd)/lib/judge-bin.sh"
resolve_judge strip-cfg-test TASTY_STRIP_CFG_TEST_BIN "$ROOT"
STRIP_BIN="$JUDGE_BIN"
# Without the judge, test-only changes are compared too, which can ask for bumps that are not needed.
if [ -z "$STRIP_BIN" ]; then
    echo "[plugin-version] cannot narrow to shipped code; test-only changes also ask for a bump." >&2
fi

MODE=""; BASE="HEAD"; BEFORE=""; AFTER=""; VIOLATIONS_OUT=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --staged) MODE=staged; shift ;;
        --base)   BASE="${2:-}"; [ -n "$BASE" ] || die "--base needs a rev."; shift 2 ;;
        --range)  MODE=range; BEFORE="${2:-}"; AFTER="${3:-}"
                  [ -n "$BEFORE" ] && [ -n "$AFTER" ] || die "--range needs two revs."
                  shift 3 ;;
        --violations-out) VIOLATIONS_OUT="${2:-}"
                  [ -n "$VIOLATIONS_OUT" ] || die "--violations-out needs a file path."
                  shift 2 ;;
        *) die "unknown argument '$1'" ;;
    esac
done
[ -n "$MODE" ] || die "give either --staged or --range."
# Resolve a relative path against the caller's directory, as the caller meant it.
if [ -n "$VIOLATIONS_OUT" ]; then
    case "$VIOLATIONS_OUT" in /*) ;; *) VIOLATIONS_OUT="$CALLER_DIR/$VIOLATIONS_OUT" ;; esac
    : > "$VIOLATIONS_OUT" || die "cannot write the --violations-out file: $VIOLATIONS_OUT"
fi

if [ "$MODE" = staged ]; then
    if ! git rev-parse --verify --quiet "$BASE^{commit}" >/dev/null; then
        # Only an unborn HEAD (the first commit) has nothing to compare with. A base that
        # names no commit is a wrong argument or a missing object, not a first commit.
        head_ref=$(git symbolic-ref --quiet HEAD 2>/dev/null) || head_ref=""
        if [ "$BASE" = HEAD ] && [ -n "$head_ref" ] \
            && ! git rev-parse --verify --quiet "$head_ref" >/dev/null; then
            echo "[plugin-version] skip: no commit to compare with (first commit). 0 judged."
            exit 0
        fi
        die "cannot find the --base rev: $BASE (in a shallow clone, raise fetch-depth)"
    fi
    BEFORE_REV="$BASE"
    AFTER_PREFIX=""          # `:path`
else
    for r in "$BEFORE" "$AFTER"; do
        git rev-parse --verify --quiet "$r^{commit}" >/dev/null \
            || die "cannot find rev: $r (in a shallow clone, raise fetch-depth)"
    done
    BEFORE_REV="$BEFORE"
    AFTER_PREFIX="$AFTER"
fi

after_ref() { printf '%s:%s' "$AFTER_PREFIX" "$1"; }

exists_at() { git cat-file -e "$1" 2>/dev/null; }

# Whole crates are extracted because out-of-line test module declarations must be read too.
# The path is made absolute here: a relative TMPDIR gives a relative one, and some steps
# read the work directory from another directory (restore_blobs hashes in the pin source).
# When that puts it inside the repository, the feature unification rule makes its own
# directory outside it (feature_base, FEAT_OWN).
WORK="$(mktemp -d)" || die "cannot create the work directory."
case "$WORK" in /*) ;; *) WORK="$PWD/$WORK" ;; esac
FEAT_OWN=""
trap 'rm -rf "$WORK"; [ -z "$FEAT_OWN" ] || rm -rf "$FEAT_OWN"' EXIT

# Caches the normal/build dependency list. Called without command substitution so that die
# ends the main shell. Empty or failed results are not cached, and Cargo's stderr is shown.
# --target all: the plugins ship for several platforms, so a crate that only one platform
# links (cfg(windows), cfg(target_os = "macos")) is part of the closure too. Every closure
# below (plugin content, pin moves, root inputs, skipping crates outside the plugins) comes
# from here, except the release build resolve of judge_feature_unification, which resolves
# every plugin together on both sides.
closure_of() {
    local pname="$1" cache="$WORK/closure.$1"
    CLOSURE_FILE="$cache"
    CLOSURE_PATHS="$cache.paths"
    [ -f "$cache" ] && return 0
    # --color never: CARGO_TERM_COLOR=always (as in CI) or term.color would put color codes
    # into the lines read below.
    if ! cargo tree -p "$pname" -e normal,build --target all --prefix none --color never --offline \
        2>"$cache.err" > "$cache.raw"; then
        if grep -q 'failed to download' "$cache.err"; then
            die "cargo tree failed ($pname): a crate for some target is not downloaded. The check reads the dependencies of every target offline; run cargo fetch --locked first. cargo's stderr:
$(cat "$cache.err")"
        fi
        die "cargo tree failed ($pname). cargo's stderr:
$(cat "$cache.err")"
    fi
    awk '{print $1}' "$cache.raw" | sort -u > "$cache.tmp"
    [ -s "$cache.tmp" ] || die "the dependency list of $pname is empty, so the scope cannot be set."
    # Keep only path dependencies inside the repository. The root package and outside paths drop out.
    sed -n 's|^[^ ]* v[^ ]* (\(/[^)]*\)).*$|\1|p' "$cache.raw" \
        | sed -n "s|^${ROOT_REAL}/||p" | sort -u > "$cache.paths"
    mv "$cache.tmp" "$cache"
}

# Read the cache file; piping a producer into grep -q can turn SIGPIPE into a wrong result.
links() {  # <pname> <crate-name>
    closure_of "$1"
    grep -qxF "$2" "$CLOSURE_FILE"
}

# Path dependencies outside the workspace can have a directory name other than the crate name.
links_crate() {  # <pname> <crate-dir>
    if is_extra_root "$2"; then
        closure_of "$1"
        grep -qxF "$2" "$CLOSURE_PATHS"
    else
        links "$1" "$(basename "$2")"
    fi
}

# Extract the crates from a git tree, put them back to what git stores (restore_blobs), and
# make a copy with test-only code removed.
materialize() {
    local label="$1" tree="$2"; shift 2
    [ "$#" -gt 0 ] || return 0
    [ -n "$STRIP_BIN" ] || return 0
    local raw="$WORK/$label.raw" cooked="$WORK/$label.cooked"
    mkdir -p "$raw" "$cooked" || die "cannot create the work directory."
    # git archive fails as a whole on a missing path, so pass only existing ones.
    local present=() p
    for p in "$@"; do
        if git cat-file -e "$tree:$p" 2>/dev/null; then present+=("$p"); fi
    done
    [ "${#present[@]}" -gt 0 ] || return 0
    git archive --format=tar "$tree" -- "${present[@]}" | tar -x -C "$raw" \
        || die "cannot extract the tree ($label)."
    # A build and a checkout start from what git stores: the judge and the comparison read
    # that. The tree is read through this git, which a hook may point at its own objects.
    restore_blobs - "$tree" "$raw" "${present[@]}"
    # Directories without Rust files are not passed to the judge.
    local scan=() r
    # EXTRA_ROOTS is a space-separated list, so word splitting is intended.
    # shellcheck disable=SC2086
    for r in "$SCAN_ROOT" $EXTRA_ROOTS; do
        [ -d "$raw/$r" ] || continue
        [ -n "$(find "$raw/$r" -name '*.rs' -print -quit)" ] && scan+=("$r")
    done
    [ "${#scan[@]}" -gt 0 ] || return 0
    "$STRIP_BIN" --blank-test-only-files "$cooked" "$raw" "${scan[@]}" >/dev/null \
        || die "the test-only code remover failed ($label)."
}

# Puts every regular file of the extracted copy <raw> of <path>... at <tree-ish> back to the
# bytes git stores. git archive applies attributes and settings (export-subst, ident, eol,
# smudge filters, working-tree-encoding, core.autocrlf), but Cargo and a checkout build
# from what git stores, and the comparison reads these copies. <git> is a repository
# directory, read through xgit, or - for this repository's own git (a hook may point it at
# another object directory). Files that git archive left out (export-ignore), links and
# submodules are left as they are. Only the files whose bytes differ from their blob are
# rewritten. A file that the archive made unreadable is read for the hash and made
# unreadable again, so that what reads it later fails as before. Stops when a list, a hash
# or a blob cannot be read or written.
restore_blobs() {  # <git> <tree-ish> <raw> <path>...
    local g="$1" c="$2" raw="$3" t="$WORK/restore" rec meta p mode oid want got n=0 tab
    shift 3
    [ "$#" -gt 0 ] || return 0
    tab=$(printf '\t')
    if [ "$g" = - ]; then
        git --literal-pathspecs ls-tree -r -z --full-tree "$c" -- "$@" > "$t.list"
    else
        xgit -C "$g" --literal-pathspecs ls-tree -r -z --full-tree "$c" -- "$@" > "$t.list"
    fi || die "cannot list the files of ${c:0:8} to read them as git stores them."
    { : > "$t.paths" && : > "$t.oids" && : > "$t.unread"; } || die "cannot write the work directory."
    # Bytes, not characters: a name that is no valid text in the locale must not swallow
    # the records after it.
    while LC_ALL=C IFS= read -r -d '' rec; do
        meta=${rec%%"$tab"*}; p=${rec#*"$tab"}
        mode=${meta%% *}; oid=${meta##* }
        case "$mode" in 100644|100755) ;; *) continue ;; esac
        { [ -f "$raw/$p" ] && [ ! -L "$raw/$p" ]; } || continue
        if [ ! -r "$raw/$p" ]; then
            chmod u+r "$raw/$p" || die "cannot read $p of the extracted copy."
            printf '%s\0' "$raw/$p" >> "$t.unread" || die "cannot write the work directory."
        fi
        { printf '%s\0' "$raw/$p" >> "$t.paths" && printf '%s\n' "$oid" >> "$t.oids"; } \
            || die "cannot write the work directory."
        n=$((n + 1))
    done < "$t.list"
    [ "$n" -gt 0 ] || return 0
    # The paths are absolute, so the hash runs in the repository whatever its object format.
    if [ "$g" = - ]; then
        xargs -0 git hash-object --no-filters -- < "$t.paths" > "$t.hash"
    else
        (
            for v in $LOCAL_GIT_VARS; do unset "$v"; done
            cd "$g" && exec xargs -0 git hash-object --no-filters --
        ) < "$t.paths" > "$t.hash"
    fi || die "cannot hash the extracted copy of ${c:0:8}."
    [ "$(wc -l < "$t.hash")" -eq "$n" ] || die "cannot hash the extracted copy of ${c:0:8}: not one hash per file."
    while LC_ALL=C IFS= read -r -d '' p <&5 && IFS= read -r want <&3 && IFS= read -r got <&4; do
        [ "$want" != "$got" ] || continue
        [ -w "$p" ] || chmod u+w "$p" || die "cannot write ${p#"$raw"/} of the extracted copy."
        if [ "$g" = - ]; then
            git cat-file blob "$want" > "$p"
        else
            xgit -C "$g" cat-file blob "$want" > "$p"
        fi || die "cannot read ${p#"$raw"/} at ${c:0:8} as git stores it."
    done 3< "$t.oids" 4< "$t.hash" 5< "$t.paths"
    while LC_ALL=C IFS= read -r -d '' p; do
        chmod u-r "$p" || die "cannot restore the mode of ${p#"$raw"/} of the extracted copy."
    done < "$t.unread"
}

# Prints " <id CKSUM ATTRS>" when <file> holds an ident marker, and nothing otherwise:
# CKSUM is the cksum of its bytes and ATTRS the checkout attributes of the path it is read
# from (checkout_attrs). That path is <path>, or with a <root> the path of <file> below
# <root> after its links (raw_target), so that a link moved to a target with other
# attributes counts. <git> and <tree-ish> name where the attributes are read. Returns 2 when
# <file>, the path or the attributes cannot be read. A checkout with the ident attribute
# writes the blob id into such a marker, so any change of the file changes what is built
# even when its code reads the same. The markers looked for are $Id$, and $Id:...$ on one
# line without a space inside other than right after the colon or right before the closing
# dollar. Which $Id:...$ forms git rewrites differs between git versions, so this is not
# the rule of every git. A file with a NUL byte counts as marked.
# shellcheck disable=SC2016
ID_MARK_AWK='{
    s = $0
    while ((p = index(s, "$Id")) > 0) {
        c = substr(s, p + 3, 1)
        if (c == "$") { found = 1; exit }
        if (c == ":") {
            r = substr(s, p + 4); d = index(r, "$")
            if (d > 0 && index(substr(r, 2, d - 3), " ") == 0) { found = 1; exit }
        }
        s = substr(s, p + 1)
    }
}
END { if (found) print 1 }'
id_mark() {  # <file> <git> <tree-ish> <root> <path>
    local m s a n z rel="$5"
    # Not every awk reads past a NUL byte, so a file that holds one counts as marked.
    n=$(wc -c < "$1") || return 2
    z=$(tr -d '\000' < "$1" | wc -c) || return 2
    if [ "$n" -ne "$z" ]; then
        m=1
    else
        m=$(LC_ALL=C awk "$ID_MARK_AWK" "$1") || return 2
    fi
    [ -n "$m" ] || return 0
    s=$(cksum < "$1") || return 2
    if [ -n "$4" ]; then rel=$(raw_target "$4" "$1") || return 2; fi
    a=$(checkout_attrs "$2" "$3" "$rel") || return 2
    printf ' <id %s %s>' "$s" "$a"
}

# Prints the path of <file> below <root> after following the links on the way, relative to
# <root>. Returns 2 when a link cannot be read, loops, or leads out of <root>.
raw_target() {  # <root> <file>
    local root p t n=0
    root=$(cd -P -- "$1" && pwd) || return 2
    p=$2
    while [ -L "$p" ]; do
        n=$((n + 1))
        [ "$n" -le 40 ] || return 2
        t=$(readlink -- "$p") || return 2
        case "$t" in /*) p=$t ;; *) p=$(dirname -- "$p")/$t ;; esac
    done
    t=$(cd -P -- "$(dirname -- "$p")" && pwd) || return 2
    p=$t/$(basename -- "$p")
    case "$p" in "$root"/*) printf '%s' "${p#"$root"/}" ;; *) return 2 ;; esac
}

# Prints the values of the attributes that decide what a checkout writes for <path> at
# <tree-ish> (ident, line ends, filters, encoding), read from that tree as a checkout reads
# them (git check-attr --source, git 2.40 or later). <git> is a repository directory read
# through xgit, or - for this repository's own git. Returns 2 when git cannot read them.
CHECKOUT_ATTRS="ident text eol crlf filter working-tree-encoding"
checkout_attrs() {  # <git> <tree-ish> <path>
    # CHECKOUT_ATTRS is a space-separated list, so word splitting is intended.
    # shellcheck disable=SC2086
    if [ "$1" = - ]; then
        git check-attr -z --source="$2" $CHECKOUT_ATTRS -- "$3"
    else
        xgit -C "$1" check-attr -z --source="$2" $CHECKOUT_ATTRS -- "$3"
    fi | tr '\0' '\n' | awk 'NR % 3 == 0 { printf "%s ", $0 }' || return 2
}

# The first version line is the version, and the content comparison leaves out the same line.
# TOML sections are not parsed.
VERSION_LINE_RE='^version[[:space:]]*=[[:space:]]*"'
version_line_no() { awk -v re="$VERSION_LINE_RE" '$0 ~ re { print NR; exit }'; }

# The files that <path> names on <side> (before or after) as "path mode blob" lines, or
# <absent>. <path> may be a folder. A tree is listed (ls-tree), not a rev:path blob, so a
# folder lists its files; the index is listed with ls-files. A listing that fails prints a
# value of its own side, so it never equals the other side.
archive_blob_id() {  # <side> <path>
    local out
    if [ "$1" = before ]; then
        out=$(git -c core.quotePath=false ls-tree -r "$BEFORE_REV" -- "$2") || { printf '<unreadable %s>' "$1"; return; }
        out=$(printf '%s\n' "$out" | awk -F '\t' 'NF { split($1, m, " "); print $2 " " m[1] " " m[3] }')
    elif [ "$MODE" = staged ]; then
        out=$(git -c core.quotePath=false ls-files -s -- "$2") || { printf '<unreadable %s>' "$1"; return; }
        out=$(printf '%s\n' "$out" | awk -F '\t' 'NF { split($1, m, " "); print $2 " " m[1] " " m[2] }')
    else
        out=$(git -c core.quotePath=false ls-tree -r "$AFTER" -- "$2") || { printf '<unreadable %s>' "$1"; return; }
        out=$(printf '%s\n' "$out" | awk -F '\t' 'NF { split($1, m, " "); print $2 " " m[1] " " m[3] }')
    fi
    [ -n "$out" ] || out="<absent>"
    printf '%s' "$out"
}

# Rust is compared after the judge, strip_comments and rustfmt, without blank lines. Without
# a result from a step the previous content is used. A file that this side reads as text, or
# may read so (read_as_text), keeps its comments. A Rust file that ships and has an ident marker adds its
# bytes (id_mark): read through the extracted copy the judge read, or from git where the
# judge made no copy. Returns 2 when a step fails. Files that the archive carries as they
# are, lang/ and assets/NOTICE.md, and .gitattributes files are compared by mode and blob,
# so a mode or a final newline counts; tasty-plugin.toml is compared without its version
# line and with its mode.
shipped_sum() {
    local label="$1" ref="$2" path="$3" out fmt cooked vline mode mark="" src root="" tree
    case "$path" in
        *.rs)
            # A missing Rust file and a copy emptied as test-only count as the same.
            if ! exists_at "$ref"; then printf '<no-ship>'; return; fi
            cooked="$WORK/$label.cooked/$path"
            if [ -f "$cooked" ]; then
                out=$(cat "$cooked") || return 2
                root="$WORK/$label.raw"
                src="$root/$path"
            else
                # A file keeps the final line feed that command substitution drops.
                src="$WORK/shipped.blob"
                git show "$ref" > "$src" || return 2
                out=$(cat "$src") || return 2
            fi
            if ! read_as_text "$label" "$path"; then
                printf '%s\n' "$out" > "$WORK/comments.src" || return 2
                out=$(strip_comments "$WORK/comments.src" "$path") || return 2
            fi
            fmt=$(printf '%s' "$out" | rustfmt --edition "$RUST_EDITION" --emit stdout 2>/dev/null)
            [ -n "$fmt" ] && out="$fmt"
            out=$(printf '%s' "$out" | sed '/^[[:space:]]*$/d') || return 2
            if [ -z "$out" ]; then printf '<no-ship>'; return; fi
            # Only a file that ships is looked at for a marker, as in pin_sum.
            if [ "$label" = before ]; then tree="$BEFORE_REV"; else tree="$AFTER_TREE"; fi
            mark=$(id_mark "$src" - "$tree" "$root" "$path") || return 2
            ;;
        */lang/*|*/assets/NOTICE.md|*/.gitattributes)
            archive_blob_id "$label" "$path"
            return
            ;;
        */Cargo.toml|*/tasty-plugin.toml)
            # Leave the version line out so that a bump does not ask for another bump.
            if ! exists_at "$ref"; then printf '<absent>'; return; fi
            out=$(git show "$ref")
            vline=$(printf '%s' "$out" | version_line_no)
            [ -n "$vline" ] && out=$(printf '%s' "$out" | sed "${vline}d")
            case "$path" in
                */tasty-plugin.toml)
                    mode=$(archive_blob_id "$label" "$path" | awk '{ print $2 }')
                    out="$out
<mode $mode>"
                    ;;
            esac
            ;;
        *)
            # Assets tell a missing file from an empty one.
            if ! exists_at "$ref"; then printf '<absent>'; return; fi
            out=$(git show "$ref")
            ;;
    esac
    printf '%s' "$out" | cksum || return 2
    printf '%s' "$mark"
}

# Reads the first version line chosen by the rule above.
version_at() {
    local ref="$1" text vline
    if ! exists_at "$ref"; then printf ''; return; fi
    text=$(git show "$ref")
    vline=$(printf '%s' "$text" | version_line_no)
    [ -n "$vline" ] || { printf ''; return; }
    printf '%s' "$text" | sed -n "${vline}s/${VERSION_LINE_RE}\([^\"]*\)\".*/\1/p"
}

# Reads the three numbers. A pre-release or build suffix is not compared.
ver_key() {
    printf '%s' "$1" | sed -n 's/^\([0-9][0-9]*\)\.\([0-9][0-9]*\)\.\([0-9][0-9]*\).*$/\1 \2 \3/p'
}

ver_gt() {
    local ka kb; ka=$(ver_key "$1"); kb=$(ver_key "$2")
    [ -n "$ka" ] && [ -n "$kb" ] || return 1
    # Split the six integers of the two versions into positional arguments.
    # shellcheck disable=SC2086
    set -- $ka $kb
    [ "$1" -gt "$4" ] && return 0
    [ "$1" -lt "$4" ] && return 1
    [ "$2" -gt "$5" ] && return 0
    [ "$2" -lt "$5" ] && return 1
    [ "$3" -gt "$6" ]
}

# The directory of changed paths and of the plugin roster.
SCAN_ROOT=crates
# The profile that release archives are built with (release.yml, scripts/package-plugin.sh).
# A change of a profile in its inheritance chain changes every plugin binary.
RELEASE_PROFILE=dist

# --no-renames lists both paths of a move, and T lists a file that became a symbolic link
# or the other way round; both can change an archive. Names outside ASCII come as they are
# (core.quotePath off); a name with a double quote, a backslash, or a control character is
# still quoted, so the same lists are also taken with -z, where every name is as it is.
if [ "$MODE" = staged ]; then
    # The whole difference between the base and the index, not only what is staged on HEAD.
    CHANGED=$(git -c core.quotePath=false diff --cached --name-only --no-renames --diff-filter=ACMRDT "$BASE" -- "$SCAN_ROOT/")
    OUTSIDE=$(git -c core.quotePath=false diff --cached --name-only --no-renames --diff-filter=ACMRDT "$BASE" -- . ":(exclude)$SCAN_ROOT/")
    git diff -z --cached --name-only --no-renames --diff-filter=ACMRDT "$BASE" -- "$SCAN_ROOT/" > "$WORK/changed.z" \
        || die "cannot list the changed paths."
    git diff -z --cached --name-only --no-renames --diff-filter=ACMRDT "$BASE" -- . ":(exclude)$SCAN_ROOT/" > "$WORK/outside.z" \
        || die "cannot list the changed paths."
else
    CHANGED=$(git -c core.quotePath=false diff --name-only --no-renames --diff-filter=ACMRDT "$BEFORE" "$AFTER" -- "$SCAN_ROOT/")
    OUTSIDE=$(git -c core.quotePath=false diff --name-only --no-renames --diff-filter=ACMRDT "$BEFORE" "$AFTER" -- . ":(exclude)$SCAN_ROOT/")
    git diff -z --name-only --no-renames --diff-filter=ACMRDT "$BEFORE" "$AFTER" -- "$SCAN_ROOT/" > "$WORK/changed.z" \
        || die "cannot list the changed paths."
    git diff -z --name-only --no-renames --diff-filter=ACMRDT "$BEFORE" "$AFTER" -- . ":(exclude)$SCAN_ROOT/" > "$WORK/outside.z" \
        || die "cannot list the changed paths."
fi

# Whether git quotes <name> even with core.quotePath off: a double quote, a backslash, or a
# control character. Such a name in a line list does not match any path pattern.
git_quotes() {
    case "$1" in *'"'*|*\\*|*[[:cntrl:]]*) return 0 ;; esac
    return 1
}
QUOTED_NOTE="git prints its name quoted (it holds a double quote, a backslash, or a control character), and the path lists of this check do not read quoted names; rename it or judge the plugin versions by hand"

# src/lang/assets are compared whatever the extension, and a .gitattributes in a crate
# decides how the files it ships are checked out.
build_affecting() {
    case "$1" in
        */src/*|*/lang/*|*/assets/*|*/Cargo.toml|*/tasty-plugin.toml|*/build.rs|*/.gitattributes) return 0 ;;
        *) return 1 ;;
    esac
}

# A name under SCAN_ROOT that git quotes stops the check only where it is judged: a build
# input of a crate, or a file directly in SCAN_ROOT (an archive input of every plugin). The
# name is classified as it is, from the -z list.
while IFS= read -r -d '' f; do
    git_quotes "$f" || continue
    case "$f" in
        "$SCAN_ROOT"/*/*) build_affecting "$f" || continue ;;
        "$SCAN_ROOT"/?*) ;;
        *) continue ;;
    esac
    die "$f changed, but $QUOTED_NOTE."
done < "$WORK/changed.z"

# Changes outside SCAN_ROOT also bring in the linked path dependencies.
# Only repository paths that are not workspace members are added, using the current Cargo graph.
ROOT_REAL=$(pwd -P)
EXTRA_ROOTS=""
is_extra_root() {
    case " $EXTRA_ROOTS " in *" $1 "*) return 0 ;; *) return 1 ;; esac
}
OUTSIDE_BUILD=""
while IFS= read -r f; do
    [ -z "$f" ] && continue
    if build_affecting "$f"; then OUTSIDE_BUILD="$OUTSIDE_BUILD
$f"; fi
done <<EOF2
$OUTSIDE
EOF2
# Names outside SCAN_ROOT that git quotes and that could be a build input of a path
# dependency outside the workspace; checked against EXTRA_ROOTS below.
QUOTED_BUILD=0
while IFS= read -r -d '' f; do
    if git_quotes "$f" && build_affecting "$f"; then QUOTED_BUILD=1; fi
done < "$WORK/outside.z"
MEMBERS=""; MEMBERS_READ=0
read_members() {
    [ "$MEMBERS_READ" = 1 ] && return 0
    MEMBERS=$(cargo metadata --no-deps --offline --format-version 1 2>"$WORK/metadata.err") \
        || die "cargo metadata failed. cargo's stderr:
$(cat "$WORK/metadata.err")"
    MEMBERS=$(printf '%s' "$MEMBERS" | grep -o '"manifest_path":"[^"]*"' \
        | sed -n "s|^\"manifest_path\":\"${ROOT_REAL}/\(.*\)/Cargo.toml\"\$|\1|p")
    MEMBERS_READ=1
}
if [ -n "$OUTSIDE_BUILD" ] || [ "$QUOTED_BUILD" = 1 ]; then
    for man in "$ROOT/$SCAN_ROOT"/*/tasty-plugin.toml; do
        [ -f "$man" ] || continue
        closure_of "$(basename "$(dirname "$man")")"
        while IFS= read -r p; do
            [ -z "$p" ] && continue
            case "$p" in "$SCAN_ROOT"/*) continue ;; esac
            read_members
            case "
$MEMBERS
" in *"
$p
"*) continue ;; esac
            is_extra_root "$p" || EXTRA_ROOTS="$EXTRA_ROOTS $p"
        done < "$CLOSURE_PATHS"
    done
    while IFS= read -r f; do
        [ -z "$f" ] && continue
        for r in $EXTRA_ROOTS; do
            case "$f" in "$r"/*) CHANGED="$CHANGED
$f"; break ;; esac
        done
    done <<EOF2
$OUTSIDE_BUILD
EOF2
    while IFS= read -r -d '' f; do
        git_quotes "$f" || continue
        build_affecting "$f" || continue
        for r in $EXTRA_ROOTS; do
            case "$f" in "$r"/*) die "$f changed in the path dependency $r, but $QUOTED_NOTE." ;; esac
        done
    done < "$WORK/outside.z"
fi

# Plugins that must be judged for a reason outside their files: directory, tab, reason; one per line.
EXTRA_DIRTY=""
add_dirty() {  # <plugin dir> <reason>
    EXTRA_DIRTY="$EXTRA_DIRTY
$1	$2"
}

# ── Cargo.lock: tasty pin moves ──────────────────────────────────────────────
# The tasty crates come from git, so their content does not show up as a path in this
# repository. When Cargo.lock moves a git package to another commit, the two commits are
# compared crate by crate, and a plugin whose dependency closure holds a changed crate must
# go up. Git packages are paired by name and repository URL. See docs/branching.md.

LIB_DIR="$(cd "$(dirname "$0")" && pwd)/lib"
EXTRA_INPUTS="$LIB_DIR/tasty-extra-inputs.txt"
LOCAL_GIT_VARS=$(git rev-parse --local-env-vars)

# git on another repository, without the variables that point at this one (set inside hooks).
xgit() {
    (
        for v in $LOCAL_GIT_VARS; do unset "$v"; done
        exec git "$@"
    )
}

# A here-string, not a pipe: grep -q may stop reading early, and with pipefail the
# producer's SIGPIPE would turn a match into a failure.
outside_has() { grep -qxF "$1" <<<"$OUTSIDE"; }

# name, version, source, checksum of every package in the Cargo.lock at <ref>, tab separated.
lock_rows() {
    git show "$1" | awk '
        function flush() { if (name != "") print name "\t" ver "\t" src "\t" sum; name = ver = src = sum = "" }
        /^\[\[package\]\]/ { flush(); next }
        /^\[/ { flush(); next }
        /^name = /    { name = $3; gsub(/"/, "", name); next }
        /^version = / { ver = $3; gsub(/"/, "", ver); next }
        /^source = /  { src = $3; gsub(/"/, "", src); next }
        /^checksum = / { sum = $3; gsub(/"/, "", sum); next }
        END { flush() }'
}

# The plugin directories, one per line.
plugin_dirs() {
    local man
    for man in "$ROOT/$SCAN_ROOT"/*/tasty-plugin.toml; do
        [ -f "$man" ] && printf '%s\n' "$SCAN_ROOT/$(basename "$(dirname "$man")")"
    done
    return 0
}

# Sets LINKED to the plugin directories whose normal/build closure holds package <name>.
plugins_linking() {
    local p
    LINKED=""
    for p in $(plugin_dirs); do
        closure_of "$(basename "$p")"
        if grep -qxF "$1" "$CLOSURE_FILE"; then LINKED="$LINKED $p"; fi
    done
}

# As plugins_linking, restricted to a git repository. Cargo prints the source
# after any (proc-macro) marker and before the optional (*) for a repeated edge.
# A git URL missing from the lock could hide a link to the package being judged.
plugins_linking_source() {  # <name> <url>
    local p result rc
    LINKED=""
    for p in $(plugin_dirs); do
        closure_of "$(basename "$p")"
        rc=0
        result=$(N="$1" URL="$2" awk '
            function reject(msg) { failed = 1; print msg; exit 2 }
            FILENAME == ARGV[1] {
                if ($1 == ENVIRON["N"] && $3 ~ /^git\+/) {
                    url = $3; sub(/^git\+/, "", url); sub(/[?#].*$/, "", url)
                    locked[url] = 1
                }
                next
            }
            $1 == ENVIRON["N"] && /:\/\// {
                sub(/ \(\*\)$/, "")
                src = $0
                if (!sub(/^.* \(/, "", src) || !sub(/\)$/, "", src))
                    reject("cannot read the source in " $0)
                if (src ~ /^registry `.*`$/ || src ~ /^\//) next
                if (src !~ /^[A-Za-z][A-Za-z0-9+.-]*:\/\/[^[:space:]]+$/)
                    reject("cannot read the source in " $0)
                sub(/[?#].*$/, "", src)
                if (!(src in locked))
                    reject("Cargo.lock (after) has no git source " src " for " $1)
                if (src == ENVIRON["URL"]) linked = 1
            }
            END { if (!failed && linked) print "linked" }
        ' "$WORK/lock.after" "$CLOSURE_FILE.raw") || rc=$?
        [ "$rc" -eq 0 ] || die "cannot determine the source of $1 for $p: $result"
        if [ "$result" = linked ]; then LINKED="$LINKED $p"; fi
    done
}

# Finds a git directory that has every commit given after the url; sets PIN_SRC.
# Order: TASTY_GIT_DIR, the cargo git databases, then a shallow fetch of the url.
PIN_FETCHES=0
pin_source() {  # <url> <commit>...
    local url="$1" d
    shift
    has_all() {
        local dir="$1" c
        shift
        for c in "$@"; do
            xgit -C "$dir" cat-file -e "$c^{commit}" 2>/dev/null || return 1
        done
    }
    PIN_SRC=""
    if [ -n "${TASTY_GIT_DIR:-}" ] && has_all "$TASTY_GIT_DIR" "$@"; then
        PIN_SRC="$TASTY_GIT_DIR"; return 0
    fi
    for d in "${CARGO_HOME:-$HOME/.cargo}"/git/db/*/; do
        [ -d "$d" ] || continue
        if has_all "$d" "$@"; then PIN_SRC="${d%/}"; return 0; fi
    done
    PIN_FETCHES=$((PIN_FETCHES + 1))
    d="$WORK/git-src.$PIN_FETCHES"
    if xgit init -q --bare "$d" \
        && xgit -C "$d" fetch -q --no-tags --depth=1 "$url" "$@" 2>"$WORK/fetch.err" \
        && has_all "$d" "$@"; then
        PIN_SRC="$d"; return 0
    fi
    return 1
}

# Writes "name<TAB>dir" for every package manifest in <src> at <commit> to <file>, and the
# paths of the manifests, NUL separated, to <file>.manifests. The paths are read as they are
# (-z). A manifest whose path git quotes gets the directory <quoted>, which stops the check
# only when a package that is looked up has it. A list or a manifest that git cannot give
# stops the check: a part of the list could leave out the package looked up. The name is
# read as TOML (package_name_of); a manifest whose name cannot be read gets the name
# <unreadable>, which stops every lookup in the list (package_dir_in).
package_dirs_at() {  # <src> <commit> <file>
    local f n dir
    : > "$3" || die "cannot write the work directory."
    : > "$3.manifests" || die "cannot write the work directory."
    xgit -C "$1" ls-tree -r -z --name-only "$2" > "$3.list" \
        || die "cannot list the files of $1 at ${2:0:8}."
    while IFS= read -r -d '' f; do
        case "$f" in Cargo.toml|*/Cargo.toml) ;; *) continue ;; esac
        printf '%s\0' "$f" >> "$3.manifests" || die "cannot write the work directory."
        xgit -C "$1" show "$2:$f" > "$3.man" || die "cannot read $f at ${2:0:8} in $1."
        n=$(package_name_of < "$3.man") || die "cannot read the package name of $f at ${2:0:8}."
        [ -n "$n" ] || continue
        if git_quotes "$f"; then dir="<quoted>"; else dir=$(dirname "$f"); fi
        printf '%s\t%s\n' "$n" "$dir" >> "$3"
    done < "$3.list"
}

# The package name of the manifest on stdin, read as TOML records (toml_lines_body with
# TOML_MULTI=1): the key name of the section package, or the dotted key package.name at the
# top, whose value is a literal string or a basic string without a backslash (escapes are
# not decoded). Nothing without a package section; <unreadable> when the manifest has a
# record that cannot be read, or a package section whose name is not read so.
package_name_of() {
    TOML_MULTI=1 toml_lines_body | awk -F '\t' "$TOML_KEY_AWK"'
        $1 == "<unreadable>" { bad = 1; next }
        {
            line = substr($0, length($1) + 2)
            m = (substr(line, 1, 8) == "<multi> ")
            if (m) line = substr(line, 9)
            ns = ($1 == "") ? 0 : split_key($1, sp)
            e = eq_at(line)
            nk = e ? split_key(substr(line, 1, e - 1), kp) : 0
            # The part of the key below package: all of it in a package section, the rest
            # of package.<key> at the top.
            if (ns >= 1 && sp[1] == "package") { pkg = 1; if (ns > 1) next; first = 1 }
            else if (ns == 0 && nk >= 1 && kp[1] == "package") { pkg = 1; first = 2 }
            else next
            if (nk < first || kp[first] != "name") next
            v = trim(substr(line, e + 1))
            if (m || nk != first || seen++) { bad = 1; next }
            if (v ~ /^"[^"\\]*"$/ || v ~ /^\047[^\047]*\047$/) name = substr(v, 2, length(v) - 2)
            else bad = 1
        }
        END {
            if (bad) print "<unreadable>"
            else if (name != "") print name
            else if (pkg) print "<unreadable>"
        }'
}

# Sets PKG_DIR to the directory of package <name> in <file>; returns 1 when missing,
# 2 when several manifests carry the name, 3 when a manifest has a name that cannot be read
# (PKG_DIR is then its directory): it may be the package looked up.
package_dir_in() {  # <file> <name>
    local hits
    hits=$(awk -F '\t' '$1 == "<unreadable>" { print $2; exit }' "$1")
    PKG_DIR="$hits"
    [ -z "$hits" ] || return 3
    hits=$(N="$2" awk -F '\t' '$1 == ENVIRON["N"] { print $2 }' "$1")
    PKG_DIR="$hits"
    [ -n "$hits" ] || return 1
    [ "$(printf '%s\n' "$hits" | wc -l)" -eq 1 ] || return 2
}

# Paths that tasty-extra-inputs.txt lists for <package> with <kind> (use or ignore).
extra_inputs_of() {  # <package> <kind>
    [ -f "$EXTRA_INPUTS" ] || return 0
    P="$1" K="$2" awk '/^[[:space:]]*(#|$)/ { next } $1 == ENVIRON["P"] && $2 == ENVIRON["K"] { print $3 }' "$EXTRA_INPUTS"
}

# Whether <path> is listed for <package> (use or ignore). A listed directory ends with "/".
extra_input_listed() {  # <package> <path>
    local e
    for e in $(extra_inputs_of "$1" use) $(extra_inputs_of "$1" ignore); do
        [ "$2" = "$e" ] && return 0
        case "$e" in */) case "$2" in "$e"*) return 0 ;; esac ;; esac
        case "$2" in */) case "$e" in "$2"*) return 0 ;; esac ;; esac
    done
    return 1
}

# Resolves "." and ".." in a relative path; keeps a trailing "/". Prints nothing when the
# path climbs above the root.
norm_path() {
    printf '%s\n' "$1" | awk '{
        n = split($0, part, "/"); top = 0; bad = 0
        for (i = 1; i <= n; i++) {
            if (part[i] == "" || part[i] == ".") continue
            if (part[i] == "..") { if (top == 0) { bad = 1; break } top--; continue }
            stack[++top] = part[i]
        }
        if (bad) exit
        out = ""
        for (i = 1; i <= top; i++) out = out (i > 1 ? "/" : "") stack[i]
        if ($0 ~ /\/$/ && out != "") out = out "/"
        print out
    }'
}

# A stop on what the tree holds at a path (check_link_steps, open_tree_file), which a caller
# may take back: with TREE_SOFT set, in a subshell of the caller, the message goes to
# stderr and the subshell exits 3, not 2 as for die.
tree_stop() {
    printf 'undecidable: %s\n' "$*" >&2
    [ -z "${TREE_SOFT:-}" ] || exit 3
    exit 2
}

# Stops as undecidable when the path <path> of <src> at <commit>, joined as written, has a ..
# step that may go up from a link: the system goes up from the target of a link, while
# norm_path drops the link. Each directory that a .. step leaves is looked up as a tree
# entry. A directory (mode 040000) passes, a link or any other entry stops the check. A
# path that git has no entry for stops it too: it may be below a link, which has no entry
# of its own, or something the build script makes, a directory or a link, which the tree
# cannot tell. The nearest entry above it only names the reason. A lookup that fails stops
# the check too. A path without a .. step is not looked up. The stops on what the tree
# holds are tree_stop. A stop names <file> reading <path>, or <head> when given.
check_link_steps() {  # <src> <commit> <path> <file> [<head>]
    local part up="" rest rc a head="${5:-$4 reads $3}"
    case "/$3/" in */../*) ;; *) return 0 ;; esac
    rest=$3
    while [ -n "$rest" ]; do
        part=${rest%%/*}
        if [ "$part" = "$rest" ]; then rest=""; else rest=${rest#*/}; fi
        case "$part" in
            ""|.) ;;
            ..)
                [ -n "$up" ] || return 0
                rc=0; tree_entry "$1" "$2" "$up" || rc=$?
                [ "$rc" -le 1 ] || die "cannot read the tree entry of $up at ${2:0:8} in $1."
                if [ "$rc" = 0 ] && [ "$TREE_MODE" = 120000 ]; then
                    tree_stop "$head, a path that goes up from the link $up; judge the plugin versions by hand."
                fi
                if [ "$rc" = 1 ]; then
                    a=$up
                    while [ "${a%/*}" != "$a" ]; do
                        a=${a%/*}
                        rc=0; tree_entry "$1" "$2" "$a" || rc=$?
                        [ "$rc" -le 1 ] || die "cannot read the tree entry of $a at ${2:0:8} in $1."
                        [ "$rc" = 1 ] && continue
                        [ "$TREE_MODE" = 040000 ] && break
                        [ "$TREE_MODE" = 120000 ] \
                            && tree_stop "$head, a path that goes up from $up, which is below the link $a; judge the plugin versions by hand."
                        tree_stop "$head, a path that goes up from $up, which is below $a (mode $TREE_MODE) at ${2:0:8}; judge the plugin versions by hand."
                    done
                    tree_stop "$head, a path that goes up from $up, which is no directory of the tree at ${2:0:8} (the build may make it, as a directory or a link); judge the plugin versions by hand."
                elif [ "$TREE_MODE" != 040000 ]; then
                    tree_stop "$head, a path that goes up from $up, which is no directory of the tree at ${2:0:8}; judge the plugin versions by hand."
                fi
                case "$up" in */*) up=${up%/*} ;; *) up="" ;; esac ;;
            *) up=${up:+$up/}$part ;;
        esac
    done
}

# The repository path of <rel> inside the crate directory <dir>. A crate at the root of its
# repository has the directory "." and no prefix: git cannot read <commit>:./path.
repo_path() {  # <dir> <rel>
    if [ "$1" = . ]; then printf '%s' "$2"; else printf '%s/%s' "$1" "$2"; fi
}

# Stops as undecidable when package <name> in <dir> reads a file outside its directory that
# tasty-extra-inputs.txt does not list. Lines that name include_str!, include_bytes!, concat!
# or rerun-if-changed and ../ are read as text, test files and comment lines skipped:
# mask_literals blanks out of a line what the Rust tokens (crate_rust_records) read there,
# path_candidate picks its quoted texts, and outside_text_string and outside_text_directives
# check them. The string literals of the include calls and the directive strings are
# resolved here instead, decoded and within their own quotes, so a quote of another string
# or a comment on the line does not swallow them, also when the call spans lines, is
# escaped, or sits in an included file (doc attributes too, as for the lines). The arguments of a call that are no literal are
# searched for a string with ../ as a line is, and a literal path that cannot be decoded
# stops the check when its decoded part has a .. step. Unlike include_paths, which leaves
# doc attributes out and stops on any such literal, this check reads them too, so it stops
# only on a .. step: a part that is not decoded is never a . or a /, so every .. step that
# could climb out is kept. A crate at the root of its repository has the whole repository
# as its directory. A text search that git cannot do stops the check.
pin_check_outside_inputs() {  # <src> <commit> <dir> <name>
    local src="$1" c="$2" dir="$3" name="$4" hits line rest file content lno masked cand cands tab
    local t kind f l a p partial text value rc=0 anywhere
    tab=$(printf '\t')
    # A search that git cannot do is no search without matches (grep returns 1 for those).
    hits="$WORK/outside-hits"
    xgit -C "$src" -c core.quotePath=false grep -nE '(include_(str|bytes)!|concat!|rerun-if-changed).*\.\./' "$c" -- \
        "$dir" ":(exclude)$dir/tests" ":(exclude)$dir/**/tests.rs" ":(exclude)$dir/**/tests/**" \
        ":(exclude)$dir/benches" ":(exclude)$dir/examples" > "$hits" || rc=$?
    [ "$rc" -le 1 ] || die "cannot search the sources of $name at ${c:0:8} in $src."
    crate_rust_records "$src" "$c" "$dir"
    while IFS= read -r line; do
        [ -n "$line" ] || continue
        rest=${line#"$c":}
        file=${rest%%:*}
        content=${rest#*:}
        lno=${content%%:*}
        content=${content#*:}
        case "$content" in *[![:space:]]*) ;; *) continue ;; esac
        if grep -qE '^[[:space:]]*//' <<<"$content"; then continue; fi
        # A quoted file name cannot be split from the line or resolved.
        case "$rest" in '"'*) die "$name has a file $file that may read outside its crate, but $QUOTED_NOTE." ;; esac
        # A line that cannot be blanked would read as empty and drop its candidates.
        masked=$(mask_literals "$CRATE_RECORDS" "$file" "$lno" "$content") \
            || die "cannot blank the literals of $file line $lno at ${c:0:8}."
        anywhere=0
        case "$content" in *rerun-if-changed*) anywhere=1 ;; esac
        cands=$(path_candidate "$CRATE_RECORDS" "$file" "$lno" "$masked" "$anywhere") \
            || die "cannot look for the paths of $file line $lno at ${c:0:8}."
        while IFS= read -r cand; do
            [ -z "$cand" ] || outside_text_string "$src" "$c" "$dir" "$name" "$file" "$cand"
        done <<EOF5
$cands
EOF5
        while IFS= read -r cand; do
            [ -n "$cand" ] && outside_text_directives "$src" "$c" "$dir" "$name" "$file" "$cand"
        done <<EOF3
$(printf '%s\n' "$masked" | grep -oE '"[^"]*rerun-if-changed[[:blank:]]*=[^"]*"')
EOF3
    done < "$hits"
    while IFS="$tab" read -r t kind f _ l a p partial text value; do
        case "$t" in
            lit)
                # a is the start column, p the end column, partial the decoded path.
                case "/$partial/" in */../*) ;; *) continue ;; esac
                outside_resolved "$dir" "$name" "$f" "$partial" "$(norm_path "$(dirname "$f")/$partial")" ;;
            str)
                # A build directive string, as decoded: partial tells whether it holds
                # rerun-if-changed=, text is the string, value the text after its key. A
                # string that holds the key only with blanks is read as a path too, as it
                # was before such a key was read, also when it names another directive.
                if [ "$partial" = 0 ]; then
                    case "$text" in *..*) outside_text_path "$src" "$c" "$dir" "$name" "$f" path "$text" ;; esac
                fi
                case "$value" in *..*) ;; *) continue ;; esac
                outside_text_path "$src" "$c" "$dir" "$name" "$f" directive "$value" ;;
            arg)
                cand=$(printf '%s\n' "$a" | grep -oE '"[^"]*\.\./[^"]*"' | sed -n '1p')
                [ -z "$cand" ] || outside_text_string "$src" "$c" "$dir" "$name" "$f" "$cand" ;;
            cand)
                # A file that a #[path] module may be, as joined.
                case "/$a/" in */../*) outside_resolved "$dir" "$name" "$f" "$a" "$(norm_path "$a")" ;; esac ;;
            bad)
                case "/$p/" in
                    */../*) die "$name has a $kind! in $f line $l whose path cannot be read ($a) and climbs out of its directory; judge the plugin versions by hand." ;;
                esac ;;
        esac
    done < "$CRATE_RECORDS"
}

# The values after the keys of build directives in the text on stdin, one per line: after
# the first rerun-if-changed=, and after each rerun-if-changed with blanks before the =.
directive_values() {
    awk '{
        k = index($0, "rerun-if-changed="); if (k) print substr($0, k + 17)
        r = $0
        while (match(r, /rerun-if-changed[[:blank:]]+=/)) { r = substr(r, RSTART + RLENGTH); print r }
    }'
}

# A string <lit> (with its quotes) of <file> that the text search found, checked as the
# values of its build directives (outside_text_path directive).
outside_text_directives() {  # <src> <commit> <dir> <name> <file> <lit>
    local v lit=${6#\"}
    lit=${lit%\"}
    while IFS= read -r v; do
        [ -n "$v" ] && outside_text_path "$1" "$2" "$3" "$4" "$5" directive "$v"
    done <<EOF4
$(printf '%s\n' "$lit" | directive_values)
EOF4
}

# A string <lit> (with its quotes) of <file>, checked as a path from <file> and, when it holds
# the key of a build directive, also as the values of its directives.
outside_text_string() {  # <src> <commit> <dir> <name> <file> <lit>
    local lit=${6#\"}
    lit=${lit%\"}
    outside_text_path "$1" "$2" "$3" "$4" "$5" path "$lit"
    outside_text_directives "$@"
}

# The text <lit> of <file>, cut at a { (a format string), checked as a path that package
# <name> in <dir> reads, of the kind the caller gives: a directive value from the root of the
# package that runs the build script (a build.rs next to a manifest is run by that
# package), a path from the directory of <file>. The outside check is outside_resolved, the
# link steps check_link_steps (of a path, after key_free_steps). Stops when git cannot look
# up the manifest next to a build.rs.
outside_text_path() {  # <src> <commit> <dir> <name> <file> <path|directive> <lit>
    local dir="$3" file="$5" lit="$7" base fdir rc steps
    case "$6" in
        directive)
            # Cargo runs a build script in the root of the package that owns it. A
            # build.rs right next to a package manifest is read from that package; any
            # other file (a helper a build script includes) from the crate judged. A
            # manifest that git cannot look up is not taken as missing.
            base="$dir"
            fdir=$(dirname "$file")
            if [ "$(basename "$file")" = build.rs ]; then
                rc=0; tree_entry "$1" "$2" "$(repo_path "$fdir" Cargo.toml)" || rc=$?
                [ "$rc" -le 1 ] || die "cannot read the tree entry of $(repo_path "$fdir" Cargo.toml) at ${2:0:8} in $1."
                [ "$rc" = 1 ] || base="$fdir"
            fi ;;
        *) base=$(dirname "$file") ;;
    esac
    lit=${lit%%\{*}
    outside_resolved "$dir" "$4" "$file" "$lit" "$(norm_path "$base/$lit")"
    # A path stays where it is only when no .. step goes up from a link. The outside check
    # comes first, so a path that leaves the crate keeps that reason. A string read as a
    # path may hold the key of a directive; key_free_steps says which such parts the link
    # steps leave out.
    if [ "$6" = directive ]; then
        check_link_steps "$1" "$2" "$(repo_path "$base" "$lit")" "$file"
    else
        # A lookup that fails ends only the command substitution; its exit ends the check.
        steps=$(key_free_steps "$1" "$2" "$(repo_path "$base" "$lit")") || exit 2
        check_link_steps "$1" "$2" "$steps" "$file"
    fi
}

# The path <path> of <src> at <commit> without each part that holds the key of a directive
# (rerun-if-changed and an =, with blanks or ? for a tab between, as RUST_SCAN_AWK writes
# the string) and that the system reads as no directory, the parts below it and the .. steps
# that leave them: they go up from no directory, so check_link_steps reads every other step
# as written. Such a part is left out only when the directory it is in is a directory of the
# tree that git finds without a link (the root when it has none) and the tree has no entry
# for the part there or a regular file (mode 100644 or 100755), which no .. step goes up
# from either. A part below a link, which git has no entry for, and any other entry, a
# link, a submodule or a directory, are steps like any other, whatever their name. Stops
# when git cannot look up an entry.
key_free_steps() {  # <src> <commit> <path>
    local part rest=$3 kept=() n k=-1 rc q d free re='rerun-if-changed[[:blank:]?]*='
    while [ -n "$rest" ]; do
        part=${rest%%/*}
        if [ "$part" = "$rest" ]; then rest=""; else rest=${rest#*/}; fi
        n=${#kept[@]}
        if [ "$part" = .. ] && [ "$k" -ge 0 ]; then
            kept=("${kept[@]:0:n-1}")
            [ "$((n - 1))" -gt "$k" ] || k=-1
            continue
        fi
        if [ "$k" -lt 0 ] && [[ $part =~ $re ]]; then
            # The part and its directory <d> as git stores them; above the root they are
            # none.
            d=""
            [ "$n" = 0 ] || d=$(IFS=/; printf '%s' "${kept[*]}")
            q=$(norm_path "${d:+$d/}$part")
            free=0
            if [ -n "$q" ]; then
                d=${q%"$part"}; d=${d%/}
                rc=0
                [ -z "$d" ] || tree_entry "$1" "$2" "$d" || rc=$?
                [ "$rc" -le 1 ] || die "cannot read the tree entry of $d at ${2:0:8} in $1."
                if [ "$rc" = 0 ] && { [ -z "$d" ] || [ "$TREE_MODE" = 040000 ]; }; then
                    rc=0; tree_entry "$1" "$2" "$q" || rc=$?
                    [ "$rc" -le 1 ] || die "cannot read the tree entry of $q at ${2:0:8} in $1."
                    if [ "$rc" = 1 ]; then
                        free=1
                    else
                        case "$TREE_MODE" in 100644|100755) free=1 ;; esac
                    fi
                fi
            fi
            kept+=("$part")
            [ "$free" = 0 ] || k=$n
            continue
        fi
        kept+=("$part")
    done
    [ "${#kept[@]}" -gt 0 ] || { echo; return 0; }
    (IFS=/; printf '%s\n' "${kept[*]}")
}

# Stops when the path <resolved> (empty above the source root) that <file> of package <name>
# in <dir> reads as <lit> is outside <dir> and not listed in tasty-extra-inputs.txt.
outside_resolved() {  # <dir> <name> <file> <lit> <resolved>
    [ -n "$5" ] || die "$2 reads a path above the source root ($3: $4)"
    [ "$1" = . ] && return 0
    case "$5" in "$1"/*) return 0 ;; esac
    extra_input_listed "$2" "$5" \
        || die "$2 reads $5 outside its crate ($3); add it to scripts/lib/tasty-extra-inputs.txt"
}

# The quoted texts with ../ in <text>, line <line> of <file>, as the text search reads them,
# one per line in the order they start, each once. In a file whose tokens were read to the
# end (a read record in <records>) they come from the string tokens there (qs records): the
# text from the opening quote of a token to the next quote, as a quote inside a raw string or
# another string is no path, and the whole token from its opening to its closing quote when
# that has ../ anywhere, also between two quotes inside it, as the string itself may be the
# path. Every such text of the line is given, so a string that only may be the path does not
# hide a later one that is. <anywhere> 1 (a line with a directive key) and a file that was
# not read give the first quoted text with ../ only, as text.
path_candidate() {  # <records> <file> <line> <text> <anywhere>
    F="$2" N="$3" X="$4" A="$5" LC_ALL=C awk -F '\t' '
        $1 == "read" && $3 == ENVIRON["F"] { r = 1 }
        $1 == "qs" && $3 == ENVIRON["F"] && $5 == ENVIRON["N"] { Q[$6 + 0] = $7 + 0 }
        END {
            x = ENVIRON["X"]
            if (ENVIRON["A"] == "1" || !r) {
                if (match(x, /"[^"]*\.\.\/[^"]*"/)) print substr(x, RSTART, RLENGTH)
                exit
            }
            n = length(x)
            for (s = 1; s <= n; s++) {
                if (!(s in Q)) continue
                if (i = index(substr(x, s + 1), "\"")) {
                    t = substr(x, s, i + 1)
                    if (index(t, "../") && !(t in seen)) { print t; seen[t] = 1 }
                }
                if (Q[s] > s) {
                    t = substr(x, s, Q[s] - s + 1)
                    if (index(t, "../") && !(t in seen)) { print t; seen[t] = 1 }
                }
            }
        }' "$1"
}

# <text>, line <line> of <file>, with the bytes of the string literals that the lit and str
# records in <records> give for that line, and of the comments that the cmt records give,
# turned into blanks. Comments are blanked only in a file whose tokens were read to the end
# (a read record): in any other the text search reads the line as before.
mask_literals() {  # <records> <file> <line> <text>
    F="$2" N="$3" X="$4" LC_ALL=C awk -F '\t' '
        $1 == "read" && $3 == ENVIRON["F"] { r = 1 }
        ($1 == "lit" || $1 == "str" || $1 == "cmt") && $3 == ENVIRON["F"] {
            n = ENVIRON["N"] + 0; split($6, a, ":"); split($7, b, ":")
            if (a[1] + 0 > n || b[1] + 0 < n) next
            k++; S[k] = (a[1] + 0 < n) ? 1 : a[2] + 0; E[k] = (b[1] + 0 > n) ? -1 : b[2] + 0
            C[k] = ($1 == "cmt")
        }
        END {
            x = ENVIRON["X"]
            for (i = 1; i <= k; i++) {
                if (C[i] && !r) continue
                e = E[i]; if (e < 0 || e > length(x)) e = length(x)
                if (S[i] > e) continue
                x = substr(x, 1, S[i] - 1) sprintf("%" (e - S[i] + 1) "s", "") substr(x, e + 1)
            }
            print x
        }' "$1"
}

# Reads a manifest on stdin for pin_edition. Prints "edition<TAB><value>" for the edition of
# [package], or with edition.workspace = true the one of [workspace.package] in the same
# manifest; else "inherit<TAB><root><TAB><key>" when [package] inherits it, where <root> is 1
# when the manifest has a workspace table and <key> is 1 when [package] names its workspace
# with a workspace key; else nothing. An edition in another table is not taken.
# TOML_KEY_AWK goes in front when it runs (it is set further down).
# This is an awk program, so its $ fields must not expand in the shell.
# shellcheck disable=SC2016
PIN_EDITION_AWK='
    /^[[:space:]]*\[/ {
        h = $0; sub(/^[[:space:]]*\[+/, "", h); sub(/\].*$/, "", h)
        n = split_key(h, hp); in_pkg = (n == 1 && hp[1] == "package")
        in_wp = (n == 2 && hp[1] == "workspace" && hp[2] == "package")
        if (n >= 1 && hp[1] == "workspace") root = 1
        next
    }
    in_pkg && /^edition[[:space:]]*=[[:space:]]*"[0-9]*"/ { if (pe == "") { pe = $0; sub(/^[^"]*"/, "", pe); sub(/".*/, "", pe) } next }
    in_pkg && /^edition[[:space:]]*\.[[:space:]]*workspace[[:space:]]*=[[:space:]]*true/ { inherit = 1; next }
    in_pkg && /^edition[[:space:]]*=[[:space:]]*\{[[:space:]]*workspace[[:space:]]*=[[:space:]]*true[[:space:]]*\}/ { inherit = 1; next }
    in_pkg && /^workspace[[:space:]]*=/ { key = 1; next }
    in_wp && /^edition[[:space:]]*=[[:space:]]*"[0-9]*"/ { if (we == "") { we = $0; sub(/^[^"]*"/, "", we); sub(/".*/, "", we) } next }
    END {
        if (pe != "") print "edition\t" pe
        else if (inherit && we != "") print "edition\t" we
        else if (inherit) print "inherit\t" (root ? 1 : 0) "\t" (key ? 1 : 0)
    }'

# Reads the edition of package <name> in <dir> at <commit> into PIN_EDITION; stops when it
# cannot. The edition of [package], or with edition.workspace = true the one of
# [workspace.package]: in the same manifest, or else in the nearest manifest above <dir>
# that has a workspace table, which is where Cargo finds the root of the workspace.
# PIN_EDITION_ROOT is that manifest, empty when the crate's own manifest gave the value. An
# inheriting crate that is a workspace root itself, or that names its root with a workspace
# key, stops: that root is not read.
pin_edition() {  # <src> <commit> <dir> <name>
    local e man d m rc r
    PIN_EDITION=""; PIN_EDITION_ROOT=""
    man=$(repo_path "$3" Cargo.toml)
    r=$(xgit -C "$1" show "$2:$man" | awk "$TOML_KEY_AWK$PIN_EDITION_AWK")
    case "$r" in
        $'edition\t'*) PIN_EDITION=${r#*$'\t'}; return 0 ;;
        $'inherit\t0\t0') ;;
        *) die "cannot read the edition of $4 ($man at ${2:0:8})" ;;
    esac
    d=$3
    while [ "$d" != . ]; do
        d=$(dirname "$d")
        m=$(repo_path "$d" Cargo.toml)
        rc=0; tree_entry "$1" "$2" "$m" || rc=$?
        [ "$rc" -le 1 ] || die "cannot read the tree entry of $m at ${2:0:8} in $1."
        [ "$rc" = 0 ] || continue
        case "$TREE_MODE" in
            100644|100755) ;;
            *) die "cannot read the edition of $4 ($man at ${2:0:8}): $m above it is not a regular file." ;;
        esac
        xgit -C "$1" show "$2:$m" > "$WORK/edition-root.toml" \
            || die "cannot read $m of $1 at ${2:0:8}."
        r=$(awk "$TOML_KEY_AWK"'
            /^[[:space:]]*\[/ {
                h = $0; sub(/^[[:space:]]*\[+/, "", h); sub(/\].*$/, "", h)
                n = split_key(h, hp); in_wp = (n == 2 && hp[1] == "workspace" && hp[2] == "package")
                if (n >= 1 && hp[1] == "workspace") root = 1
                next
            }
            in_wp && /^edition[[:space:]]*=[[:space:]]*"[0-9]*"/ { if (we == "") { we = $0; sub(/^[^"]*"/, "", we); sub(/".*/, "", we) } next }
            END { if (root) print "root\t" we }' "$WORK/edition-root.toml")
        case "$r" in
            $'root\t') die "cannot read the edition of $4 ($man at ${2:0:8}): the workspace root $m has none." ;;
            $'root\t'*) e=${r#*$'\t'}; PIN_EDITION=$e; PIN_EDITION_ROOT=$m; return 0 ;;
        esac
    done
    die "cannot read the edition of $4 ($man at ${2:0:8}): no workspace root above it."
}

# Stops as undecidable when the [package] build of the manifest of <dir> at <commit> names
# a build script next to the manifest of another package, or cannot be read. Cargo reads the
# paths of a build script from the package that runs it, but pin_check_outside_inputs takes
# a build.rs next to a manifest as a script of that manifest. true, false, no build, and a
# script without another manifest next to it (./build.rs too) go on as before. A lookup of
# that other manifest that git cannot do stops the check too.
pin_check_build_script() {  # <src> <commit> <dir> <name>
    local man b p fdir rc
    man=$(repo_path "$3" Cargo.toml)
    b=$(xgit -C "$1" show "$2:$man" | awk "$TOML_KEY_AWK"'
        /^[[:space:]]*\[/ {
            h = $0; sub(/^[[:space:]]*\[+/, "", h); sub(/\].*$/, "", h)
            n = split_key(h, hp); in_pkg = (n == 1 && hp[1] == "package")
            next
        }
        in_pkg {
            line = trim($0)
            if (line == "" || substr(line, 1, 1) == "#") next
            e = eq_at(line); if (!e) next
            np = split_key(substr(line, 1, e - 1), kp)
            if (np < 1 || kp[1] != "build") next
            if (np != 1 || seen++) { bad = 1; next }
            v = trim(substr(line, e + 1))
            if (match(v, /^"[^"\\]*"/) || match(v, /^\047[^\047]*\047/)) s = substr(v, 2, RLENGTH - 2)
            else if (match(v, /^(true|false)/)) s = "<bool>"
            else { bad = 1; next }
            if (s == "" || substr(v, RLENGTH + 1) !~ /^[[:space:]]*(#.*)?$/) { bad = 1; next }
            val = s
        }
        END { if (bad) print "<bad>"; else if (seen) print val }') \
        || die "cannot read the manifest of $4 ($man at ${2:0:8})"
    case "$b" in
        ""|"<bool>") return ;;
        "<bad>") die "cannot read the build script of $4 ($man at ${2:0:8}): a [package] build that is not true, false, or a plain string; judge the plugin versions by hand." ;;
    esac
    p=$(norm_path "$(repo_path "$3" "$b")")
    [ -n "$p" ] || die "$4 names a build script above the source root ($man: $b)"
    fdir=$(dirname "$p")
    [ "$fdir" != "$3" ] || return
    # A manifest that git cannot look up is not taken as missing.
    rc=0; tree_entry "$1" "$2" "$(repo_path "$fdir" Cargo.toml)" || rc=$?
    [ "$rc" -le 1 ] || die "cannot read the tree entry of $(repo_path "$fdir" Cargo.toml) at ${2:0:8} in $1."
    if [ "$rc" = 0 ]; then
        die "$4 uses $p as its build script, which sits next to the manifest of another package ($(repo_path "$fdir" Cargo.toml)); its paths are not resolved here, so judge the plugin versions by hand."
    fi
}

# Stops as undecidable when a Rust source of package <name> in <dir> at <commit>, of the
# files that crate_rust_records reads, is the build script of another package: Cargo reads
# the paths of a build script from the package that runs it, the crate judged, but
# pin_check_outside_inputs reads them from that other package. Such a script is a build.rs
# next to the manifest of another package, or one that declared_build_check finds. A file
# opened through a link is judged by its target (its open record), a #[path] module at each
# of its candidates that git has (its cand records). An include! path that cannot be
# decoded and ends in build.rs stops it too, as does a lookup that git cannot do.
pin_check_included_build_scripts() {  # <src> <commit> <dir> <name>
    local tab t kind f l a b p q fdir rc via
    tab=$(printf '\t')
    crate_rust_records "$1" "$2" "$3"
    while IFS="$tab" read -r t kind f _ l a b p; do
        via=""
        case "$t" in
            cand)
                q=$(norm_path "$a")
                [ -n "$q" ] || continue
                rc=0; tree_entry "$1" "$2" "$q" || rc=$?
                [ "$rc" -le 1 ] || die "cannot read the tree entry of $q at ${2:0:8} in $1."
                [ "$rc" = 0 ] || continue
                via=" through #[path]" ;;
            *) [ "$kind" = include ] || continue ;;
        esac
        case "$t" in
            cand) ;;
            lit)
                case "$p" in ""|/*) continue ;; esac
                q=$(norm_path "$(dirname "$f")/$p") ;;
            # A file opened through a link is judged by what it is, not by its name.
            open) q=$a ;;
            bad)
                case "$b" in
                    build.rs|*/build.rs) die "$4 includes a file in $f line $l whose path cannot be read ($a) and may be the build script of another package; judge the plugin versions by hand." ;;
                esac
                continue ;;
            *) continue ;;
        esac
        declared_build_check "$1" "$2" "$3" "$4" "$q" "$via"
        case "$q" in build.rs|*/build.rs) ;; *) continue ;; esac
        fdir=$(dirname "$q")
        [ "$fdir" != "$3" ] || continue
        # A manifest that git cannot look up is not taken as missing.
        rc=0; tree_entry "$1" "$2" "$(repo_path "$fdir" Cargo.toml)" || rc=$?
        [ "$rc" -le 1 ] || die "cannot read the tree entry of $(repo_path "$fdir" Cargo.toml) at ${2:0:8} in $1."
        if [ "$rc" = 0 ]; then
            die "$4 uses $q, the build script of another package ($(repo_path "$fdir" Cargo.toml)), as a source$via; its paths are not resolved here, so judge the plugin versions by hand."
        fi
    done < "$CRATE_RECORDS"
}

# Stops as undecidable when the source <path> of package <name> in <dir> is a build script
# that the manifest of another package at <commit> names with its build key, read from the
# directory of that manifest (declared_build_scripts), or when such a manifest cannot be
# read, or <path> may lie where the links of such a script could not be followed (a
# "<links>" row of declared_build_scripts: below its prefix, or anywhere when it has none):
# Cargo reads the paths of that script from the package that runs it, the crate judged.
# <via> ends the message.
declared_build_check() {  # <src> <commit> <dir> <name> <path> <via>
    local m own
    declared_build_scripts "$1" "$2"
    own=$(repo_path "$3" Cargo.toml)
    m=$(awk -F '\t' -v own="$own" '$1 == "<bad>" && $2 != own { print $2; exit }' "$BUILD_DECLS") \
        || die "cannot read the list of build scripts of $1 at ${2:0:8}."
    [ -z "$m" ] || die "cannot read the build key of $m at ${2:0:8}, which may name $5 that $4 uses as a source$6; judge the plugin versions by hand."
    m=$(P="$5" awk -F '\t' -v own="$own" '$1 == "<links>" && $2 != own && ($4 == "" || ENVIRON["P"] == $4 || index(ENVIRON["P"], $4 "/") == 1) { print $3 " that " $2; exit }' "$BUILD_DECLS") \
        || die "cannot read the list of build scripts of $1 at ${2:0:8}."
    [ -z "$m" ] || die "cannot follow the links of the build script $m names at ${2:0:8}, which may be $5 that $4 uses as a source$6; judge the plugin versions by hand."
    m=$(P="$5" awk -F '\t' -v own="$own" '$1 == ENVIRON["P"] && $2 != own { print $2; exit }' "$BUILD_DECLS") \
        || die "cannot read the list of build scripts of $1 at ${2:0:8}."
    [ -z "$m" ] || die "$4 uses $5, the build script of another package ($m), as a source$6; its paths are not resolved here, so judge the plugin versions by hand."
}

# Writes to the file BUILD_DECLS the build scripts that the package manifests of <src> at
# <commit> (package_dirs_at, which judge_pin_moves runs first) name with the build key of
# their package: "path<TAB>manifest", the path folded from the directory of the manifest,
# and once more as the file of the repository it is (tree_real_path) when that differs, or
# "<bad><TAB>manifest" when that key cannot be read (package_build_of). A script that is no
# file of the repository is kept as written only. One that tree_real_path cannot follow
# to its end gives "<links><TAB>manifest<TAB>path<TAB>prefix", the prefix it gives (empty
# when it gives none), which declared_build_check stops on. Once per commit.
declared_build_scripts() {  # <src> <commit>
    local f b t rc
    BUILD_DECLS="$WORK/builds.$2"
    [ -f "$BUILD_DECLS" ] && return 0
    [ -f "$WORK/dirs.$2.manifests" ] || die "no list of the manifests of $1 at ${2:0:8}."
    : > "$BUILD_DECLS.part" || die "cannot write the work directory."
    while IFS= read -r -d '' f; do
        xgit -C "$1" show "$2:$f" > "$WORK/builds.man" || die "cannot read $f at ${2:0:8} in $1."
        b=$(package_build_of < "$WORK/builds.man") || die "cannot read the build key of $f at ${2:0:8}."
        case "$b" in
            "") continue ;;
            "<bad>") printf '<bad>\t%s\n' "$f" ;;
            *)
                b=$(norm_path "$(dirname "$f")/$b"); [ -n "$b" ] || continue
                printf '%s\t%s\n' "$b" "$f"
                # A script named through a link, of the file or of a directory on the way,
                # is also the file the links lead to, which a source may open by that name.
                rc=0
                t=$(tree_real_path "$1" "$2" "$b" 2> "$WORK/builds.err") || rc=$?
                case "$rc" in
                    0) [ "$t" = "$b" ] || printf '%s\t%s\n' "$t" "$f" ;;
                    1) ;;
                    3) printf '<links>\t%s\t%s\t%s\n' "$f" "$b" "$t" ;;
                    *) cat "$WORK/builds.err" >&2; exit 2 ;;
                esac ;;
        esac >> "$BUILD_DECLS.part" || die "cannot write the work directory."
    done < "$WORK/dirs.$2.manifests"
    mv "$BUILD_DECLS.part" "$BUILD_DECLS" || die "cannot write the work directory."
}

# The repository path of the file that <path> of <src> at <commit> is, read as the system
# reads it: part by part from the root, a link replaced by its target in the directory
# that holds it (40 links in all, the limit of Linux), a .. step going up from the
# directory reached so far, empty and . parts left out. Returns 1 when the system finds no
# file there: no entry, a part below a file, a directory at the end, a step above the root,
# an absolute link (out of the repository). Returns 3 when it cannot read on: with the
# path of a submodule that the path ends at, whose files git has not got; with no prefix
# when parts are left after a submodule, whose files may hold links that lead anywhere, or
# after more links.
# Stops when git cannot look up an entry.
tree_real_path() {  # <src> <commit> <path>
    local done="" rest="$3" part cur hops=0 rc t file=0
    while skip_still_parts && [ -n "$rest" ]; do
        part=${rest%%/*}
        if [ "$part" = "$rest" ]; then rest=""; else rest=${rest#*/}; fi
        case "$part" in
            ..)
                [ -n "$done" ] || return 1
                case "$done" in */*) done=${done%/*} ;; *) done="" ;; esac
                file=0
                continue ;;
        esac
        cur=${done:+$done/}$part
        rc=0; tree_entry "$1" "$2" "$cur" || rc=$?
        [ "$rc" -le 1 ] || die "cannot read the tree entry of $cur at ${2:0:8} in $1."
        [ "$rc" = 0 ] || return 1
        case "$TREE_MODE" in
            040000) [ -n "$rest" ] || return 1; done=$cur ;;
            120000)
                hops=$((hops + 1))
                [ "$hops" -le 40 ] || return 3
                t=$(xgit -C "$1" cat-file blob "$TREE_OID") || die "cannot read the link $cur at ${2:0:8} in $1."
                case "$t" in /*) return 1 ;; esac
                rest=$t${rest:+/$rest} ;;
            160000) skip_still_parts; [ -n "$rest" ] || printf '%s\n' "$cur"; return 3 ;;
            *) [ -z "$rest" ] || return 1; done=$cur; file=1 ;;
        esac
    done
    [ "$file" = 1 ] || return 1
    printf '%s\n' "$done"
}

# Leaves out the empty and . parts at the start of rest, the path that tree_real_path has
# still to read: the system reads them as no step.
skip_still_parts() {
    while :; do
        case "$rest" in
            /*) rest=${rest#/} ;;
            ./*) rest=${rest#./} ;;
            .) rest="" ;;
            *) return 0 ;;
        esac
    done
}

# The build script that the manifest on stdin names, read as TOML records as
# package_name_of reads the name: the key build of the section package or package.build at
# the top, when it is a string; nothing for true, false or no such key; <bad> for any other
# value, more than one, or a manifest with a record that cannot be read.
package_build_of() {
    TOML_MULTI=1 toml_lines_body | awk -F '\t' "$TOML_KEY_AWK"'
        $1 == "<unreadable>" { bad = 1; next }
        {
            line = substr($0, length($1) + 2)
            m = (substr(line, 1, 8) == "<multi> ")
            if (m) line = substr(line, 9)
            ns = ($1 == "") ? 0 : split_key($1, sp)
            e = eq_at(line)
            nk = e ? split_key(substr(line, 1, e - 1), kp) : 0
            if (ns == 1 && sp[1] == "package") first = 1
            else if (ns == 0 && nk >= 2 && kp[1] == "package") first = 2
            else next
            if (nk < first || kp[first] != "build") next
            v = trim(substr(line, e + 1))
            if (m || nk != first || seen++) { bad = 1; next }
            if (v ~ /^"[^"\\]*"$/ || v ~ /^\047[^\047]*\047$/) val = substr(v, 2, length(v) - 2)
            else if (v != "true" && v != "false") bad = 1
        }
        END { if (bad) print "<bad>"; else if (val != "") print val }'
}

# The shipped content of one Rust file or of the crate manifest of an extracted tree, whose
# files hold what git stores (restore_blobs): Rust after the judge, strip_comments and
# rustfmt without blank lines (with <comments> 1 the comments stay), the manifest without its version line (manifest_version_line). A file with an
# ident marker (id_mark) adds its bytes, through a link the bytes of its target. Any other
# file is compared by pin_entry. Returns 2 when a file cannot be read.
pin_sum() {  # <root> <cooked root> <path> <crate dir> <edition> <src> <commit> <comments>
    local f="$1/$3" out fmt vline man root triple mark
    man=$(repo_path "$4" Cargo.toml)
    if [ ! -f "$f" ]; then
        # A missing Rust file and a copy emptied as test-only count as the same, as in
        # shipped_sum; a manifest tells a missing file from an empty one.
        case "$3" in *.rs) printf '<no-ship>' ;; *) printf '<absent>' ;; esac
        return
    fi
    case "$3" in
        *.rs)
            if [ -f "$2/$3" ]; then out=$(cat "$2/$3"); else out=$(cat "$f"); fi || return 2
            # A Rust file that shipped code reads as text by a literal path does not come here
            # (pin_entry).
            if [ "$8" = 0 ]; then
                printf '%s\n' "$out" > "$WORK/comments.src" || return 2
                out=$(strip_comments "$WORK/comments.src" "$3") || return 2
            fi
            fmt=$(printf '%s' "$out" | rustfmt --edition "$5" --emit stdout 2>/dev/null)
            [ -n "$fmt" ] && out="$fmt"
            out=$(printf '%s' "$out" | sed '/^[[:space:]]*$/d') || return 2
            [ -n "$out" ] || { printf '<no-ship>'; return; }
            mark=$(id_mark "$f" "$6" "$7" "$1" "") || return 2
            printf '%s' "$out" | cksum || return 2
            printf '%s' "$mark"
            ;;
        "$man")
            out=$(cat "$f") || return 2
            # The version declared in [package] is left out, at the root of a repository
            # too, where [workspace.package] can come first with a version of its own.
            if [ "$4" = . ]; then root=1; else root=0; fi
            case "$out" in *"'''"*|*'"""'*) triple=1 ;; *) triple=0 ;; esac
            vline=$(manifest_version_line "$root" "$triple" < "$f") || return 2
            if [ -n "$vline" ]; then out=$(printf '%s' "$out" | sed "${vline}d") || return 2; fi
            mark=$(id_mark "$f" "$6" "$7" "$1" "") || return 2
            printf '%s' "$out" | cksum || return 2
            printf '%s' "$mark"
            ;;
        *) return 1 ;;
    esac
}

# The number of the line that declares the package version of the manifest on stdin, read
# as TOML records (toml_lines_body with TOML_MULTI=1 and TOML_LINENO=1): the first key
# version of the section package whose value is a basic or literal string on one line, not a
# multi-line one.
# A package that inherits its version (version.workspace = true) gives the first such key
# of [workspace.package] in the same manifest instead: with <root> 1, the manifest at the
# root of its repository, which pin_root_inherited_changed judges, and in any other manifest
# only when <triple> is 0, that is when its text has no ''' and no """ anywhere (comments
# and one-line strings too), as such a manifest was compared whole before.
# Text inside a multi-line string is no record, and a dependency table is another section. Nothing without one, or when the
# manifest has a record that cannot be read: the manifest is then compared whole.
manifest_version_line() {  # <root> <triple>
    TOML_LINENO=1 TOML_MULTI=1 toml_lines_body | ROOT="$1" TRIPLE="$2" awk -F '\t' "$TOML_KEY_AWK"'
        $2 == "<unreadable>" { bad = 1; next }
        {
            line = substr($0, length($1) + length($2) + 3)
            if (substr(line, 1, 8) == "<multi> ") next
            ns = ($2 == "") ? 0 : split_key($2, sp)
            pkg = (ns == 1 && sp[1] == "package")
            wsp = (ns == 2 && sp[1] == "workspace" && sp[2] == "package")
            if (!pkg && !wsp) next
            e = eq_at(line)
            if (!e) next
            nk = split_key(substr(line, 1, e - 1), kp)
            if (kp[1] != "version") next
            v = trim(substr(line, e + 1))
            if (nk == 1 && (substr(v, 1, 1) == "\"" || substr(v, 1, 1) == "\047")) {
                if (pkg && found == "") found = $1
                if (wsp && wfound == "") wfound = $1
            } else if (pkg && ((nk == 2 && kp[2] == "workspace" && v == "true") || (nk == 1 && field_value(v, "workspace") == "true"))) {
                inherits = 1
            }
        }
        END {
            if (bad) exit
            if (found != "") print found
            else if (inherits && wfound != "" && (ENVIRON["ROOT"] == "1" || ENVIRON["TRIPLE"] != "1")) print wfound
        }'
}

# Sets PIN_ENTRY to what Cargo checks out at <path> of <src> at <commit>: the mode, type and
# object id of its tree entry (tree_entry), or <absent>; for a link also the cksum of what
# the extracted copy <root>/<path> reads through it, whose files hold what git stores
# (restore_blobs); a target it cannot read stops the check. The object id, not the bytes git
# archive writes, is compared: those expand export-subst. A mode or a link target that
# changes is a change. Returns 2 when git cannot list the tree.
pin_entry() {  # <src> <commit> <root> <path>
    local rc=0
    tree_entry "$1" "$2" "$4" || rc=$?
    case "$rc" in
        0) PIN_ENTRY="$TREE_MODE $TREE_TYPE $TREE_OID"
           if [ "$TREE_MODE" = 120000 ]; then
               if [ -e "$3/$4" ]; then PIN_ENTRY="$PIN_ENTRY $(cksum < "$3/$4")"; else PIN_ENTRY="$PIN_ENTRY <not extracted>"; fi
           fi ;;
        1) PIN_ENTRY="<absent>" ;;
        *) return 2 ;;
    esac
}

# Sets TREE_MODE, TREE_TYPE and TREE_OID to the entry of exactly <path> in the tree of <rev>
# in <src> (ls-tree -z --full-tree, the name as it is). Returns 0 when the entry is there, 1
# when git listed the tree and it has no such entry, 2 when git cannot list it. Called
# without command substitution, so that the caller tells the three apart in the main shell.
tree_entry() {  # <src> <rev> <path>
    local t="$WORK/tree-entry" rec meta tab
    tab=$(printf '\t')
    TREE_MODE=""; TREE_TYPE=""; TREE_OID=""
    xgit -C "$1" --literal-pathspecs ls-tree -z --full-tree "$2" -- "$3" > "$t" || return 2
    while IFS= read -r -d '' rec; do
        [ "${rec#*"$tab"}" = "$3" ] || continue
        meta=${rec%%"$tab"*}
        TREE_MODE=${meta%% *}; meta=${meta#* }
        TREE_TYPE=${meta%% *}; TREE_OID=${meta#* }
        return 0
    done < "$t"
    return 1
}

# Writes the file <path> of <src> at <commit> to <out>, through links inside the repository
# (each resolved from its own directory, at most 8 in a row). Returns 1 when git listed the
# tree and has no entry there, and no directory above it is a link or a submodule: rustc
# finds nothing there either. Stops on a link that leaves the repository, a submodule or
# a directory, a path below a link or a submodule (tree_stop), and a tree that git cannot
# list.
open_tree_file() {  # <src> <commit> <path> <out>
    local p="$3" hops=0 rc t up
    while :; do
        rc=0; tree_entry "$1" "$2" "$p" || rc=$?
        [ "$rc" -le 1 ] || die "cannot read the tree entry of $p at ${2:0:8} in $1."
        if [ "$rc" = 1 ]; then
            up=$p
            while [ "${up%/*}" != "$up" ]; do
                up=${up%/*}
                rc=0; tree_entry "$1" "$2" "$up" || rc=$?
                [ "$rc" -le 1 ] || die "cannot read the tree entry of $up at ${2:0:8} in $1."
                [ "$rc" = 1 ] && continue
                [ "$TREE_MODE" = 040000 ] && break
                tree_stop "$3 at ${2:0:8} is below $up, which is not a directory (mode $TREE_MODE); judge the plugin versions by hand."
            done
            return 1
        fi
        case "$TREE_MODE" in
            100644|100755)
                xgit -C "$1" cat-file blob "$TREE_OID" > "$4" || die "cannot read $p at ${2:0:8} in $1."
                OPEN_TREE_PATH=$p
                return 0 ;;
            120000)
                hops=$((hops + 1))
                [ "$hops" -le 8 ] || tree_stop "$3 at ${2:0:8} goes through more than 8 links; judge the plugin versions by hand."
                t=$(xgit -C "$1" cat-file blob "$TREE_OID") || die "cannot read the link $p at ${2:0:8} in $1."
                # The target is folded as written, so it goes through the link step check.
                case "$t" in /*) up="" ;; *) check_link_steps "$1" "$2" "$(dirname "$p")/$t" "$3" \
                        "$3 opens the link $p, whose target is $(dirname "$p")/$t"
                    up=$(norm_path "$(dirname "$p")/$t") ;; esac
                [ -n "$up" ] || tree_stop "$3 at ${2:0:8} is a link that leaves the repository ($p -> $t); judge the plugin versions by hand."
                p=$up ;;
            *) tree_stop "$3 at ${2:0:8} is not a file ($p is a $TREE_TYPE, mode $TREE_MODE); judge the plugin versions by hand." ;;
        esac
    done
}

# Reads one Rust file as tokens, byte by byte (run with LC_ALL=C, so every awk reads the same
# bytes), and prints a record per include!, include_str! and include_bytes! call, tab
# separated: "lit <kind> <file> <doc> <line> <start line:col> <end line:col> <path>" when
# the first token of its arguments is a plain or raw string, "bad <kind> <file> <doc>
# <line> <reason> <path with ? for what is not decoded>" when that string cannot be
# decoded to one line, and "arg <kind> <file> <doc> <line> <arguments as written>"
# otherwise; and "str rerun <file> <doc> <line> <start> <end> <old> <string> <value>" for
# each key of a build directive in the text of a plain or raw string (tok) that names no
# other directive outright (an LF, written or escaped, ends a line; an escaped CR or a byte
# that is not decoded reads as ?), <value> the text after the key, or one with an empty
# <value> when every line names another, so that the string is still blanked out of its
# line. <old> is 1 when the string holds rerun-if-changed=, 0 when it holds the key only
# with blanks before the =; <string> is the whole text, an LF or a tab as ?, which the
# outside input check reads as a path when <old> is 0. <file> is RS_NAME, <line> the line of the macro
# name (of the string for str), <doc> 1 inside a doc attribute (#[doc = ...] or
# #![doc = ...], to the bracket that closes it), and the columns those of the literal with
# its prefix and quotes, in bytes. A module declared with #[path] gives a pathmod record
# (pathmod_out), one without it a plainmod record (plainmod_out). Each line or block comment
# gives "cmt comment <file> <doc> <line> <start> <end>", each string whose text holds ../
# "qs <kind> <file> <doc> <line> <column of its opening quote> <column of its closing quote,
# 0 on another line>", and a file read to its end,
# with no string or comment left open, the last record "read file <file> 0 0".
# Line, block (nested) and doc comments, strings, byte and C strings, raw strings (closed
# by a quote and as many hashes as opened them), character and byte literals, lifetimes and
# raw identifiers are tokens, so a call written inside them is not read. Rust whitespace
# (also U+0085, U+200E, U+200F, U+2028, U+2029) separates tokens; any other byte outside
# ASCII belongs to an identifier, so my_include_str! and an identifier that ends in
# include_str are other macros. A call inside the arguments of another macro is read, also
# inside stringify!, which does not open the file: a call the tokens name counts.
# A path is decoded from \\, \", \', \x00-\x7F, \u{0}-\u{7F} and line continuations (also
# before a CR LF line end); any other escape, a line break, a tab, a CR or a NUL makes it a
# bad record.
# This is an awk program, so its $ fields must not expand in the shell.
# shellcheck disable=SC2016
RUST_SCAN_AWK='
function cur() { if (ln > N) return ""; return (cl <= LN[ln]) ? substr(L[ln], cl, 1) : "\n" }
function peek(k,    p) {
    if (ln > N) return ""
    p = cl + k
    if (p <= LN[ln]) return substr(L[ln], p, 1)
    return (p == LN[ln] + 1) ? "\n" : ""
}
function adv() { if (ln > N) return; if (cl <= LN[ln]) cl++; else { ln++; cl = 1 } }
function advn(k) { while (k-- > 0) adv() }
function wslen(    c, s) {
    c = cur()
    if (c == " " || c == "\t" || c == "\n" || c == "\r" || c == "\013" || c == "\014") return 1
    if (c == "\302") return (peek(1) == "\205") ? 2 : 0
    if (c == "\342") {
        s = peek(1) peek(2)
        if (s == "\200\216" || s == "\200\217" || s == "\200\250" || s == "\200\251") return 3
    }
    return 0
}
function idc(c) { return c ~ /^[A-Za-z0-9_]$/ || c >= "\200" }
function ident(    s, c) {
    s = ""
    while (ln <= N) {
        c = cur()
        if (!idc(c) || (c >= "\200" && wslen())) break
        s = s c; adv()
    }
    return s
}
function hexval(h,    i, c, d, n) {
    if (h == "" || substr(h, 1, 1) == "_") return -1
    n = 0
    for (i = 1; i <= length(h); i++) {
        c = substr(h, i, 1)
        if (c == "_") continue
        d = index("0123456789abcdef", tolower(c))
        if (!d) return -1
        n = n * 16 + d - 1
        if (n > 1114111) return 1114112
    }
    return n
}
function addc(n) {
    if (n == 0 || n == 9 || n == 10 || n == 13) {
        SB = "a control character in the path"; SV = SV "?"; SD = SD (n == 10 ? "\n" : n == 9 ? "\t" : "?"); return
    }
    SV = SV sprintf("%c", n); SD = SD sprintf("%c", n)
}
function plain(sl, sc, kind,    c, e, h) {
    SV = ""; SB = ""; SD = ""; QL = ln; QC = cl; adv()
    while (ln <= N) {
        c = cur()
        if (c == "\"") { QEL = ln; QE = cl; adv(); return lit(kind, sl, sc) }
        if (c == "\\") {
            adv(); e = cur()
            # A line continuation, also before a CR LF line end (rustc reads CR LF as LF).
            if (e == "\r" && peek(1) == "\n") { adv(); e = "\n" }
            if (e == "\n") {
                adv()
                while (ln <= N && (cur() == " " || cur() == "\t" || cur() == "\n" || cur() == "\r")) adv()
                continue
            }
            if (e == "\\" || e == "\"" || e == "\047") { SV = SV e; SD = SD e; adv(); continue }
            if (e == "x") {
                adv(); h = cur(); adv(); h = h cur(); adv()
                e = hexval(h)
                if (e < 0 || e > 127) { SB = "the escape \\x" h; SV = SV "?"; SD = SD "?" } else addc(e)
                continue
            }
            if (e == "u") {
                adv(); h = ""
                if (cur() == "{") {
                    adv()
                    while (ln <= N && cur() ~ /^[0-9A-Fa-f_]$/) { h = h cur(); adv() }
                    if (cur() == "}") adv()
                }
                e = hexval(h)
                if (e < 0 || e > 127) { SB = "the escape \\u{" h "}"; SV = SV "?"; SD = SD "?" } else addc(e)
                continue
            }
            SB = "the escape \\" e; SV = SV "?"; SD = SD (e == "n" ? "\n" : e == "t" ? "\t" : "?"); adv(); continue
        }
        if (c == "\n" || c == "\t" || c == "\r") {
            # A CR before LF is the CR LF line end that rustc reads as LF.
            SB = "a line break or a tab in the path"; SV = SV "?"
            SD = SD ((c == "\n" || c == "\t") ? c : (c == "\r" && peek(1) == "\n") ? "" : "?"); adv(); continue
        }
        SV = SV c; SD = SD c; adv()
    }
    return 0
}
function raw(sl, sc, h, kind,    c, j) {
    SV = ""; SB = ""; SD = ""; QL = ln; QC = cl + h; advn(h + 1)
    while (ln <= N) {
        c = cur()
        if (c == "\"") {
            j = 0
            while (j < h && peek(j + 1) == "#") j++
            if (j == h) { QEL = ln; QE = cl; advn(h + 1); return lit(kind, sl, sc) }
        }
        SD = SD ((c == "\n") ? "\n" : (c == "\r" && peek(1) == "\n") ? "" : (c == "\r") ? "?" : c)
        if (c == "\n" || c == "\t" || c == "\r") { SB = "a line break or a tab in the path"; c = "?" }
        SV = SV c; adv()
    }
    return 0
}
function lit(kind, sl, sc) {
    SK = kind; SEL = ln; SEC = cl - 1
    if (index(SD, "../")) out("qs", kind, INDOC, QL, QC "\t" ((QEL == QL) ? QE : 0))
    tok("s", "", sl, sc); return 1
}
function quote(sl, sc,    p, k) {
    p = peek(1)
    if (p == "\\") {
        advn(3)
        while (ln <= N && cur() != "\047" && cur() != "\n") adv()
        if (cur() == "\047") adv()
        tok("c", "", sl, sc); return
    }
    if (p != "" && p != "\n" && p != "\047" && p < "\200" && peek(2) == "\047") { advn(3); tok("c", "", sl, sc); return }
    if (p >= "\200") {
        k = 1
        while (k < 4 && peek(k + 1) >= "\200") k++
        if (peek(k + 1) == "\047") { advn(k + 2); tok("c", "", sl, sc); return }
    }
    if (idc(p)) { adv(); ident(); tok("l", "", sl, sc); return }
    adv(); tok("p", "\047", sl, sc)
}
function comment(    d) {
    d = 1; advn(2)
    while (ln <= N) {
        if (cur() == "/" && peek(1) == "*") { d++; advn(2); continue }
        if (cur() == "*" && peek(1) == "/") { d--; advn(2); if (d == 0) return 1; continue }
        adv()
    }
    return 0
}
function span(l1, c1, l2, c2,    s, i) {
    if (l1 == l2) s = substr(L[l1], c1, c2 - c1 + 1)
    else {
        s = substr(L[l1], c1)
        for (i = l1 + 1; i < l2; i++) s = s " " L[i]
        s = s " " substr(L[l2], 1, c2)
    }
    gsub(/\t/, " ", s)
    return s
}
function out(type, kind, doc, line, rest) {
    print type "\t" kind "\t" NAME "\t" (doc + 0) "\t" line "\t" rest
}
# Whether the line dt of a directive string (blanks in front dropped) is read as the
# directive whose key rerun-if-changed starts at k: it is not, when no format brace comes
# before k and dt names another directive outright, cargo: or cargo:: and a name before
# the first = other than rerun-if-changed with blanks after it.
function rerun_key(dt, k,    dn) {
    # A format brace anywhere before the key may give an LF and a new prefix, so only a
    # line without one names another directive for sure.
    if (!index(substr(dt, 1, k - 1), "{") && match(dt, /^cargo::?[^={]*=/)) {
        dn = substr(dt, 1, RLENGTH - 1); sub(/^cargo::?/, "", dn); sub(/[ \t?\013\014]+$/, "", dn)
        if (dn != "rerun-if-changed") return 0
    }
    return 1
}
function rerun_out(sl, sc, v) {
    gsub(/\t/, "?", v)
    out("str", "rerun", INDOC, sl, sl ":" sc "\t" SEL ":" SEC "\t" SOLD "\t" STX "\t" v)
}
# The module declared with a #[path] attribute: "pathmod path <file> <doc> <line> <start>
# <end> <path> <chain>", or "bad path <file> <doc> <line> <reason> <path>" when the path, or
# the #[path] of an inline module around it, cannot be decoded. <chain> holds the inline
# modules around it, outermost first, joined by the byte \037: each "e" and its #[path], or
# "n" and its name (chain_of).
function pathmod_out(    ch, bad) {
    ch = chain_of(); bad = (CHAINBAD != "") ? CHAINBAD : PPB
    if (bad != "") out("bad", "path", INDOC, PPL, bad "\t" PPV)
    else out("pathmod", "path", INDOC, PPL, PPS "\t" PPE "\t" PPV "\t" ch)
}
# The module declared without a #[path] attribute: "plainmod path <file> <doc> <line> <name>
# <chain> <bad>", <bad> 1 when the #[path] of an inline module around it cannot be decoded.
function plainmod_out(    ch) {
    ch = chain_of()
    out("plainmod", "path", INDOC, ML, MN "\t" ch "\t" (CHAINBAD != "" ? 1 : 0))
}
# The chain of the inline modules around the module item read now; CHAINBAD the reason of
# the innermost #[path] in it that cannot be decoded, or "".
function chain_of(    i, ch) {
    ch = ""; CHAINBAD = ""
    for (i = 1; i <= NCH; i++) {
        if (CHB[i] != "") CHAINBAD = CHB[i]
        ch = ch (i > 1 ? "\037" : "") (CHE[i] ? "e" : "n") CHV[i]
    }
    return ch
}
# Reads the module items: an outer attribute #[path = <plain or raw string>] (path also as
# r#path) is kept for the first item after it, over other outer attributes and a
# visibility (pub, pub(...)); mod <name>; with one gives a pathmod record, without one a
# plainmod record, mod <name> { a level of the chain, with its path or its name, to the
# brace that closes it. A raw identifier (RID, r#pub) is a name, never the keyword pub or
# mod. Called before tok counts the brackets of the token.
function modtok(t, x, sl, sc,    open, shut) {
    open = (t == "p" && (x == "(" || x == "[" || x == "{"))
    shut = (t == "p" && (x == ")" || x == "]" || x == "}"))
    if (AT >= 2) {
        # Inside the brackets of an outer attribute.
        if (shut && BD == ATL) {
            if (AT == 5) { PP = 1; PS = 1; PPV = APV; PPB = APB; PPL = APL; PPS = APS; PPE = APE }
            AT = 0; return
        }
        if (BD != ATL) return
        if (AT == 2) AT = (t == "i" && x == "path") ? 3 : 9
        else if (AT == 3) AT = (t == "p" && x == "=") ? 4 : 9
        else if (AT == 4) {
            if (t == "s" && (SK == "plain" || SK == "raw")) {
                AT = 5; APV = SV; APB = SB; APL = sl; APS = sl ":" sc; APE = SEL ":" SEC
            } else AT = 9
        } else if (AT == 5) AT = 9
        return
    }
    if (AT == 1) {
        AT = 0
        if (open && x == "[") { AT = 2; ATL = BD + 1; return }
    }
    if (shut && x == "}") while (NCH > 0 && CHD[NCH] == BD) NCH--
    if (t == "p" && x == "#") { AT = 1; return }
    if (PS == 3) { if (shut && BD == VL) PS = 1; return }
    if (PS == 2) { PS = 1; if (open && x == "(") { PS = 3; VL = BD + 1; return } }
    if (PS == 1 && t == "i" && x == "pub" && !RID) { PS = 2; return }
    if (MS == 2) {
        MS = 0
        if (t == "p" && x == ";") { if (PP) pathmod_out(); else plainmod_out(); PP = 0; PS = 0; return }
        if (open && x == "{") {
            NCH++; CHD[NCH] = BD + 1
            if (PP) { CHE[NCH] = 1; CHV[NCH] = PPV; CHB[NCH] = PPB }
            else { CHE[NCH] = 0; CHV[NCH] = MN; CHB[NCH] = "" }
            PP = 0; PS = 0; return
        }
    }
    if (MS == 1) { MS = 0; if (t == "i") { MS = 2; MN = x; return } }
    if (t == "i" && x == "mod" && !RID) { MS = 1; ML = sl; return }
    PP = 0; PS = 0
}
function tok(t, x, sl, sc,    open, nd, nr, i, dt, k, e, r) {
    modtok(t, x, sl, sc)
    # A string that names rerun-if-changed= is a build directive for the outside input check,
    # read within its own quotes; so is one that names rerun-if-changed with blanks before
    # the =, whether Cargo trims the key or not. Cargo splits the output of a build script at
    # LF only and trims each line, so each line of the string text (SD: LF and tab kept, an
    # escaped CR or a byte that is not decoded as ?) is read on its own, after the blanks
    # and ? in front of it. A line is left out only when it names another directive
    # outright (rerun_key): cargo::warning=... rerun-if-changed=x is a warning, and
    # cargo::warning=x{}rerun-if-changed=x is not, since a format argument may print an LF
    # and a new prefix there ("\ncargo:"). Every other line that holds the key is read as
    # one, also one without the prefix or with a brace, whose format arguments may give it.
    # The key rerun-if-changed= is read where it first comes, as before blanks were allowed,
    # and each key with blanks on its own, so that one key does not hide the other.
    if (t == "s" && (SK == "plain" || SK == "raw") && (index(SD, "rerun-if-changed=") || match(SD, /rerun-if-changed[[:blank:]]+=/))) {
        SOLD = index(SD, "rerun-if-changed=") ? 1 : 0
        STX = SD; gsub(/\n/, "?", STX); gsub(/\t/, "?", STX)
        nd = split(SD, DL, "\n"); nr = 0
        for (i = 1; i <= nd; i++) {
            dt = DL[i]; sub(/^[ \t?\013\014]+/, "", dt)
            k = index(dt, "rerun-if-changed=")
            if (k && rerun_key(dt, k)) { rerun_out(sl, sc, substr(dt, k + 17)); nr++ }
            r = dt; e = 0
            while (match(r, /rerun-if-changed[[:blank:]]+=/)) {
                k = e + RSTART; e += RSTART + RLENGTH - 1; r = substr(dt, e + 1)
                if (rerun_key(dt, k)) { rerun_out(sl, sc, r); nr++ }
            }
        }
        if (nr == 0) rerun_out(sl, sc, "")
    }
    if (CS == 3) {
        if (t == "s" && (SK == "plain" || SK == "raw")) {
            if (SB != "") out("bad", CK, CD, CL, SB "\t" SV)
            else out("lit", CK, CD, CL, sl ":" sc "\t" SEL ":" SEC "\t" SV)
        } else {
            NP++; PL[NP] = CLEV; PK[NP] = CK; PD[NP] = CD; PN[NP] = CL; PSL[NP] = AL; PSC[NP] = AC
        }
        CS = 0
    }
    open = (t == "p" && (x == "(" || x == "[" || x == "{"))
    if (open) BD++
    else if (t == "p" && (x == ")" || x == "]" || x == "}")) {
        while (NP > 0 && PL[NP] == BD) {
            out("arg", PK[NP], PD[NP], PN[NP], span(PSL[NP], PSC[NP], sl, sc - 1))
            NP--
        }
        if (INDOC && BD == DOCBD && x == "]") INDOC = 0
        if (BD > 0) BD--
    }
    # A name that is not followed by ! and a delimiter is no call, but the token after it
    # can still start one: before!(include_str include_str!("x")) reads the second name.
    if (CS == 1 && t == "p" && x == "!") CS = 2
    else if (CS == 2 && open) { CS = 3; CLEV = BD; AL = sl; AC = sc + 1 }
    else {
        CS = 0
        if (t == "i" && (x == "include" || x == "include_str" || x == "include_bytes")) {
            CS = 1; CK = x; CD = INDOC; CL = sl
        }
    }
    if (DA == 1 || DA == 2) {
        if (DA == 1 && t == "p" && x == "!") DA = 2
        else if (open && x == "[") { DA = 3; ALEV = BD }
        else DA = 0
    } else if (DA == 3) DA = (t == "i" && x == "doc") ? 4 : 0
    else if (DA == 4) { if (t == "p" && x == "=") { INDOC = 1; DOCBD = ALEV } DA = 0 }
    if (DA == 0 && t == "p" && x == "#") DA = 1
}
function scan(    c, k, sl, sc, id, h) {
    ln = 1; cl = 1
    while (ln <= N) {
        k = wslen()
        if (k) { advn(k); continue }
        c = cur(); sl = ln; sc = cl
        if (c == "/" && peek(1) == "/") { out("cmt", "comment", INDOC, sl, sl ":" sc "\t" sl ":" LN[sl]); ln++; cl = 1; continue }
        if (c == "/" && peek(1) == "*") { if (!comment()) return; out("cmt", "comment", INDOC, sl, sl ":" sc "\t" ln ":" (cl - 1)); continue }
        if (c == "\"") { if (!plain(sl, sc, "plain")) return; continue }
        if (c == "\047") { quote(sl, sc); continue }
        if (idc(c)) {
            id = ident(); c = cur()
            if ((id == "r" || id == "br" || id == "cr") && (c == "\"" || c == "#")) {
                h = 0
                while (peek(h) == "#") h++
                if (peek(h) == "\"") { if (!raw(sl, sc, h, id == "r" ? "raw" : id)) return; continue }
                if (id == "r" && h == 1 && idc(peek(1))) { adv(); RID = 1; tok("i", ident(), sl, sc); RID = 0; continue }
            }
            if ((id == "b" || id == "c") && c == "\"") { if (!plain(sl, sc, id)) return; continue }
            if (id == "b" && c == "\047") { quote(sl, sc); continue }
            tok("i", id, sl, sc); continue
        }
        adv(); tok("p", c, sl, sc)
    }
    return 1
}
{ L[++N] = $0; LN[N] = length($0) }
END { NAME = ENVIRON["RS_NAME"]; if (scan()) out("read", "file", 0, 0, "") }
'

# Prints the Rust text of <file> without its comments, which the cmt records of
# RUST_SCAN_AWK give. A comment at the end of a line goes with the blanks before it, one
# with code after it becomes a space, and the line breaks inside one stay. A file whose
# tokens are not read to the end (a string or a comment left open) is printed as it is, so
# its comments count as content, and <label> is named on stderr. Returns 2 when the file
# cannot be read.
strip_comments() {  # <file> <label>
    local rec="$WORK/comments.rec" res="$WORK/comments.out"
    if RS_NAME=file LC_ALL=C awk "$RUST_SCAN_AWK" "$1" > "$rec" && grep -q '^read' "$rec" \
        && LC_ALL=C awk -F '\t' '
            NR == FNR {
                if ($1 != "cmt") next
                split($6, a, ":"); split($7, b, ":")
                for (i = a[1] + 0; i <= b[1] + 0; i++) {
                    k = ++C[i]
                    S[i, k] = (i == a[1] + 0) ? a[2] + 0 : 1
                    E[i, k] = (i == b[1] + 0) ? b[2] + 0 : -1
                }
                next
            }
            !(FNR in C) { print; next }
            {
                x = $0; cr = ""
                if (sub(/\r$/, "", x)) cr = "\r"
                n = length(x); o = ""; p = 1
                for (k = 1; k <= C[FNR]; k++) {
                    o = o substr(x, p, S[FNR, k] - p) " "
                    p = (E[FNR, k] < 0 || E[FNR, k] > n) ? n + 1 : E[FNR, k] + 1
                }
                x = substr(x, p)
                # Only blanks after the last comment: no string is open here.
                if (x ~ /^[ \t]*$/) { sub(/[ \t]+$/, "", o); x = "" }
                print o x cr
            }' "$rec" "$1" > "$res"; then
        cat "$res" || return 2
        return 0
    fi
    printf '[plugin-version] cannot read the comments of %s; its comment changes also ask for a bump.\n' "$2" >&2
    cat "$1" || return 2
}

# Whether the shipped sources of the side <label> (before or after) read the Rust file <path>
# with include_str! or include_bytes!, or may read it (text_reads): its text then ships,
# comments too. A file that they read through a link counts as read.
read_as_text() {  # <label> <path>
    local rc=0
    text_reads "$1"
    [ ! -s "$WORK/text.$1.opaque" ] || return 0
    grep -qxF -- "$2" "$WORK/text.$1.paths" || rc=$?
    [ "$rc" -le 1 ] || die "cannot search the files that are read as text ($1)."
    return "$rc"
}

# Lists what the shipped sources of every crate under SCAN_ROOT, changed or not, and of the
# path dependencies in EXTRA_ROOTS read with include_str! or include_bytes! on the side
# <label>: the paths of the literals in text.<label>.paths, with the files that links among
# them lead to (include_targets), and the calls that may read any Rust file in
# text.<label>.opaque (opaque_includes, and include_targets for a link that cannot be
# followed), the first of which is named on stderr. Tests, benches and examples are left
# out, as in crate_rust_records. Read once per side: the result files are kept, also from a command substitution. To keep the
# check fast, only files that hold the word include or a #[path] attribute are read, with
# the files their include! calls and #[path] modules open, which may lie outside these
# folders. A plain mod in any other file is not seen, so a file opened both by one and
# through #[path] is taken as a mod-rs file for the #[path] modules in its inline modules.
# Stops when git cannot search or a file cannot be read.
text_reads() {  # <label>
    local t="$WORK/text.$1" tree r f rc=0 specs=() rs=()
    # The tree is read through this git, which a hook may point at its own objects, so xgit
    # drops no variables here.
    local LOCAL_GIT_VARS=""
    [ ! -f "$t.done" ] || return 0
    if [ "$1" = before ]; then tree="$BEFORE_REV"; else tree="$AFTER_TREE"; fi
    specs=("$SCAN_ROOT/" ":(exclude,glob)$SCAN_ROOT/*/**/tests.rs" ":(exclude,glob)$SCAN_ROOT/*/**/tests/**" \
        ":(exclude,glob)$SCAN_ROOT/*/benches/**" ":(exclude,glob)$SCAN_ROOT/*/examples/**")
    for r in $EXTRA_ROOTS; do
        specs+=("$r/" ":(exclude,glob)$r/**/tests.rs" ":(exclude,glob)$r/**/tests/**" \
            ":(exclude,glob)$r/benches/**" ":(exclude,glob)$r/examples/**")
    done
    git grep -z -l -E -e include -e '#[[:space:]]*\[[[:space:]]*((r#)?path|/|$)' -e '(^|[[:space:]])#[[:space:]]*(/|$)' \
        "$tree" -- "${specs[@]}" > "$t.list" || rc=$?
    [ "$rc" -le 1 ] || die "cannot search the sources for files that are read as text ($1)."
    while IFS= read -r -d '' f; do
        f=${f#"$tree":}
        case "$f" in *.rs) rs+=("$f") ;; esac
    done < "$t.list"
    : > "$t.rec" || die "cannot write the work directory."
    if [ "${#rs[@]}" -gt 0 ]; then rust_records "$ROOT" "$tree" "" "$t.rec" 0 "${rs[@]}"; fi
    opaque_includes "$t.rec" > "$t.opaque" || die "cannot list the include paths that are no literal ($1)."
    include_targets "$ROOT" "$tree" "$t.rec" "$t.opaque" > "$t.paths" \
        || die "cannot list the files that are read as text ($1)."
    if [ -s "$t.opaque" ]; then
        printf '[plugin-version] cannot tell which file %s reads as text (%s); comment changes in Rust files also ask for a bump.\n' \
            "$(sed -n 1p "$t.opaque")" "$1" >&2
    fi
    : > "$t.done" || die "cannot write the work directory."
}

# The repository paths that the include_str! and include_bytes! calls with a string literal
# in the rust_records file <records> read, sorted, one "<path><tab><file> line <line>" per
# line, resolved against the file that holds the call. A call in a doc attribute is crate
# documentation and is left out, as is a path that is absolute or climbs above the
# repository root. A link in a path is not followed here (include_targets).
literal_includes() {  # <records>
    awk -F '\t' '
        $1 != "lit" || $4 != 0 || ($2 != "include_str" && $2 != "include_bytes") { next }
        {
            lit = $8
            if (lit == "" || substr(lit, 1, 1) == "/") next
            base = $3; sub(/[^\/]*$/, "", base)
            np = split(base lit, parts, "/"); top = 0; bad = 0
            for (j = 1; j <= np; j++) {
                if (parts[j] == "" || parts[j] == ".") continue
                if (parts[j] == "..") { if (top == 0) { bad = 1; break } top--; continue }
                stack[++top] = parts[j]
            }
            if (bad) next
            out = ""
            for (j = 1; j <= top; j++) out = out (j > 1 ? "/" : "") stack[j]
            print out "\t" $3 " line " $5
        }' "$1" | LC_ALL=C sort -u
}

# The paths of literal_includes for <records>, one per line, and for each that is a link of
# <src> at <commit>, or lies below one, also the file it leads to (tree_real_path), whatever
# the name of the link ends in: that file is what the call reads. A call whose link leads to
# no file of the tree, or cannot be followed to the end, is added to the file <opaque> like
# those of opaque_includes. A path that goes through no link is not looked up. Stops when
# git cannot read the tree.
include_targets() {  # <src> <commit> <records> <opaque>
    local t="$3.targets" tab p call q rc last=""
    tab=$(printf '\t')
    literal_includes "$3" > "$t.calls" || return 1
    [ -s "$t.calls" ] || return 0
    cut -f 1 "$t.calls" > "$t.paths" || return 1
    # A line break in a name becomes another byte: no include path holds one.
    xgit -C "$1" ls-tree -r -z --full-tree "$2" | LC_ALL=C tr '\n\000' '\001\n' > "$t.tree" \
        || die "cannot list the tree at ${2:0:8} in $1."
    LC_ALL=C awk '/^120000 / { sub(/^[^\t]*\t/, ""); print }' "$t.tree" > "$t.links" || return 1
    if [ -s "$t.links" ]; then
        LC_ALL=C awk -F '\t' '
            NR == FNR { LINK[$0] = 1; next }
            {
                n = split($1, part, "/"); up = ""
                for (i = 1; i <= n; i++) {
                    up = up (i > 1 ? "/" : "") part[i]
                    if (up in LINK) { print; next }
                }
            }' "$t.links" "$t.calls" > "$t.through" || return 1
        while IFS="$tab" read -r p call; do
            [ "$p" != "$last" ] || continue
            last=$p
            rc=0; q=$(tree_real_path "$1" "$2" "$p") || rc=$?
            case "$rc" in
                0) printf '%s\n' "$q" >> "$t.paths" || return 1 ;;
                1|3) printf '%s\n' "$call" >> "$4" || return 1 ;;
                *) exit 2 ;;  # tree_real_path has said why.
            esac
        done < "$t.through"
    fi
    LC_ALL=C sort -u "$t.paths"
}

# The include_str! and include_bytes! calls outside doc attributes in the rust_records file
# <records> whose path is not known and may name a Rust file, one "<file> line <line>" per
# line: the argument is no literal (a macro builds the path) or cannot be decoded. Left out
# is a concat!(...) whose last piece is a string literal without an escape that ends in an
# extension other than rs, as concat!("../lang/", $code, ".toml") of tasty-i18n: whatever
# comes before it, the file is no Rust file. An argument with a comment, or with // in a
# string, is not looked into and counts.
opaque_includes() {  # <records>
    LC_ALL=C awk -F '\t' '
        ($1 != "arg" && $1 != "bad") || $4 != 0 || ($2 != "include_str" && $2 != "include_bytes") { next }
        $1 == "arg" && $6 !~ /\/[\/*]/ && $6 ~ /^[ \r]*concat[ \r]*!/ {
            a = $6; sub(/[ \r]*,?[ \r]*$/, "", a)
            if (index(")]}", substr(a, length(a)))) {
                a = substr(a, 1, length(a) - 1); sub(/[ \r]*,?[ \r]*$/, "", a)
                if (a ~ /"[^"\\]*\.[A-Za-z0-9_]+"$/) {
                    a = substr(a, 1, length(a) - 1); sub(/^.*\./, "", a)
                    if (tolower(a) != "rs") next
                }
            }
        }
        { print $3 " line " $5 }' "$1"
}

# Runs RUST_SCAN_AWK on the Rust files <path>... of <src> at <commit> and on the files that
# their include! calls outside doc attributes and their #[path] modules open, also from
# those files, appending the records to <out>. A file is read from <root>/<path> when <root>
# is given and holds it as a regular file, otherwise from git: a <path> as git stores it,
# an opened file through open_tree_file (one read through a link adds the record "open
# include <name> 0 0 <target>"). Each reading (rust_pass, below) reads a file once; an
# include! path that is absolute or climbs above the repository root is not followed, nor
# one that git has not got. The literal paths of every include kind with a .. step (of a
# doc attribute only when <docs> is 1) and the #[path] candidates go through
# check_link_steps. An include! path is resolved from the file that holds the call, as
# include! names it (a link, not its target). The files of a #[path] module are those pathmod_candidates gives, each with the
# record "cand path <file> 0 <line> <candidate as joined>" (pathmod_take). A #[path] that
# cannot be decoded stops the check.
# Whether a file is a mod-rs file depends on the ways the files read open it, so the files
# are read again (rust_pass) until the ways agree with what the reading took: a file is
# taken as a mod-rs file only when it is mod.rs, or a file read opens it through #[path]
# and none opens it as a plain module (plainmod_marks). A file that stops being taken so
# is never taken so again, so the reading ends. The stops of a reading on what the tree
# holds (tree_stop) count only for the reading that agrees: the files of another one may
# be no module at all.
rust_records() {  # <src> <commit> <root> <out> <docs> <path>...
    local src="$1" c="$2" root="$3" out="$4" docs="$5" queue=() i first seen nl tab rs
    local pmonly pinned pway oway oname asked f used now changed
    shift 5
    nl='
'
    tab=$(printf '\t')
    rs=$(printf '\036')
    pmonly=$nl
    pinned=$nl
    while :; do
        rust_pass "$@"
        changed=0
        while IFS="$tab" read -r f used; do
            [ -n "$f" ] || continue
            now=0
            case "$f" in mod.rs|*/mod.rs) now=1 ;; *) if pm_only "$f"; then now=1; fi ;; esac
            [ "$now" = "$used" ] && continue
            changed=1
            [ "$used" = 1 ] && pinned="$pinned$f$nl"
        done <<EOF5
$asked
EOF5
        [ "$changed" = 1 ] || break
        pmonly=$nl
        while IFS= read -r f; do
            if [ -n "$f" ] && pm_only "$f"; then pmonly="$pmonly$f$nl"; fi
        done <<EOF6
$pway
EOF6
    done
    if [ -s "$out.err" ]; then
        head -n 1 "$out.err" >&2
        exit 2
    fi
    cat "$out.try" >> "$out" || die "cannot write the work directory."
}

# Whether <file> is taken as a mod-rs file after the reading of rust_pass (whose variables it
# uses): opened through #[path], not as a plain module, and never dropped from that before.
pm_only() {  # <file>
    local stem=${1##*/}
    stem=${stem%.rs}
    case "$pway" in *"$nl$1$nl"*) ;; *) return 1 ;; esac
    case "$oway$pinned" in *"$nl$1$nl"*) return 1 ;; esac
    case "$oname" in *"$nl$stem$nl"*) return 1 ;; esac
    return 0
}

# One reading of the files for rust_records (whose variables it uses), with the files in
# pmonly taken as mod-rs files: the records go to <out>.try, the stops on what the tree holds
# to <out>.err, the files opened through #[path] to pway, as a plain module to oway (or by
# name only to oname), and each file whose #[path] modules lie inside inline modules, with
# the mod-rs value taken for it, to asked.
rust_pass() {  # <path>...
    local f p q l ch modrs bad needs
    queue=(); i=0; first=$#; seen=$nl; pway=$nl; oway=$nl; oname=$nl; asked=""
    for f in "$@"; do queue+=("$f"); seen="$seen$f$nl"; done
    : > "$out.try" || die "cannot write the work directory."
    : > "$out.err" || die "cannot write the work directory."
    while [ "$i" -lt "${#queue[@]}" ]; do
        f=${queue[$i]}; i=$((i + 1))
        if [ -n "$root" ] && [ -f "$root/$f" ] && [ ! -L "$root/$f" ]; then
            cp "$root/$f" "$out.src" || die "cannot copy $f."
        elif [ "$i" -le "$first" ]; then
            xgit -C "$src" show "$c:$f" > "$out.src" || die "cannot read $f at ${c:0:8} in $src."
        else
            tree_soft open_tree_at "$src" "$c" "$f" "$out.src" || continue
            # Through a link: the file read, for a caller that asks what was opened.
            if [ "$SOFT_OUT" != "$f" ]; then
                printf 'open\tinclude\t%s\t0\t0\t%s\n' "$f" "$SOFT_OUT" >> "$out.try" \
                    || die "cannot write the work directory."
            fi
        fi
        RS_NAME="$f" LC_ALL=C awk "$RUST_SCAN_AWK" "$out.src" > "$out.one" \
            || die "cannot read the Rust tokens of $f at ${c:0:8}."
        cat "$out.one" >> "$out.try" || die "cannot write the work directory."
        # Every literal path with a .. step, of any include kind, is checked here once, before
        # a caller folds it, the calls in doc attributes only for a caller that reads them.
        # The list is a file, so an awk that fails stops the check instead of reading as no
        # such path.
        awk -F '\t' -v docs="$docs" '$1 == "lit" && (docs == 1 || $4 == 0) && index($8, "..") && substr($8, 1, 1) != "/" { print $8 "\t" $3 }' \
            "$out.one" > "$out.steps" || die "cannot list the include paths of $f at ${c:0:8}."
        while IFS="$tab" read -r p q; do
            tree_soft check_link_steps "$src" "$c" "$(dirname "$q")/$p" "$q"
        done < "$out.steps"
        awk -F '\t' '$1 == "lit" && $2 == "include" && $4 == 0 { print $8 }' "$out.one" > "$out.next" \
            || die "cannot list the include! paths of $f at ${c:0:8}."
        while IFS= read -r p; do
            case "$p" in ""|/*) continue ;; esac
            q=$(norm_path "$(dirname "$f")/$p")
            [ -n "$q" ] || continue
            case "$seen" in *"$nl$q$nl"*) continue ;; esac
            seen="$seen$q$nl"; queue+=("$q")
        done < "$out.next"
        awk -F '\t' '$1 == "plainmod" { print $6 "\036" $7 "\036" $8 }' "$out.one" > "$out.plain" \
            || die "cannot list the modules of $f at ${c:0:8}."
        while IFS="$rs" read -r p ch bad; do
            if [ "$bad" = 1 ]; then oname="$oname$p$nl"; continue; fi
            plainmod_marks "$f" "$p" "$ch" > "$out.marks" || die "cannot resolve the modules of $f."
            while IFS= read -r q; do
                [ -n "$q" ] && oway="$oway$q$nl"
            done < "$out.marks"
        done < "$out.plain"
        bad=$(awk -F '\t' '$1 == "bad" && $2 == "path" { print $5 " (" $6 ")"; exit }' "$out.one") \
            || die "cannot look for the #[path] attributes that cannot be read in $f at ${c:0:8}."
        if [ -n "$bad" ]; then
            printf 'undecidable: cannot read the #[path] of a module in %s line %s; judge the plugin versions by hand.\n' "$f" "$bad" >> "$out.err" \
                || die "cannot write the work directory."
            continue
        fi
        awk -F '\t' '$1 == "pathmod" { print $5 "\036" $8 "\036" $9 }' "$out.one" > "$out.mods" \
            || die "cannot list the #[path] modules of $f at ${c:0:8}."
        [ -s "$out.mods" ] || continue
        modrs=0
        case "$f" in mod.rs|*/mod.rs) modrs=1 ;; *) case "$pmonly" in *"$nl$f$nl"*) modrs=1 ;; esac ;; esac
        needs=0
        while IFS="$rs" read -r l p ch; do
            [ -z "$ch" ] || needs=1
            pathmod_candidates "$f" "$modrs" "$p" "$ch" > "$out.cands" \
                || die "cannot resolve the #[path] module of $f line $l."
            while IFS= read -r q; do
                pathmod_take "$f" "$l" "$q"
            done < "$out.cands"
        done < "$out.mods"
        [ "$needs" = 0 ] || asked="$asked$f$tab$modrs$nl"
    done
}

# Runs <command>... in a subshell with TREE_SOFT set, for rust_pass (whose variables it
# uses): a stop on what the tree holds (tree_stop) goes to <out>.err and returns 3, any
# other stop stops the check. The output of the command is in SOFT_OUT.
SOFT_OUT=""
tree_soft() {  # <command>...
    local rc=0
    SOFT_OUT=$(TREE_SOFT=1; "$@" 2> "$out.err1") || rc=$?
    case "$rc" in
        0|1) return "$rc" ;;
        3) cat "$out.err1" >> "$out.err" || die "cannot write the work directory."
            return 3 ;;
    esac
    cat "$out.err1" >&2
    exit 2
}

# open_tree_file that prints the path it read, run through tree_soft.
# shellcheck disable=SC2329
open_tree_at() {  # <src> <commit> <path> <out>
    open_tree_file "$@" && printf '%s' "$OPEN_TREE_PATH"
}

# The files that a plain module <name> (mod <name>; without #[path]) of <file> may be, one
# per line, folded, for a mod-rs file and any other: inside inline modules (<chain>) the
# file <name>.rs at each place pathmod_candidates gives, whose levels a plain module shares;
# without them <name>.rs from the directory of <file> and from the directory named after
# its stem, where a #[path] reads from the directory alone. A file a plain module opens is
# no mod-rs file.
plainmod_marks() {  # <file> <name> <chain>
    local dir stem q
    if [ -n "$3" ]; then
        pathmod_candidates "$1" 0 "$2.rs" "$3" > "$out.pmc" || return 1
        while IFS= read -r q; do norm_path "$q"; done < "$out.pmc"
        return 0
    fi
    dir=$(dirname "$1")
    stem=$(basename "$1"); stem=${stem%.*}
    norm_path "$(repo_path "$dir" "$2.rs")"
    norm_path "$(repo_path "$(repo_path "$dir" "$stem")" "$2.rs")"
}

# One candidate <cand> of a #[path] module of <file> line <line>, for rust_pass (whose
# variables it uses): the cand record, the link steps, the way it is opened, and the queue.
pathmod_take() {  # <file> <line> <cand>
    local q
    printf 'cand\tpath\t%s\t0\t%s\t%s\n' "$1" "$2" "$3" >> "$out.try" \
        || die "cannot write the work directory."
    tree_soft check_link_steps "$src" "$c" "$3" "$1"
    q=$(norm_path "$3")
    [ -n "$q" ] || return 0
    case "$pway" in *"$nl$q$nl"*) ;; *) pway="$pway$q$nl" ;; esac
    case "$seen" in *"$nl$q$nl"*) return 0 ;; esac
    seen="$seen$q$nl"; queue+=("$q")
}

# The files that a module declared in <file> with #[path = <path>] may be, one per line, as
# joined (not folded), after the Rust Reference, "The path attribute": without inline
# modules around it, <path> from the directory of <file>. Inside inline modules (<chain>, as
# RUST_SCAN_AWK writes it), a mod-rs file (<mod-rs> 1, as rust_records takes it) adds each
# level to its directory, its #[path] or its name; any other file adds them below a
# directory named after its stem, unless the outermost level has a #[path], which starts
# from the directory of <file>. A file that may be either (a crate root is not told apart)
# gives both.
pathmod_candidates() {  # <file> <mod-rs> <path> <chain>
    local dir stem part base i parts=() us
    dir=$(dirname "$1")
    if [ -z "$4" ]; then repo_path "$dir" "$3"; echo; return 0; fi
    us=$(printf '\037')
    IFS="$us" read -r -a parts <<<"$4"
    base=$dir
    for part in "${parts[@]}"; do base=$(repo_path "$base" "${part#?}"); done
    repo_path "$base" "$3"; echo
    [ "$2" = 1 ] && return 0
    stem=$(basename "$1"); stem=${stem%.*}
    base=""
    for i in "${!parts[@]}"; do
        part=${parts[$i]}
        if [ "$i" = 0 ]; then
            case "$part" in e*) base=$(repo_path "$dir" "${part#?}") ;; *) base=$(repo_path "$(repo_path "$dir" "$stem")" "${part#?}") ;; esac
        else
            base=$(repo_path "$base" "${part#?}")
        fi
    done
    repo_path "$base" "$3"; echo
}

# The rust_records of the Rust files of package <dir> of <src> at <commit> that hold the word
# include, rerun-if-changed, path, mod or concat (a file that declares a module tells how it opens
# it), outside its tests, benches and examples (the files that pin_check_outside_inputs
# reads), with the files their include! calls and #[path] modules open, into the file
# CRATE_RECORDS. The result of the last arguments is kept. Stops when git cannot list the
# files.
CRATE_KEY=""; CRATE_SEQ=0; CRATE_RECORDS=""; OPEN_TREE_PATH=""
crate_rust_records() {  # <src> <commit> <dir>
    local f rs=() rc=0
    [ "$CRATE_KEY" = "$1 $2 $3" ] && return 0
    CRATE_SEQ=$((CRATE_SEQ + 1)); CRATE_RECORDS="$WORK/crate-rust.$CRATE_SEQ"
    xgit -C "$1" grep -z -l -F -e include -e rerun-if-changed -e path -e mod -e concat "$2" -- \
        "$3" ":(exclude)$3/tests" ":(exclude)$3/**/tests.rs" ":(exclude)$3/**/tests/**" \
        ":(exclude)$3/benches" ":(exclude)$3/examples" > "$CRATE_RECORDS.list" || rc=$?
    [ "$rc" -le 1 ] || die "cannot list the Rust files of $3 at ${2:0:8} in $1."
    while IFS= read -r -d '' f; do
        f=${f#"$2":}
        case "$f" in *.rs) rs+=("$f") ;; esac
    done < "$CRATE_RECORDS.list"
    : > "$CRATE_RECORDS" || die "cannot write the work directory."
    if [ "${#rs[@]}" -gt 0 ]; then rust_records "$1" "$2" "" "$CRATE_RECORDS" 1 "${rs[@]}"; fi
    CRATE_KEY="$1 $2 $3"
}

# The repository paths that the Rust files under <root> (the shipped sources of a crate of
# <src> at <commit>) read with include_str! or include_bytes! and a string literal, one per
# line, resolved against the file that holds the call. The files are read as tokens
# (RUST_SCAN_AWK, rust_records), with the files that their include! calls and #[path]
# modules open, which are read from git when <root> has not got them. A path that goes
# through a link gives the file it leads to at <commit> too (include_targets). A
# literal path that cannot be decoded stops the check, as does a failure to list or search
# the files. A path built by a macro is not resolved: the calls whose path may name a Rust
# file are added to the file <opaque> (opaque_includes), as are those whose link cannot be
# followed.
include_paths() {  # <root> <src> <commit> <opaque>
    local root="$1" rec="$WORK/include-paths" rs=() f bad
    [ -d "$root" ] || return 0
    # A list that cannot be made stops the check: an empty list would read as no includes.
    # grep -l returns 1 for files without the word, which is no failure.
    (cd "$root" && find . -name '*.rs' -type f -print0) > "$rec.all" \
        || die "cannot list the Rust files of $root."
    : > "$rec.files" || die "cannot write the work directory."
    if [ -s "$rec.all" ]; then
        (cd "$root" && xargs -0 sh -c '[ "$#" -gt 0 ] || exit 0; grep -l --null -e include -e path -e mod -- "$@"; [ "$?" -le 1 ]' sh) \
            < "$rec.all" > "$rec.files" || die "cannot search the Rust files of $root."
    fi
    while IFS= read -r -d '' f; do rs+=("${f#./}"); done < "$rec.files"
    : > "$rec" || die "cannot write the work directory."
    [ "${#rs[@]}" -gt 0 ] || return 0
    rust_records "$2" "$3" "$root" "$rec" 0 "${rs[@]}"
    bad=$(awk -F '\t' '$1 == "bad" && $4 == 0 { print $3 " line " $5 " (" $6 ")"; exit }' "$rec") \
        || die "cannot look for the include paths that cannot be read in $root."
    [ -z "$bad" ] || die "cannot read the path of an include in $bad; judge the plugin versions by hand."
    opaque_includes "$rec" >> "$4" || die "cannot list the include paths that are no literal in $root."
    include_targets "$2" "$3" "$rec" "$4"
}

# Copies the Rust files of the crate in <dir> at <commit> outside its tests/, benches/ and
# examples/ (Cargo targets that no plugin binary holds) from the extracted tree <raw> to
# <out>, and from git those that git archive left out (export-ignore), a link by the file it
# leads to (open_tree_file): the sources whose includes are read.
shipped_sources() {  # <src> <commit> <dir> <raw> <out>
    local f t
    mkdir -p "$5" || die "cannot create the work directory."
    t="$5.list"
    xgit -C "$1" ls-tree -r -z --name-only "$2" -- "$3" > "$t" \
        || die "cannot list the files of $3 at ${2:0:8}."
    while IFS= read -r -d '' f; do
        case "$f" in *.rs) ;; *) continue ;; esac
        case "$f" in
            "$(repo_path "$3" tests)"/*|"$(repo_path "$3" benches)"/*|"$(repo_path "$3" examples)"/*) continue ;;
        esac
        mkdir -p "$(dirname "$5/$f")" || die "cannot create the work directory."
        if [ -f "$4/$f" ]; then
            cp "$4/$f" "$5/$f" || die "cannot copy $f."
        else
            # Through a link, as rustc reads it: git show of a link gives its target path.
            # A link to nothing in the tree leaves no file.
            open_tree_file "$1" "$2" "$f" "$5/$f" || true
        fi
    done < "$t"
}

# Whether package <name> in <dir> ships other content at <new> than at <old>. Sets PIN_FILES
# to the changed paths. Tests, benches, examples and Markdown are left out, except a file
# that shipped code reads with include_str! or include_bytes! (include_paths, of the code
# that the judge keeps). Such a file is content as git stores it (pin_entry), also a Rust
# file: its bytes are what ships, so it is not formatted or judged as code. When the crate has
# a call on either side whose path a macro builds and that may name a Rust file
# (opaque_includes), or whose link cannot be followed (include_targets), its Rust files are
# compared with their comments. Both commits are
# extracted with git archive, which decides which files there are, and their files are put
# back to what git stores (restore_blobs) before the judge, the include lists and pin_sum
# read them. Stops when git cannot list the changed paths or their tree entries.
PIN_SEQ=0
pin_package_changed() {  # <src> <old> <new> <dir> <name> <edition>
    local src="$1" old="$2" new="$3" dir="$4" name="$5" ed="$6" paths=("$4") e f
    local present side k raw cooked has_rs=0 a b c hit bytes comments=0
    PIN_FILES=""
    for e in $(extra_inputs_of "$name" use); do paths+=("${e%/}"); done
    local diffs=() cands=()
    PIN_SEQ=$((PIN_SEQ + 1))
    k="pin.$PIN_SEQ"
    # Into a file first: a list that git cannot give is undecidable, not an empty list.
    xgit -C "$src" diff -z --name-only "$old" "$new" -- "${paths[@]}" > "$WORK/$k.diff" \
        || die "cannot list the paths of $name that changed between ${old:0:8} and ${new:0:8}."
    # NUL separated: the paths as they are, not quoted as git prints names outside ASCII.
    while IFS= read -r -d '' f; do
        [ -n "$f" ] || continue
        case "$f" in
            # Kept apart: compared only when shipped code includes it (below).
            "$(repo_path "$dir" tests)"/*|"$(repo_path "$dir" benches)"/*|"$(repo_path "$dir" examples)"/*|*.md)
                cands+=("$f"); continue ;;
        esac
        diffs+=("$f")
        case "$f" in *.rs) has_rs=1 ;; esac
    done < "$WORK/$k.diff"
    # Arrays are guarded by their length: bash 3.2 stops on an empty "${a[@]}" under set -u.
    [ "${#diffs[@]}" -gt 0 ] || [ "${#cands[@]}" -gt 0 ] || return 1
    for side in old new; do
        if [ "$side" = old ]; then c="$old"; else c="$new"; fi
        raw="$WORK/$k.$side.raw"; cooked="$WORK/$k.$side.cooked"
        mkdir -p "$raw" "$cooked" || die "cannot create the work directory."
        present=()
        for f in "${paths[@]}"; do
            # The crate at the root of its repository is the tree itself: <commit>:. does not read.
            if [ "$f" = . ]; then
                xgit -C "$src" cat-file -e "$c^{tree}" 2>/dev/null && present+=("$f")
            else
                xgit -C "$src" cat-file -e "$c:$f" 2>/dev/null && present+=("$f")
            fi
        done
        if [ "${#present[@]}" -gt 0 ]; then
            xgit -C "$src" archive --format=tar "$c" -- "${present[@]}" | tar -x -C "$raw" \
                || die "cannot extract $name at ${c:0:8}."
            # Cargo builds from what git stores: the judge and the comparison read that.
            restore_blobs "$src" "$c" "$raw" "${present[@]}"
        fi
        if [ "$has_rs" = 1 ] && [ -n "$STRIP_BIN" ] && [ -d "$raw/$dir" ]; then
            "$STRIP_BIN" --blank-test-only-files "$cooked" "$raw" "$dir" >/dev/null \
                || die "the test-only code remover failed ($name at ${c:0:8})."
        fi
    done
    if [ "${#cands[@]}" -gt 0 ] || [ "$has_rs" = 1 ]; then
        # The includes of the shipped sources of either side, as they are first. Only when one
        # of them names a left-out path or a changed Rust file is the judge run, on those
        # sources alone: it reads every file it is given, and a test fixture need not be
        # valid Rust or UTF-8.
        : > "$WORK/$k.included"
        : > "$WORK/$k.opaque"
        for side in old new; do
            if [ "$side" = old ]; then c="$old"; else c="$new"; fi
            shipped_sources "$src" "$c" "$dir" "$WORK/$k.$side.raw" "$WORK/$k.$side.ship"
            include_paths "$WORK/$k.$side.ship" "$src" "$c" "$WORK/$k.opaque" >> "$WORK/$k.included" \
                || die "cannot read the includes of $name at ${c:0:8}."
        done
        hit=0
        for f in ${cands[@]+"${cands[@]}"} ${diffs[@]+"${diffs[@]}"}; do
            case "$f" in "$(repo_path "$dir" tests)"/*|"$(repo_path "$dir" benches)"/*|"$(repo_path "$dir" examples)"/*|*.md|*.rs) ;; *) continue ;; esac
            if grep -qxF -- "$f" "$WORK/$k.included"; then hit=1; break; fi
        done
        if [ "$hit" = 1 ] && [ -n "$STRIP_BIN" ]; then
            : > "$WORK/$k.included"
            : > "$WORK/$k.opaque"
            for side in old new; do
                if [ "$side" = old ]; then c="$old"; else c="$new"; fi
                [ -d "$WORK/$k.$side.ship/$dir" ] || continue
                "$STRIP_BIN" --blank-test-only-files "$WORK/$k.$side.shipcooked" "$WORK/$k.$side.ship" "$dir" >/dev/null \
                    || die "the test-only code remover failed ($name at ${c:0:8})."
                include_paths "$WORK/$k.$side.shipcooked" "$src" "$c" "$WORK/$k.opaque" >> "$WORK/$k.included" \
                    || die "cannot read the includes of $name at ${c:0:8}."
            done
        fi
        if [ "$hit" = 1 ] && [ "${#cands[@]}" -gt 0 ]; then
            for f in "${cands[@]}"; do
                if grep -qxF -- "$f" "$WORK/$k.included"; then diffs+=("$f"); fi
            done
        fi
        [ ! -s "$WORK/$k.opaque" ] || comments=1
    fi
    [ "${#diffs[@]}" -gt 0 ] || return 1
    for f in "${diffs[@]}"; do
        # A submodule (git archive writes an empty directory for it) and a link without its
        # target (an export-ignore target, say) have no content to compare here, so a changed
        # one counts as changed.
        if [ -d "$WORK/$k.old.raw/$f" ] || [ -d "$WORK/$k.new.raw/$f" ] \
            || { [ -L "$WORK/$k.old.raw/$f" ] && [ ! -e "$WORK/$k.old.raw/$f" ]; } \
            || { [ -L "$WORK/$k.new.raw/$f" ] && [ ! -e "$WORK/$k.new.raw/$f" ]; }; then
            PIN_FILES="$PIN_FILES $f"
            continue
        fi
        # git archive leaves out export-ignore paths that Cargo still builds with: a changed
        # path that neither extracted copy has counts as changed.
        if [ ! -e "$WORK/$k.old.raw/$f" ] && [ ! -L "$WORK/$k.old.raw/$f" ] \
            && [ ! -e "$WORK/$k.new.raw/$f" ] && [ ! -L "$WORK/$k.new.raw/$f" ]; then
            PIN_FILES="$PIN_FILES $f"
            continue
        fi
        # A Rust file that shipped code reads as text is compared as bytes, as is every file
        # but Rust code and the manifest. Each value is read in this shell and checked: a
        # failure inside a command substitution would leave two equal empty values.
        bytes=1
        case "$f" in
            *.rs) { [ -f "$WORK/$k.included" ] && grep -qxF -- "$f" "$WORK/$k.included"; } || bytes=0 ;;
            "$(repo_path "$dir" Cargo.toml)") bytes=0 ;;
        esac
        if [ "$bytes" = 0 ]; then
            a=$(pin_sum "$WORK/$k.old.raw" "$WORK/$k.old.cooked" "$f" "$dir" "$ed" "$src" "$old" "$comments") \
                || die "cannot compare $f of $name at ${old:0:8}."
            b=$(pin_sum "$WORK/$k.new.raw" "$WORK/$k.new.cooked" "$f" "$dir" "$ed" "$src" "$new" "$comments") \
                || die "cannot compare $f of $name at ${new:0:8}."
        else
            pin_entry "$src" "$old" "$WORK/$k.old.raw" "$f" \
                || die "cannot read the tree entry of $f at ${old:0:8} ($name)."
            a=$PIN_ENTRY
            pin_entry "$src" "$new" "$WORK/$k.new.raw" "$f" \
                || die "cannot read the tree entry of $f at ${new:0:8} ($name)."
            b=$PIN_ENTRY
        fi
        [ "$a" = "$b" ] || PIN_FILES="$PIN_FILES $f"
    done
    [ -n "$PIN_FILES" ]
}

# Whether the inherited sources of the tasty root Cargo.toml differ between two commits:
# [workspace.dependencies] and [workspace.package] with their subtables, and the keys
# dependencies and package of [workspace], dotted or as inline tables (or the same keys under
# workspace. at the top). An inline table is one record, so a change of any of its fields is
# a change. The manifest is read as TOML keys (toml_lines_body with TOML_MULTI=1). A comment
# does not count, nor do the blanks at the ends of a line that no multi-line string spans.
# Spacing inside a line is kept, and so are the lines after the first that a multi-line
# string spans, with their blanks (also those after its closing delimiter, up to a comment),
# which errs toward a bump or a stop; the line that opens the string loses its leading
# blanks, which come before its key. Only matters to a crate that inherits from them. Stops
# when a record that cannot be read could be in those sources, or when a multi-line value
# in them changed; a multi-line string elsewhere, or one in them that did not change, is
# passed over. A root manifest that git cannot look up or read stops it too.
pin_root_inherited_changed() {  # <src> <old> <new>
    local c bad rc
    for c in "$2" "$3"; do
        # No root manifest reads as empty; a lookup or a read that git cannot do stops.
        rc=0; tree_entry "$1" "$c" Cargo.toml || rc=$?
        [ "$rc" -le 1 ] || die "cannot read the tree entry of Cargo.toml at ${c:0:8} in $1."
        : > "$WORK/root-inherit.$c.toml" || die "cannot write the work directory."
        if [ "$rc" = 0 ]; then
            xgit -C "$1" show "$c:Cargo.toml" > "$WORK/root-inherit.$c.toml" \
                || die "cannot read the root Cargo.toml of $1 at ${c:0:8}."
        fi
        TOML_MULTI=1 toml_lines_body < "$WORK/root-inherit.$c.toml" \
            > "$WORK/root-inherit.$c.lines" || die "cannot read the root Cargo.toml of $1 at ${c:0:8}."
        awk -F '\t' "$TOML_KEY_AWK"'
            function source(sec, line,    n, e, m) {
                n = split_key(sec, sp)
                if (n >= 2 && sp[1] == "workspace" && (sp[2] == "dependencies" || sp[2] == "package")) return 1
                e = eq_at(line); if (!e) return 0
                m = split_key(substr(line, 1, e - 1), kp)
                if (sec != "" && n == 1 && sp[1] == "workspace") return m >= 1 && (kp[1] == "dependencies" || kp[1] == "package")
                if (sec == "") return m >= 2 && kp[1] == "workspace" && (kp[2] == "dependencies" || kp[2] == "package")
                return 0
            }
            $1 == "<unreadable>" {
                # Where the record is: its table, unless the table name itself is not read.
                n = split_key($2, sp)
                if ($3 ~ /^line [0-9]+, a backslash escape in a table name/ || $3 !~ /^line / \
                    || (n >= 2 && sp[1] == "workspace" && (sp[2] == "dependencies" || sp[2] == "package")) \
                    || (n == 1 && sp[1] == "workspace") || $2 == "") print "<bad>\t" $3
                next
            }
            {
                line = substr($0, length($1) + 2)
                m = (substr(line, 1, 8) == "<multi> ")
                if (m) line = substr(line, 9)
                if (source($1, line)) { n = split_key($1, sp); print (m ? "<multi>" : "<plain>") "\t" join_parts(sp, 1, n) "\t" line }
            }' "$WORK/root-inherit.$c.lines" | sort > "$WORK/root-inherit.$c" \
            || die "cannot read the root Cargo.toml of $1 at ${c:0:8}."
        bad=$(awk -F '\t' '$1 == "<bad>" { print "    " $2 }' "$WORK/root-inherit.$c")
        [ -z "$bad" ] || die "cannot read the inherited sections of the root Cargo.toml of $1 at ${c:0:8}; judge the plugin versions by hand:
$bad"
    done
    cmp -s "$WORK/root-inherit.$2" "$WORK/root-inherit.$3" && return 1
    if comm -3 "$WORK/root-inherit.$2" "$WORK/root-inherit.$3" | first_field | grep -q '^<multi>$'; then
        die "a multi-line string in the inherited sections of the root Cargo.toml of $1 changed between ${2:0:8} and ${3:0:8}, which is not read; judge the plugin versions by hand."
    fi
    return 0
}

# Whether the manifest of <dir> inherits something other than lints from the workspace. The
# manifest is read as TOML records (toml_lines_body with TOML_MULTI=1): a key whose last part
# is workspace with the value true, or an inline table whose field workspace is true, outside
# the lints table. A record that cannot be read counts as an inheritance, so that
# pin_root_inherited_changed decides; text inside a string is no key.
pin_inherits() {  # <src> <commit> <dir>
    xgit -C "$1" show "$2:$(repo_path "$3" Cargo.toml)" | TOML_MULTI=1 toml_lines_body \
        | awk -F '\t' "$TOML_KEY_AWK"'
        $1 == "<unreadable>" { found = 1; next }
        {
            line = substr($0, length($1) + 2)
            if (substr(line, 1, 8) == "<multi> ") line = substr(line, 9)
            e = eq_at(line); if (!e) next
            n = ($1 == "") ? 0 : split_key($1, sp)
            m = split_key(substr(line, 1, e - 1), kp)
            if ((n >= 1 ? sp[1] : kp[1]) == "lints") next
            v = trim(substr(line, e + 1))
            if (kp[m] == "workspace" && v == "true") found = 1
            else if (substr(v, 1, 1) == "{") { w = field_value(v, "workspace"); if (w == "true" || w == "<bad>") found = 1 }
        }
        END { exit found ? 0 : 1 }'
}

# One summary line per changed crate and the plugins it reaches, for the messages.
PIN_SUMMARY=""

judge_pin_moves() {
    local before_lock="$BEFORE_REV:Cargo.lock" after_lock key url old new name side versions
    local dirs_old dirs_new d_old d_new rc reason vb va label plugins p e_new
    local kind ver sha from
    exists_at "$before_lock" || die "cannot read Cargo.lock at $BEFORE_REV."
    exists_at "$(after_ref Cargo.lock)" \
        || die "cannot read Cargo.lock at ${AFTER_PREFIX:-the index}."
    after_lock=$(after_ref Cargo.lock)
    lock_rows "$before_lock" > "$WORK/lock.before" || die "cannot read Cargo.lock at $BEFORE_REV."
    lock_rows "$after_lock" > "$WORK/lock.after" || die "cannot read Cargo.lock at ${AFTER_PREFIX:-the index}."
    # Pair by name and URL, ignoring the reference query and commit fragment. A new
    # URL at a previously locked commit of the same name is no move. Otherwise the
    # package is new at that URL, so there is no old commit to read there.
    # Report a change from one URL to another only for a unique replacement.
    # Each move carries the URL, old and new commits, name and both lock versions.
    : > "$WORK/pin.dups" || die "cannot write the work directory."
    : > "$WORK/pin.relocated" || die "cannot write the work directory."
    DUPS="$WORK/pin.dups" RELOCATED="$WORK/pin.relocated" awk -F '\t' '
        BEGIN { OFS = "\t" }
        $3 ~ /^git\+/ {
            url = $3; sub(/^git\+/, "", url); sub(/[?#].*$/, "", url)
            sha = $3; sub(/^.*#/, "", sha)
            side = FILENAME == ARGV[1] ? "before" : "after"
            row = side OFS $1 OFS url
            if (++count[row] == 2) duplicate[++n] = row
            versions[row] = versions[row] (count[row] == 1 ? "" : ", ") $2

            key = $1 SUBSEP url
            if (side == "before") {
                if (!listed[$1, sha, url]++) {
                    urls = same[$1, sha]
                    same[$1, sha] = urls (urls == "" ? "" : OFS) url
                }
                old[key] = sha
                version[key] = $2
                next
            }
            after[key] = 1
            if (key in old) {
                if (old[key] != sha) print url, old[key], sha, $1, version[key], $2
            } else if (!(($1, sha) in same)) {
                print url, "-", sha, $1, "<none>", $2
            } else {
                candidate[++nc] = $1 OFS $2 OFS sha OFS url
                newcount[$1, sha]++
            }
        }
        END {
            for (i = 1; i <= n; i++)
                print duplicate[i], versions[duplicate[i]] > ENVIRON["DUPS"]

            for (i = 1; i <= nc; i++) {
                split(candidate[i], fields, OFS)
                name = fields[1]; sha = fields[3]
                urls = same[name, sha]
                total = split(urls, before, OFS)
                gone = 0
                for (j = 1; j <= total; j++) {
                    if ((name, before[j]) in after) continue
                    from = before[j]
                    gone++
                }
                if (gone == 1 && newcount[name, sha] == 1)
                    print "moved", candidate[i], from > ENVIRON["RELOCATED"]
                else {
                    gsub(OFS, ", ", urls)
                    print "same", candidate[i], urls > ENVIRON["RELOCATED"]
                }
            }
        }' "$WORK/lock.before" "$WORK/lock.after" | sort > "$WORK/pin.moves" \
        || die "cannot compare the git sources in Cargo.lock."

    # With several references at one URL, even the pairing is ambiguous. Check
    # the name alone for scope, including when neither commit appears to move.
    while IFS=$'\t' read -r side name url versions; do
        plugins_linking "$name"
        [ -z "$LINKED" ] || die "Cargo.lock ($side) locks $name from $url more than once (versions: $versions); judge the plugin versions by hand."
    done < "$WORK/pin.dups"

    sort -o "$WORK/pin.relocated" "$WORK/pin.relocated" || die "cannot sort the git source changes."
    while IFS=$'\t' read -r kind name ver sha url from; do
        plugins_linking_source "$name" "$url"
        [ -n "$LINKED" ] || continue
        if [ "$kind" = moved ]; then
            note "$name $ver: source moved from $from to $url at the same commit ${sha:0:8}; no bump needed for it."
        else
            note "$name $ver: Cargo.lock (after) locks commit ${sha:0:8} from $url, a URL new for this package; Cargo.lock (before) has that commit from $from; no bump needed for it."
        fi
    done < "$WORK/pin.relocated"

    # Moves are sorted by repository and commit pair. Open each pair once,
    # on the first package linked from that repository by a plugin.
    local previous=""
    while IFS=$'\t' read -r url old new name vb va; do
        plugins_linking_source "$name" "$url"
        [ -n "$LINKED" ] || continue
        key="$url $old $new"
        if [ "$key" != "$previous" ]; then
            previous="$key"
            if [ "$old" = "-" ]; then
                label="$(basename "$url" .git) (new) → ${new:0:8}"
                pin_source "$url" "$new" || die "cannot read $url at ${new:0:8}: $(cat "$WORK/fetch.err" 2>/dev/null)"
            else
                label="$(basename "$url" .git) ${old:0:8} → ${new:0:8}"
                pin_source "$url" "$old" "$new" \
                    || die "cannot read $url at ${old:0:8} and ${new:0:8}: $(cat "$WORK/fetch.err" 2>/dev/null)"
            fi
            dirs_new="$WORK/dirs.${new}"
            [ -f "$dirs_new" ] || package_dirs_at "$PIN_SRC" "$new" "$dirs_new"
            if [ "$old" != "-" ]; then
                dirs_old="$WORK/dirs.${old}"
                [ -f "$dirs_old" ] || package_dirs_at "$PIN_SRC" "$old" "$dirs_old"
            fi
        fi
        rc=0; package_dir_in "$dirs_new" "$name" || rc=$?
        [ "$rc" -ne 3 ] || die "cannot read the package name of $(repo_path "$PKG_DIR" Cargo.toml) in $url at ${new:0:8}, which may be $name; judge the plugin versions by hand."
        [ "$rc" -eq 0 ] || die "cannot find the directory of $name in $url at ${new:0:8}$([ "$rc" -eq 2 ] && printf ' (several manifests: %s)' "$(printf '%s' "$PKG_DIR" | tr '\n' ' ')")"
        d_new="$PKG_DIR"
        [ "$d_new" != "<quoted>" ] || die "cannot read the directory of $name in $url at ${new:0:8}: $QUOTED_NOTE."
        pin_edition "$PIN_SRC" "$new" "$d_new" "$name"
        pin_check_build_script "$PIN_SRC" "$new" "$d_new" "$name"
        pin_check_included_build_scripts "$PIN_SRC" "$new" "$d_new" "$name"
        pin_check_outside_inputs "$PIN_SRC" "$new" "$d_new" "$name"
        reason=""
        if [ "$old" = "-" ]; then
            reason="new in Cargo.lock"
        else
            # The comparison below reads the crate directory and the root Cargo.toml only.
            [ -z "$PIN_EDITION_ROOT" ] || [ "$PIN_EDITION_ROOT" = Cargo.toml ] \
                || die "the edition of $name is inherited from $PIN_EDITION_ROOT in $url at ${new:0:8}, which this check does not compare; judge the plugin versions by hand."
            rc=0; package_dir_in "$dirs_old" "$name" || rc=$?
            [ "$rc" -ne 3 ] || die "cannot read the package name of $(repo_path "$PKG_DIR" Cargo.toml) in $url at ${old:0:8}, which may be $name; judge the plugin versions by hand."
            d_old="$PKG_DIR"
            [ "$d_old" != "<quoted>" ] || die "cannot read the directory of $name in $url at ${old:0:8}: $QUOTED_NOTE."
            if [ "$rc" -eq 0 ] && [ "$d_old" = "$d_new" ] && [ -n "$PIN_EDITION_ROOT" ]; then
                # The root Cargo.toml is compared only when both commits take the edition
                # from it: one taken from another workspace root would not be compared.
                e_new=$PIN_EDITION
                pin_edition "$PIN_SRC" "$old" "$d_old" "$name"
                [ "$PIN_EDITION_ROOT" = Cargo.toml ] \
                    || die "the edition of $name is inherited from Cargo.toml in $url at ${new:0:8} but from ${PIN_EDITION_ROOT:-its own manifest} at ${old:0:8}, which this check does not compare; judge the plugin versions by hand."
                PIN_EDITION=$e_new
            fi
            if [ "$rc" -ne 0 ] || [ "$d_old" != "$d_new" ]; then
                reason="moved to $d_new"
            elif pin_package_changed "$PIN_SRC" "$old" "$new" "$d_new" "$name" "$PIN_EDITION"; then
                reason="changed:$PIN_FILES"
            elif pin_inherits "$PIN_SRC" "$new" "$d_new" \
                && pin_root_inherited_changed "$PIN_SRC" "$old" "$new"; then
                reason="the inherited [workspace.dependencies] or [workspace.package] changed"
            fi
        fi
        [ -n "$reason" ] || continue
        plugins="${LINKED# }"
        PIN_SUMMARY="$PIN_SUMMARY
    $name ${vb:-<none>} → ${va:-<none>} ($label; ${reason}); plugins: $plugins"
        for p in $LINKED; do
            add_dirty "$p" "$name ${vb:-<none>} → ${va:-<none>} ($label; $reason)"
        done
    done < "$WORK/pin.moves"
}

# ── Root build inputs ────────────────────────────────────────────────────────
# The plugins declare their dependencies in the root [workspace.dependencies], and their
# external crates are locked in the root Cargo.lock, so these files can change a plugin's
# build output without touching its directory. Git references are judged through Cargo.lock.

NOTES=""
note() { NOTES="$NOTES
[plugin-version] note: $*"; }

# The baseline of released versions: the tip of origin/main, written "<ref> (<sha8>)".
# main moves only for releases, so its tip is the baseline. Neither tags nor
# the state of Releases are read, so the result does not depend on which tags a clone
# fetched; the tip can be ahead of what is published (between a tag push and its publish).
# A local main is used only when origin/main
# does not exist: it is rarely updated, so an old local main would pass versions that were
# already published.
release_base() {
    local ref=origin/main sha
    if ! sha=$(git rev-parse --verify --quiet "$ref^{commit}"); then
        ref=main
        sha=$(git rev-parse --verify --quiet "$ref^{commit}") || return 1
    fi
    RELEASE_COMMIT="$sha"
    printf '%s (%s)' "$ref" "${sha:0:8}"
}

# Whether an external crate update (Cargo.lock only) needs a version bump of <plugin dir>.
# Several lock updates that go out in one release need only one bump: a plugin whose version
# at the end of the range is already above its version at the tip of origin/main passes.
# Without origin/main or main, or without a readable plugin version there, the bump is
# required. This is the only place that decides it; RELEASED_NOTE explains a pass.
RELEASED_NOTE=""
RELEASE_COMMIT=""
external_update_needs_bump() {  # <plugin dir>
    local base vt va
    RELEASED_NOTE=""
    release_base > "$WORK/release.base" || return 0
    base=$(cat "$WORK/release.base")
    vt=$(version_at "$RELEASE_COMMIT:$1/tasty-plugin.toml")
    va=$(version_at "$(after_ref "$1/tasty-plugin.toml")")
    [ -n "$vt" ] && [ -n "$va" ] || return 0
    if ver_gt "$va" "$vt"; then
        RELEASED_NOTE="$1 is already at $va, above $vt at $base"
        return 1
    fi
    return 0
}

# The first field of each line of comm -3: a line only in the second file starts with a tab.
# awk, not sed 's/^\t//': BSD sed (macOS) reads \t in a pattern as the letter t.
first_field() { awk -F '\t' '{ print ($1 == "" ? $2 : $1) }'; }

# (ii) crates.io packages whose locked versions or checksums changed.
judge_external_lock() {
    local name vb va plugins p needed
    awk -F '\t' '$3 ~ /^(registry|sparse)\+/ { print $1 "\t" $2 "\t" $4 }' "$WORK/lock.before" | sort > "$WORK/ext.before"
    awk -F '\t' '$3 ~ /^(registry|sparse)\+/ { print $1 "\t" $2 "\t" $4 }' "$WORK/lock.after" | sort > "$WORK/ext.after"
    while IFS= read -r name; do
        [ -n "$name" ] || continue
        plugins_linking "$name"
        [ -n "$LINKED" ] || continue
        vb=$(N="$name" awk -F '\t' '$1 == ENVIRON["N"] { print $2 }' "$WORK/ext.before" | tr '\n' ' ')
        va=$(N="$name" awk -F '\t' '$1 == ENVIRON["N"] { print $2 }' "$WORK/ext.after" | tr '\n' ' ')
        vb=${vb% }; va=${va% }
        needed=""
        for p in $LINKED; do
            if external_update_needs_bump "$p"; then
                add_dirty "$p" "$name ${vb:-<none>} → ${va:-<none>} (Cargo.lock)"
                needed="$needed $p"
            else
                note "$name ${vb:-<none>} → ${va:-<none>} (Cargo.lock): $RELEASED_NOTE; no further bump needed."
            fi
        done
        plugins="${LINKED# }"
        PIN_SUMMARY="$PIN_SUMMARY
    $name ${vb:-<none>} → ${va:-<none>} (Cargo.lock); plugins: $plugins"
    done <<EOF2
$(comm -3 "$WORK/ext.before" "$WORK/ext.after" | first_field | sort -u)
EOF2
}

# Sections of a root Cargo.toml as "section<TAB>line", one line per TOML key/value: comments,
# leading and trailing spaces and blank lines are dropped, and a value whose brackets stay
# open ([ or {, outside strings) takes the following lines until they close. Lines before
# the first header belong to section "". Multi-line strings (""" or ''') are not read: their
# brackets would be counted and swallow the sections after them. Such a line, brackets that
# close more than they open, and brackets still open at the end come out as
# "<unreadable><TAB>reason" so that the caller stops. So does a backslash in a table name or
# a key: escapes are not decoded, so "rele\u0061se" would not read as release.
toml_lines() {
    git show "$1" | toml_lines_body
}

# toml_lines of the TOML on stdin. With TOML_MULTI=1 a multi-line string is read to its
# closing delimiter: its lines are text (joined with the byte \036), its record comes out as
# "section<TAB><multi> line", and the other unreadable records as
# "<unreadable><TAB>section<TAB>reason", so that a caller can tell where they are. With
# TOML_LINENO=1 every record starts with the number of its first line and a tab.
toml_lines_body() {
    awk '
        # The key of a key/value line: the text before the first = outside strings.
        function key_of(s,    i, c, q) {
            q = ""
            for (i = 1; i <= length(s); i++) {
                c = substr(s, i, 1)
                if (q != "") { if (c == q) q = ""; continue }
                if (c == "\"" || c == "\047") { q = c; continue }
                if (c == "=") return substr(s, 1, i - 1)
            }
            return s
        }
        # Drops a comment and counts the brackets outside strings; the count goes to depth.
        function scan(s,    i, n, c, q, out) {
            out = ""; q = ""; n = length(s)
            for (i = 1; i <= n; i++) {
                c = substr(s, i, 1)
                if (q != "") {
                    out = out c
                    if (q == "\"" && c == "\\" && i < n) { i++; out = out substr(s, i, 1); continue }
                    if (c == q) q = ""
                    continue
                }
                if (c == "#") break
                if ((c == "\"" || c == "\047") && substr(s, i, 3) == c c c) multi = 1
                if (c == "\"" || c == "\047") q = c
                else if (c == "[" || c == "{") depth++
                else if (c == "]" || c == "}") depth--
                out = out c
            }
            return out
        }
        # scan for TOML_MULTI=1: a multi-line string (mq is its delimiter) is text up to its
        # closing delimiter, also over lines; up to two more quotes right before it belong to it.
        function scan_multi(s,    i, n, c, q, out) {
            out = ""; q = ""; n = length(s); i = 1
            while (i <= n) {
                c = substr(s, i, 1)
                if (mq != "") {
                    if (mq == "\"\"\"" && c == "\\") { out = out substr(s, i, 2); i += 2; continue }
                    if (substr(s, i, 3) == mq) {
                        i += 3; out = out mq
                        while (i <= n && substr(s, i, 1) == substr(mq, 1, 1) && substr(s, i, 3) != mq) { out = out substr(s, i, 1); i++ }
                        mq = ""; continue
                    }
                    out = out c; i++; continue
                }
                if (q != "") {
                    out = out c
                    if (q == "\"" && c == "\\" && i < n) { i++; out = out substr(s, i, 1) }
                    else if (c == q) q = ""
                    i++; continue
                }
                if (c == "#") break
                if ((c == "\"" || c == "\047") && substr(s, i, 3) == c c c) { mq = c c c; multi = 1; out = out mq; i += 3; continue }
                if (c == "\"" || c == "\047") q = c
                else if (c == "[" || c == "{") depth++
                else if (c == "]" || c == "}") depth--
                out = out c; i++
            }
            return out
        }
        function unreadable(why) {
            if (ML) print LN "<unreadable>\t" sec "\t" why; else print LN "<unreadable>\t" why
        }
        function emit(text) {
            print (NL ? start "\t" : "") sec "\t" ((ML && pm) ? "<multi> " : "") text
            pm = 0
        }
        BEGIN { ML = (ENVIRON["TOML_MULTI"] == "1"); NL = (ENVIRON["TOML_LINENO"] == "1") }
        {
            multi = 0; wasin = (mq != ""); LN = NL ? NR "\t" : ""
            if (ML) line = scan_multi($0); else line = scan($0)
            if (multi && !ML) unreadable("line " NR ", a multi-line string: " $0)
            if (multi) pm = 1
            if (depth < 0) { unreadable("line " NR ", a bracket that closes nothing: " $0); depth = 0 }
            if (wasin) {
                # A line inside a multi-line string is text, as it is.
                pending = pending "\036" line; pm = 1
                if (mq == "" && depth <= 0) { emit(pending); pending = ""; depth = 0 }
                next
            }
            # Blanks at the end of a line that leaves a multi-line string open are text of it.
            sub(/^[[:space:]]+/, "", line)
            if (mq == "") sub(/[[:space:]]+$/, "", line)
            if (line == "") next
            if (pending == "") start = NR
            if (pending != "") {
                pending = pending " " line
                if (mq == "" && depth <= 0) { emit(pending); pending = ""; depth = 0 }
                next
            }
            if (line ~ /^\[/ && line ~ /\]$/ && depth == 0) {
                sec = line; gsub(/^\[+[[:space:]]*|[[:space:]]*\]+$/, "", sec)
                if (index(sec, "\\")) unreadable("line " NR ", a backslash escape in a table name: " $0)
                pm = 0
                next
            }
            if (index(key_of(line), "\\")) unreadable("line " NR ", a backslash escape in a key: " $0)
            if (depth > 0 || mq != "") { pending = line; next }
            depth = 0
            emit(line)
        }
        END {
            if (pending != "" || depth != 0) {
                unreadable("brackets still open at the end of the file, after: " substr(pending, 1, 80))
            }
            if (mq != "") unreadable("a multi-line string still open at the end of the file")
        }'
}

# Read [workspace.dependencies] once. Compare each entry with its git URL masked
# and its reference omitted. Keep the git field itself so a switch to another kind
# of source still changes the entry. Fold dotted keys and subtables into the value.
# Write the package name (defaulting to the key) and git source separately. A source
# row is key<TAB>URL<TAB>reference, with an empty reference for the default branch.
# Keep unreadable lines under <unparsed> and mark unreadable names and sources so
# a change cannot disappear behind a placeholder.
dep_entries() {  # <toml_lines file> <names file> <sources file>
    : > "$2" && : > "$3" || return 1
    NAMES="$2" SOURCES="$3" awk -F '\t' "$TOML_KEY_AWK"'
        # Single quotes are literal. Double quotes can hold escapes, which we do not read.
        function plain_string(v) { return v ~ /^\047[^\047]*\047$/ || v ~ /^"[^"\\]*"$/ }
        function field(k, name, v,    value) {
            v = trim(v)
            value = substr(v, 2, length(v) - 2)
            if (name == "package") {
                if (k in pkg || !plain_string(v)) badname[k] = 1
                pkg[k] = value
            }
            if (name !~ /^(git|rev|tag|branch)$/) return 0
            if (!plain_string(v) || value == "" || index(value, "\t")) badsrc[k] = 1
            if (name == "git") {
                if (k in url) badsrc[k] = 1
                url[k] = value
            } else {
                if (k in ref) badsrc[k] = 1
                ref[k] = name "=" value
            }
            return 1
        }
        function inline_value(k, v,    items, n, j, e, f, parts, out, item) {
            if (substr(v, 1, 1) != "{") return v
            n = inline_items(v, items)
            if (n < 0) { badname[k] = badsrc[k] = 1; return v }
            out = ""
            for (j = 1; j <= n; j++) {
                item = items[j]
                e = eq_at(item)
                f = substr(item, 1, e - 1)
                if (!e || index(f, "\\")) { badname[k] = badsrc[k] = 1; return v }
                if (split_key(f, parts) == 1 && field(k, parts[1], substr(item, e + 1))) {
                    if (parts[1] != "git") continue
                    item = " git = *"
                }
                # A field next to a dropped reference can become the last field.
                out = out (out == "" ? " " : ", ") trim(item)
            }
            return "{" out " }"
        }
        function add(k, sub_key, v) {
            seen[k] = 1
            raw[k] = raw[k] "\t" sub_key "=" v
            if (sub_key == "") { plain[k] = inline_value(k, v); return }
            if (field(k, sub_key, v)) {
                if (sub_key != "git") return
                v = "*"
            }
            tab[k] = tab[k] " " sub_key " = " v ","
        }
        {
            # The name judge_root_manifest reads: quotes and spaces dropped.
            n = $1; gsub(/["\047 ]/, "", n)
            if (n != "workspace.dependencies" && index(n, "workspace.dependencies.") != 1) next
            # The whole line after the table name: a value may hold tabs.
            body = substr($0, length($1) + 2)
            ns = split_key($1, sp)
            shape = 0
            if (sp[1] == "workspace" && sp[2] == "dependencies") {
                if (ns == 2) shape = 1
                else if (ns == 3) shape = 2
            }
            if (shape == 0) {
                if (ns >= 3 && sp[1] == "workspace" && sp[2] == "dependencies") badname[sp[3]] = 1
                print "<unparsed>\t[" $1 "] " body; next
            }
        }
        shape == 1 {
            line = body
            if (!match(line, /^[A-Za-z0-9_-]+([[:space:]]*\.[[:space:]]*[A-Za-z0-9_-]+)*[[:space:]]*=/)) {
                # The entry of a line that is not read cannot name its package.
                e = eq_at(line)
                if (e && split_key(substr(line, 1, e - 1), kq) >= 1) badname[kq[1]] = 1
                print "<unparsed>\t" line; next
            }
            lhs = substr(line, 1, RLENGTH - 1); val = substr(line, RLENGTH + 1)
            sub(/^[[:space:]]+/, "", val); gsub(/[[:space:]]/, "", lhs)
            key = lhs; sub(/\..*/, "", key)
            add(key, substr(lhs, length(key) + 2), val); next
        }
        shape == 2 {
            key = sp[3]
            if (key !~ /^[A-Za-z0-9_-]+$/) { badname[key] = 1; print "<unparsed>\t[" $1 "] " body; next }
            if (!match(body, /^[A-Za-z0-9_-]+([[:space:]]*\.[[:space:]]*[A-Za-z0-9_-]+)*[[:space:]]*=/)) {
                badname[key] = 1
                print "<unparsed>\t[" $1 "] " body; next
            }
            lhs = substr(body, 1, RLENGTH - 1); val = substr(body, RLENGTH + 1)
            sub(/^[[:space:]]+/, "", val); gsub(/[[:space:]]/, "", lhs)
            add(key, lhs, val); next
        }
        END {
            for (k in seen) {
                v = plain[k]
                if (k in tab) v = v (v == "" ? "" : " + ") "{" tab[k] " }"
                print k "\t" v
                print k "\t" ((k in badname) ? "<unreadable>" : (k in pkg) ? pkg[k] : k) > ENVIRON["NAMES"]
                # Distinguish two different unreadable sources as well.
                if (k in badsrc || (k in ref && !(k in url)))
                    print k "\t<bad>" raw[k] > ENVIRON["SOURCES"]
                else if (k in url)
                    print k "\t" url[k] "\t" ref[k] > ENVIRON["SOURCES"]
            }
        }' "$1" | sort || return 1
    LC_ALL=C sort -o "$3" "$3"
}

# Whether a package named <name> is in Cargo.lock on either side of the range. The lock is
# read from a file: grep -q on a pipe can stop early and the SIGPIPE of git show would make
# pipefail report a match as a failure.
in_either_lock() {  # <name>
    local side n=0
    for side in "$BEFORE_REV:Cargo.lock" "$(after_ref Cargo.lock)"; do
        n=$((n + 1))
        exists_at "$side" || continue
        if [ ! -f "$WORK/either-lock.$n" ]; then
            git show "$side" > "$WORK/either-lock.$n" || die "cannot read $side."
        fi
        grep -qxF "name = \"$1\"" "$WORK/either-lock.$n" && return 0
    done
    return 1
}

# ── Build settings: profiles, toolchain, cargo config ───────────────────────
# The release archives are built with the profile dist. A profile in its inheritance chain,
# the toolchain, and the repository cargo config change every plugin binary, so they ask
# every plugin with an archive for a bump, once per release (the rule of a lock update).

# awk functions for TOML keys: split_key splits a dotted key or table name into its parts,
# without quotes and without spaces around the dots; QUOTED[i] tells a quoted part. eq_at
# gives the position of the first = outside quotes, or 0.
TOML_KEY_AWK='
function split_key(s, parts,    n, i, c, q, cur, wasq) {
    n = 0; cur = ""; q = ""; wasq = 0
    for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (q != "") { if (c == q) q = ""; else cur = cur c; continue }
        if (c == "\"" || c == "\047") { q = c; wasq = 1; continue }
        if (c == ".") { n++; parts[n] = cur; QUOTED[n] = wasq; cur = ""; wasq = 0; continue }
        if (c ~ /[[:space:]]/) continue
        cur = cur c
    }
    n++; parts[n] = cur; QUOTED[n] = wasq
    return n
}
function eq_at(s,    i, c, q) {
    q = ""
    for (i = 1; i <= length(s); i++) {
        c = substr(s, i, 1)
        if (q != "") { if (c == q) q = ""; continue }
        if (c == "\"" || c == "\047") { q = c; continue }
        if (c == "=") return i
    }
    return 0
}
function join_parts(parts, from, to,    i, out) {
    out = ""
    for (i = from; i <= to; i++) out = out (i > from ? "." : "") parts[i]
    return out
}
function trim(s) { sub(/^[[:space:]]+/, "", s); sub(/[[:space:]]+$/, "", s); return s }
# The fields of an inline table <v> (trimmed, starting with "{") into items[1..n], each
# field as written ("key = value"); returns n, or -1 when the table cannot be read.
function inline_items(v, items,    body, i, c, q, depth, item, n) {
    if (substr(v, length(v), 1) != "}") return -1
    body = substr(v, 2, length(v) - 2); n = 0; item = ""; q = ""; depth = 0
    for (i = 1; i <= length(body); i++) {
        c = substr(body, i, 1)
        if (q != "") {
            item = item c
            if (q == "\"" && c == "\\" && i < length(body)) { i++; item = item substr(body, i, 1); continue }
            if (c == q) q = ""
            continue
        }
        if (c == "\"" || c == "\047") q = c
        else if (c == "[" || c == "{") depth++
        else if (c == "]" || c == "}") depth--
        if (c == "," && depth == 0) { items[++n] = item; item = ""; continue }
        item = item c
    }
    if (q != "" || depth != 0) return -1
    if (trim(item) != "") items[++n] = item
    return n
}
# An inline table with its keys written bare, so { "path" = "x" } reads as { path = "x" };
# any other value as it is. <bad> for a key with a backslash (escapes are not decoded) or a
# table that cannot be read.
function norm_inline(v,    items, n, j, e, k, np, kq, out) {
    v = trim(v)
    if (substr(v, 1, 1) != "{") return v
    n = inline_items(v, items)
    if (n < 0) return "<bad>"
    out = ""
    for (j = 1; j <= n; j++) {
        e = eq_at(items[j]); if (!e) return "<bad>"
        k = substr(items[j], 1, e - 1)
        if (index(k, "\\")) return "<bad>"
        np = split_key(k, kq)
        out = out (j > 1 ? ", " : " ") join_parts(kq, 1, np) " = " trim(substr(items[j], e + 1))
    }
    return "{" out " }"
}
# The value of the top-level field <key> of a [patch] value as patch_entries writes it (a plain
# value, an inline table, or both joined with " + "), trimmed; "" without the field, <bad>
# when a table cannot be read. A string that only mentions the key is no field.
function field_value(v, key,    parts, np, i, c, q, d, st, j, n, items, e, kq, nk) {
    np = 0; q = ""; d = 0; st = 1
    for (i = 1; i <= length(v); i++) {
        c = substr(v, i, 1)
        if (q != "") {
            if (q == "\"" && c == "\\") { i++; continue }
            if (c == q) q = ""
            continue
        }
        if (c == "\"" || c == "\047") q = c
        else if (c == "[" || c == "{") d++
        else if (c == "]" || c == "}") d--
        else if (d == 0 && substr(v, i, 3) == " + ") { parts[++np] = substr(v, st, i - st); st = i + 3; i += 2 }
    }
    parts[++np] = substr(v, st)
    for (j = 1; j <= np; j++) {
        parts[j] = trim(parts[j])
        if (substr(parts[j], 1, 1) != "{") continue
        n = inline_items(parts[j], items)
        if (n < 0) return "<bad>"
        for (i = 1; i <= n; i++) {
            e = eq_at(items[i]); if (!e) return "<bad>"
            nk = split_key(substr(items[i], 1, e - 1), kq)
            if (nk == 1 && kq[1] == key) return trim(substr(items[i], e + 1))
        }
    }
    return ""
}
'

# The ref of <path> on <side> (before or after).
side_ref() {  # <side> <path>
    if [ "$1" = before ]; then printf '%s:%s' "$BEFORE_REV" "$2"; else after_ref "$2"; fi
}

# toml_lines of <ref> into <out>; stops when the file cannot be read or parsed.
toml_lines_to() {  # <ref> <out file> <what>
    toml_lines "$1" > "$2" || die "cannot read $3."
    if grep -q '^<unreadable>' "$2"; then
        die "cannot read $3; judge the plugin versions by hand:
$(grep '^<unreadable>' "$2" | cut -f2- | sed 's/^/    /')"
    fi
}

# The include entries of a cargo config file (toml_lines in <lines>) as "optional<TAB>path",
# each path as written. A form that is not read comes out as "<bad><TAB>reason".
config_includes() {  # <lines file>
    awk -F '\t' "$TOML_KEY_AWK"'
        function entry(t,    p, o) {
            if (t ~ /^\{/) {
                t = norm_inline(t)
                if (t == "<bad>") { print "<bad>\tan include table that is not read"; return }
                if (!match(t, /path[[:space:]]*=[[:space:]]*("[^"]*"|\047[^\047]*\047)/)) {
                    print "<bad>\tan include table without a path: " t; return
                }
                p = substr(t, RSTART, RLENGTH); sub(/^path[[:space:]]*=[[:space:]]*/, "", p)
                o = (t ~ /optional[[:space:]]*=[[:space:]]*true/) ? 1 : 0
            } else { p = t; o = 0 }
            print o "\t" substr(p, 2, length(p) - 2)
        }
        {
            sec = $1; line = substr($0, length($1) + 2)
            if (sec == "<unreadable>") next
            n = split_key(sec, sp)
            if (sp[1] == "include") { print "<bad>\tan [include] or [[include]] table: [" sec "] " line; next }
            if (sec != "") next
            e = eq_at(line); if (!e) next
            nk = split_key(substr(line, 1, e - 1), kp)
            if (kp[1] != "include") next
            if (nk != 1) { print "<bad>\ta dotted include key: " line; next }
            v = trim(substr(line, e + 1))
            if (v ~ /^("[^"]*"|\047[^\047]*\047)$/) { entry(v); next }
            if (v !~ /^\[.*\]$/) { print "<bad>\tan include value that is not read: " line; next }
            v = trim(substr(v, 2, length(v) - 2))
            while (v != "") {
                if (match(v, /^("[^"]*"|\047[^\047]*\047|\{[^}]*\})/)) {
                    len = RLENGTH; entry(substr(v, 1, len)); v = trim(substr(v, len + 1))
                    sub(/^,[[:space:]]*/, "", v)
                } else { print "<bad>\tan include value that is not read: " line; break }
            }
        }' "$1"
}

# Writes the repository cargo config files of <side> to <out>, one per line, lowest
# precedence first: each file follows the files it includes, and .cargo/config follows
# .cargo/config.toml. Includes are followed as cargo does (relative to the including file),
# each file once. An include outside the repository, a glob, or a missing file that is not
# optional stops the check.
INCLUDE_SEQ=0
cargo_config_files() {  # <side> <out file>
    : > "$2"
    : > "$WORK/config.seen.$1"
    config_walk "$1" .cargo/config.toml 1 "$2"
    config_walk "$1" .cargo/config 1 "$2"
}

config_walk() {  # <side> <path> <optional> <out file>
    local side="$1" path="$2" opt="$3" out="$4" ref inc o p dir resolved
    grep -qxF "$path" "$WORK/config.seen.$side" && return 0
    printf '%s\n' "$path" >> "$WORK/config.seen.$side"
    ref=$(side_ref "$side" "$path")
    if ! exists_at "$ref"; then
        [ "$opt" = 1 ] && return 0
        die "$path, included from the cargo config, is missing on the $side side."
    fi
    INCLUDE_SEQ=$((INCLUDE_SEQ + 1))
    inc="$WORK/config.inc.$INCLUDE_SEQ"
    toml_lines_to "$ref" "$inc.lines" "the cargo config $path ($side)"
    config_includes "$inc.lines" > "$inc" || die "cannot read the includes of $path."
    if grep -q '^<bad>' "$inc"; then
        die "cannot follow the includes of the cargo config $path ($side); judge the plugin versions by hand:
$(grep '^<bad>' "$inc" | cut -f2- | sed 's/^/    /')"
    fi
    dir=$(dirname "$path")
    while IFS="$TAB" read -r o p; do
        [ -n "$p" ] || continue
        case "$p" in
            /*|*'*'*|*'?'*|*'['*)
                die "the cargo config $path includes $p, which is outside the repository or a glob; judge the plugin versions by hand." ;;
        esac
        resolved=$(norm_path "$dir/$p")
        [ -n "$resolved" ] \
            || die "the cargo config $path includes $p, which is outside the repository; judge the plugin versions by hand."
        config_walk "$side" "$resolved" "$o" "$out"
    done < "$inc"
    printf '%s\n' "$path" >> "$out"
}

# The profile settings of a toml_lines file as "name<TAB>table<TAB>key<TAB>value": name is
# the profile, table the rest of the table name (package.<crate>, build-override), key the
# dotted key. A profile written as a top-level dotted key comes out as <unreadable>.
profile_entries() {  # <lines file>
    awk -F '\t' "$TOML_KEY_AWK"'
        {
            sec = $1; line = substr($0, length($1) + 2)
            if (sec == "<unreadable>") { print "<unreadable>\t\t\t" line; next }
            e = eq_at(line); if (!e) next
            nk = split_key(substr(line, 1, e - 1), kp); val = trim(substr(line, e + 1))
            if (sec == "") {
                if (kp[1] == "profile") print "<unreadable>\t\t\ta top-level dotted profile key: " line
                next
            }
            ns = split_key(sec, sp)
            if (sp[1] != "profile") next
            if (ns == 1) {
                if (nk < 2) { print "<unreadable>\t\t\ta key of [profile] without a profile name: " line; next }
                print kp[1] "\t\t" join_parts(kp, 2, nk) "\t" val
            } else {
                print sp[2] "\t" join_parts(sp, 3, ns) "\t" join_parts(kp, 1, nk) "\t" val
            }
        }' "$1"
}

# Writes the inheritance chain of RELEASE_PROFILE on <side> to <out> as "dist → release".
# The profiles are those of the root Cargo.toml and of the repository cargo config files,
# which win over the manifest. The chain follows inherits to release or dev; test and bench
# inherit dev and release unless they say otherwise. Stops when the chain cannot be found.
profile_chain() {  # <side> <out file>
    local side="$1" out="$2" f n=0
    : > "$WORK/chain.entries.$side"
    toml_lines_to "$(side_ref "$side" Cargo.toml)" "$WORK/chain.lines" "the root Cargo.toml ($side)"
    profile_entries "$WORK/chain.lines" >> "$WORK/chain.entries.$side" || die "cannot read the profiles ($side)."
    cargo_config_files "$side" "$WORK/chain.configs.$side"
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        n=$((n + 1))
        toml_lines_to "$(side_ref "$side" "$f")" "$WORK/chain.lines" "the cargo config $f ($side)"
        profile_entries "$WORK/chain.lines" >> "$WORK/chain.entries.$side" || die "cannot read the profiles of $f ($side)."
    done < "$WORK/chain.configs.$side"
    START="$RELEASE_PROFILE" awk -F '\t' '
        $1 == "<unreadable>" { bad = bad "\n    " $4; next }
        {
            defined[$1] = 1
            if ($2 == "" && $3 == "inherits") { v = $4; gsub(/^["\047]|["\047]$/, "", v); inh[$1] = v }
        }
        function builtin(p) { return p == "release" || p == "dev" || p == "test" || p == "bench" }
        END {
            if (bad != "") { print "<error>\tcannot read a profile:" bad; exit }
            cur = ENVIRON["START"]; chain = cur; seen[cur] = 1
            while (cur != "release" && cur != "dev") {
                if (cur in inh) nxt = inh[cur]
                else if (cur == "test") nxt = "dev"
                else if (cur == "bench") nxt = "release"
                else if (!(cur in defined)) { print "<error>\tprofile " cur " is not defined (" chain ")"; exit }
                else { print "<error>\tprofile " cur " has no inherits (" chain ")"; exit }
                if (!builtin(nxt) && !(nxt in defined)) {
                    print "<error>\tprofile " cur " inherits " nxt ", which is not defined (" chain " → " nxt ")"; exit
                }
                if (nxt in seen) { print "<error>\tthe profiles inherit in a cycle (" chain " → " nxt ")"; exit }
                seen[nxt] = 1; chain = chain " → " nxt; cur = nxt
            }
            print chain
        }' "$WORK/chain.entries.$side" > "$out" || die "cannot work out the profile chain ($side)."
    if grep -q '^<error>' "$out"; then
        die "the release profile $RELEASE_PROFILE cannot be followed on the $side side: $(cut -f2- "$out"); judge the plugin versions by hand."
    fi
    [ -s "$out" ] || die "cannot work out the profile chain ($side)."
}

# The reasons for which the rules below judged every plugin, one per line, written before
# their plugin loop, and the plugin directories those loops judged. The feature unification
# rule reads them to judge, with the same reasons, a plugin that the work tree does not list.
ALL_PLUGIN_REASONS=""
ALL_PLUGIN_JUDGED=""
all_plugin_reason() {  # <reason>
    ALL_PLUGIN_REASONS="$ALL_PLUGIN_REASONS
$1"
}
all_plugin_judged() {  # <plugin dir>
    ALL_PLUGIN_JUDGED="$ALL_PLUGIN_JUDGED
$1"
}

# Bumps every plugin with an archive for <reason>, or notes that it is already above the
# release (the rule of a lock update).
bump_every_plugin() {  # <reason>
    local p
    all_plugin_reason "$1"
    for p in $(plugin_dirs); do
        all_plugin_judged "$p"
        if external_update_needs_bump "$p"; then
            add_dirty "$p" "$1"
        else
            note "$1: $RELEASED_NOTE; no further bump needed."
        fi
    done
}

# The profiles of the root Cargo.toml that changed, judged against the chain of both sides.
judge_profiles() {
    local name cb ca chain names
    profile_entries "$WORK/root.before" | sort > "$WORK/profiles.before" || die "cannot read the profiles."
    profile_entries "$WORK/root.after" | sort > "$WORK/profiles.after" || die "cannot read the profiles."
    if grep -q '^<unreadable>' "$WORK/profiles.before" "$WORK/profiles.after"; then
        die "cannot read a profile of the root Cargo.toml; judge the plugin versions by hand:
$(grep -h '^<unreadable>' "$WORK/profiles.before" "$WORK/profiles.after" | cut -f4- | sort -u | sed 's/^/    /')"
    fi
    names=$(comm -3 "$WORK/profiles.before" "$WORK/profiles.after" | first_field | sort -u)
    [ -n "$names" ] || return 0
    profile_chain before "$WORK/chain.before"
    profile_chain after "$WORK/chain.after"
    cb=$(cat "$WORK/chain.before"); ca=$(cat "$WORK/chain.after")
    chain="$cb"
    [ "$cb" = "$ca" ] || chain="$cb before, $ca after"
    for name in $names; do
        if printf '%s\n%s\n' "$cb" "$ca" | tr ' ' '\n' | grep -qxF "$name"; then
            bump_every_plugin "Cargo.toml [profile.$name] (release profile chain: $chain)"
        else
            note "[profile.$name] changed in Cargo.toml, not in the inheritance chain of the release profile $RELEASE_PROFILE ($chain); plugin versions are not bumped for it, see docs/ci.md."
        fi
    done
}

# Writes the build-relevant lines of a toolchain or cargo config file at <ref> to <out>: the
# toml_lines without the keys that do not change the build ([alias], [term], [net], [http]
# of a cargo config; components and profile of rust-toolchain.toml). The legacy
# rust-toolchain file is its lines without blank ones. A missing file is empty.
build_config_lines() {  # <ref> <path> <kind: config|toolchain|legacy> <out> <all lines out>
    : > "$4"; : > "$5"
    exists_at "$1" || return 0
    if [ "$3" = legacy ]; then
        git show "$1" > "$WORK/legacy.src" || die "cannot read $2."
        sed '/^[[:space:]]*$/d' "$WORK/legacy.src" > "$4"
        cp "$4" "$5"
        return 0
    fi
    toml_lines_to "$1" "$5" "$2"
    KIND="$3" awk -F '\t' "$TOML_KEY_AWK"'
        {
            sec = $1; line = substr($0, length($1) + 2)
            e = eq_at(line); nk = e ? split_key(substr(line, 1, e - 1), kp) : 0
            if (ENVIRON["KIND"] == "config") {
                if (sec != "") { split_key(sec, sp); top = sp[1] } else top = kp[1]
                if (top == "alias" || top == "term" || top == "net" || top == "http") next
            } else {
                ns = split_key(sec, sp)
                if (sec == "") { t = kp[1]; k = kp[2]; n = nk - 1 } else { t = sp[1]; k = kp[1]; n = ns - 1 + nk }
                if (t == "toolchain" && n == 1 && (k == "components" || k == "profile")) next
            }
            print
        }' "$5" > "$4" || die "cannot read $2."
}

# The toolchain files and the repository cargo config files, with what they include on
# either side. A change asks every plugin for a bump unless only the keys above changed.
judge_build_config() {
    local f kind
    cargo_config_files before "$WORK/configs.before"
    cargo_config_files after "$WORK/configs.after"
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        outside_has "$f" || continue
        case "$f" in
            rust-toolchain.toml) kind=toolchain ;;
            rust-toolchain) kind=legacy ;;
            *) kind=config ;;
        esac
        build_config_lines "$BEFORE_REV:$f" "$f" "$kind" "$WORK/bc.before" "$WORK/bc.before.all"
        build_config_lines "$(after_ref "$f")" "$f" "$kind" "$WORK/bc.after" "$WORK/bc.after.all"
        if ! cmp -s "$WORK/bc.before" "$WORK/bc.after"; then
            bump_every_plugin "$f (build settings)"
        elif ! cmp -s "$WORK/bc.before.all" "$WORK/bc.after.all"; then
            case "$kind" in
                toolchain) note "$f changed only in components or profile, which do not change the build; plugin versions are not bumped for it, see docs/ci.md." ;;
                *) note "$f changed only in [alias], [term], [net], or [http], which do not change the build; plugin versions are not bumped for it, see docs/ci.md." ;;
            esac
        fi
    done <<EOF2
$(printf '%s\n' .cargo/config.toml .cargo/config rust-toolchain.toml rust-toolchain \
    | cat - "$WORK/configs.before" "$WORK/configs.after" | awk 'NF && !seen[$0]++')
EOF2
}

# ── [patch] ──────────────────────────────────────────────────────────────────
# A [patch] entry changes where a crate comes from. Cargo.lock shows the result, and the lock
# rules above judge it (a git source each commit, crates.io once per release), so a patch
# entry adds no reason of its own: it is checked against the lock. A path patch is not
# reproducible in a clean clone or in CI and is rejected.

# The entries of the [patch.<source>] tables of a toml_lines file as
# "source<TAB>name<TAB>value", rev kept. Dotted keys (name.git = ...) and
# [patch.<source>.<name>] tables are folded into the value of <name>; a quoted source name
# loses its quotes. Other spellings ([patch] with dotted keys, a quoted "patch", a top-level
# patch key) come out as "<unparsed><TAB><TAB>line".
patch_entries() {  # <lines file>
    awk -F '\t' "$TOML_KEY_AWK"'
        function add(src, name, sk, v,    k) {
            k = src "\t" name; seen[k] = 1
            if (sk == "") plain[k] = v
            else tab[k] = tab[k] " " sk " = " v ","
        }
        {
            sec = $1; line = substr($0, length($1) + 2)
            if (sec == "<unreadable>") { print "<unparsed>\t\t" line; next }
            e = eq_at(line)
            if (sec == "") {
                if (e && split_key(substr(line, 1, e - 1), kp) && kp[1] == "patch") print "<unparsed>\t\t" line
                next
            }
            ns = split_key(sec, sp)
            if (sp[1] != "patch") next
            if (QUOTED[1] || ns == 1 || ns > 3 || !e) { print "<unparsed>\t\t[" sec "] " line; next }
            src = sp[2]; name = sp[3]
            nk = split_key(substr(line, 1, e - 1), kp); val = norm_inline(substr(line, e + 1))
            if (val == "<bad>") { print "<unparsed>\t\t[" sec "] " line; next }
            if (ns == 2) add(src, kp[1], join_parts(kp, 2, nk), val)
            else add(src, name, join_parts(kp, 1, nk), val)
        }
        END {
            for (k in seen) {
                v = plain[k]
                if (k in tab) v = v (v == "" ? "" : " + ") "{" tab[k] " }"
                print k "\t" v
            }
        }' "$1" | sort
}

# Sets PATH_PATCHES to the path [patch] entries and paths overrides that <side> declares in
# the root Cargo.toml or in a repository cargo config file (with its includes), one per line,
# and PATCH_ENTRIES to a file of its other [patch] entries as "file<TAB>source<TAB>name<TAB>
# value". Stops when a [patch] table or an entry cannot be read, so a path patch cannot be
# ruled out.
find_path_patches() {  # <side>
    local side="$1" f bad="" what
    PATCH_ENTRIES="$WORK/patches.$side"
    : > "$PATCH_ENTRIES"
    if exists_at "$(side_ref "$side" Cargo.toml)"; then
        toml_lines "$(side_ref "$side" Cargo.toml)" > "$WORK/reject.lines" || die "cannot read the root Cargo.toml."
        if grep -q '^<unreadable>' "$WORK/reject.lines"; then
            die "cannot read the root Cargo.toml; judge the plugin versions by hand:
$(grep '^<unreadable>' "$WORK/reject.lines" | cut -f2- | sort -u | sed 's/^/    /')"
        fi
        printf 'Cargo.toml\n' > "$WORK/reject.files"
        cp "$WORK/reject.lines" "$WORK/reject.lines.1"
    else
        : > "$WORK/reject.files"
    fi
    cargo_config_files "$side" "$WORK/reject.configs"
    cat "$WORK/reject.configs" >> "$WORK/reject.files"
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        if [ "$f" != Cargo.toml ]; then
            toml_lines_to "$(side_ref "$side" "$f")" "$WORK/reject.lines.1" "the cargo config $f"
        fi
        patch_entries "$WORK/reject.lines.1" > "$WORK/reject.patch" || die "cannot read the [patch] tables of $f."
        if grep -q '^<unparsed>' "$WORK/reject.patch"; then
            die "cannot read a [patch] table of $f, so a path patch cannot be ruled out; only [patch.<source>] tables with name = { ... } entries or dotted keys, and [patch.<source>.<name>] tables, are read:
$(grep '^<unparsed>' "$WORK/reject.patch" | cut -f3- | sed 's/^/    /')"
        fi
        # The whole value after the second tab (it may hold tabs), read by field.
        what=$(F="$f" awk -F '\t' "$TOML_KEY_AWK"'{
            src = $1; name = $2; v = substr($0, length($1) + length($2) + 3); p = field_value(v, "path")
            if (p != "") print (p == "<bad>" ? "<bad>" : "") "    " ENVIRON["F"] ": patch." src "." name " = " v
        }' "$WORK/reject.patch")
        if grep -q '^<bad>' <<<"$what"; then
            die "cannot read the fields of a [patch] entry of $f, so a path patch cannot be ruled out:
$(sed -n 's/^<bad>//p' <<<"$what")"
        fi
        [ -z "$what" ] || bad="$bad
$what"
        F="$f" awk -F '\t' "$TOML_KEY_AWK"'{
            v = substr($0, length($1) + length($2) + 3)
            if (field_value(v, "path") == "") print ENVIRON["F"] "\t" $0
        }' "$WORK/reject.patch" >> "$PATCH_ENTRIES" || die "cannot write the work directory."
        if [ "$f" != Cargo.toml ]; then
            what=$(F="$f" awk -F '\t' "$TOML_KEY_AWK"'
                $1 == "" { line = substr($0, length($1) + 2); e = eq_at(line); if (e && split_key(substr(line, 1, e - 1), kp) == 1 && kp[1] == "paths") print "    " ENVIRON["F"] ": " line }' "$WORK/reject.lines.1")
            [ -z "$what" ] || bad="$bad
$what"
        fi
    done < "$WORK/reject.files"
    PATH_PATCHES="$bad"
}

# Stops when the after side declares a path [patch] in the root Cargo.toml or in a
# repository cargo config file (with its includes), or a paths override. Read on every run,
# not only when these files change, so a path patch committed earlier blocks every commit.
reject_path_patches() {
    find_path_patches after
    [ -z "$PATH_PATCHES" ] || die "a path [patch] or paths override is not reproducible in a clean clone or in CI, which do not have the path:$PATH_PATCHES
    Use git with the pinned rev, or pass the path with cargo --config as scripts/dev-bundle.sh --tasty does."
}

lock_rows_both() {  # <what changed>
    local side
    for side in before after; do
        [ -f "$WORK/lock.$side" ] && continue
        exists_at "$(side_ref "$side" Cargo.lock)" || die "$1 changed, but there is no Cargo.lock on the $side side."
        lock_rows "$(side_ref "$side" Cargo.lock)" > "$WORK/lock.$side" || die "cannot read Cargo.lock ($side)."
    done
}

# The [patch] entries of the root Cargo.toml that changed, checked against Cargo.lock: the
# lock rules judge what the lock shows, so this only notes, or stops when the lock cannot
# show it. The lock rows of judge_pin_moves are used, or read here.
judge_patch_entries() {
    local src name vb va pkgs pkg rb ra n side
    patch_entries "$WORK/root.before" > "$WORK/patch.before" || die "cannot read the [patch] tables."
    patch_entries "$WORK/root.after" > "$WORK/patch.after" || die "cannot read the [patch] tables."
    if grep -q '^<unparsed>' "$WORK/patch.before" "$WORK/patch.after"; then
        die "cannot read a [patch] table of the root Cargo.toml; judge the plugin versions by hand:
$(grep -h '^<unparsed>' "$WORK/patch.before" "$WORK/patch.after" | cut -f3- | sort -u | sed 's/^/    /')"
    fi
    comm -3 "$WORK/patch.before" "$WORK/patch.after" | awk '{ sub(/^\t/, ""); print }' \
        | cut -f1-2 | sort -u > "$WORK/patch.changed"
    [ -s "$WORK/patch.changed" ] || return 0
    lock_rows_both "[patch]"
    while IFS="$TAB" read -r src name; do
        [ -n "$name" ] || continue
        # The whole value after the second tab: it may hold tabs.
        vb=$(S="$src" N="$name" awk -F '\t' '$1 == ENVIRON["S"] && $2 == ENVIRON["N"] { print substr($0, length($1) + length($2) + 3) }' "$WORK/patch.before")
        va=$(S="$src" N="$name" awk -F '\t' '$1 == ENVIRON["S"] && $2 == ENVIRON["N"] { print substr($0, length($1) + length($2) + 3) }' "$WORK/patch.after")
        # The package of each side that has the entry: its top-level field package, a string
        # in single quotes or in double quotes without a backslash (escapes are not decoded),
        # or the entry name without that field. A side without the entry adds no name.
        pkgs=$(V1="$vb" V2="$va" N="$name" awk "$TOML_KEY_AWK"'BEGIN {
            for (i = 1; i <= 2; i++) {
                v = ENVIRON["V" i]; if (v == "") continue
                p = field_value(v, "package")
                if (p == "<bad>") print "<bad>"
                else if (p == "") print ENVIRON["N"]
                else if (p ~ /^"[^"\\]*"$/ || p ~ /^\047[^\047]*\047$/) print substr(p, 2, length(p) - 2)
                else print "<bad>"
            }
        }')
        if grep -qx '<bad>' <<<"$pkgs"; then
            die "[patch] $src.$name changed in the root Cargo.toml, but the package of the entry cannot be read (a field that is not read, or a package that is not a plain string); judge the plugin versions by hand."
        fi
        for pkg in $(printf '%s\n' "$pkgs" | sed -n '/./p' | sort -u); do
            # A changed patch still requires an unambiguous git source for the
            # name, even though the pin rule can pair distinct repositories.
            for side in before after; do
                # Counted by awk, not wc -l: BSD wc (macOS) pads the number with blanks.
                n=$(P="$pkg" awk -F '\t' '$1 == ENVIRON["P"] && $3 ~ /^git\+/ { print $3 }' "$WORK/lock.$side" | sort -u | awk 'END { print NR }')
                [ "$n" -le 1 ] || die "[patch] $src.$name changed, and Cargo.lock ($side) has $pkg from $n git sources, which the lock rules cannot tell apart; judge the plugin versions by hand."
            done
            rb=$(P="$pkg" awk -F '\t' '$1 == ENVIRON["P"] { print $1 "\t" $2 "\t" $3 }' "$WORK/lock.before" | sort)
            ra=$(P="$pkg" awk -F '\t' '$1 == ENVIRON["P"] { print $1 "\t" $2 "\t" $3 }' "$WORK/lock.after" | sort)
            if [ -z "$rb" ] && [ -z "$ra" ]; then
                die "[patch] $src.$name changed in the root Cargo.toml, but no package $pkg is in Cargo.lock; judge the plugin versions by hand."
            fi
            if [ "$rb" != "$ra" ]; then
                note "[patch] $src.$name changed; judged through Cargo.lock ($pkg)."
            else
                note "[patch] $src.$name changed, but Cargo.lock locks $pkg the same; no bump needed for it."
            fi
        done
    done < "$WORK/patch.changed"
}

# Match the manifest to Cargo.lock. Only this lookup accepts alternate spellings
# of the URL. The pin comparison still uses the repository URL as locked.
locked_git_rows() {  # <side> <package> <url>
    LC_ALL=C PKG="$2" URL="$3" awk -F '\t' '
        function canon_git_url(u) {
            sub(/\/$/, "", u)
            if (tolower(u) ~ /^[^:]+:\/\/github\.com\//) u = tolower(u)
            sub(/\.git$/, "", u)
            return u
        }
        # Lock v4 percent-encodes reference names. Decode bytes, including UTF-8,
        # without interpreting a literal plus sign as a space.
        function decode(s,    out, hex, byte) {
            out = ""
            while (match(s, /%[[:xdigit:]][[:xdigit:]]/)) {
                hex = toupper(substr(s, RSTART + 1, 2))
                byte = (index(digits, substr(hex, 1, 1)) - 1) * 16 + index(digits, substr(hex, 2, 1)) - 1
                if (byte < 32) return "<bad>"
                out = out substr(s, 1, RSTART - 1) sprintf("%c", byte)
                s = substr(s, RSTART + 3)
            }
            return out s
        }
        BEGIN { digits = "0123456789ABCDEF"; wanted = canon_git_url(ENVIRON["URL"]) }
        $1 == ENVIRON["PKG"] && $3 ~ /^git\+/ {
            url = substr($3, 5); sub(/[?#].*$/, "", url)
            if (canon_git_url(url) != wanted) next
            tail = substr($3, length(url) + 5)
            sha = tail; sub(/^.*#/, "", sha)
            if (tail !~ /#/ || length(sha) != 40 || sha ~ /[^0-9a-f]/) { print "<bad>"; next }
            sub(/#[^#]*$/, "", tail)
            if (tail != "" && tail !~ /^\?(rev|branch|tag)=/) { print "<bad>"; next }
            print decode(substr(tail, 2)) "\t" sha "\t" url
        }' "$WORK/lock.$1"
}

# Look up the value after the first tab, preserving tabs inside it.
dep_value() {  # <key> <file>
    K="$1" awk -F '\t' '$1 == ENVIRON["K"] { print substr($0, length($1) + 2) }' "$2"
}

# Set DEP_BEFORE and DEP_AFTER to the package names, empty for an absent entry.
root_dep_names() {
    local key="$1" side pkg
    DEP_BEFORE=$(dep_value "$key" "$WORK/depnames.before") || die "cannot read the package of $key (before)."
    DEP_AFTER=$(dep_value "$key" "$WORK/depnames.after") || die "cannot read the package of $key (after)."
    for side in before after; do
        if [ "$side" = before ]; then pkg="$DEP_BEFORE"; else pkg="$DEP_AFTER"; fi
        [ "$pkg" != "<unreadable>" ] \
            || die "[workspace.dependencies] $key changed in the root Cargo.toml, but the package name of the entry cannot be read on the $side side (an escape, or a line of the entry that is not read); judge the plugin versions by hand."
    done
}

# A removed rename points at a different package. Check both names for entry changes.
link_root_dep() {  # <key>
    local key="$1" pb="$DEP_BEFORE" pa="$DEP_AFTER" linked=""
    LINKED=""
    # plugins_linking resets LINKED. Call it outside command substitution so die ends the check.
    if [ -n "$pb" ]; then plugins_linking "$pb"; linked="$LINKED"; fi
    if [ -n "$pa" ] && [ "$pa" != "$pb" ]; then plugins_linking "$pa"; linked="$linked $LINKED"; fi
    # Plugin directories have no spaces, so word splitting is intended.
    # shellcheck disable=SC2086
    LINKED=$(printf '%s\n' $linked | sed -n '/./p' | sort -u | sed 's/^/ /' | tr -d '\n')
    if [ -z "$LINKED" ]; then
        # A crate that is locked but outside every plugin closure cannot change a plugin.
        { [ -n "$pb" ] && in_either_lock "$pb"; } && return
        { [ -n "$pa" ] && in_either_lock "$pa"; } && return
        die "[workspace.dependencies] $key changed in the root Cargo.toml, but no package ${pa:-$pb} is in Cargo.lock; judge the plugin versions by hand."
    fi
}

# A query match alone cannot disambiguate multiple revisions of the same
# package in one repository. Require exactly one candidate on each side.
judge_root_sources() {
    local key sb sa side spec url ref rows locked sha old new label where old_url new_url
    LC_ALL=C comm -3 "$WORK/depsrc.before" "$WORK/depsrc.after" | first_field | sort -u > "$WORK/depsrc.changed" \
        || die "cannot compare [workspace.dependencies] sources."
    while IFS= read -r key; do
        sb=$(dep_value "$key" "$WORK/depsrc.before") || die "cannot read the source of $key (before)."
        sa=$(dep_value "$key" "$WORK/depsrc.after") || die "cannot read the source of $key (after)."
        root_dep_names "$key"
        if [ "${sb%%"$TAB"*}" = "<bad>" ] || [ "${sa%%"$TAB"*}" = "<bad>" ]; then
            die "[workspace.dependencies] $key changed, but its git source cannot be read."
        fi
        # Additions, removals and switches between git and other source kinds
        # change the entry itself.
        [ -n "$sb" ] && [ -n "$sa" ] || continue
        [ "$DEP_BEFORE" = "$DEP_AFTER" ] || continue  # A rename changes the entry.
        link_root_dep "$key"
        [ -n "$LINKED" ] || continue
        lock_rows_both "[workspace.dependencies] $key"
        for side in after before; do
            if [ "$side" = after ]; then spec=$sa; where=""; else spec=$sb; where=" (before)"; fi
            url=${spec%%"$TAB"*}
            ref=${spec#*"$TAB"}
            rows=$(locked_git_rows "$side" "$DEP_AFTER" "$url") || die "cannot read Cargo.lock ($side)."
            if [[ "$rows" != *"$TAB"* || "$rows" == *$'\n'* || "${rows%%"$TAB"*}" != "$ref" ]]; then
                die "Cargo.lock$where does not resolve [workspace.dependencies] $key ($url ${ref:-default branch}); update the lock."
            fi
            locked=${rows#*"$TAB"}
            sha=${locked%%"$TAB"*}
            if [ "$side" = after ]; then
                new=$sha
                new_url=${locked#*"$TAB"}
                label="$url ${ref:-default branch}"
            else
                old=$sha
                old_url=${locked#*"$TAB"}
                label="Cargo.toml [workspace.dependencies] $key: $url ${ref:-default branch} → $label"
            fi
        done
        if [ "$old" = "$new" ]; then
            note "$label, locked at the same commit ${new:0:8}; no bump needed for it."
        else
            outside_has Cargo.lock || die "[workspace.dependencies] $key resolves to a different commit, but Cargo.lock did not change."
            # An entry can switch to another dependency's existing pin while
            # Cargo.lock only loses the old row. The pin rule would compare
            # against the other dependency or see no move at all.
            if [ "$old_url" != "$new_url" ]; then
                PKG="$DEP_AFTER" URL="$new_url" SHA="$new" awk '
                    $1 == ENVIRON["PKG"] && $3 ~ /^git\+/ {
                        u = substr($3, 5); sub(/[?#].*$/, "", u)
                        s = $3; sub(/^.*#/, "", s)
                        if (u == ENVIRON["URL"] || s == ENVIRON["SHA"]) exit 1
                    }' "$WORK/lock.before" \
                    || die "[workspace.dependencies] $key switched to a different commit whose URL or SHA was already locked for $DEP_AFTER; judge the plugin versions by hand."
            fi
            note "$label, ${old:0:8} → ${new:0:8}; judged as a pin move."
        fi
    done < "$WORK/depsrc.changed"
}

# Judge git URLs and references by the commits Cargo.lock resolves. Any other
# field change or switch of source kind still counts as an entry change.
judge_root_manifest() {
    local before="$BEFORE_REV:Cargo.toml" after sec key val_b val_a p
    after=$(after_ref Cargo.toml)
    if ! exists_at "$before" || ! exists_at "$after"; then
        die "the root Cargo.toml is missing on one side of the range."
    fi
    toml_lines "$before" > "$WORK/root.before" || die "cannot read the root Cargo.toml at $BEFORE_REV."
    toml_lines "$after" > "$WORK/root.after" || die "cannot read the root Cargo.toml at ${AFTER_PREFIX:-the index}."
    if grep -q '^<unreadable>' "$WORK/root.before" "$WORK/root.after"; then
        die "cannot read the root Cargo.toml; judge the plugin versions by hand:
$(grep -h '^<unreadable>' "$WORK/root.before" "$WORK/root.after" | cut -f2- | sort -u | sed 's/^/    /')"
    fi
    local profiles_changed=0 nsec
    while IFS= read -r sec; do
        # ENVIRON, not -v: awk would read the backslashes of a name as escapes.
        if cmp -s <(S="$sec" awk -F '\t' '$1 == ENVIRON["S"]' "$WORK/root.before") \
                  <(S="$sec" awk -F '\t' '$1 == ENVIRON["S"]' "$WORK/root.after"); then
            continue
        fi
        # Quotes and spaces around the dots do not change the table cargo reads.
        nsec=$(printf '%s' "$sec" | tr -d "\"' ")
        case "$nsec" in
            workspace.dependencies|workspace.dependencies.*) ;;  # by entry, below
            profile|profile.*) profiles_changed=1 ;;  # by profile, below
            patch.*) ;;  # by entry, below
            workspace.lints|workspace.lints.*) ;;
            *) die "[${sec:-top level}] changed in the root Cargo.toml; judge the plugin versions by hand." ;;
        esac
    done <<EOF2
$(cut -f1 "$WORK/root.before" "$WORK/root.after" | sort -u)
EOF2
    [ "$profiles_changed" = 0 ] || judge_profiles
    judge_patch_entries
    dep_entries "$WORK/root.before" "$WORK/depnames.before" "$WORK/depsrc.before" > "$WORK/deps.before" \
        || die "cannot read [workspace.dependencies] at $BEFORE_REV."
    dep_entries "$WORK/root.after" "$WORK/depnames.after" "$WORK/depsrc.after" > "$WORK/deps.after" \
        || die "cannot read [workspace.dependencies] at ${AFTER_PREFIX:-the index}."
    judge_root_sources
    while IFS= read -r key; do
        [ -n "$key" ] || continue
        if [ "$key" = "<unparsed>" ]; then
            die "cannot read a changed line of [workspace.dependencies] in the root Cargo.toml:
$(awk -F '\t' '$1 == "<unparsed>"' "$WORK/deps.before" "$WORK/deps.after" | sort | uniq -u | cut -f2- | sed 's/^/    /')"
        fi
        val_b=$(dep_value "$key" "$WORK/deps.before")
        val_a=$(dep_value "$key" "$WORK/deps.after")
        root_dep_names "$key"
        link_root_dep "$key"
        [ -n "$LINKED" ] || continue
        for p in $LINKED; do
            add_dirty "$p" "Cargo.toml [workspace.dependencies] $key: ${val_b:-<none>} → ${val_a:-<none>}"
        done
        PIN_SUMMARY="$PIN_SUMMARY
    $key ${val_b:-<none>} → ${val_a:-<none>} (Cargo.toml [workspace.dependencies]); plugins: ${LINKED# }"
    done <<EOF2
$(comm -3 "$WORK/deps.before" "$WORK/deps.after" | first_field | sort -u)
EOF2
}

# ── Archive inputs outside the crates ────────────────────────────────────────
# The notice set, .gitattributes, and the packaging code go into or decide every plugin
# archive. scripts/lib/archive-inputs.txt lists them and how each is compared. The archive
# bytes are not reproducible (tar keeps mtimes), so the git content decides. These helpers
# write to a file and are called without command substitution, so that die ends the check.

# The list is read from the two trees that are judged, not from the running script, so that
# a commit cannot drop an input from the list and change it at once.
ARCHIVE_INPUTS=scripts/lib/archive-inputs.txt
ARCHIVE_SUMMARY=""
TAB=$(printf '\t')

# Whether OUTSIDE has <path>, or a path under it when <path> ends with "/".
outside_touches() {  # <path>
    local q
    # A name git quotes does not match in OUTSIDE: stop when it is the path or under it.
    while IFS= read -r -d '' q; do
        git_quotes "$q" || continue
        case "$1" in
            */) case "$q" in "$1"*) die "$q changed in the archive input $1, but $QUOTED_NOTE." ;; esac ;;
            *) [ "$q" != "$1" ] || die "the archive input $q changed, but $QUOTED_NOTE." ;;
        esac
    done < "$WORK/outside.z"
    case "$1" in
        */) P="$1" awk 'index($0, ENVIRON["P"]) == 1 { f = 1 } END { exit !f }' <<<"$OUTSIDE" ;;
        *) outside_has "$1" ;;
    esac
}

# The checksum of a packaging script at <ref>, into <out>. The text is compared as it is: a
# line that starts with # can be data of a string, a here-document, or a continued line,
# which only a shell parser could tell from a comment.
script_norm() {  # <ref> <out file>
    if ! exists_at "$1"; then printf '<absent>' > "$2"; return 0; fi
    git show "$1" | cksum > "$2" || die "cannot read $1."
}

# The checksum of the regions of <path> at <ref> that <regions> names ("how<TAB>open<TAB>close"
# lines), into <out>. Stops when the file exists but a region cannot be found or is not closed.
region_of() {  # <ref> <path> <regions file> <out file>
    local ref="$1" path="$2" regions="$3" out="$4" how open close where
    if ! exists_at "$ref"; then printf '<absent>' > "$out"; return 0; fi
    where="${ref%%:*}"; where="${where:-the index}"
    git show "$ref" > "$WORK/region.src" || die "cannot read $path at $where."
    : > "$WORK/region.out"
    while IFS="$TAB" read -r how open close; do
        [ -n "$how" ] || continue
        case "$how" in
            block) [ -n "$close" ] || die "$ARCHIVE_INPUTS: the block region $open of $path has no closing pattern." ;;
            line|top|job) ;;
            *) die "$ARCHIVE_INPUTS: unknown region kind '$how' for $path." ;;
        esac
        # ENVIRON, not -v: awk would read the backslashes of the patterns as escapes.
        if ! R_HOW="$how" R_OPEN="$open" R_CLOSE="$close" awk '
            function keep(s) { print s }
            BEGIN { how = ENVIRON["R_HOW"]; opn = ENVIRON["R_OPEN"]; cls = ENVIRON["R_CLOSE"]
                    print "@ " opn }
            # Markers and boundaries are read without a trailing comment and trailing blanks.
            { b = $0; sub(/[[:space:]]+#.*$/, "", b); sub(/[[:space:]]+$/, "", b) }
            how == "line" { if (b ~ opn) { found = 1; keep($0) } next }
            state == 0 {
                if (b ~ opn) { state = 1; found = 1; keep($0); match($0, /^ */); kin = RLENGTH }
                next
            }
            state != 1 { next }
            how == "block" {
                if (b ~ cls) { keep($0); state = 2; next }
                # A new function or array starts: this block was not closed.
                if ($0 ~ /^[A-Za-z_][A-Za-z0-9_]*(=\(|[[:space:]]*\(\))/) { bad = NR; exit }
                keep($0); next
            }
            how == "top" && /^[^[:space:]#]/ { state = 2; next }
            how == "job" && (b ~ /^  [A-Za-z0-9_-]+:$/ || /^[^[:space:]#]/) { state = 2; next }
            # Comment lines that start no deeper than the region key, and blank lines, wait in
            # held: before more region text they belong to the region, before the end of a top
            # or job region (or of the file) they belong to what follows. A deeper line can be
            # data of a block scalar and always counts.
            how != "block" && ($0 ~ /^[[:space:]]*$/ || ($0 ~ /^ *#/ && match($0, /^ */) && RLENGTH <= kin)) {
                held = held $0 "\n"; next
            }
            how != "block" && held != "" { printf "%s", held; held = "" }
            { keep($0) }
            END {
                if (!found) { print "cannot find the line " opn > "/dev/stderr"; exit 3 }
                if (how == "block" && state == 1) {
                    print "the block from " opn " is not closed by " cls (bad ? " before line " bad : "") > "/dev/stderr"
                    exit 3
                }
            }' "$WORK/region.src" >> "$WORK/region.out" 2>"$WORK/region.err"; then
            die "$path at $where: $(cat "$WORK/region.err"). The archive input regions are listed in $ARCHIVE_INPUTS; judge the plugin versions by hand or fix the list."
        fi
    done <<EOF2
$(cat "$regions")
EOF2
    cksum < "$WORK/region.out" > "$out"
}

# The list of <side> into <out> without comment and blank lines; returns 1 when the tree has
# no list.
archive_list_at() {  # <side> <out file>
    local ref
    ref=$(side_ref "$1" "$ARCHIVE_INPUTS")
    : > "$2"
    exists_at "$ref" || return 1
    git show "$ref" > "$WORK/list.src" || die "cannot read $ARCHIVE_INPUTS ($1)."
    awk '/^[[:space:]]*(#|$)/ { next } { print }' "$WORK/list.src" > "$2" \
        || die "cannot read $ARCHIVE_INPUTS ($1)."
}

# The region lines of <path> in <list> as "how<TAB>open<TAB>close", in list order.
regions_in() {  # <list file> <path> <out file>
    P="$2" awk -F '\t' '$1 == "region" && $2 == ENVIRON["P"] { print $3 "\t" $4 "\t" $5 }' "$1" > "$3" \
        || die "cannot read the region lines of $2."
}

# Checks the after side of the list on every run, like the path patch check, so that
# something committed earlier keeps blocking: a script or shell region file must source only
# files the list names, by a path written out; and a job region of a workflow may use only
# actions written as owner/repo@ref, since the list does not judge the content of others.
check_archive_structure() {
    local kind path how ref names sk ln target line
    names=$(awk -F '\t' '$1 == "blob" || $1 == "script" || $1 == "region" { print $2 }' "$WORK/list.after" | sort -u)
    # The packaging copies a blob input with cp, which follows a symbolic link, so a link would
    # let the target change without a change of the listed path.
    while IFS= read -r path; do
        [ -n "$path" ] || continue
        archive_blob_id after "$path" | awk '$2 == "120000" { print "    " $1 }' > "$WORK/structure.links" \
            || die "cannot list $path (after)."
        if [ -s "$WORK/structure.links" ]; then
            die "the archive input $path is or holds a symbolic link, which the archive would follow to a file the gate does not judge; judge the plugin versions by hand:
$(cat "$WORK/structure.links")"
        fi
    done <<EOF2
$(awk -F '\t' '$1 == "blob" { print $2 }' "$WORK/list.before" "$WORK/list.after" | sort -u)
EOF2
    while IFS="$TAB" read -r kind path how; do
        [ -n "$path" ] || continue
        ref=$(after_ref "$path")
        exists_at "$ref" || continue
        git show "$ref" > "$WORK/structure.src" || die "cannot read $path (after)."
        case "$kind" in
            region) case "$how" in job) ;; block|line) ;; *) continue ;; esac ;;
        esac
        if [ "$kind" = region ] && [ "$how" = job ]; then
            # A file, not <( ): bash 3.2 (macOS) closes a <( ) given to a function once the
            # function has run its first command, before region_of reads it.
            P="$path" awk -F '\t' '$1 == "region" && $2 == ENVIRON["P"] && $3 == "job" { print $3 "\t" $4 "\t" $5 }' "$WORK/list.after" > "$WORK/structure.regions"
            region_of "$ref" "$path" "$WORK/structure.regions" "$WORK/structure.cksum"
            # The package job is read line by line as indentation, "- " items, a key, and a
            # value; text inside a scalar value is not read. A uses key passes only with
            # owner/repo@ref or owner/repo/path@ref as its value on the same line, quoted or
            # not, maybe with a trailing comment (U otherwise: a local action or workflow, a
            # Docker image, a value on the next line or in a block scalar). YAML forms that
            # could spell a uses key another way stop the check too (Y): an explicit key (?), a
            # double-quoted key with a backslash escape, a merge key (<<), a key or an item that
            # starts with a tag (!), an anchor (&), an alias (*), or a flow collection ({ [),
            # and a value that starts with one of these, and a quote in the place of a key (at
            # the start of a line or after "- ") that the line does not close. A one-line flow
            # sequence of plain words ([self-hosted, Linux, X64]) cannot hold a key and passes.
            # The body of a block scalar (run: |) and the rest of a quoted value over several
            # lines are data.
            awk '
                function lead(t) { match(t, /^ */); return RLENGTH }
                # The position of the quote that ends the quoted scalar at the start of t, or 0.
                function qend(t,   qc, i, c) {
                    qc = substr(t, 1, 1)
                    for (i = 2; i <= length(t); i++) {
                        c = substr(t, i, 1)
                        if (qc == "\"" && c == "\\") { i++; continue }
                        if (c == qc) {
                            if (qc == "\047" && substr(t, i + 1, 1) == "\047") { i++; continue }
                            return i
                        }
                    }
                    return 0
                }
                function y() { print "Y\t    " $0 }
                /^@ / { next }
                blk >= 0 { if ($0 ~ /^[[:space:]]*$/ || lead($0) > blk) next; blk = -1 }
                mq != "" { if (qend(mq $0)) mq = ""; next }
                /^[[:space:]]*(#|$)/ { next }
                {
                    r = $0; sub(/^ */, "", r); seq = 0
                    while (r ~ /^-([[:space:]]|$)/) { r = substr(r, 2); sub(/^[[:space:]]+/, "", r); seq = 1 }
                    col = length($0) - length(r)
                    if (r == "") next
                    if (r ~ /^\?([[:space:]]|$)/ || (seq && r ~ /^[{[&*!]/)) { y(); next }
                    # The key: a quoted scalar or plain text, followed by ": " or a final ":".
                    if (r ~ /^["\047]/) {
                        e = qend(r)
                        # A quote in the place of a key that the line does not close.
                        if (e == 0) { y(); next }
                        v = substr(r, e + 1)
                        if (v !~ /^[[:space:]]*:([[:space:]]|$)/) next
                        key = substr(r, 1, e); sub(/^[[:space:]]*:/, "", v)
                        if (key ~ /^"/ && key ~ /\\/) { y(); next }
                        name = substr(key, 2, e - 2)
                    } else if (match(r, /:([[:space:]]|$)/)) {
                        key = substr(r, 1, RSTART - 1); v = substr(r, RSTART + 1); name = key
                        sub(/[[:space:]]+$/, "", name)
                        if (key ~ /^[{[&*!]/) { y(); next }
                    } else next
                    if (name == "<<") { y(); next }
                    sub(/^[[:space:]]+/, "", v)
                    # The value: quoted, plain without a trailing comment, or a block scalar.
                    if (v ~ /^["\047]/) {
                        e = qend(v)
                        if (e == 0) { mq = substr(v, 1, 1); val = "" } else val = substr(v, 2, e - 2)
                    } else {
                        val = v; sub(/(^|[[:space:]]+)#.*$/, "", val); sub(/[[:space:]]+$/, "", val)
                        if (val ~ /^[&*!{]/ || (val ~ /^\[/ && val !~ /^\[[^][{}:&*!?"\047#]*\]$/)) { y(); next }
                    }
                    if (name == "uses" && val !~ /^[A-Za-z0-9_-][A-Za-z0-9_.-]*\/[A-Za-z0-9_.-]+(\/[^@[:space:]]+)?@[A-Za-z0-9_.\/-]+$/) {
                        print "U\t    " $0
                    }
                    # A block scalar starts: its body is the lines indented deeper than its key.
                    if (v !~ /^["\047]/ && val ~ /^[|>][-+0-9]*$/) blk = col
                }
            ' blk=-1 "$WORK/region.out" > "$WORK/structure.uses" || die "cannot read $path (after)."
            if grep -q '^U' "$WORK/structure.uses"; then
                die "a job that builds the archives in $path has a uses: value that is not owner/repo@ref or owner/repo/path@ref on its line (a local action or workflow, a Docker image, or a form the gate does not read), whose content is not judged; judge the plugin versions by hand:
$(sed -n "s/^U$TAB//p" "$WORK/structure.uses")"
            fi
            if [ -s "$WORK/structure.uses" ]; then
                die "a job that builds the archives in $path uses a YAML form the gate does not read (an explicit ? key, a double-quoted key with a backslash escape, a merge key, a tag, an anchor, an alias, a flow collection, or a quote in the place of a key that its line does not close), which could spell a uses: key another way; judge the plugin versions by hand:
$(sed -n "s/^Y$TAB//p" "$WORK/structure.uses")"
            fi
            continue
        fi
        # A source or . in command position: at the start of a line, after one of ; & | ( ) and
        # the words { and }, inside $( ), <( ), >( ) and backticks, after the ) of a case
        # pattern, after then do else elif if while until ! coproc (and its name) time exec
        # builtin command (and their - options), after an assignment (also a[i]= and +=), and
        # after a redirection. Quoted text, text after an unquoted #, the words after a
        # substitution that ends inside a word, case patterns, and here-document bodies are no
        # commands, except the substitutions in a body whose end word has no quote or
        # backslash; the word after source or . is its target, without its quotes. A command
        # word written with a backslash or with $'...' or $"..." quoting is not read: it stops
        # the check (Q), and so do a here-document without its end word (H), a quote that
        # is still open at the end of the file (O), and a substitution, arithmetic, or ${ }
        # still open there (P). A here-document starts at << or <<- outside
        # quotes, also inside a word (cat<<EOF), but not at <<< or in arithmetic ($(( )),
        # (( )), for (( ))), where << is a shift. ${ } is part of its word up to its closing
        # brace, and the substitutions inside it and inside arithmetic are read as commands.
        awk '
            # Ends a word. raw is the word as written, word the word without its quotes.
            function endword(   w, r, cop, d, dr, h) {
                if (!inword) return
                w = word; r = raw; h = hst; word = ""; raw = ""; inword = 0; hst = -1
                cop = coproc; coproc = 0
                # A here-document: its body runs from the next line to its end word. With a
                # quote or a backslash in the end word the body is data; without, only the
                # substitutions in it are read.
                if (hdnext) {
                    d = w; gsub(/\\/, "", d); hw[++hn] = d; hdash[hn] = hdnext - 1
                    hquo[hn] = (r ~ /["\047\\]/); hdnext = 0; redir = 0; return
                }
                # << or <<- anywhere outside quotes (cat<<EOF, cmd>f<<EOF), not <<<.
                if (h >= 0) {
                    d = substr(w, h + 1); sub(/^<<-?/, "", d); gsub(/\\/, "", d)
                    dr = substr(r, hrst + 1); sub(/^<<-?/, "", dr)
                    if (dr == "") hdnext = hdsh ? 2 : 1
                    else { hw[++hn] = d; hdash[hn] = hdsh; hquo[hn] = (dr ~ /["\047\\]/) }
                    w = substr(w, 1, h); r = substr(r, 1, hrst)
                    if (w ~ /^[0-9]*$/) return
                }
                if (redir) { redir = 0; return }
                if (want) { print "S\t" NR "\t" w "\t" $0; want = 0; cmd = 0; return }
                # The words of a case statement up to in, and its patterns up to ), are no commands.
                if (pat) { if (w == "esac") { pat = 0; cases--; cmd = 0 } return }
                if (casehead) { if (w == "in") { casehead = 0; pat = 1; cases++ } return }
                if (!cmd) return
                # A redirection before the command, with its target attached or next.
                if (r ~ /^[0-9]*(<<<|<>|<&|>&|>>|>\||&>>|&>|<|>)/) {
                    if (r ~ /^[0-9]*(<<<|<>|<&|>&|>>|>\||&>>|&>|<|>)$/) redir = 1
                    return
                }
                if (opts && w ~ /^-/) return
                opts = 0
                if (w ~ /^[A-Za-z_][A-Za-z0-9_]*(\[[^]]*\])?\+?=/) return
                if (r ~ /\\|\$\047|\$"/) { print "Q\t" NR "\t" r "\t" $0; cmd = 0; return }
                if (w == "source" || w == ".") { want = 1; cmd = 0; return }
                if (w ~ /^(time|command|exec|builtin)$/) { opts = 1; return }
                if (w == "coproc") { coproc = 1; return }
                if (w == "case") { casehead = 1; cmd = 0; return }
                if (w == "esac" && cases > 0) { cases--; cmd = 0; return }
                if (w ~ /^(then|do|else|elif|if|while|until|!|\{|\})$/) return
                if (cop && w ~ /^[A-Za-z_][A-Za-z0-9_]*$/) return
                cmd = 0
            }
            # After a separator a command starts.
            function sep() { want = 0; opts = 0; redir = 0; coproc = 0; cmd = 1 }
            # $( ), <( ), >( ), and backticks: the text inside is commands; the substitution is
            # part of the word around it, and the state outside comes back after it. A new line
            # inside it starts a command, as at the top level. $(( )) and (( )) are arithmetic
            # (A): only the command substitutions inside are read, and a new line starts nothing.
            function opensub(t) {
                sd++; st[sd] = t; sl[sd] = NR; pc[sd] = 0; bd[sd] = 0; sw[sd] = word; sr[sd] = raw
                scmd[sd] = cmd; swant[sd] = want; sopts[sd] = opts; sredir[sd] = redir; shst[sd] = hst
                word = ""; raw = ""; inword = 0; hst = -1; sep()
            }
            function closesub(arith) {
                if (arith) { word = ""; raw = ""; inword = 0 } else endword()
                word = sw[sd] "$()"; raw = sr[sd] "$()"; inword = 1; hst = shst[sd]
                cmd = scmd[sd]; want = swant[sd]; opts = sopts[sd]; redir = sredir[sd]; sd--
            }
            BEGIN { hst = -1; sd = 0 }
            # A line of a here-document body outside the substitutions in it: its end word,
            # data (a quoted end word), or text whose substitutions are read (below).
            hmode && sd == hbase && bd[sd] == 0 {
                l = $0
                if (hdash[hi]) sub(/^\t+/, "", l)
                if (l == hw[hi]) {
                    if (++hi > hn) { hmode = 0; hn = 0; word = ""; raw = ""; inword = 0 }
                    next
                }
                if (hquo[hi]) next
            }
            {
                s = $0; n = length(s)
                if (q == "" && !cont && !(sd > 0 && st[sd] == "A")) { cmd = 1; want = 0; opts = 0; redir = 0; coproc = 0 }
                cont = 0
                for (i = 1; i <= n; i++) {
                    c = substr(s, i, 1)
                    c2 = substr(s, i + 1, 1); c3 = substr(s, i + 2, 1)
                    # The body of a here-document with an unquoted end word: quotes are text, a
                    # backslash escapes the next character, and $( ), $(( )), backticks, and ${ }
                    # are read as outside quotes. The body goes on where they close.
                    if (hmode && sd == hbase) {
                        if (c == "\\") { i++; continue }
                        if (c == "$" && c2 == "{") { if (!bd[sd]) bl[sd] = NR; bd[sd]++; i++; continue }
                        if (c == "$" && c2 == "(") { i++; if (c3 == "(") { i++; opensub("A") } else opensub("("); continue }
                        if (c == "`") { opensub("`"); continue }
                        if (bd[sd] > 0 && c == "}") bd[sd]--
                        continue
                    }
                    if (q == "\047") { raw = raw c; if (c == "\047") q = ""; else word = word c; continue }
                    if (q == "\"") {
                        raw = raw c
                        if (c == "\\" && i < n) { i++; raw = raw substr(s, i, 1); word = word "\\" substr(s, i, 1); continue }
                        if (c == "\"") q = ""; else word = word c
                        continue
                    }
                    if (c == "\\") {
                        if (i == n) { cont = 1; break }
                        i++; word = word "\\" substr(s, i, 1); raw = raw "\\" substr(s, i, 1); inword = 1; continue
                    }
                    if (c == "\047" || c == "\"") { q = c; qline = NR; raw = raw c; inword = 1; continue }
                    # Arithmetic: parentheses are counted, << is a shift.
                    if (sd > 0 && st[sd] == "A") {
                        if (c == "$" && c2 == "(") { i++; if (c3 == "(") { i++; opensub("A") } else opensub("("); continue }
                        if (c == "`") { opensub("`"); continue }
                        if (c == "(") { pc[sd]++; continue }
                        if (c == ")") { if (pc[sd] > 0) pc[sd]--; else if (c2 == ")") { i++; closesub(1) } }
                        continue
                    }
                    # ${ }: part of the word, up to its closing brace; substitutions inside are read.
                    if (c == "$" && c2 == "{") { if (!bd[sd]) bl[sd] = NR; bd[sd]++; word = word "${"; raw = raw "${"; inword = 1; i++; continue }
                    if (bd[sd] > 0) {
                        if (c == "}") bd[sd]--
                        else if (c == "$" && c2 == "(") {
                            word = word c; raw = raw c; inword = 1; i++
                            if (c3 == "(") { i++; opensub("A") } else opensub("(")
                            continue
                        }
                        else if (c == "`") { opensub("`"); continue }
                        word = word c; raw = raw c; continue
                    }
                    if (c == "#" && !inword) break
                    if (c == " " || c == "\t") { endword(); continue }
                    # >& <& >| belong to a redirection word; &> and &>> start one.
                    if ((c == "&" || c == "|") && inword && raw ~ /[<>]$/) { word = word c; raw = raw c; continue }
                    if (c == "&" && c2 == ">") { endword(); word = c; raw = c; inword = 1; continue }
                    # << outside quotes starts a here-document, <<< does not.
                    if (c == "<" && c2 == "<" && c3 != "<" && raw !~ /<$/) { hst = length(word); hrst = length(raw); hdsh = (c3 == "-") }
                    if (c == "(" && inword && raw ~ /\$$/ && c2 == "(") { i++; opensub("A"); continue }
                    if (c == "(" && !inword && c2 == "(") { i++; opensub("A"); continue }
                    if (c == "(" && inword && raw ~ /[$<>]$/) { opensub("("); continue }
                    if (c == "`") { if (sd > 0 && st[sd] == "`") closesub(); else opensub("`"); continue }
                    if (c == ")" && pat) { endword(); pat = 0; sep(); continue }
                    if (c == ")" && sd > 0 && st[sd] == "(" && pc[sd] == 0) { closesub(); continue }
                    if (c == ";") {
                        endword()
                        if (c2 == ";") { i++; if (substr(s, i + 1, 1) == "&") i++; if (cases > 0) pat = 1 }
                        else if (c2 == "&") { i++; if (cases > 0) pat = 1 }
                        sep(); continue
                    }
                    if (c == "|" || c == "(") {
                        endword()
                        if (pat) continue
                        if (c == "(" && sd > 0) pc[sd]++
                        sep(); continue
                    }
                    if (c == ")") { endword(); if (sd > 0) pc[sd]--; sep(); continue }
                    if (c == "&") { endword(); sep(); continue }
                    word = word c; raw = raw c; inword = 1
                }
                if (q == "" && !cont && !(sd > 0 && st[sd] == "A") && bd[sd] == 0 && !(hmode && sd == hbase)) {
                    endword(); if (hn > 0 && !hdnext && !hmode) { hmode = 1; hi = 1; hbase = sd }
                }
            }
            END {
                if (hmode) print "H\t" NR "\t" hw[hi] "\t"
                if (q != "") print "O\t" qline "\t" q "\t"
                # A substitution, arithmetic, or ${ } still open at the end of the file.
                if (sd > 0) print "P\t" sl[1] "\t" (st[1] == "A" ? "((" : st[1] == "`" ? "`" : "(") "\t"
                else if (bd[0] > 0) print "P\t" bl[0] "\t${\t"
            }
        ' "$WORK/structure.src" > "$WORK/structure.sources" || die "cannot read $path (after)."
        while IFS="$TAB" read -r sk ln target line; do
            [ -n "$ln" ] || continue
            if [ "$sk" = H ]; then
                die "$path has a here-document whose end word $target is not found by the end of the file, so the source check cannot tell its text from commands; judge the plugin versions by hand."
            fi
            if [ "$sk" = O ]; then
                die "$path line $ln opens a quote ($target) that is not closed by the end of the file, so the source check cannot tell text from commands; judge the plugin versions by hand."
            fi
            if [ "$sk" = P ]; then
                die "$path line $ln opens $target that is not closed by the end of the file, so the source check cannot tell where its commands end; judge the plugin versions by hand."
            fi
            if [ "$sk" = Q ]; then
                die "$path line $ln has a command word written with a backslash or with \$'...' or \$\"...\" quoting ($target), which the source check does not read; write it plainly or judge the plugin versions by hand:
    $line"
            fi
            target=${target#\"}; target=${target%\"}; target=${target#\'}; target=${target%\'}
            target=${target#./}
            case "$target" in
                *[!A-Za-z0-9_./-]*|'')
                    die "$path line $ln sources a file whose path is not written out, so the list cannot name it; judge the plugin versions by hand:
    $line" ;;
            esac
            printf '%s\n' "$names" | grep -qxF "$target" \
                || die "$path line $ln sources $target, which $ARCHIVE_INPUTS does not list, so its changes would not be judged; add it to the list:
    $line"
        done < "$WORK/structure.sources"
    done <<EOF2
$(awk -F '\t' '$1 == "script" || $1 == "region" { print $1 "\t" $2 "\t" $3 }' "$WORK/list.after" | awk '!seen[$0]++')
EOF2
}

# The inputs of the lists of both sides that changed. blob and script lines count from either
# list, so a line that one side drops is still judged. The region lines of a path are compared
# first: when they differ between the lists, the path counts as changed. A side without a
# list uses the list of the other side; without a list on either side nothing is judged here.
judge_archive_inputs() {
    local kind path changed="" shown seen=" " a b p f has_b=1 has_a=1
    # A file directly in SCAN_ROOT belongs to no crate. crates/.gitattributes decides how the
    # files of every crate check out, so such a file counts as an archive input.
    # One path per line: a path may hold spaces.
    while IFS= read -r f; do
        case "$f" in "$SCAN_ROOT"/*/*) ;; "$SCAN_ROOT"/?*) changed="$changed
$f" ;; esac
    done <<EOF2
$CHANGED
EOF2
    archive_list_at before "$WORK/list.before" || has_b=0
    # An earlier format of the list left parts of a script out with except lines. Dropped on the
    # before side, they only widen the comparison; on the after side they are an unknown kind.
    awk -F '\t' '$1 != "except"' "$WORK/list.before" > "$WORK/list.before.kept" \
        || die "cannot read $ARCHIVE_INPUTS (before)."
    mv "$WORK/list.before.kept" "$WORK/list.before" || die "cannot read $ARCHIVE_INPUTS (before)."
    archive_list_at after "$WORK/list.after" || has_a=0
    if [ "$has_b" = 0 ] && [ "$has_a" = 1 ]; then cp "$WORK/list.after" "$WORK/list.before"; fi
    if [ "$has_a" = 0 ] && [ "$has_b" = 1 ]; then cp "$WORK/list.before" "$WORK/list.after"; fi
    check_archive_structure
    while IFS="$TAB" read -r kind path _; do
        [ -n "$kind" ] || continue
        [ -n "$path" ] || die "$ARCHIVE_INPUTS: a $kind line without a path."
        case "$seen" in *" $kind:$path "*) continue ;; esac
        seen="$seen$kind:$path "
        case "$kind" in
            blob)
                outside_touches "$path" || continue
                a=$(archive_blob_id before "$path"); b=$(archive_blob_id after "$path") ;;
            script)
                outside_touches "$path" || continue
                script_norm "$BEFORE_REV:$path" "$WORK/archive.before"
                script_norm "$(after_ref "$path")" "$WORK/archive.after"
                a=$(cat "$WORK/archive.before"); b=$(cat "$WORK/archive.after") ;;
            region)
                regions_in "$WORK/list.before" "$path" "$WORK/regions.before"
                regions_in "$WORK/list.after" "$path" "$WORK/regions.after"
                if ! cmp -s "$WORK/regions.before" "$WORK/regions.after"; then
                    a=list-before; b=list-after
                else
                    outside_touches "$path" || continue
                    region_of "$BEFORE_REV:$path" "$path" "$WORK/regions.after" "$WORK/archive.before"
                    region_of "$(after_ref "$path")" "$path" "$WORK/regions.after" "$WORK/archive.after"
                    a=$(cat "$WORK/archive.before"); b=$(cat "$WORK/archive.after")
                fi ;;
            *) die "$ARCHIVE_INPUTS: unknown kind '$kind' for $path." ;;
        esac
        case "$changed
" in *"
$path
"*) continue ;; esac
        [ "$a" = "$b" ] || changed="$changed
$path"
    done <<EOF2
$(cat "$WORK/list.before" "$WORK/list.after")
EOF2
    [ -n "$changed" ] || return 0
    changed=${changed#
}
    # For the messages: the paths joined with ", ".
    shown=$(printf '%s\n' "$changed" | awk 'NR > 1 { printf ", " } { printf "%s", $0 }')
    while IFS= read -r path; do all_plugin_reason "$path (archive input)"; done <<EOF2
$changed
EOF2
    for p in $(plugin_dirs); do
        all_plugin_judged "$p"
        if external_update_needs_bump "$p"; then
            while IFS= read -r path; do add_dirty "$p" "$path (archive input)"; done <<EOF2
$changed
EOF2
        else
            note "archive inputs changed ($shown): $RELEASED_NOTE; no further bump needed."
        fi
    done
    ARCHIVE_SUMMARY="$shown"
}

# ── Release build feature unification ────────────────────────────────────────
# A release build selects every plugin of scripts/check.sh in one cargo call per target, so
# with resolver 2 a dependency is built with the union of the features that all of them turn
# on. A manifest or lock change in one crate can then change the binary of another plugin
# whose files and closure did not change. When a Cargo.toml or Cargo.lock changed, both sides
# are copied out of git (outside the work tree), resolved as the release build resolves them
# for every release target, and each plugin's units (package, host or target build, features)
# are compared. A plugin whose units differ is judged once per release, as a lock update is.
# The closures of closure_of are not used here: they resolve one plugin alone.

FEATURE_SUMMARY=""
FEAT_BASE=""

# Whether <real path> is the repository root or below it.
inside_root() {
    case "$1" in "$ROOT_REAL"|"$ROOT_REAL"/*) return 0 ;; esac
    return 1
}

# Sets FEAT_BASE to a directory outside the work tree for the copies of both sides. cargo
# reads the .cargo/config* of every parent of its directory, so a copy below the work tree
# would resolve with the work tree's settings. WORK is used when it lies outside (a relative
# TMPDIR puts it inside); otherwise a directory is made in /tmp and removed on exit.
feature_base() {
    local real
    real=$(cd -P "$WORK" && pwd -P) || die "cannot read the path of the work directory."
    if ! inside_root "$real"; then
        FEAT_BASE="$real/feat"
    else
        FEAT_OWN=$(mktemp -d /tmp/tasty-feat.XXXXXX) \
            || die "the work directory for the feature resolve is inside the repository; set TMPDIR outside it"
        real=$(cd -P "$FEAT_OWN" && pwd -P) || die "cannot read the path of $FEAT_OWN."
        inside_root "$real" \
            && die "the work directory for the feature resolve is inside the repository; set TMPDIR outside it"
        FEAT_BASE="$real/feat"
    fi
    mkdir -p "$FEAT_BASE" || die "cannot create the work directory for the feature resolve."
}

# The tree of the after side: the commit, or in staged mode the index written as a tree.
feature_tree() {  # <side>
    if [ "$1" = before ]; then
        printf '%s' "$BEFORE_REV"
    elif [ "$MODE" = staged ]; then
        git write-tree || die "cannot write the index tree."
    else
        printf '%s' "$AFTER"
    fi
}

# The plugin directories with a tasty-plugin.toml in <tree-ish>, one per line.
plugin_dirs_at() {  # <tree-ish>
    git ls-tree -r --name-only "$1" -- "$SCAN_ROOT/" > "$WORK/feat.ls" \
        || die "cannot list the plugins of ${1:0:8}."
    S="$SCAN_ROOT" awk 'index($0, ENVIRON["S"] "/") == 1 {
        r = substr($0, length(ENVIRON["S"]) + 2)
        if (r ~ /^[^\/]+\/tasty-plugin\.toml$/) { sub(/\/.*/, "", r); print ENVIRON["S"] "/" r }
    }' "$WORK/feat.ls" | sort -u
}

# The packages that the release build of <side> selects, one per line: the PLUGINS array of
# scripts/check.sh read as text (the script is not run), or without that script the plugin
# directory names. Stops when the script is there but the array cannot be read.
feature_build_set() {  # <side> <tree-ish> <out>
    local ref
    ref=$(side_ref "$1" scripts/check.sh)
    if exists_at "$ref"; then
        git show "$ref" | awk '
            /^PLUGINS=\(/ { on = 1; sub(/^PLUGINS=\(/, "") }
            !on { next }
            {
                line = $0; sub(/#.*/, "", line)
                n = split(line, w, /[[:space:]]+/)
                for (i = 1; i <= n; i++) {
                    if (w[i] == "") continue
                    if (w[i] == ")") { done = 1; exit }
                    end = sub(/\)$/, "", w[i])
                    if (w[i] != "") print (w[i] ~ /^[A-Za-z0-9_-]+$/ ? w[i] : "<bad>\t" w[i])
                    if (end) { done = 1; exit }
                }
            }
            END { if (!done) print "<bad>\tno closing parenthesis" }' > "$3.raw" \
            || die "cannot read scripts/check.sh ($1)."
        if grep -q '^<bad>' "$3.raw" || [ ! -s "$3.raw" ]; then
            die "cannot read the PLUGINS list of scripts/check.sh ($1), so the plugins that the release builds together are unknown:
$(grep '^<bad>' "$3.raw" | cut -f2- | sed 's/^/    /')"
        fi
        sort -u "$3.raw" > "$3"
    else
        plugin_dirs_at "$2" > "$3.dirs"
        awk '{ sub(/.*\//, ""); print }' "$3.dirs" | sort -u > "$3"
    fi
}

# The targets that the release of <side> builds, one per line, from the matrix of the package
# job of .github/workflows/release.yml. <host> when it does not pass --target (no file, no
# package job, or no --target in it): the packaging then builds for the machine it runs on.
# Stops when the job passes --target but no target: value is read.
feature_targets() {  # <side> <out>
    local ref
    ref=$(side_ref "$1" .github/workflows/release.yml)
    if ! exists_at "$ref"; then
        printf '<host>\n' > "$2"
        return 0
    fi
    git show "$ref" | awk '
        /^[[:space:]]*#/ { next }
        /^[^[:space:]]/ { job = 0; next }
        /^  [^[:space:]#]/ { job = ($0 ~ /^  package:[[:space:]]*(#.*)?$/); if (job) found = 1; next }
        !job { next }
        /--target/ { tgt = 1 }
        /^[[:space:]]*(-[[:space:]]+)?target:/ {
            v = $0; sub(/^[[:space:]]*(-[[:space:]]+)?target:[[:space:]]*/, "", v)
            sub(/[[:space:]]+#.*$/, "", v); sub(/[[:space:]]+$/, "", v)
            if (v ~ /^".*"$/ || v ~ /^\047.*\047$/) v = substr(v, 2, length(v) - 2)
            print (v ~ /^[A-Za-z0-9_.-]+$/ ? "T\t" v : "B\t" v)
        }
        END { print "F\t" (found && tgt ? 1 : 0) }' > "$2.raw" || die "cannot read release.yml ($1)."
    if grep -qx "F${TAB}0" "$2.raw"; then
        printf '<host>\n' > "$2"
    elif grep -q "^B${TAB}" "$2.raw" || ! grep -q "^T${TAB}" "$2.raw"; then
        die "cannot read the release targets of the $1 side: the package job of .github/workflows/release.yml passes --target, but its target: values are not read:
$(grep "^B${TAB}" "$2.raw" | cut -f2- | sed 's/^/    /')"
    else
        awk -F '\t' '$1 == "T" { print $2 }' "$2.raw" | sort -u > "$2"
    fi
}

# The [patch] entries of <side> that its Cargo.lock does not record, one per line. A git entry
# is recorded when the lock has a package (or an unused patch) of its name (package field, or
# the entry name) from that git url; any other entry when the lock has a package of its name.
unrecorded_patches() {  # <side>
    lock_rows "$(side_ref "$1" Cargo.lock)" > "$WORK/feat.lock.$1" || die "cannot read Cargo.lock ($1)."
    awk -F '\t' "$TOML_KEY_AWK"'
        function unq(v) {
            if (v ~ /^"[^"\\]*"$/ || v ~ /^\047[^\047]*\047$/) return substr(v, 2, length(v) - 2)
            return "<bad>"
        }
        function base(u) { sub(/^git\+/, "", u); sub(/[?#].*$/, "", u); return u }
        FILENAME == LOCK { if ($3 ~ /^git\+/) GIT[$1 SUBSEP base($3)] = 1; ANY[$1] = 1; next }
        {
            v = substr($0, length($1) + length($2) + length($3) + 4)
            pkg = field_value(v, "package"); pkg = (pkg == "" ? $3 : unq(pkg))
            g = field_value(v, "git")
            if (g != "") {
                g = unq(g); sub(/[?#].*$/, "", g)
                if (!((pkg SUBSEP g) in GIT)) print $1 ": patch." $2 "." $3 " (git " g ")"
            } else if (!(pkg in ANY)) print $1 ": patch." $2 "." $3
        }' LOCK="$WORK/feat.lock.$1" "$WORK/feat.lock.$1" "$PATCH_ENTRIES"
}

# Copies <tree-ish> into <dir> as git stores it, readable whatever the archive modes: git
# archive, restore_blobs, and the entries that the archive leaves out (export-ignore) from
# git, so that cargo reads every manifest and target file. A submodule stays an empty
# directory, as in the archive.
feature_copy() {  # <tree-ish> <dir>
    local tree="$1" dir="$2" rec meta p mode oid tops=()
    mkdir -p "$dir" || die "cannot create the copy for the feature resolve."
    git archive --format=tar "$tree" | tar -x -C "$dir" || die "cannot extract ${tree:0:8} for the feature resolve."
    # git config (tar.umask) can make the extracted files unreadable; cargo must read them.
    chmod -R u+rwX "$dir" || die "cannot make the copy of ${tree:0:8} readable."
    git ls-tree -z --name-only "$tree" > "$WORK/feat.tops" || die "cannot list ${tree:0:8}."
    while IFS= read -r -d '' p; do tops+=("$p"); done < "$WORK/feat.tops"
    [ "${#tops[@]}" -eq 0 ] || restore_blobs - "$tree" "$dir" "${tops[@]}"
    git ls-tree -r -z --full-tree "$tree" > "$WORK/feat.entries" || die "cannot list ${tree:0:8}."
    while LC_ALL=C IFS= read -r -d '' rec; do
        meta=${rec%%"$TAB"*}; p=${rec#*"$TAB"}
        { [ -e "$dir/$p" ] || [ -L "$dir/$p" ]; } && continue
        mode=${meta%% *}; oid=${meta##* }
        mkdir -p "$(dirname "$dir/$p")" || die "cannot write the copy for the feature resolve."
        case "$mode" in
            100644|100755)
                git cat-file blob "$oid" > "$dir/$p" || die "cannot read $p at ${tree:0:8}."
                [ "$mode" = 100644 ] || chmod +x "$dir/$p" || die "cannot write $p of the copy." ;;
            120000)
                ln -s "$(git cat-file blob "$oid")" "$dir/$p" || die "cannot write the link $p of the copy." ;;
            160000)
                mkdir -p "$dir/$p" || die "cannot write the copy for the feature resolve." ;;
        esac
    done < "$WORK/feat.entries"
}

# Reads the output of cargo tree --prefix indent --charset ascii -f '{p}|{f}' and prints one
# record per unit that a root reaches, tab separated: root, key, build (target or host), name,
# "name version", features (sorted, comma separated). The key is the path below the copy DIR
# for a path package, name, version, url with its query (?tag=, ?branch=, ?rev=) and the full
# commit that the copy's lock records (LOCKGIT, "name<TAB>version<TAB>url?query<TAB>commit")
# for a git package, and name, version and source otherwise. A unit is host when its parent
# is, when it comes in below a [build-dependencies] line, or when it is a proc-macro. The
# lines give the edges of the unit graph, and the records of a root come from walking it, so
# the output with duplicates removed (a unit seen before ends in (*), also across roots) and
# the one with --no-dedupe give the same records. A unit with two feature sets, a line that
# is not read, or a git package whose commit the lock does not record once gives an
# "<error><TAB>reason" line.
# This is an awk program, so its $ fields must not expand in the shell.
# shellcheck disable=SC2016
FEATURE_UNITS_AWK='
function sortfeat(s,    n, a, i, j, t, out) {
    if (s == "") return ""
    n = split(s, a, ",")
    for (i = 2; i <= n; i++) { t = a[i]; j = i - 1; while (j > 0 && a[j] > t) { a[j + 1] = a[j]; j-- } a[j + 1] = t }
    out = ""
    for (i = 1; i <= n; i++) if (a[i] != "" && (i == 1 || a[i] != a[i - 1])) out = out (out == "" ? "" : ",") a[i]
    return out
}
BEGIN {
    while ((getline l < LOCKGIT) > 0) {
        split(l, g, "\t"); k = g[1] SUBSEP g[2] SUBSEP g[3]; GS[k, ++GN[k]] = g[4]
    }
    close(LOCKGIT)
}
{
    line = $0; d = 0
    while (1) {
        g4 = substr(line, 1, 4)
        if (g4 == "|   " || g4 == "    " || g4 == "|-- " || g4 == "`-- ") { line = substr(line, 5); d++ } else break
    }
    if (line == "") next
    if (substr(line, 1, 1) == "[") { KIND[d] = (line == "[build-dependencies]") ? "build" : "normal"; next }
    sub(/ \(\*\)$/, "", line)
    if (!match(line, /\|[^|]*$/)) { print "<error>\tcannot read the line: " $0; next }
    spec = substr(line, 1, RSTART - 1); feats = sortfeat(substr(line, RSTART + 1))
    sp = index(spec, " ")
    if (!sp) { print "<error>\tcannot read the line: " $0; next }
    name = substr(spec, 1, sp - 1); rest = substr(spec, sp + 1)
    sp = index(rest, " ")
    if (sp) { ver = substr(rest, 1, sp - 1); src = substr(rest, sp + 1) } else { ver = rest; src = "" }
    # cargo writes (proc-macro) right after the version, before the source.
    proc = sub(/^\(proc-macro\)( |$)/, "", src)
    v = ver; sub(/^v/, "", v)
    if (src == "") key = "reg " name " " ver
    else if (src ~ /^\(.*\)$/) {
        s = substr(src, 2, length(src) - 2)
        if (substr(s, 1, 1) == "/") {
            if (s == DIR) key = "path ."
            else if (index(s, DIR "/") == 1) key = "path " substr(s, length(DIR) + 2)
            else key = "path " s
        } else if (s ~ /^[A-Za-z][A-Za-z0-9+.-]*:\/\// && index(s, "#")) {
            # cargo prints the first characters of the commit after #; the lock has all of it.
            # The query stays: two references of one url to one commit are two lock rows.
            u = s; sub(/#.*$/, "", u); k = name SUBSEP v SUBSEP u
            h = s; sub(/^[^#]*#/, "", h); n = 0
            if (h != "") for (i = 1; i <= GN[k]; i++) if (index(GS[k, i], h) == 1) { n++; full = GS[k, i] }
            if (n != 1) {
                print "<error>\t" name " " ver " from " u "#" h " is " (n ? "locked more than once" : "not locked") " in the Cargo.lock of the copy: " $0
                next
            }
            key = "git " name " " ver " " u "#" full
        } else key = "src " name " " ver " " s
    } else { print "<error>\tcannot read the source of: " $0; next }
    if (d == 0) ctx = "target"
    else ctx = (CTX[d - 1] == "host" || KIND[d - 1] == "build" || proc) ? "host" : "target"
    CTX[d] = ctx; KIND[d] = "normal"
    u = key SUBSEP ctx
    if ((u in F) && F[u] != feats) {
        print "<error>\t" key " (" ctx ") comes with two feature sets: [" F[u] "] and [" feats "]"
        next
    }
    F[u] = feats; NAME[u] = name; DISP[u] = name " " ver
    if (d == 0) {
        if (!(u in ISROOT)) { ISROOT[u] = 1; ROOT[++nr] = u }
    } else if (!((NODE[d - 1], u) in EDGE)) {
        EDGE[NODE[d - 1], u] = 1; n = ++NADJ[NODE[d - 1]]; ADJ[NODE[d - 1], n] = u
    }
    NODE[d] = u
}
END {
    for (i = 1; i <= nr; i++) {
        r = ROOT[i]; top = 1; STACK[1] = r; SEEN[i, r] = 1
        while (top > 0) {
            u = STACK[top--]
            split(u, kc, SUBSEP)
            print NAME[r] "\t" kc[1] "\t" kc[2] "\t" NAME[u] "\t" DISP[u] "\t" F[u]
            for (j = 1; j <= NADJ[u]; j++) {
                w = ADJ[u, j]
                if (!((i, w) in SEEN)) { SEEN[i, w] = 1; STACK[++top] = w }
            }
        }
    }
}'

# Compares the unit records (FEATURE_UNITS_AWK, sorted -u) of the roots in ROOTS (space
# separated) between the file BEFORE and the file after it, and prints "root<TAB>what" per
# difference. Units are paired by key and build first, then by name and build when each side
# has exactly one left (a version, url, commit or source that moved); a pair differs when its
# features differ. A unit left without a pair is added or removed.
# shellcheck disable=SC2016
FEATURE_DIFF_AWK='
function shown(f) { return f == "" ? "no features" : f }
function label(n, c) { return n (c == "host" ? " (host)" : "") }
BEGIN { FS = "\t"; n = split(ROOTS, rs, " "); for (i = 1; i <= n; i++) WANT[rs[i]] = 1 }
!($1 in WANT) { next }
{
    u = $1 SUBSEP $2 SUBSEP $3
    if (FILENAME == BEFORE) { B[u] = $6; BN[u] = $4; BD[u] = $5 } else { A[u] = $6; AN[u] = $4; AD[u] = $5 }
}
END {
    for (u in B) if (u in A) {
        MB[u] = 1; MA[u] = 1
        if (B[u] != A[u]) { split(u, p, SUBSEP); print p[1] "\t" label(BD[u], p[3]) ": " shown(B[u]) " → " shown(A[u]) }
    }
    for (u in B) if (!(u in MB)) { split(u, p, SUBSEP); g = p[1] SUBSEP BN[u] SUBSEP p[3]; CB[g]++; IB[g] = u }
    for (u in A) if (!(u in MA)) { split(u, p, SUBSEP); g = p[1] SUBSEP AN[u] SUBSEP p[3]; CA[g]++; IA[g] = u }
    for (g in CB) if (CB[g] == 1 && CA[g] == 1) {
        b = IB[g]; a = IA[g]; MB[b] = 1; MA[a] = 1
        if (B[b] != A[a]) {
            split(b, p, SUBSEP)
            print p[1] "\t" label(BD[b] (BD[b] == AD[a] ? "" : " → " AD[a]), p[3]) ": " shown(B[b]) " → " shown(A[a])
        }
    }
    for (u in B) if (!(u in MB)) { split(u, p, SUBSEP); print p[1] "\t" label(BD[u], p[3]) " removed" }
    for (u in A) if (!(u in MA)) { split(u, p, SUBSEP); print p[1] "\t" label(AD[u], p[3]) " added" }
}'

# The rustc that cargo tree runs. Each release target is built on a runner of that platform
# (the package job of release.yml), so the host of a release build is its target: build
# dependencies and proc-macros take the [target.'cfg(..)'] sections and features of that
# platform, not of the machine that runs this check. cargo reads the host from rustc -vV
# and its cfg from a --print query without --target; this rustc answers both for
# TASTY_FEAT_HOST and passes everything else to the rustc that cargo would run.
FEAT_RUSTC=""
feature_rustc() {
    [ -z "$FEAT_RUSTC" ] || return 0
    FEAT_RUSTC="$WORK/feat-rustc"
    cat > "$FEAT_RUSTC" <<'EOF_RUSTC' || die "cannot write the work directory."
#!/usr/bin/env bash
real="$TASTY_FEAT_REAL_RUSTC"
# rustc never runs RUSTC, so a nested call means that the real rustc is this script.
if [ -n "${TASTY_FEAT_IN_RUSTC:-}" ]; then
    echo "the rustc stand-in of the feature resolve called itself (real rustc: $real)" >&2
    exit 1
fi
export TASTY_FEAT_IN_RUSTC=1
if [ "$#" -eq 1 ] && [ "$1" = -vV ]; then
    out=$("$real" -vV) || exit
    printf '%s\n' "$out" | sed "s/^host: .*/host: $TASTY_FEAT_HOST/"
    exit
fi
print=0
for a in "$@"; do
    case "$a" in
        --target | --target=*) exec "$real" "$@" ;;
        --print | --print=*) print=1 ;;
    esac
done
[ "$print" = 0 ] || exec "$real" "$@" --target "$TASTY_FEAT_HOST"
exec "$real" "$@"
EOF_RUSTC
    chmod +x "$FEAT_RUSTC" || die "cannot write the work directory."
}

# Resolves the copy <dir> of <side> for <target> into unit records <out>. A crate that is not
# downloaded makes cargo fetch run once for the side. Stops with cargo's stderr otherwise.
FEAT_FETCHED=" "
feature_tree_run() {  # <dir> <target> <out> <cargo tree arguments>...
    local dir="$1" t="$2" out="$3" real="${RUSTC:-rustc}"
    shift 3
    feature_rustc
    # real is read before the command: its RUSTC= assignment is in effect for the ones after it.
    # --color never, as in closure_of: the records are read from this output.
    (cd "$dir" && RUSTC="$FEAT_RUSTC" TASTY_FEAT_REAL_RUSTC="$real" TASTY_FEAT_HOST="$t" \
        CARGO_CACHE_RUSTC_INFO=0 cargo tree "$@" -e normal,build --target "$t" --prefix indent \
        --charset ascii -f '{p}|{f}' --color never --offline) > "$out.raw" 2> "$out.err"
}
feature_resolve() {  # <side> <dir> <target> <out>
    local side="$1" dir="$2" t="$3" out="$4" p sel=() locked=()
    exists_at "$(side_ref "$side" Cargo.lock)" && locked=(--locked)
    while IFS= read -r p; do sel+=(-p "$p"); done < "$WORK/feat.set.$side"
    if ! feature_tree_run "$dir" "$t" "$out" "${sel[@]}" ${locked[@]+"${locked[@]}"}; then
        case "$FEAT_FETCHED" in *" $side "*) ;; *)
            if grep -q 'failed to download\|offline' "$out.err"; then
                FEAT_FETCHED="$FEAT_FETCHED$side "
                (cd "$dir" && cargo fetch ${locked[@]+"${locked[@]}"}) > /dev/null 2> "$out.fetch" \
                    || die "cargo fetch failed for the $side side of the feature resolve. cargo's stderr:
$(cat "$out.fetch")"
            fi ;;
        esac
        feature_tree_run "$dir" "$t" "$out" "${sel[@]}" ${locked[@]+"${locked[@]}"} \
            || die "cargo tree failed for the $side side of the feature resolve ($t). cargo's stderr:
$(cat "$out.err")"
    fi
    : > "$out.git" || die "cannot write the work directory."
    if [ -f "$dir/Cargo.lock" ]; then
        awk '
            function flush() { if (name != "") print name "\t" ver "\t" src; name = ver = src = "" }
            /^\[/ { flush(); next }
            /^name = /    { name = $3; gsub(/"/, "", name); next }
            /^version = / { ver = $3; gsub(/"/, "", ver); next }
            /^source = /  { src = $3; gsub(/"/, "", src); next }
            END { flush() }' "$dir/Cargo.lock" | awk -F '\t' '$3 ~ /^git\+/ {
                u = $3; sub(/^git\+/, "", u); c = u; sub(/#.*$/, "", u)
                if (index(c, "#")) { sub(/^[^#]*#/, "", c); print $1 "\t" $2 "\t" u "\t" c }
            }' > "$out.git" || die "cannot read the Cargo.lock of the $side copy."
    fi
    awk -v DIR="$dir" -v LOCKGIT="$out.git" "$FEATURE_UNITS_AWK" "$out.raw" | sort -u > "$out" \
        || die "cannot read the feature resolve of the $side side ($t)."
    if grep -q '^<error>' "$out"; then
        die "cannot read the feature resolve of the $side side ($t):
$(grep '^<error>' "$out" | cut -f2- | sed 's/^/    /')"
    fi
}

# Judges, once per release, the plugins whose release build units change because the
# features of their dependencies are unified differently. Runs only when a Cargo.toml or a
# Cargo.lock changed. Skipped, with a note, when a rule above already judged every plugin
# (the plugins it did not list are judged here with its reasons), when the before side uses
# a path [patch] (not reproducible in the copy; the lock rules judge it), and when a side's
# lock does not record one of its [patch] sources (no locked release build there). When the
# release targets differ between the sides, every plugin is judged for it instead. Each side
# is resolved with its own build set; a plugin that only one side builds is judged for that.
judge_feature_unification() {
    local f run=0 plugins p r side t reason roots="" sets
    while IFS= read -r f; do
        case "${f##*/}" in Cargo.toml|Cargo.lock) run=1; break ;; esac
    done <<EOF2
$CHANGED
$OUTSIDE
EOF2
    [ "$run" = 1 ] || return 0
    FEAT_TREE_BEFORE=$(feature_tree before) || exit 2
    FEAT_TREE_AFTER=$(feature_tree after) || exit 2
    plugin_dirs_at "$FEAT_TREE_BEFORE" > "$WORK/feat.plugins.before"
    plugin_dirs_at "$FEAT_TREE_AFTER" > "$WORK/feat.plugins.after"
    plugins=$(comm -12 "$WORK/feat.plugins.before" "$WORK/feat.plugins.after")
    [ -n "$plugins" ] || return 0

    if [ -n "$ALL_PLUGIN_REASONS" ]; then
        for p in $plugins; do
            grep -qxF "$p" <<<"$ALL_PLUGIN_JUDGED" && continue
            if external_update_needs_bump "$p"; then
                while IFS= read -r reason; do
                    [ -n "$reason" ] && add_dirty "$p" "$reason"
                done <<EOF2
$ALL_PLUGIN_REASONS
EOF2
            else
                note "$p is judged for every plugin's reasons: $RELEASED_NOTE; no further bump needed."
            fi
        done
        note "release build features are not compared: every plugin is judged for another reason already."
        return 0
    fi

    find_path_patches before
    if [ -n "$PATH_PATCHES" ]; then
        note "release build features are not compared: the before side uses a path [patch] or paths override, which the copy cannot reproduce; Cargo.lock judges the dependencies.$PATH_PATCHES"
        return 0
    fi
    for side in before after; do
        exists_at "$(side_ref "$side" Cargo.lock)" || continue
        find_path_patches "$side"
        unrecorded_patches "$side" > "$WORK/feat.unrecorded"
        if [ -s "$WORK/feat.unrecorded" ]; then
            note "Cargo.lock at the $side side does not record the [patch] source of $(awk 'NR > 1 { printf "; " } { printf "%s", $0 }' "$WORK/feat.unrecorded"); the feature unification is not compared."
            return 0
        fi
    done

    feature_build_set before "$FEAT_TREE_BEFORE" "$WORK/feat.set.before"
    feature_build_set after "$FEAT_TREE_AFTER" "$WORK/feat.set.after"
    feature_targets before "$WORK/feat.targets.before"
    feature_targets after "$WORK/feat.targets.after"
    if ! cmp -s "$WORK/feat.targets.before" "$WORK/feat.targets.after"; then
        sets=$(comm -3 "$WORK/feat.targets.before" "$WORK/feat.targets.after" | awk -F '\t' '{ printf "%s%s", (NR > 1 ? ", " : ""), ($1 == "" ? "+" $2 : "-" $1) }')
        reason="release targets changed ($sets)"
        for p in $plugins; do
            if external_update_needs_bump "$p"; then
                add_dirty "$p" "$reason"
            else
                note "$reason: $RELEASED_NOTE; no further bump needed."
            fi
        done
        FEATURE_SUMMARY="every plugin: $reason"
        return 0
    fi
    # A plugin that only one side builds is judged for that; the others are compared.
    for p in $plugins; do
        r=${p##*/}
        side=""
        grep -qxF "$r" "$WORK/feat.set.before" && side="b"
        grep -qxF "$r" "$WORK/feat.set.after" && side="${side}a"
        case "$side" in
            ba) roots="$roots $r" ;;
            b|a)
                case "$side" in a) reason="+$r" ;; *) reason="-$r" ;; esac
                reason="release build set changed ($reason)"
                FEATURE_SUMMARY="$FEATURE_SUMMARY $p"
                if external_update_needs_bump "$p"; then
                    add_dirty "$p" "$reason"
                else
                    note "$reason: $RELEASED_NOTE; no further bump needed."
                fi ;;
        esac
    done
    if [ -z "$roots" ]; then
        FEATURE_SUMMARY="${FEATURE_SUMMARY# }"
        return 0
    fi

    feature_base
    feature_copy "$FEAT_TREE_BEFORE" "$FEAT_BASE/before"
    feature_copy "$FEAT_TREE_AFTER" "$FEAT_BASE/after"
    : > "$WORK/feat.diff"
    while IFS= read -r t; do
        [ -n "$t" ] || continue
        for side in before after; do
            r="$t"
            if [ "$t" = '<host>' ]; then
                r=$(cd "$FEAT_BASE/$side" && rustc -vV | sed -n 's/^host: //p') || r=""
                [ -n "$r" ] || die "cannot read the host triple for the feature resolve ($side)."
            fi
            feature_resolve "$side" "$FEAT_BASE/$side" "$r" "$WORK/feat.units.$side"
        done
        awk -v BEFORE="$WORK/feat.units.before" -v ROOTS="$roots" "$FEATURE_DIFF_AWK" \
            "$WORK/feat.units.before" "$WORK/feat.units.after" \
            | T="$r" awk '{ print $0 "\t" ENVIRON["T"] }' >> "$WORK/feat.diff" \
            || die "cannot compare the feature resolve ($r)."
    done < "$WORK/feat.targets.before"
    if [ ! -s "$WORK/feat.diff" ]; then
        FEATURE_SUMMARY="${FEATURE_SUMMARY# }"
        return 0
    fi
    # One reason per root and difference, with the targets where it shows, in target order.
    awk -F '\t' '{
        k = $1 "\t" $2
        if (!(k in T)) { K[++m] = k; T[k] = $3 } else if (index(", " T[k] ", ", ", " $3 ", ") == 0) T[k] = T[k] ", " $3
    } END { for (i = 1; i <= m; i++) print K[i] " (release build feature unification; " T[K[i]] ")" }' \
        "$WORK/feat.diff" | sort > "$WORK/feat.reasons" || die "cannot write the work directory."
    for p in $plugins; do
        R="${p##*/}" awk -F '\t' '$1 == ENVIRON["R"] { print substr($0, length($1) + 2) }' \
            "$WORK/feat.reasons" > "$WORK/feat.reasons.one" || die "cannot write the work directory."
        [ -s "$WORK/feat.reasons.one" ] || continue
        FEATURE_SUMMARY="$FEATURE_SUMMARY $p"
        if external_update_needs_bump "$p"; then
            while IFS= read -r reason; do add_dirty "$p" "$reason"; done < "$WORK/feat.reasons.one"
        else
            note "release build features of $p changed: $RELEASED_NOTE; no further bump needed."
        fi
    done
    FEATURE_SUMMARY="${FEATURE_SUMMARY# }"
}

reject_path_patches
# Check the stricter single-source rule for changed patches before pairing pins.
if outside_has Cargo.toml; then
    judge_root_manifest
fi
if outside_has Cargo.lock; then
    judge_pin_moves
    judge_external_lock
fi
judge_build_config
judge_archive_inputs
if [ -n "$ARCHIVE_SUMMARY" ]; then
    printf '[plugin-version] archive inputs that changed, which go into every plugin archive: %s\n' \
        "$ARCHIVE_SUMMARY" >&2
fi
if [ -n "$PIN_SUMMARY" ]; then
    printf '[plugin-version] crates that changed in a plugin dependency closure:%s\n' "$PIN_SUMMARY" >&2
fi
[ -z "$NOTES" ] || printf '%s\n' "${NOTES#
}" >&2
NOTES_SHOWN="$NOTES"

crate_dir_of() {
    local r
    for r in $EXTRA_ROOTS; do
        case "$1" in "$r"/*) printf '%s' "$r"; return ;; esac
    done
    printf '%s' "$1" | sed -n "s|^\\(${SCAN_ROOT}/[^/]*\\)/.*\$|\\1|p"
}

VIOLATIONS=0
CONSIDERED=0
BEHIND=0

CHANGED_CRATES=""
while IFS= read -r f; do
    [ -z "$f" ] && continue
    # A folder in SCAN_ROOT without a Cargo.toml on either side is no crate, so no plugin
    # version would cover a change in it.
    case "$f" in
        "$SCAN_ROOT"/*/*)
            c=${f#"$SCAN_ROOT"/}; c="$SCAN_ROOT/${c%%/*}"
            exists_at "$BEFORE_REV:$c/Cargo.toml" || exists_at "$(after_ref "$c/Cargo.toml")" \
                || die "$f is in $c, which has no Cargo.toml on either side, so it belongs to no crate and no plugin version covers it; judge the plugin versions by hand."
            ;;
    esac
    build_affecting "$f" || continue
    # Files directly in SCAN_ROOT are judged as archive inputs above.
    case "$f" in "$SCAN_ROOT"/*/*) ;; "$SCAN_ROOT"/*) continue ;; esac
    c=$(crate_dir_of "$f")
    [ -n "$c" ] || die "cannot tell which crate $f belongs to; judge the plugin versions by hand."
    CHANGED_CRATES="$CHANGED_CRATES
$c"
done <<EOF2
$CHANGED
EOF2
CHANGED_CRATES=$(printf '%s\n' "$CHANGED_CRATES" | sed -n '/./p' | sort -u)

SHARED_CHANGED=""
for c in $CHANGED_CRATES; do
    [ -f "$ROOT/$c/tasty-plugin.toml" ] || SHARED_CHANGED="$SHARED_CHANGED $c"
done

PLUGINS=""
for c in $CHANGED_CRATES; do
    [ -f "$ROOT/$c/tasty-plugin.toml" ] && PLUGINS="$PLUGINS $c"
done

# cargo tree reads the current work tree, not the graph of each past commit in the range.
# Added or removed dependencies can make the judgement wider or narrower than it was then.
if [ -n "${SHARED_CHANGED// /}" ]; then
    for man in "$ROOT/$SCAN_ROOT"/*/tasty-plugin.toml; do
        [ -f "$man" ] || continue
        pdir=$(dirname "$man"); pname=$(basename "$pdir"); prel="$SCAN_ROOT/$pname"
        case " $PLUGINS " in *" $prel "*) continue ;; esac
        for c in $SHARED_CHANGED; do
            if links_crate "$pname" "$c"; then PLUGINS="$PLUGINS $prel"; break; fi
        done
    done
fi
EXTRA_PLUGINS=$(printf '%s\n' "$EXTRA_DIRTY" | awk -F '\t' 'NF { print $1 }')
# shellcheck disable=SC2086
PLUGINS=$(printf '%s\n' $PLUGINS $EXTRA_PLUGINS | sed -n '/./p' | sort -u)

# The root Cargo.toml has no [package] here, so rustfmt takes the edition the crates declare.
# They must agree on one value. Read only when there are plugins to compare.
RUST_EDITION=""
read_rust_edition() {
    RUST_EDITION=$(
        for f in "$SCAN_ROOT"/*/Cargo.toml; do
            [ -f "$f" ] || continue
            sed -n 's/^edition[[:space:]]*=[[:space:]]*"\([0-9]*\)".*/\1/p' "$f" | sed -n '1p'
        done | sort -u
    )
    case "$RUST_EDITION" in
        ''|*[!0-9]*) die "$SCAN_ROOT/*/Cargo.toml must declare one edition (found: $(printf '%s' "$RUST_EDITION" | tr '\n' ' '))" ;;
    esac
}
[ -z "$PLUGINS" ] || read_rust_edition

# The release build resolve comes after the checks above, so their reasons to stop come first.
judge_feature_unification
if [ -n "$FEATURE_SUMMARY" ]; then
    printf '[plugin-version] release build features that changed (feature unification): %s\n' "$FEATURE_SUMMARY" >&2
fi
[ "$NOTES" = "$NOTES_SHOWN" ] || printf '%s\n' "${NOTES#"$NOTES_SHOWN"
}" >&2
EXTRA_PLUGINS=$(printf '%s\n' "$EXTRA_DIRTY" | awk -F '\t' 'NF { print $1 }')
# shellcheck disable=SC2086
PLUGINS=$(printf '%s\n' $PLUGINS $EXTRA_PLUGINS | sed -n '/./p' | sort -u)
[ -z "$PLUGINS" ] || [ -n "$RUST_EDITION" ] || read_rust_edition

# Reasons recorded for a plugin outside its own files, one per line. A reason may hold tabs.
extra_reasons_of() {
    printf '%s\n' "$EXTRA_DIRTY" | P="$1" awk -F '\t' '$1 == ENVIRON["P"] { print "      " substr($0, length($1) + 2) }'
}

INVOLVED=$(printf '%s\n' "$CHANGED_CRATES" | sed -n '/./p' | sort -u)
if [ "$MODE" = staged ]; then
    AFTER_TREE=$(git write-tree) || die "cannot write the index tree."
else
    AFTER_TREE="$AFTER"
fi
# Pass each path in INVOLVED as its own argument.
# shellcheck disable=SC2086
materialize before "$BEFORE_REV" $INVOLVED
# shellcheck disable=SC2086
materialize after "$AFTER_TREE" $INVOLVED

for base in $PLUGINS; do
    man="$base/tasty-plugin.toml"
    exists_at "$(after_ref "$man")" || continue
    exists_at "$BEFORE_REV:$man" || continue

    scope="$base"
    if [ -n "${SHARED_CHANGED// /}" ]; then
        for c in $SHARED_CHANGED; do
            if links_crate "$(basename "$base")" "$c"; then scope="$scope $c"; fi
        done
    fi
    files=""
    for d in $scope; do
        files="$files
$(printf '%s\n' "$CHANGED" | sed -n "s|^\($d/.*\)$|\1|p")"
    done
    files=$(printf '%s\n' "$files" | sed -n '/./p' | sort -u)
    content_changed=0
    changed_list=""
    # One path per line: a path may hold spaces.
    while IFS= read -r f; do
        [ -n "$f" ] || continue
        build_affecting "$f" || continue
        a=$(shipped_sum before "$BEFORE_REV:$f" "$f") || die "cannot compare $f before the change."
        b=$(shipped_sum after "$(after_ref "$f")" "$f") || die "cannot compare $f after the change."
        if [ "$a" != "$b" ]; then
            content_changed=1
            changed_list="$changed_list
      $f"
        fi
    done <<EOF2
$files
EOF2
    extra=$(extra_reasons_of "$base")
    if [ -n "$extra" ]; then
        content_changed=1
        changed_list="$changed_list
$extra"
    fi
    [ "$content_changed" = 1 ] || continue

    CONSIDERED=$((CONSIDERED + 1))
    vb=$(version_at "$BEFORE_REV:$man")
    va=$(version_at "$(after_ref "$man")")
    if [ -z "$vb" ] || [ -z "$va" ]; then
        printf '✘ [plugin-version] %s: cannot read the version from the manifest (before=%s after=%s)\n' \
            "$base" "${vb:-<none>}" "${va:-<none>}" >&2
        VIOLATIONS=$((VIOLATIONS + 1))
        continue
    fi
    # A lower version cannot be told apart from a wrong comparison base, so it is undecidable.
    if ver_gt "$vb" "$va"; then
        printf '▲ [plugin-version] %s: the start of this range is newer than its end (%s → %s)\n' \
            "$base" "$vb" "$va" >&2
        printf '    This check alone cannot tell a wrong base from a deliberate downgrade:\n' >&2
        printf '      (a) you are behind: the base (%s) is ahead of where the work started.\n' \
            "$BEFORE_REV" >&2
        printf '          Check whether a shared ref with other changes was used as the base.\n' >&2
        printf '          Run again from the exact commit the work started at:\n' >&2
        printf '            %s --range <start commit> HEAD\n' \
            "scripts/check-plugin-version-bump.sh" >&2
        printf '      (b) it was lowered on purpose: review the downgrade separately.\n' >&2
        printf '    Do not just raise the version before checking the base.\n' >&2
        printf '      Compare the released version with the work first.\n' >&2
        BEHIND=$((BEHIND + 1))
    elif ! ver_gt "$va" "$vb"; then
        printf '✘ [plugin-version] %s: shipped content changed but the version did not go up (%s → %s)\n' \
            "$base" "$vb" "$va" >&2
        printf '    changed:%s\n' "$changed_list" >&2
        printf '    fix: patch +1 on the version of %s and %s, to the same value.\n' \
            "$base/Cargo.toml" "$man" >&2
        [ -z "$VIOLATIONS_OUT" ] || printf '%s\n' "$base" >> "$VIOLATIONS_OUT"
        if [ "$MODE" = staged ]; then
            printf '    This check compares the index with %s. Before a release, also check\n' \
                "$BEFORE_REV" >&2
            printf '      every change since the last push. When one piece of work is split over\n' >&2
            printf '      several commits, a later content change can ask for another bump even\n' >&2
            printf '      though an earlier commit already raised the version. Either:\n' >&2
            printf '        (a) fold this change into the earlier commit that bumped, or\n' >&2
            printf '        (b) bump once more and ask the person merging to confirm the final version.\n' >&2
            printf '      To see the release range: %s --range <last push> HEAD\n' \
                "scripts/check-plugin-version-bump.sh" >&2
            printf '      Before a commit the staged content is checked, before a push the range\n' >&2
            printf '        after the remote; the two use different bases.\n' >&2
            printf '        The pre-push hook (B.9) checks again from the remote tip.\n' >&2
        fi
        VIOLATIONS=$((VIOLATIONS + 1))
    fi
done

# When every candidate fails, the range itself may be wrong, so say so.
flagged=$((VIOLATIONS + BEHIND))
if [ "$CONSIDERED" -ge 2 ] && [ "$flagged" -eq "$CONSIDERED" ]; then
    printf '[plugin-version] all %d judged plugins failed. They may all have changed, or the\n' \
        "$CONSIDERED" >&2
    printf '    range may be wrong; check the base (BEFORE=%s).\n' "$BEFORE_REV" >&2
fi

if [ "$VIOLATIONS" -gt 0 ]; then
    printf '[plugin-version] %d violations / %d judged' "$VIOLATIONS" "$CONSIDERED" >&2
    [ "$BEHIND" -gt 0 ] && printf ' (and %d with a reversed range)' "$BEHIND" >&2
    printf '\n' >&2
    exit 1
fi
if [ "$BEHIND" -gt 0 ]; then
    printf '[plugin-version] undecidable — %d with a reversed range / %d judged.\n' \
        "$BEHIND" "$CONSIDERED" >&2
    printf '    Nothing was measured, so do not read this as a pass.\n' >&2
    exit 2
fi
# Files of path dependencies outside the workspace are counted apart from files under crates.
n_all=$(printf '%s\n' "$CHANGED" | sed -n '/./p' | wc -l)
n_extra=$(printf '%s\n' "$CHANGED" | sed -n "/^${SCAN_ROOT}\//!{/./p;}" | wc -l)
# Nothing to judge is normal and exits 0, but nothing was checked, so it is not called a pass.
if [ "$CONSIDERED" -eq 0 ]; then
    printf '[plugin-version] nothing to judge — 0 judged (of %d changed files under crates). No plugin content changed that needs a version check.\n' \
        "$n_all"
elif [ "$n_extra" -gt 0 ]; then
    printf '[plugin-version] pass — %d judged (of %d changed files under crates and %d path dependency files outside the workspace)\n' \
        "$CONSIDERED" "$((n_all - n_extra))" "$n_extra"
else
    printf '[plugin-version] pass — %d judged (of %d changed files under crates)\n' \
        "$CONSIDERED" "$n_all"
fi
exit 0
