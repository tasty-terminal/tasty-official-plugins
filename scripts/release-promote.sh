#!/usr/bin/env bash
# Promotes a plugin pre-release to Latest, after a published Tasty release bundles it.
# promote.yml runs it; it also runs locally with gh signed in. See docs/ci.md#promotion.
#
#   scripts/release-promote.sh --tag TAG --min-tasty X.Y.Z --new-tasty X.Y.Z \
#       --verified-on "PLATFORMS"
#
# --tag          the plugin Release to promote, such as v0.1.3
# --min-tasty    the oldest Tasty release the Release supports
# --new-tasty    the Tasty release that bundles the Release
# --verified-on  the platforms where both Tasty releases were verified with the Release,
#                on one line: names from PLATFORMS below separated by commas, with spaces
#                around a name ignored, no empty name, and no name twice. Every name of
#                REQUIRED_PLATFORMS must be there; each other platform may be added on its
#                own. The notes carry the value as given.
#
# The repository is GH_REPO (owner/name), and gh needs a token that may edit its Releases.
# Before anything is changed, every check below must pass; the first one that fails ends
# the run with nothing changed. The checks, in order:
#   0. Already done: the Release is Latest and its marker block holds exactly the lines
#      these inputs write. Then nothing is changed and the run succeeds, so a run whose
#      edit reply was lost can be run again. Latest with other lines fails.
#   1. The Release is published and a pre-release, and the Commit line of its marker
#      block is the commit the tag points at (an annotated tag is peeled).
#   2. tasty has published Releases v<new-tasty> and v<min-tasty> (not drafts or
#      pre-releases).
#   3. The lock of the bundling Tasty names this Release. Below RESOLVED_FROM (Tasty
#      releases without the resolution assets): official-plugins.lock.toml at tasty tag
#      v<new-tasty> names this repository, this tag, and the peeled commit in [release].
#      From RESOLVED_FROM on, Tasty picks the plugin Release when it releases, and the
#      Tasty Release v<new-tasty> carries what it picked; the tag's lock file is not read.
#      In order (the format the reads assume is in "The Tasty Release format" below):
#      a. The marker block of its notes has one line each for the Tasty tag, the Tasty
#         commit, and the sha256 of the two assets. The tag is v<new-tasty>, and the
#         commit is the one that tag points at (an annotated tag is peeled).
#      b. The lock asset and the audit bundle are published and downloaded; the sha256 of
#         each file is its GitHub digest and its marker line.
#      c. The audit bundle is a tar.gz with exactly one resolution member, read without
#         unpacking it; its lock sha256 is the marker value.
#      d. The bundled ids come from neither asset: builtin.rs at the peeled Tasty commit is
#         read from the tasty repository (contents API), and each const BUILTINS block in
#         it gives the same nonempty id set. The BUILTINS list of the resolution member is
#         that set.
#      e. The lock asset names this repository, this tag, and the peeled commit in
#         [release].
#   4. min-tasty is not higher than new-tasty.
#   5. The Latest Release is older than the tag, or there is no Latest Release. Checked
#      again right before the edit.
#   6. The marker block has one Requires Tasty line, and it is pending.
#   7. The published files are the set a tag release of the tag commit uploads, with no
#      file missing or extra. The expected archives come from the tag commit, not from the
#      published lists: its scripts/check.sh list-bins and the id and version in each
#      crate's tasty-plugin.toml, named as scripts/package-plugin.sh names archives. The
#      published SHA256SUMS lists, plugins TSV lists, and release-meta.toml plugins list
#      exactly those archives, with the GitHub digests as hashes; the published
#      release-meta.toml is for this tag and commit; and the marker block matches it as
#      scripts/release-check.sh verify judges. The lock of check 3 has the same tasty_rev,
#      and pins:
#      - below RESOLVED_FROM: exactly those archives, with the same hashes (the lock file
#        lists every archive);
#      - from RESOLVED_FROM on: exactly the plugins Tasty bundles, no subset. They are the
#        BUILTINS ids of check 3 taken through release-meta.toml: every id must be there,
#        and each of its [[plugin]] tables must say bundle = true or bundle = false, all
#        alike; false leaves the id out, true keeps it (one table only). Ids outside
#        BUILTINS are left out, and an empty set fails. Each [[plugin]] of the lock has
#        the version of the tag commit, bundle = true, and one [[plugin.artifact]] per
#        release platform, with the file name, download URL of this tag, and GitHub
#        digest of the published archive. A plugin table twice, a key twice in one table,
#        or an artifact before the first plugin table fails.
#   8. Every manifest of the tag commit (each crate of list-bins, read on its own) requires
#      the minimum Tasty: its top-level min_tasty_version equals --min-tasty. In order:
#      a. A tag in UNVALUED_TAGS whose commit is the listed one skips the check before any
#         manifest is read, so the manifest shape of an old tag cannot stop it. A listed
#         name with another commit is not an exception.
#      b. Each manifest is read line by line, as toml_lines in
#         scripts/check-plugin-version-bump.sh reads (comments dropped, brackets counted
#         outside strings, a line is a table header or a key line only when it starts with
#         all brackets closed). The read takes only a shape where the line it finds is the
#         TOML top-level value, and fails as unreadable on a multi-line string, brackets
#         that close nothing or stay open, a table header whose first part is quoted,
#         escaped, or named min_tasty_version, or a key before the first table that is not
#         a bare key. Every line that names min_tasty_version counts: there must be at most
#         one, and it must be a top-level line min_tasty_version = "X.Y.Z" (only spaces
#         after it) before the first table, with a value that release-check.sh semver
#         takes. An empty string is unreadable, not missing. The read does not judge that
#         the file is TOML: the check CI of the tag commit parses the manifests.
#      c. No manifest has the key: passes as a tag from before the key while UNVALUED_TAGS
#         is empty, and fails once it lists tags. Some have it: fails, naming the others.
#         All have it: each value must be --min-tasty as a string.
#      It catches a value left from an earlier Release only when --min-tasty is the right
#      new value. See docs/ci.md#minimum-tasty-version.
# The promotion is one gh release edit: the pending line becomes "Requires Tasty: <min>
# or later", a Verified with Tasty line is added, the Release stops being a pre-release,
# and it becomes Latest. Then the Latest Release must be the tag.
#
# Runs in a clone that has the tag commit (git reads its tree for check 7).
# Needs bash 3.2 or later (the macOS /bin/bash: no bash 4 syntax), git, gh, sha256sum, awk,
# sed, and tar with gzip (the audit bundle of check 3).
set -euo pipefail

