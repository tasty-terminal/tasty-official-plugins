#!/usr/bin/env bash
# Builds every plugin of this repository and copies it into a tasty builtin-plugins
# folder, laid out as tasty lays out its own builds: DIR/<id>/ holds the executable,
# tasty-plugin.toml, and lang/ when the plugin has one. Plugins whose manifest says
# `bundle = false` are included, as in tasty's development builds.
#
#   scripts/dev-bundle.sh --out DIR [--profile debug|release|dist] [--tasty DIR]
#                         [--target TRIPLE]
#
# --out      The builtin-plugins folder to fill, for example
#            ../tasty/target/debug/builtin-plugins. Only the <id> folders of the plugins
#            built here are replaced, each as a whole; anything else in DIR is left alone.
# --profile  debug (the default; cargo's dev profile, output in target/debug), release,
#            or dist.
# --tasty    A local tasty checkout, for example ../tasty. Every package that Cargo.lock
#            takes from the tasty git repository, including the tiny_http copy, is
#            built from that checkout instead, with cargo --config patch options.
#            epaint comes from the egui fork and is not one of them. The build runs in a copy of this repository under
#            target/dev-bundle/, so Cargo.lock here does not change. Without --tasty the
#            build runs here with --locked.
# --target   A target triple to build for.
#
# Nothing is signed and no .sig file is written. tasty's debug builds do not check
# plugin signatures. A tasty release or dist build loads the plugins in DIR only after
# tasty signs their manifests with the key it was built with (tasty's
# scripts/sign-bundle.sh). Needs bash, tar, awk, and cargo. Runs under Git Bash on
# Windows.
set -euo pipefail

# --out, --tasty, and CARGO_TARGET_DIR are relative to where the script is run from.
# They are made absolute before the script changes directory.
caller=$PWD
abs_path() {
  case "$1" in
    /* | [A-Za-z]:[\\/]*) printf '%s\n' "$1" ;;
    *) printf '%s/%s\n' "$caller" "$1" ;;
  esac
}
if [[ -n "${CARGO_TARGET_DIR:-}" ]]; then
  CARGO_TARGET_DIR=$(abs_path "$CARGO_TARGET_DIR")
  export CARGO_TARGET_DIR
fi
cd "$(dirname "$0")/.."
repo=$PWD

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'
  exit "${1:-2}"
}

# shellcheck source=scripts/lib/plugin-build.sh
. scripts/lib/plugin-build.sh

TASTY_GIT=https://github.com/tasty-terminal/tasty

OUT=""
PROFILE=debug
TASTY=""
TARGET=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) [[ $# -ge 2 ]] || usage; OUT="$2"; shift 2 ;;
    --profile) [[ $# -ge 2 ]] || usage; PROFILE="$2"; shift 2 ;;
    --tasty) [[ $# -ge 2 ]] || usage; TASTY="$2"; shift 2 ;;
    --target) [[ $# -ge 2 ]] || usage; TARGET="$2"; shift 2 ;;
    -h | --help) usage 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[[ -n "$OUT" ]] || die "--out is required"
OUT=$(abs_path "$OUT")
if [[ -n "$TASTY" ]]; then TASTY=$(abs_path "$TASTY"); fi

# cargo has no profile named debug: the debug build is the dev profile, chosen by
# passing no profile at all.
build_args=()
case "$PROFILE" in
  debug) ;;
  release) build_args+=(--release) ;;
  dist) build_args+=(--profile dist) ;;
  *) die "--profile must be debug, release, or dist" ;;
esac
[[ -n "$TARGET" ]] && build_args+=(--target "$TARGET")

# A path as cargo on this platform reads it, inside a TOML string.
toml_path() {
  local p="$1"
  if command -v cygpath >/dev/null 2>&1; then p=$(cygpath -m "$p"); fi
  p=${p//\\/\\\\}
  p=${p//\"/\\\"}
  printf '"%s"' "$p"
}

# Names of the packages that the Cargo.lock in $1 takes from the tasty git repository.
tasty_git_packages() {
  awk -v src="\"git+$TASTY_GIT?" '
    /^\[\[package\]\]/ { name = "" }
    /^name = / { name = $3; gsub(/"/, "", name) }
    /^source = / && index($3, src) == 1 { print name }
  ' "$1/Cargo.lock"
}

# Names under [patch.crates-io] in the Cargo.toml in $1.
crates_io_patches() {
  awk '
    /^\[/ { in_patch = ($0 == "[patch.crates-io]"); next }
    in_patch && /^[A-Za-z0-9_-]+[[:space:]]*=/ { sub(/[[:space:]]*=.*/, ""); print }
  ' "$1/Cargo.toml"
}