cd "$(dirname "$0")/.."

# shellcheck source=scripts/lib/min-tasty.sh
source scripts/lib/min-tasty.sh

CHECK=scripts/release-check.sh
TASTY_REPO=tasty-terminal/tasty
# The platforms of a release, as PLATFORMS in release.yml.
PLATFORMS=(windows-x64 windows-arm64 macos-arm64 linux-x64 linux-arm64)
# The platforms --verified-on must name, as "Platforms" in
# docs/ci.md#verification-before-promotion asks. Change both together.
REQUIRED_PLATFORMS=(linux-x64 macos-arm64 windows-x64)
# The tags whose manifests have no min_tasty_version, as "<tag> <peeled commit>"; check 8
# skips them. These are all the v* tags made before the manifests carried the key; no tag
# is added after that. Keep it on one line, or one entry per line with ")" alone on the
# last line: the promotion tests rewrite it in those forms.
UNVALUED_TAGS=(
  "v0.1.0 ba234e6e4bc3a7789517ce38cc22a7341f8719e9"
  "v0.1.1 92385b5a08e6b34cb109bdb781b7f92905a8c395"
  "v0.1.2 7dc7ec7d8ff23700a9da8944fa161744c43b6b9b"
)

# ---- The Tasty Release format ----
# The first Tasty release whose Release carries the lock it was built with; checks 3 and 7
# read older ones from the lock file of the tag.
RESOLVED_FROM=0.15.2
# What checks 3 and 7 assume about the Tasty Release from RESOLVED_FROM on is here and in
# tasty_marker, audit_value, builtin_ids, and lock_entries below; a change of the format
# changes only these.
# The marker block is the last paragraph of the notes: one "<key>: <value>" line per value,
# a commit as 40 and a sha256 as 64 lowercase hex digits, without a prefix.
TASTY_MARK_TAG="Tasty tag"
TASTY_MARK_COMMIT="Tasty commit"
TASTY_MARK_LOCK="Official plugins lock sha256"
TASTY_MARK_AUDIT="Official plugins resolution sha256"
# The two assets: the lock Tasty was built with, and the audit bundle (a tar.gz).
TASTY_LOCK_ASSET=official-plugins.lock.toml
TASTY_AUDIT_ASSET=official-plugins-resolution.tar.gz
# The member of the audit bundle that records the resolution, at its root, with
# "<key>: <value>" lines: the sha256 of the lock asset, and the BUILTINS ids on one line,
# separated by spaces.
AUDIT_MEMBER=resolution.txt
AUDIT_LOCK="lock sha256"
AUDIT_BUILTINS="BUILTINS"
# Where tasty names the plugins it bundles: the const BUILTINS blocks of builtin.rs, whose
# string literals that start with com.tasty. are the ids.
BUILTINS_FILE=crates/tasty-host-plugin/src/builtin.rs
BUILTINS_CONST=BUILTINS
BUILTINS_ID_PREFIX=com.tasty.

say() {
  if [[ "${GITHUB_ACTIONS:-}" == "true" ]]; then
    echo "::error::$*" >&2
  else
    echo "error: $*" >&2
  fi
}

fail() {
  say "$@"
  exit 1
}

usage() {
  say "$@"
  echo "usage: scripts/release-promote.sh --tag TAG --min-tasty X.Y.Z --new-tasty X.Y.Z --verified-on PLATFORMS" >&2
  exit 2
}

TAG="" MIN="" NEW="" ON=""
while [[ $# -gt 0 ]]; do
  [[ $# -ge 2 ]] || usage "$1 needs a value"
  case "$1" in
    --tag) TAG=$2 ;;
    --min-tasty) MIN=$2 ;;
    --new-tasty) NEW=$2 ;;
    --verified-on) ON=$2 ;;
    *) usage "unknown option: $1" ;;
  esac
  shift 2
done
[[ -n "${GH_REPO:-}" ]] || usage "GH_REPO is not set"
if [[ "$TAG" != v* ]] || ! "$CHECK" semver "${TAG#v}"; then
  usage "the tag is not v<MAJOR.MINOR.PATCH>: '$TAG'"
fi
"$CHECK" semver "$MIN" || usage "--min-tasty is not MAJOR.MINOR.PATCH: '$MIN'"
"$CHECK" semver "$NEW" || usage "--new-tasty is not MAJOR.MINOR.PATCH: '$NEW'"
[[ -n "${ON//[[:space:]]/}" ]] || usage "--verified-on is empty"
# A line break would break the marker block of the notes.
[[ "$ON" != *$'\n'* && "$ON" != *$'\r'* ]] || usage "--verified-on must be one line"
# --verified-on names release platforms, each once, with every required one.
verified=" "
rest="$ON,"
while [[ -n "$rest" ]]; do
  name=${rest%%,*}
  rest=${rest#*,}
  name=${name#"${name%%[![:space:]]*}"}
  name=${name%"${name##*[![:space:]]}"}
  [[ -n "$name" ]] || usage "--verified-on has an empty platform name: '$ON'"
  known=""
  for platform in "${PLATFORMS[@]}"; do
    [[ "$name" != "$platform" ]] || known=yes
  done
  [[ -n "$known" ]] ||
    usage "--verified-on names '$name', which is not a release platform (${PLATFORMS[*]})"
  [[ "$verified" != *" $name "* ]] || usage "--verified-on names $name twice"
  verified="$verified$name "
done
for platform in "${REQUIRED_PLATFORMS[@]}"; do
  [[ "$verified" == *" $platform "* ]] ||
    usage "--verified-on lacks $platform, which docs/ci.md#verification-before-promotion requires"
done

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

release_api() {
  gh api "repos/$GH_REPO/releases/tags/$TAG" --jq "$1"
}

read_notes() {
  release_api .body >"$WORK/notes.md" || fail "cannot read the notes of Release $TAG"
}

# Passes when there is no Latest Release or it is older than the tag.
check_latest_is_older() {
  local latest
  latest=$("$CHECK" latest) || fail "check $1: cannot read the Latest Release"
  [[ -z "$latest" ]] && return 0
  if [[ "$latest" != v* ]] || ! "$CHECK" semver "${latest#v}"; then
    fail "check $1: the Latest Release $latest is not v<MAJOR.MINOR.PATCH>"
  fi
  "$CHECK" semver-lt "${latest#v}" "${TAG#v}" ||
    fail "check $1: the Latest Release $latest is not older than $TAG; an older tag is never made Latest again"
}

# The commit tag $2 of repository $1 points at, through annotated tags; failures name
# check $3.
peel_tag() {
  local repo=$1 tag=$2 check=$3 obj type sha i
  obj=$(gh api "repos/$repo/git/ref/tags/$tag" --jq '"\(.object.type) \(.object.sha)"') ||
    fail "check $check: cannot read the tag $tag"
  for i in 1 2 3 4 5; do
    type=${obj%% *}
    sha=${obj#* }
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || fail "check $check: unexpected tag object reply: '$obj'"
    case "$type" in
      commit)
        echo "$sha"
        return 0
        ;;
      tag)
        obj=$(gh api "repos/$repo/git/tags/$sha" --jq '"\(.object.type) \(.object.sha)"') ||
          fail "check $check: cannot read the tag object $sha"
        ;;
      *) fail "check $check: the tag $tag points at a $type" ;;
    esac
  done
  fail "check $check: the tag $tag is nested deeper than $i tag objects"
}