bins=$(scripts/check.sh list-bins) || die "cannot list the plugin crates"
mkdir -p "$OUT"
out=$(cd "$OUT" && pwd)

build_dir=$repo
build_copy=""
files_list=""
staging=""
# The <id> being replaced, where this run moved its previous folder, and whether the
# new folder took its place. old is set only after checking that nothing is at that
# path yet and right before the move, and cleared before the folder is removed, so
# whatever the cleanup finds there is the folder this run moved, as long as other
# writers respect the lock. The cleanup removes it only when the new folder is known
# to be in place, puts it back when <id> is missing, and otherwise leaves it and says
# where. removing is the previous folder while it is being removed.
cur=""
old=""
removing=""
published_id=0
lock=""
locked=0
# Set by the last line. bash 3.2 can run the EXIT trap with $? 0 after an
# expansion error ends the script, so a run that ends with 0 before that line failed.
finished=0

# Each step runs even when one before it fails; the failed steps are listed and the
# exit code stays non-zero.
cleanup() {
  local rc=$? failed=""
  set +e
  if [[ -n "$staging" && -e "$staging" ]]; then
    rm -rf "$staging" || failed="$failed, remove $staging"
  fi
  if [[ -n "$old" && ( -e "$old" || -L "$old" ) ]]; then
    if [[ ! -e "$cur" && ! -L "$cur" ]]; then
      # Stopped after the previous folder was moved aside and before the new one
      # took its place.
      if mv "$old" "$cur"; then
        echo "put the previous $(basename "$cur") back" >&2
      else
        failed="$failed, put back $cur"
        echo "the previous $(basename "$cur") is in $old" >&2
      fi
    elif [[ $published_id -eq 1 ]]; then
      # The new folder is in place; only the previous one is left to remove.
      rm -rf "$old" || failed="$failed, remove $old"
    else
      echo "the previous $(basename "$cur") is in $old" >&2
    fi
  fi
  if [[ -n "$removing" ]] && [[ -e "$removing" || -L "$removing" ]]; then
    echo "the previous $(basename "$cur") may be partly left in $removing" >&2
  fi
  if [[ $locked -eq 1 ]]; then
    # The lock is first moved out of its path in one rename, into a new empty folder of
    # this run, and only then taken apart. A run that is about to create the owner file in
    # the same folder then finds no folder and fails, and the folder a later run makes at
    # the lock path is never the one removed here. mv moves into the new folder rather
    # than to a new name because mv -T, which refuses an existing target, is not in BSD
    # mv; the folder is empty, so nothing is in the way.
    # Not rm -f: an owner file that is already gone is reported. rm asks before removing
    # a write-protected file when stdin is a terminal; with stdin from /dev/null it never
    # asks.
    released=""
    if released=$(mktemp -d "$lock.release.XXXXXX") && mv "$lock" "$released/"; then
      # shellcheck disable=SC2217
      { rm "$released/.dev-bundle.lock/owner" </dev/null \
        && rmdir "$released/.dev-bundle.lock" "$released"; } \
        || failed="$failed, remove the lock $lock (moved to $released)"
    else
      failed="$failed, remove the lock $lock"
      if [[ -n "$released" ]]; then rmdir "$released" || failed="$failed, remove $released"; fi
    fi
  fi
  cd "$repo" || failed="$failed, leave the build copy"
  if [[ -n "$build_copy" ]]; then rm -rf "$build_copy" || failed="$failed, remove $build_copy"; fi
  if [[ -n "$files_list" ]]; then rm -f "$files_list" || failed="$failed, remove $files_list"; fi
  if [[ -n "$failed" ]]; then
    echo "error: cleanup could not${failed#,}" >&2
    if [[ $rc -eq 0 ]]; then rc=1; fi
  fi
  if [[ $rc -eq 0 && $finished -ne 1 ]]; then
    echo "error: dev-bundle.sh stopped before it finished" >&2
    rc=1
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

cargo_opts=(--locked)
if [[ -n "$TASTY" ]]; then
  tasty=$(cd "$TASTY" 2>/dev/null && pwd) || die "--tasty: no such directory: $TASTY"
  [[ -f "$tasty/Cargo.toml" && -d "$tasty/crates" ]] || die "--tasty: $tasty is not a tasty checkout"

  # Build in a copy, so the Cargo.lock that the patches change stays out of this
  # repository. Each run has a copy of its own, removed when it ends, so runs at the
  # same time do not delete each other's sources. They share the build target, which
  # cargo locks. tar keeps the modification times, so although the copy's path changes
  # every run, cargo does not rebuild crates that did not change.
  work="${CARGO_TARGET_DIR:-$repo/target}/dev-bundle"
  mkdir -p "$work"
  build_copy=$(mktemp -d "$work/src.XXXXXX")
  files_list=$(mktemp "$work/files.XXXXXX")
  build_dir=$build_copy
  # Tracked and new files as they are in the working tree; a deleted file is left out.
  git ls-files -z --cached --others --exclude-standard >"$files_list" \
    || die "cannot list the files of this repository"
  while IFS= read -r -d '' f; do
    if [[ -e "$f" ]]; then printf '%s\0' "$f"; fi
  done <"$files_list" | tar --null -T - -cf - | tar -xf - -C "$build_dir"
  export CARGO_TARGET_DIR="$work/target"

  io_patches=$(crates_io_patches "$build_dir")
  packages=$(tasty_git_packages "$build_dir")
  [[ -n "$packages" ]] || die "Cargo.lock takes no package from $TASTY_GIT"
  cargo_opts=()
  while IFS= read -r name; do
    path=""
    for d in crates vendor; do
      if [[ -f "$tasty/$d/$name/Cargo.toml" ]]; then path="$tasty/$d/$name"; break; fi
    done
    [[ -n "$path" ]] || die "--tasty: $tasty has no crates/$name or vendor/$name"
    if grep -qx "$name" <<<"$io_patches"; then
      cargo_opts+=(--config "patch.crates-io.$name.path=$(toml_path "$path")")
    else
      cargo_opts+=(--config "patch.\"$TASTY_GIT\".$name.path=$(toml_path "$path")")
    fi
    echo "using $path for $name" >&2
  done <<<"$packages"
fi

pkg_args=()
while IFS= read -r crate; do
  [[ -n "$crate" ]] && pkg_args+=(-p "$crate")
done <<<"$bins"
[[ ${#pkg_args[@]} -gt 0 ]] || die "no plugin crates to build"

cd "$build_dir"
# Each array is expanded as ${a[@]+"${a[@]}"}: bash before 4.4, such as the /bin/bash of
# macOS, stops on an empty "${a[@]}" under set -u, and build_args is empty for the
# default profile.
echo "+ cargo build ${cargo_opts[*]+${cargo_opts[*]}} ${pkg_args[*]+${pkg_args[*]}}" \
  "${build_args[*]+${build_args[*]}}" >&2
cargo build ${cargo_opts[@]+"${cargo_opts[@]}"} ${pkg_args[@]+"${pkg_args[@]}"} \
  ${build_args[@]+"${build_args[@]}"}
# A second, fresh build prints the artifact messages without rebuilding.
artifacts=$(
  cargo build ${cargo_opts[@]+"${cargo_opts[@]}"} ${pkg_args[@]+"${pkg_args[@]}"} \
    ${build_args[@]+"${build_args[@]}"} \
    --message-format=json-render-diagnostics | cargo_executables
)

if [[ -n "$TASTY" ]]; then
  # Every patched package must resolve to the local checkout: a lock entry without a
  # source line. A patch that cargo did not use is listed under [[patch.unused]], and the
  # package then comes from git, or for a [patch.crates-io] name from crates.io (cargo
  # only warns). Fail instead of handing out plugins built against another copy.
  wrong=$(awk -v names="$(tr '\n' ' ' <<<"$packages")" '
    BEGIN { n = split(names, a, " "); for (i = 1; i <= n; i++) patched[a[i]] = 1 }
    function flush() {
      if (kind == "unused") print "  " name " " version ": patch not used"
      else if (kind == "package" && (name in patched) && src != "") print "  " name " " version ": from " src
      kind = ""; name = ""; version = ""; src = ""
    }
    /^\[\[package\]\]/ { flush(); kind = "package"; next }
    /^\[\[patch\.unused\]\]/ { flush(); kind = "unused"; next }
    /^\[/ { flush(); next }
    /^name = / { name = $3; gsub(/"/, "", name) }
    /^version = / { version = $3; gsub(/"/, "", version) }
    /^source = / { src = $3; gsub(/"/, "", src) }
    END { flush() }
  ' "$build_dir/Cargo.lock")
  [[ -z "$wrong" ]] || die "not built from $tasty:
$wrong
A version in $tasty that the requirements here do not accept leaves its patch unused."
fi

# One run at a time replaces the plugins in DIR. The lock is the folder
# DIR/.dev-bundle.lock with the file owner in it. mkdir alone does not keep two runs
# apart: some mkdir builds (uutils before 0.11.0, the default on Ubuntu 26.04) also
# exit 0 for the run that lost a race to create the same folder. The owner file, made
# with bash noclobber (an exclusive create), decides which run holds the lock. A run
# that cannot create the folder or the owner file fails at once and does not remove
# what is there, since it may belong to another run.
#
# Limits:
# - Runs exclude each other only where the file system of DIR creates files
#   exclusively, as local file systems do.
# - An earlier version of this script took the lock with mkdir alone. It is refused at
#   a lock that is already held, but with a mkdir that exits 0 for the run that lost the
#   race (uutils before 0.11.0), an earlier version that creates the lock folder at the
#   same moment as this one can go on without the owner file.
# - A run that ends on a signal while it takes or releases the lock, or that makes the
#   folder but cannot create the owner file, can leave the lock folder behind, or a
#   DIR/.dev-bundle.lock.release.* folder. Remove it by hand when no other run is
#   writing to DIR.
lock="$out/.dev-bundle.lock"
if ! { mkdir "$lock" 2>/dev/null && ( set -C; : >"$lock/owner" ) 2>/dev/null; }; then
  die "cannot create the lock $lock: another dev-bundle.sh is writing $out, or a killed run left the lock; remove it if none runs"
fi
locked=1

count=0
while IFS= read -r crate; do
  [[ -n "$crate" ]] || continue
  src="crates/$crate"
  manifest="$src/tasty-plugin.toml"
  [[ -f "$manifest" ]] || die "missing $manifest"
  id=$(manifest_string id "$manifest")
  exe=$(awk -F'\t' -v c="$crate" '$1 == c { print $2; exit }' <<<"$artifacts")
  [[ -n "$exe" ]] || die "cargo reported no executable for $crate"
  exe=$(to_unix_path "$exe")
  [[ -f "$exe" ]] || die "executable missing: $exe"

  # Fill a folder next to the target, then swap it in, so DIR/<id> is never half
  # written. A .sig left from an earlier signed build goes with the old folder: it
  # would not match the new manifest.
  staging="$out/.$id.dev-bundle.$$"
  rm -rf "$staging"
  mkdir -p "$staging"
  cp "$exe" "$staging/"
  cp "$manifest" "$staging/tasty-plugin.toml"
  if [[ -d "$src/lang" ]]; then
    cp -R "$src/lang" "$staging/lang"
  fi
  cur="$out/$id"
  published_id=0
  if [[ -e "$cur" || -L "$cur" ]]; then
    aside="$out/.$id.old.$$"
    # A folder left at that name by an earlier run with the same pid is not this
    # run's; mv would also put <id> inside it.
    [[ ! -e "$aside" && ! -L "$aside" ]] || die "leftover $aside from an earlier run; remove it"
    old=$aside
    mv "$cur" "$old" || die "cannot move $cur aside"
  fi
  # mv into an existing folder would put the new one inside it.
  [[ ! -e "$cur" && ! -L "$cur" ]] || die "$cur appeared while it was being replaced"
  if ! mv "$staging" "$cur"; then
    if [[ -n "$old" ]] && [[ -e "$old" || -L "$old" ]] && mv "$old" "$cur"; then
      old=""
      die "cannot move the new $id into $cur; kept the previous one"
    fi
    die "cannot move the new $id into $cur"
  fi
  published_id=1
  # The previous folder is removed only once the new one is in place. old is cleared
  # first, so a cleanup after this point never removes what is at that path.
  if [[ -n "$old" ]]; then
    removing=$old
    old=""
    rm -rf "$removing"
    removing=""
  fi
  staging=""
  published_id=0
  echo "bundled $id ($crate) into $out/$id" >&2
  count=$((count + 1))
done <<<"$bins"

[[ $count -gt 0 ]] || die "no plugins bundled"
echo "bundled $count plugins into $out ($PROFILE${TARGET:+, $TARGET}); nothing is signed" >&2
finished=1