# The value of the one line "$2: <value>" in the marker block of Tasty notes file $1: its
# last paragraph (blank lines end a paragraph). Fails unless there is exactly one.
tasty_marker() {
  local found count
  found=$(awk -v key="$2: " '
    { sub(/\r$/, ""); sub(/[[:space:]]+$/, "") }
    /^[[:space:]]*$/ { gap = 1; next }
    {
      if (gap) { n = 0; gap = 0 }
      par[++n] = $0
    }
    END {
      for (i = 1; i <= n; i++) if (index(par[i], key) == 1) print substr(par[i], length(key) + 1)
    }' "$1")
  count=0
  [[ -z "$found" ]] || count=$(wc -l <<<"$found")
  ((count == 1)) ||
    fail "check 3: the marker block of $TASTY_REPO Release v$NEW has $count '$2' lines, expected one"
  printf '%s\n' "$found"
}

# The value of the one line "$2: <value>" of resolution file $1; fails unless there is
# exactly one.
audit_value() {
  local found count
  found=$(awk -v key="$2: " '
    { sub(/\r$/, ""); sub(/[[:space:]]+$/, "") }
    index($0, key) == 1 { print substr($0, length(key) + 1) }' "$1")
  count=0
  [[ -z "$found" ]] || count=$(wc -l <<<"$found")
  ((count == 1)) ||
    fail "check 3: $AUDIT_MEMBER of $TASTY_AUDIT_ASSET has $count '$2' lines, expected one"
  printf '%s\n' "$found"
}

# The ids of const BUILTINS in Rust file $1 ($2 names it in messages), one per line, sorted.
# It reads as tasty's own doc guard reads the const (id_sets_in_const in
# crates/tasty-doc-guards/tests/official_plugins_lock.rs): from "const BUILTINS:" to the
# next line that starts with "];", each line cut at "//", the string literals that start
# with the prefix. Every definition must give the same nonempty set.
builtin_ids() {
  local out defs n set first=""
  out=$(awk -v def="const $BUILTINS_CONST:" -v prefix="$BUILTINS_ID_PREFIX" '
    inblk && /^\];/ { inblk = 0; next }
    !inblk && index($0, def) {
      inblk = 1
      n++
      print "def", n
      $0 = substr($0, index($0, def) + length(def))
    }
    inblk {
      line = $0
      sub(/\/\/.*/, "", line)
      m = split(line, part, "\"")
      for (i = 2; i <= m; i += 2) if (index(part[i], prefix) == 1) print n "\t" part[i]
    }
    END { if (inblk) print "open" }' "$1")
  if grep -qx open <<<"$out"; then
    fail "check 3: a const $BUILTINS_CONST of $2 has no end (a line that starts with \"];\")"
  fi
  defs=$(grep -c '^def ' <<<"$out" || true)
  ((defs > 0)) || fail "check 3: $2 has no const $BUILTINS_CONST"
  for ((n = 1; n <= defs; n++)); do
    set=$(awk -F'\t' -v n="$n" '$1 == n { print substr($0, length($1) + 2) }' <<<"$out" | LC_ALL=C sort -u)
    [[ -n "$set" ]] || fail "check 3: a const $BUILTINS_CONST of $2 names no $BUILTINS_ID_PREFIX id"
    if ((n == 1)); then
      first=$set
    elif [[ "$set" != "$first" ]]; then
      fail "check 3: the const $BUILTINS_CONST definitions of $2 name different ids"
    fi
  done
  printf '%s\n' "$first"
}

# An awk function for lock_entries and the bundle values of release-meta.toml: tval(line)
# is the value of a "key = value" line. It sets tq to 1 for a string in double quotes and
# to 0 for a bare word (true, false), and tok to 0 when the line holds more than the value
# and a comment, which TOML refuses.
TOML_VALUE_AWK='
function tval(line,   s, t, i) {
  s = line
  sub(/\r$/, "", s)
  sub(/^[^=]*=[[:space:]]*/, "", s)
  tok = 1
  tq = 0
  if (substr(s, 1, 1) == "\"") {
    tq = 1
    s = substr(s, 2)
    i = index(s, "\"")
    if (!i) { tok = 0; return s }
    t = substr(s, i + 1)
    s = substr(s, 1, i - 1)
  } else {
    t = s
    sub(/[[:space:]#].*/, "", s)
    t = substr(t, length(s) + 1)
  }
  sub(/^[[:space:]]*/, "", t)
  if (t != "" && substr(t, 1, 1) != "#") tok = 0
  return s
}
'

# The [[plugin]] and [[plugin.artifact]] tables of lock file $1, one line each:
# "plugin <id> <version> <bundle>" and "artifact <plugin id> <platform> <file> <url>
# <sha256>", with "-" for a missing or empty value. A shape tasty refuses (a key twice in
# one table, an artifact before the first plugin, a value TOML cannot read, bundle as a
# string, or an id, version, platform, file, url, or sha256 that is not a string) prints
# "error <reason>" and ends the read.
lock_entries() {
  awk "$TOML_VALUE_AWK"'
    BEGIN { n = split("id version platform file url sha256", keys, " "); for (i = 1; i <= n; i++) text[keys[i]] = 1 }
    function get(k) { return (k in v) ? v[k] : "-" }
    function flush() {
      if (kind == "plugin") print "plugin", get("id"), get("version"), get("bundle")
      if (kind == "artifact") print "artifact", pid, get("platform"), get("file"), get("url"), get("sha256")
      kind = ""
      split("", v)
    }
    function bad(s) { print "error", s; stop = 1; exit }
    /^[[:space:]]*\[/ {
      flush()
      h = $0
      sub(/#.*/, "", h)
      gsub(/[[:space:]]/, "", h)
      if (h == "[[plugin]]") {
        kind = "plugin"
        pid = "-"
        plugins++
      } else if (h == "[[plugin.artifact]]") {
        if (!plugins) bad("an artifact table comes before the first plugin table")
        kind = "artifact"
      }
      next
    }
    kind != "" && /^[[:space:]]*[A-Za-z0-9_-]+[[:space:]]*=/ {
      k = $0
      sub(/^[[:space:]]*/, "", k)
      sub(/[[:space:]]*=.*/, "", k)
      s = tval($0)
      if (k in v) bad("a " kind " table has " k " twice")
      if (!tok) bad("a " kind " table has a " k " line that is not one value")
      if (k == "bundle" && tq) bad("a plugin table gives bundle as a string, not as true or false")
      if ((k in text) && !tq) bad("a " kind " table gives " k " without double quotes")
      if (s == "" || s ~ /[[:space:]]/) s = "-"
      v[k] = s
      if (kind == "plugin" && k == "id") pid = s
    }
    END { if (!stop) flush() }' "$1"
}

# Downloaded Tasty asset $1 has the sha256 of its marker line $2 and of its GitHub digest.
check_tasty_asset() {
  local file="$tdl/$1" lines digest
  lines=$(awk -v n="$1" '$1 == n' "$WORK/tasty-assets.txt")
  [[ -n "$lines" ]] || fail "check 3: $TASTY_REPO Release v$NEW has no $1"
  [[ "$(wc -l <<<"$lines")" -eq 1 ]] || fail "check 3: $TASTY_REPO Release v$NEW lists $1 twice"
  [[ "$lines" =~ ^[^[:space:]]+\ sha256:([0-9a-f]{64})$ ]] ||
    fail "check 3: unexpected file reply for $1 (a name and a sha256 digest): '$lines'"
  digest=${BASH_REMATCH[1]}
  [[ -f "$file" ]] || fail "check 3: $1 of $TASTY_REPO Release v$NEW was not downloaded"
  [[ "$(sha_of "$file")" == "$digest" ]] || fail "check 3: $1 of Release v$NEW differs from its GitHub digest"
  [[ "$digest" == "$2" ]] || fail "check 3: $1 of Release v$NEW has sha256 $digest, but the marker block names $2"
}

# The value of key $2 in table [$3] of TOML file $1; fails unless there is exactly one.
toml_value() {
  local found count
  found=$(awk -v key="$2" -v table="[$3]" '
    /^[[:space:]]*\[/ { sec = $0; gsub(/[[:space:]]/, "", sec); next }
    sec == table && $1 == key && $2 == "=" {
      v = $0; sub(/^[^=]*=[[:space:]]*"/, "", v); sub(/"[[:space:]]*$/, "", v); print v
    }' "$1")
  count=0
  [[ -z "$found" ]] || count=$(wc -l <<<"$found")
  ((count == 1)) || fail "$4: $(basename "$1") has $count '$2' values in [$3], expected one"
  printf '%s\n' "$found"
}

# The GitHub digest of published file $1, or nothing.
digest_of() {
  awk -v n="$1" '$1 == n { print $2 }' "$digests"
}

# The value of key $1 in tasty-plugin.toml $2, read as scripts/lib/plugin-build.sh
# manifest_string reads it: the first "$1 = ..." line, its quoted text.
manifest_value() {
  grep -m1 -E "^$1[[:space:]]*=" "$2" | sed 's/.*"\([^"]*\)".*/\1/' || true
}

sha_of() {
  sha256sum "$1" | cut -d' ' -f1
}

# ---- 0. Already done ----
latest=$("$CHECK" latest) || fail "check 0: cannot read the Latest Release"
if [[ "$latest" == "$TAG" ]]; then
  read_notes
  if "$CHECK" promoted "$WORK/notes.md" "$MIN" "$NEW" "$ON"; then
    echo "Release $TAG is already Latest with these Requires Tasty and Verified with Tasty lines; nothing to change"
    exit 0
  fi
  fail "check 0: Release $TAG is already Latest, but its marker block does not hold the lines for these inputs"
fi

# ---- 1. A published pre-release of the tag commit ----
state=$(release_api '"\(.draft) \(.prerelease)"') || fail "check 1: cannot read Release $TAG"
[[ "$state" == "false true" ]] ||
  fail "check 1: Release $TAG is not a published pre-release (draft prerelease: $state)"
commit=$(peel_tag "$GH_REPO" "$TAG" 1)
read_notes
marked=$("$CHECK" marker "$WORK/notes.md" Commit) || fail "check 1: the marker block has no single Commit line"
[[ "$marked" == "$commit" ]] ||
  fail "check 1: the marker block has Commit $marked, but $TAG points at $commit"

# ---- 2. Published Tasty releases ----
for version in "$NEW" "$MIN"; do
  tasty_state=$(gh api "repos/$TASTY_REPO/releases/tags/v$version" --jq '"\(.draft) \(.prerelease)"') ||
    fail "check 2: $TASTY_REPO has no readable Release v$version"
  [[ "$tasty_state" == "false false" ]] ||
    fail "check 2: $TASTY_REPO Release v$version is not published as a release (draft prerelease: $tasty_state)"
done

# ---- 3. The lock of the bundling Tasty names this Release ----
# Empty below RESOLVED_FROM: the lock file of the tag. Otherwise the Tasty Release assets.
resolved=""
if ! "$CHECK" semver-lt "$NEW" "$RESOLVED_FROM"; then
  resolved=yes
fi
if [[ -z "$resolved" ]]; then
  lock="$WORK/official-plugins.lock.toml"
  gh api -H 'Accept: application/vnd.github.raw+json' \
    "repos/$TASTY_REPO/contents/official-plugins.lock.toml?ref=v$NEW" >"$lock" ||
    fail "check 3: $TASTY_REPO v$NEW has no readable official-plugins.lock.toml"
  lock_repo=$(toml_value "$lock" repository release "check 3")
  lock_tag=$(toml_value "$lock" tag release "check 3")
  lock_commit=$(toml_value "$lock" commit release "check 3")
  [[ "$lock_repo" == "$GH_REPO" ]] || fail "check 3: the lock file of v$NEW is for $lock_repo, not $GH_REPO"
  [[ "$lock_tag" == "$TAG" ]] || fail "check 3: the lock file of v$NEW pins $lock_tag, not $TAG"
  [[ "$lock_commit" == "$commit" ]] || fail "check 3: the lock file of v$NEW pins commit $lock_commit, not $commit"
else
  # a. The marker block names the Tasty tag and the commit it points at.
  gh api "repos/$TASTY_REPO/releases/tags/v$NEW" --jq .body >"$WORK/tasty-notes.md" ||
    fail "check 3: cannot read the notes of $TASTY_REPO Release v$NEW"
  marked_tag=$(tasty_marker "$WORK/tasty-notes.md" "$TASTY_MARK_TAG")
  marked_commit=$(tasty_marker "$WORK/tasty-notes.md" "$TASTY_MARK_COMMIT")
  marked_lock=$(tasty_marker "$WORK/tasty-notes.md" "$TASTY_MARK_LOCK")
  marked_audit=$(tasty_marker "$WORK/tasty-notes.md" "$TASTY_MARK_AUDIT")
  [[ "$marked_tag" == "v$NEW" ]] ||
    fail "check 3: the marker block of $TASTY_REPO Release v$NEW names the tag '$marked_tag'"
  [[ "$marked_commit" =~ ^[0-9a-f]{40}$ ]] ||
    fail "check 3: the $TASTY_MARK_COMMIT line of Release v$NEW is not a commit: '$marked_commit'"
  for value in "$marked_lock" "$marked_audit"; do
    [[ "$value" =~ ^[0-9a-f]{64}$ ]] || fail "check 3: a sha256 line of the marker block of Release v$NEW is not a sha256: '$value'"
  done
  tasty_commit=$(peel_tag "$TASTY_REPO" "v$NEW" 3)
  [[ "$marked_commit" == "$tasty_commit" ]] ||
    fail "check 3: the marker block of $TASTY_REPO Release v$NEW names commit $marked_commit, but v$NEW points at $tasty_commit"

  # b. Both assets, with the hashes of the marker block and of GitHub.
  gh api "repos/$TASTY_REPO/releases/tags/v$NEW" --jq '.assets[] | "\(.name) \(.digest)"' \
    >"$WORK/tasty-assets.txt" || fail "check 3: cannot list the files of $TASTY_REPO Release v$NEW"
  tdl="$WORK/tasty-download"
  mkdir -p "$tdl"
  gh release download "v$NEW" -R "$TASTY_REPO" --dir "$tdl" --pattern "$TASTY_LOCK_ASSET" \
    --pattern "$TASTY_AUDIT_ASSET" || fail "check 3: cannot download the assets of $TASTY_REPO Release v$NEW"
  check_tasty_asset "$TASTY_LOCK_ASSET" "$marked_lock"
  check_tasty_asset "$TASTY_AUDIT_ASSET" "$marked_audit"
  lock="$tdl/$TASTY_LOCK_ASSET"

  # c. The resolution member, read to standard output: the bundle is not unpacked. tar
  # joins the contents of members with the same name, so there must be one.
  audit="$tdl/$TASTY_AUDIT_ASSET"
  members=$(tar -tzf "$audit") || fail "check 3: $TASTY_AUDIT_ASSET of Release v$NEW is not a readable tar.gz"
  count=$(grep -cxF "$AUDIT_MEMBER" <<<"$members" || true)
  [[ "$count" -eq 1 ]] ||
    fail "check 3: $TASTY_AUDIT_ASSET of Release v$NEW has $count $AUDIT_MEMBER members, expected one"
  tar -xOzf "$audit" "$AUDIT_MEMBER" >"$WORK/resolution.txt" ||
    fail "check 3: cannot read $AUDIT_MEMBER of $TASTY_AUDIT_ASSET"
  audit_lock=$(audit_value "$WORK/resolution.txt" "$AUDIT_LOCK")
  [[ "$audit_lock" == "$marked_lock" ]] ||
    fail "check 3: $AUDIT_MEMBER names lock sha256 $audit_lock, but the marker block of Release v$NEW names $marked_lock"

  # d. The bundled ids, read from the Tasty commit itself.
  gh api -H 'Accept: application/vnd.github.raw+json' \
    "repos/$TASTY_REPO/contents/$BUILTINS_FILE?ref=$tasty_commit" >"$WORK/builtin.rs" ||
    fail "check 3: cannot read $BUILTINS_FILE at $TASTY_REPO commit $tasty_commit"
  builtins="$WORK/builtins.txt"
  ids=$(builtin_ids "$WORK/builtin.rs" "$BUILTINS_FILE at $tasty_commit")
  printf '%s\n' "$ids" >"$builtins"
  audit_builtins=$(audit_value "$WORK/resolution.txt" "$AUDIT_BUILTINS")
  if ! diff <(tr ' ' '\n' <<<"$audit_builtins" | grep -v '^$' | LC_ALL=C sort -u) "$builtins" \
    >"$WORK/builtins.diff"; then
    sed 's/^/  /' "$WORK/builtins.diff" >&2
    fail "check 3: the $AUDIT_BUILTINS list of $AUDIT_MEMBER is not the const $BUILTINS_CONST of $BUILTINS_FILE at $tasty_commit (< $AUDIT_MEMBER, > $BUILTINS_FILE)"
  fi

  # e. The lock asset names this Release.
  lock_repo=$(toml_value "$lock" repository release "check 3")
  lock_tag=$(toml_value "$lock" tag release "check 3")
  lock_commit=$(toml_value "$lock" commit release "check 3")
  [[ "$lock_repo" == "$GH_REPO" ]] || fail "check 3: the lock asset of Release v$NEW is for $lock_repo, not $GH_REPO"
  [[ "$lock_tag" == "$TAG" ]] || fail "check 3: the lock asset of Release v$NEW pins $lock_tag, not $TAG"
  [[ "$lock_commit" == "$commit" ]] ||
    fail "check 3: the lock asset of Release v$NEW pins commit $lock_commit, not $commit"
fi

# ---- 4. min-tasty <= new-tasty ----
if "$CHECK" semver-lt "$NEW" "$MIN"; then
  fail "check 4: --min-tasty $MIN is higher than --new-tasty $NEW"
fi

# ---- 5. The Latest Release is older ----
check_latest_is_older 5

# ---- 6. One pending Requires Tasty line ----
requires=$("$CHECK" marker "$WORK/notes.md" "Requires Tasty") ||
  fail "check 6: the marker block does not have exactly one Requires Tasty line"
[[ "$requires" == pending* ]] || fail "check 6: the Requires Tasty line is '$requires', not pending"

# ---- 7. The published files and notes, judged as at publish time ----
release_api '.assets[] | "\(.name) \(.digest)"' >"$WORK/assets.txt" ||
  fail "check 7: cannot list the files of Release $TAG"
# "<name> <sha256>" per published file. A file, not an associative array: bash 3.2 has none.
digests="$WORK/digests.txt"
: >"$digests"
while IFS= read -r line; do
  [[ "$line" =~ ^([^[:space:]/]+)\ sha256:([0-9a-f]{64})$ ]] ||
    fail "check 7: unexpected file reply (a name and a sha256 digest): '$line'"
  [[ -z "$(digest_of "${BASH_REMATCH[1]}")" ]] || fail "check 7: ${BASH_REMATCH[1]} is listed twice"
  echo "${BASH_REMATCH[1]} ${BASH_REMATCH[2]}" >>"$digests"
done <"$WORK/assets.txt"

dl="$WORK/download"
mkdir -p "$dl"
gh release download "$TAG" --dir "$dl" --pattern 'SHA256SUMS-*.txt' --pattern 'plugins-*.tsv' \
  --pattern release-meta.toml || fail "check 7: cannot download the lists of Release $TAG"

meta="$dl/release-meta.toml"
[[ -f "$meta" ]] || fail "check 7: Release $TAG has no release-meta.toml"
[[ "$(toml_value "$meta" tag release "check 7")" == "$TAG" ]] || fail "check 7: release-meta.toml is not for $TAG"
[[ "$(toml_value "$meta" commit release "check 7")" == "$commit" ]] || fail "check 7: release-meta.toml is not for $commit"

# The expected files come from the tag commit itself, not from the lists being checked:
# its own scripts/check.sh list-bins names the plugin crates that release.yml packages
# (stage --all), and scripts/package-plugin.sh names each archive
# <id>-<version>-<platform>.tar.gz from the id and version in the crate's tasty-plugin.toml.
git cat-file -e "$commit^{commit}" 2>/dev/null ||
  fail "check 7: the tag commit $commit is not in this clone; fetch it (promote.yml checks out main with its history)"
tree="$WORK/tree"
mkdir -p "$tree/scripts"
git show "$commit:scripts/check.sh" >"$tree/scripts/check.sh" ||
  fail "check 7: cannot read scripts/check.sh at $commit"
bins=$(bash "$tree/scripts/check.sh" list-bins) || fail "check 7: cannot list the plugin crates at $commit"
plugins="$WORK/plugins.txt"
: >"$plugins"
while IFS= read -r crate; do
  [[ -n "$crate" ]] || continue
  git show "$commit:crates/$crate/tasty-plugin.toml" >"$tree/manifest.toml" ||
    fail "check 7: cannot read crates/$crate/tasty-plugin.toml at $commit"
  id=$(manifest_value id "$tree/manifest.toml")
  version=$(manifest_value version "$tree/manifest.toml")
  [[ "$id" =~ ^[^[:space:]/]+$ && "$version" =~ ^[^[:space:]/]+$ ]] ||
    fail "check 7: cannot read the id and version of crates/$crate/tasty-plugin.toml at $commit"
  echo "$id $version" >>"$plugins"
done <<<"$bins"
[[ -s "$plugins" ]] || fail "check 7: the tag commit packages no plugins"

# release-meta.toml lists exactly these plugins.
if ! diff <(awk '
    function val(s) { sub(/^[^=]*=[[:space:]]*"/, "", s); sub(/"[[:space:]]*$/, "", s); return s }
    function flush() { if (inplug) print id " " ver; inplug = 0; id = ""; ver = "" }
    /^[[:space:]]*\[/ { flush(); if ($0 ~ /^[[:space:]]*\[\[plugin\]\][[:space:]]*$/) inplug = 1; next }
    inplug && $1 == "id" { id = val($0) }
    inplug && $1 == "version" { ver = val($0) }
    END { flush() }' "$meta" | sort) <(sort "$plugins") >"$WORK/meta.diff"; then
  sed 's/^/  /' "$WORK/meta.diff" >&2
  fail "check 7: release-meta.toml lists other plugins than $commit packages (< release-meta.toml, > tag commit)"
fi

expected="$WORK/expected.txt"
archives="$WORK/archives.txt"
echo release-meta.toml >"$expected"
: >"$archives"
for platform in "${PLATFORMS[@]}"; do
  sums="$dl/SHA256SUMS-$platform.txt"
  tsv="$dl/plugins-$platform.tsv"
  [[ -f "$sums" && -f "$tsv" ]] || fail "check 7: Release $TAG lacks the lists of $platform"
  printf '%s\n' "SHA256SUMS-$platform.txt" "plugins-$platform.tsv" >>"$expected"
  while read -r id version; do
    echo "$id-$version-$platform.tar.gz" >>"$expected"
  done <"$plugins"
  # SHA256SUMS lists exactly the expected archives of the platform. release-check.sh sums
  # judges every line, as the publish job does, and reports a bad one itself.
  "$CHECK" sums "$sums" "check 7" >"$WORK/sums.txt" || exit 1
  if ! diff <(cut -d' ' -f1 "$WORK/sums.txt" | sort) \
    <(while read -r id version; do echo "$id-$version-$platform.tar.gz"; done <"$plugins" | sort) \
    >"$WORK/sums.diff"; then
    sed 's/^/  /' "$WORK/sums.diff" >&2
    fail "check 7: SHA256SUMS-$platform.txt lists other archives than $commit packages (< list, > tag commit)"
  fi
  cat "$WORK/sums.txt" >>"$archives"
  # The TSV has one row per archive of SHA256SUMS, with its hash. release-check.sh rows
  # judges the rows, as the publish job does, and reports a bad TSV itself. The id and
  # version of the rows are those of the tag commit: an id with a hyphen could otherwise
  # be split another way and still name the same file.
  "$CHECK" rows "$tsv" "$WORK/sums.txt" "$platform" "check 7" >"$WORK/rows.txt" || exit 1
  if ! diff <(LC_ALL=C sort "$WORK/rows.txt") <(LC_ALL=C sort "$plugins") >/dev/null; then
    fail "check 7: plugins-$platform.tsv does not list the archives of SHA256SUMS-$platform.txt"
  fi
done

if ! diff <(sort "$expected") <(cut -d' ' -f1 "$digests" | sort) >"$WORK/names.diff"; then
  sed 's/^/  /' "$WORK/names.diff" >&2
  fail "check 7: the files of Release $TAG are not the set a tag release uploads (< missing, > extra)"
fi
for file in "$dl"/*; do
  name=$(basename "$file")
  [[ "$(sha_of "$file")" == "$(digest_of "$name")" ]] || fail "check 7: $name differs from its GitHub digest"
done
while read -r name hash; do
  [[ "$(digest_of "$name")" == "$hash" ]] || fail "check 7: $name differs from its SHA256SUMS hash"
done <"$archives"

if [[ -z "$resolved" ]]; then
  # The lock file pins the same archives and hashes.
  if ! diff <(awk '
      function val(s) { sub(/^[^=]*=[[:space:]]*"/, "", s); sub(/"[[:space:]]*$/, "", s); return s }
      function flush() { if (inart) print file " " sha; inart = 0; file = ""; sha = "" }
      /^[[:space:]]*\[/ { flush(); if ($0 ~ /^[[:space:]]*\[\[plugin\.artifact\]\][[:space:]]*$/) inart = 1; next }
      inart && $1 == "file" { file = val($0) }
      inart && $1 == "sha256" { sha = val($0) }
      END { flush() }' "$lock" | sort) <(sort "$archives") >"$WORK/lock.diff"; then
    sed 's/^/  /' "$WORK/lock.diff" >&2
    fail "check 7: the lock file of v$NEW pins other archives or hashes than Release $TAG has (< lock, > Release)"
  fi
  [[ "$(toml_value "$lock" tasty_rev release "check 7")" == "$(toml_value "$meta" tasty_rev release "check 7")" ]] ||
    fail "check 7: the lock file of v$NEW and release-meta.toml name different tasty_rev values"
else
  # The plugins Tasty bundles: the BUILTINS ids of check 3 whose release-meta.toml plugin
  # says bundle = true. "<id><tab><bundle>" per [[plugin]] of release-meta.toml, with the
  # bundle value as TOML reads it (a string keeps its quotes, a line that is not one value
  # keeps all it holds), "-" when missing, and "twice" when it is there twice.
  awk "$TOML_VALUE_AWK"'
    function flush() {
      if (inplug) {
        b = bundle
        if (nb == 0) b = "-"
        if (nb > 1) b = "twice"
        print (id == "" ? "-" : id) "\t" b
      }
      inplug = 0; id = ""; bundle = ""; nb = 0
    }
    /^[[:space:]]*\[/ { flush(); if ($0 ~ /^[[:space:]]*\[\[plugin\]\][[:space:]]*$/) inplug = 1; next }
    inplug && /^[[:space:]]*id[[:space:]]*=/ { id = tval($0) }
    inplug && /^[[:space:]]*bundle[[:space:]]*=/ {
      bundle = tval($0)
      if (tq) bundle = "\"" bundle "\""
      if (!tok) { bundle = $0; sub(/^[^=]*=[[:space:]]*/, "", bundle) }
      nb++
    }
    END { flush() }' "$meta" >"$WORK/meta-bundle.txt"
  bundled="$WORK/bundled.txt"
  : >"$bundled"
  while IFS= read -r id; do
    rows=$(awk -F'\t' -v id="$id" '$1 == id { print substr($0, length($1) + 2) }' "$WORK/meta-bundle.txt")
    [[ -n "$rows" ]] ||
      fail "check 7: release-meta.toml lists no plugin $id, which $BUILTINS_CONST of tasty $tasty_commit names"
    first=${rows%%$'\n'*}
    while IFS= read -r value; do
      [[ "$value" == true || "$value" == false ]] ||
        fail "check 7: release-meta.toml cannot tell whether $id is bundled: bundle is '$value', not true or false"
      [[ "$value" == "$first" ]] || fail "check 7: release-meta.toml gives $id different bundle values"
    done <<<"$rows"
    [[ "$first" == true ]] || continue
    [[ "$(wc -l <<<"$rows")" -eq 1 ]] || fail "check 7: release-meta.toml lists the bundled plugin $id more than once"
    echo "$id" >>"$bundled"
  done <"$builtins"
  [[ -s "$bundled" ]] ||
    fail "check 7: no plugin of $TAG is bundled: no $BUILTINS_CONST id of tasty $tasty_commit has bundle = true in release-meta.toml"

  # The lock asset pins exactly those plugins, each with the published archives.
  lock_entries "$lock" >"$WORK/lock-entries.txt"
  reason=$(sed -n 's/^error //p' "$WORK/lock-entries.txt")
  [[ -z "$reason" ]] || fail "check 7: the lock asset of Release v$NEW cannot be read: $reason"
  awk '$1 == "plugin" { print $2 }' "$WORK/lock-entries.txt" | LC_ALL=C sort >"$WORK/lock-ids.txt"
  twice=$(uniq -d "$WORK/lock-ids.txt" | tr '\n' ' ')
  [[ -z "$twice" ]] || fail "check 7: the lock asset of Release v$NEW has more than one plugin table for ${twice% }"
  if ! diff "$WORK/lock-ids.txt" <(LC_ALL=C sort "$bundled") >"$WORK/lock.diff"; then
    sed 's/^/  /' "$WORK/lock.diff" >&2
    fail "check 7: the lock asset of Release v$NEW does not pin exactly the plugins Tasty bundles (< lock, > $BUILTINS_CONST with bundle = true)"
  fi
  awk '$1 == "plugin"' "$WORK/lock-entries.txt" >"$WORK/lock-plugins.txt"
  while read -r _ id version bundle; do
    want=$(awk -v id="$id" '$1 == id { print $2 }' "$plugins")
    [[ "$version" == "$want" ]] ||
      fail "check 7: the lock asset of Release v$NEW pins $id $version, but $commit packages $id $want"
    [[ "$bundle" == true ]] || fail "check 7: the lock asset of Release v$NEW has bundle '$bundle' for $id, not true"
    count=$(awk -v id="$id" '$1 == "artifact" && $2 == id' "$WORK/lock-entries.txt" | wc -l)
    [[ "$count" -eq ${#PLATFORMS[@]} ]] ||
      fail "check 7: the lock asset of Release v$NEW has $((count)) artifacts for $id, not one per release platform (${PLATFORMS[*]})"
    for platform in "${PLATFORMS[@]}"; do
      file="$id-$want-$platform.tar.gz"
      rows=$(awk -v id="$id" -v p="$platform" '$1 == "artifact" && $2 == id && $3 == p' "$WORK/lock-entries.txt")
      [[ -n "$rows" && "$(wc -l <<<"$rows")" -eq 1 ]] ||
        fail "check 7: the lock asset of Release v$NEW does not have one $platform artifact for $id"
      read -r _ _ _ art_file art_url art_sha <<<"$rows"
      [[ "$art_file" == "$file" ]] ||
        fail "check 7: the lock asset of Release v$NEW names $art_file for $id on $platform, not $file"
      [[ "$art_url" == "https://github.com/$GH_REPO/releases/download/$TAG/$file" ]] ||
        fail "check 7: the lock asset of Release v$NEW downloads $file from $art_url, not from Release $TAG of $GH_REPO"
      [[ "$art_sha" == "$(digest_of "$file")" ]] ||
        fail "check 7: the lock asset of Release v$NEW pins $file with sha256 $art_sha, not its GitHub digest"
    done
  done <"$WORK/lock-plugins.txt"
  [[ "$(toml_value "$lock" tasty_rev release "check 7")" == "$(toml_value "$meta" tasty_rev release "check 7")" ]] ||
    fail "check 7: the lock asset of Release v$NEW and release-meta.toml name different tasty_rev values"
fi
"$CHECK" verify "$WORK/notes.md" "$meta" || fail "check 7: the marker block does not match release-meta.toml"

# ---- 8. The manifests require the minimum Tasty ----
listed=""
for entry in ${UNVALUED_TAGS[@]+"${UNVALUED_TAGS[@]}"}; do
  [[ "${entry%% *}" == "$TAG" ]] || continue
  if [[ "${entry#* }" == "$commit" ]]; then
    listed=yes
    break
  fi
  listed="for ${entry#* }"
done
if [[ "$listed" == yes ]]; then
  echo "Check 8 skipped: $TAG ($commit) is listed as a tag whose manifests have no min_tasty_version"
else
  minimums="$WORK/min-tasty.txt"
  : >"$minimums"
  while IFS= read -r crate; do
    [[ -n "$crate" ]] || continue
    manifest="$WORK/$crate.tasty-plugin.toml"
    git show "$commit:crates/$crate/tasty-plugin.toml" >"$manifest" ||
      fail "check 8: cannot read crates/$crate/tasty-plugin.toml at $commit"
    found=$(min_tasty_of "$manifest") || fail "check 8: cannot read crates/$crate/tasty-plugin.toml at $commit"
    case "$found" in
      none) echo "$crate -" >>"$minimums" ;;
      value$'\t'*)
        value=${found#value$'\t'}
        "$CHECK" semver "$value" ||
          fail "check 8: crates/$crate/tasty-plugin.toml at $commit cannot be read: min_tasty_version '$value' is not MAJOR.MINOR.PATCH"
        echo "$crate $value" >>"$minimums"
        ;;
      *) fail "check 8: crates/$crate/tasty-plugin.toml at $commit cannot be read: ${found#bad$'\t'}" ;;
    esac
  done <<<"$bins"
  missing=$(awk '$2 == "-" { printf "%s ", $1 }' "$minimums")
  if ! awk '$2 != "-" { found = 1 } END { exit !found }' "$minimums"; then
    if [[ ${#UNVALUED_TAGS[@]} -eq 0 ]]; then
      echo "Check 8 skipped: no manifest of $TAG has min_tasty_version, a tag from before the key"
    else
      fail "check 8: no manifest of $TAG ($commit) has min_tasty_version, and the tag is not listed in UNVALUED_TAGS${listed:+ (it is listed $listed)}"
    fi
  elif [[ -n "$missing" ]]; then
    fail "check 8: some manifests of $TAG have no min_tasty_version: ${missing% }"
  else
    while read -r crate value; do
      [[ "$value" == "$MIN" ]] ||
        fail "check 8: crates/$crate/tasty-plugin.toml at $commit has min_tasty_version $value, not --min-tasty $MIN"
    done <"$minimums"
  fi
fi

# ---- Promote ----
"$CHECK" promote "$WORK/notes.md" "$MIN" "$NEW" "$ON" >"$WORK/promoted.md" ||
  fail "cannot write the promoted notes"
check_latest_is_older 5
gh release edit "$TAG" --notes-file "$WORK/promoted.md" --prerelease=false --latest ||
  fail "the edit of Release $TAG failed; run again to check its state"
latest=$("$CHECK" latest) || fail "cannot read the Latest Release after the edit"
[[ "$latest" == "$TAG" ]] || fail "after the edit the Latest Release is '${latest:-none}', not $TAG"
echo "Release $TAG is Latest: Requires Tasty $MIN or later, verified with $MIN and $NEW on $ON"
