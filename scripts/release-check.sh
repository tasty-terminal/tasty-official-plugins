#!/usr/bin/env bash
# Release checks of release.yml: create-release and publish call this script, so both jobs
# judge the tag and read the Release notes the same way. See docs/ci.md#releases.
#
# Release notes end with a marker block: the last paragraph of the notes, after the last
# blank line. Every line of it starts with one of these prefixes:
#   Commit: <sha>              the commit of this repository that the tag points at
#   tasty rev: <sha>           the tasty commit the plugins were built from
# The text above the block is free text, such as the tag commit body, and is never read.
#
#   scripts/release-check.sh semver VERSION
#       VERSION is a SemVer 2.0.0 core version: MAJOR.MINOR.PATCH, no leading zeros.
#   scripts/release-check.sh tag TAG VERSION
#       VERSION is a SemVer core version and TAG is v<VERSION>.
#   scripts/release-check.sh semver-lt A B
#       A is lower than B. Both must be SemVer core versions (exit 2 otherwise).
#   scripts/release-check.sh marker NOTES PREFIX
#       Prints the value of the one PREFIX line of the marker block, such as Commit.
#   scripts/release-check.sh verify NOTES META
#       The marker block matches META (release-meta.toml): one Commit line with its commit,
#       one tasty rev line with its tasty_rev, and no other line.
#   scripts/release-check.sh sums LIST CONTEXT
#       Prints "<file> <sha256>" for each line of the SHA256SUMS list LIST, in its order.
#       Every line, a last line without a final newline too, must be "<sha256>  <file>":
#       64 lowercase hex digits, two spaces, and a file name without spaces or slashes
#       (SUMS_RE below). A list that is missing, not a regular file, or not readable, a list
#       with a NUL byte, and a list with any other line fail with one message that starts
#       with CONTEXT and names the list. The publish job calls it.
#   scripts/release-check.sh rows TSV PAIRS PLATFORM CONTEXT
#       Prints "<id> <version>" for each row of the plugins-PLATFORM.tsv list TSV, in its
#       order. PAIRS is the output of sums for SHA256SUMS-PLATFORM.txt and must not be
#       empty. The first line of TSV is the header line that scripts/package-plugin.sh
#       writes, byte for byte. Every other line, a last line without a final newline too,
#       is a row of exactly five columns split at each tab: id, version, PLATFORM, the file
#       <id>-<version>-PLATFORM.tar.gz, and its sha256. There is at least one row, and the
#       (file, sha256) pairs of the rows are those of PAIRS, each as many times. TSV is
#       read as sums reads a list. Any other TSV fails with one message that starts with
#       CONTEXT and names TSV. The publish job calls it.
#   scripts/release-check.sh archives DIR PLATFORM CONTEXT
#       Prints the name of each regular file *-PLATFORM.tar.gz in the folder DIR, one per
#       line. Every entry of DIR, a name that starts with a dot too, must have a name that
#       a SHA256SUMS line can hold (as sums reads it) and must not start with a dot, so
#       each name printed is one line. Any other entry fails with one message that starts
#       with CONTEXT and names PLATFORM. The publish job calls it.
#   scripts/release-check.sh latest
#       Prints the tag of the Latest Release of GH_REPO, or nothing when the repository
#       reads and has no Latest Release. Any other failure to read fails.
#   scripts/release-check.sh supersedes TAG
#       TAG (v<SemVer core version>) may become Latest: the Latest Release that latest reads
#       is TAG itself or lower, or there is none. A failure to read it fails.
#
# Exit codes: 0 yes or done, 1 no or check failed, 2 usage error.
# Needs bash 3.2 or later (the macOS /bin/bash): no bash 4 syntax. latest and supersedes also
# need gh, and GH_REPO and GH_TOKEN in the environment.
set -euo pipefail

# Messages show as annotations in a workflow log.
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
  exit 2
}

SEMVER_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
SHA_RE='^[0-9a-f]{40}$'
# A file name of a SHA256SUMS line: no spaces and no slashes.
NAME_CHARS='[^[:space:]/]+'
NAME_RE="^$NAME_CHARS\$"
SUMS_RE="^([0-9a-f]{64})  ($NAME_CHARS)\$"
TSV_HEADER=$'id\tversion\tplatform\tfile\tsha256'

is_semver() {
  [[ "$1" =~ $SEMVER_RE ]]
}

# Compares two numbers of any length: shorter is lower (no leading zeros), then by text.
num_lt() {
  if ((${#1} != ${#2})); then
    ((${#1} < ${#2}))
  else
    [[ "$1" < "$2" ]]
  fi
}

semver_lt() {
  local a=$1 b=$2 i
  is_semver "$a" || usage "not a SemVer version: '$a'"
  is_semver "$b" || usage "not a SemVer version: '$b'"
  local -a x y
  IFS=. read -r -a x <<<"$a"
  IFS=. read -r -a y <<<"$b"
  for i in 0 1 2; do
    if [[ "${x[i]}" != "${y[i]}" ]]; then
      num_lt "${x[i]}" "${y[i]}"
      return
    fi
  done
  return 1
}

# Reads the marker block of the notes in $1 into BLOCK. Carriage returns are dropped.
read_block() {
  local file=$1 line
  local -a lines=()
  [[ -f "$file" ]] || usage "no notes file: $file"
  while IFS= read -r line || [[ -n "$line" ]]; do
    lines+=("${line%$'\r'}")
  done <"$file"
  local n=${#lines[@]}
  while ((n > 0)) && [[ -z "${lines[n - 1]//[[:space:]]/}" ]]; do n=$((n - 1)); done
  local start=$n
  while ((start > 0)) && [[ -n "${lines[start - 1]//[[:space:]]/}" ]]; do start=$((start - 1)); done
  # ${a[@]+...} keeps an empty array from failing set -u in bash 3.2.
  BLOCK=(${lines[@]+"${lines[@]:start:n-start}"})
  ((${#BLOCK[@]} > 0)) || fail "the release notes have no marker block"
  for line in "${BLOCK[@]}"; do
    case "$line" in
      "Commit: "* | "tasty rev: "*) ;;
      *) fail "the last paragraph of the release notes is not a marker block: '$line'" ;;
    esac
  done
}

# Prints the lines of BLOCK that start with "$1: ".
block_lines() {
  local line
  for line in "${BLOCK[@]}"; do
    if [[ "$line" == "$1: "* ]]; then printf '%s\n' "$line"; fi
  done
}

# The value of the one "$1: " line of BLOCK. Fails when there is none or more than one.
one_value() {
  local found count
  found=$(block_lines "$1")
  count=0
  [[ -z "$found" ]] || count=$(wc -l <<<"$found")
  ((count == 1)) || fail "the marker block has $count '$1:' lines, expected one"
  printf '%s\n' "${found#"$1: "}"
}

# The one value of key $2 in release-meta.toml $1, a 40 digit commit.
meta_sha() {
  local found count
  [[ -f "$1" ]] || usage "no release-meta.toml: $1"
  found=$(sed -n "s/^$2 = \"\\(.*\\)\"\$/\\1/p" "$1")
  count=0
  [[ -z "$found" ]] || count=$(wc -l <<<"$found")
  ((count == 1)) || fail "$1 has $count '$2' values, expected one"
  [[ "$found" =~ $SHA_RE ]] || fail "$1 has $2 = '$found', not a commit"
  printf '%s\n' "$found"
}

verify() {
  local notes=$1 meta=$2 commit rev value
  commit=$(meta_sha "$meta" commit)
  rev=$(meta_sha "$meta" tasty_rev)
  read_block "$notes"
  value=$(one_value Commit)
  [[ "$value" == "$commit" ]] || fail "the marker block has 'Commit: $value', release-meta.toml has $commit"
  value=$(one_value "tasty rev")
  [[ "$value" == "$rev" ]] || fail "the marker block has 'tasty rev: $value', release-meta.toml has $rev"
}

# Fails unless $1 is a readable regular file without a NUL byte. $2 starts the message.
readable_list() {
  local file=$1 context=$2 name line
  name=${file##*/}
  [[ -f "$file" && -r "$file" ]] || fail "$context: cannot read $name"
  # read -d '' succeeds only when it finds a NUL. A plain read drops a NUL (bash 5) or ends
  # the line there (bash 3.2), so a NUL is refused before the lines are read.
  if IFS= read -r -d '' line <"$file"; then
    fail "$context: $name has a NUL byte"
  fi
}

# The pairs of the SHA256SUMS list $1, judged line by line. $2 starts every message.
sums() {
  local file=$1 context=$2 name line
  local -a out=()
  name=${file##*/}
  readable_list "$file" "$context"
  while IFS= read -r line || [[ -n "$line" ]]; do
    [[ "$line" =~ $SUMS_RE ]] || fail "$context: unexpected line in $name: '$line'"
    out+=("${BASH_REMATCH[2]} ${BASH_REMATCH[1]}")
  done <"$file"
  if ((${#out[@]} > 0)); then printf '%s\n' "${out[@]}"; fi
}

# The rows of the TSV list $1 of platform $3, judged against the sums pairs $2. $4 starts
# every message.
rows() {
  local tsv=$1 pairs=$2 platform=$3 context=$4 name bad line rest n=0 tab=$'\t'
  local -a cols out=() files=()
  name=${tsv##*/}
  bad="$context: $name does not list the archives of SHA256SUMS-$platform.txt"
  readable_list "$tsv" "$context"
  [[ -f "$pairs" && -r "$pairs" ]] || fail "$context: cannot read ${pairs##*/}"
  [[ -s "$pairs" ]] || fail "$context: ${pairs##*/} has no archives to check $name against"
  while IFS= read -r line || [[ -n "$line" ]]; do
    n=$((n + 1))
    if ((n == 1)); then
      [[ "$line" == "$TSV_HEADER" ]] || fail "$bad (line 1 is not the header line)"
      continue
    fi
    # Split at each tab: IFS=$'\t' read would merge empty columns.
    cols=()
    rest=$line
    while [[ "$rest" == *"$tab"* ]]; do
      cols+=("${rest%%"$tab"*}")
      rest=${rest#*"$tab"}
    done
    cols+=("$rest")
    ((${#cols[@]} == 5)) || fail "$bad (line $n has ${#cols[@]} columns, not 5)"
    [[ "${cols[2]}" == "$platform" ]] || fail "$bad (line $n is not for $platform)"
    [[ "${cols[3]}" == "${cols[0]}-${cols[1]}-$platform.tar.gz" ]] ||
      fail "$bad (line $n names a file that is not <id>-<version>-$platform.tar.gz)"
    out+=("${cols[0]} ${cols[1]}")
    files+=("${cols[3]} ${cols[4]}")
  done <"$tsv"
  ((n > 0)) || fail "$bad (no header line)"
  ((${#out[@]} > 0)) || fail "$bad (no rows)"
  # The same pairs, each as many times: compared sorted, duplicates kept. PAIRS is read
  # through a redirection, so a path such as - or -x is still that file.
  [[ "$(printf '%s\n' "${files[@]}" | LC_ALL=C sort)" == "$(LC_ALL=C sort <"$pairs")" ]] ||
    fail "$bad (other files or hashes)"
  printf '%s\n' "${out[@]}"
}

# The archives of platform $2 in the artifact folder $1. $3 starts every message.
archives() {
  local dir=$1 platform=$2 context=$3 path name
  local -a out=()
  [[ -d "$dir" && -r "$dir" ]] || fail "$context: $platform: cannot read the artifact folder"
  # A glob keeps every name whole, line breaks included, in bash 3.2 too.
  shopt -s nullglob dotglob
  for path in "$dir"/*; do
    name=${path##*/}
    [[ "$name" == . || "$name" == .. ]] && continue
    if [[ ! "$name" =~ $NAME_RE || "$name" == .* ]]; then
      # The name itself is not printed: a line break would split the message.
      fail "$context: $platform: the artifact has a file whose name a SHA256SUMS line cannot hold or that starts with a dot"
    fi
    if [[ "$name" == *"-$platform.tar.gz" && -f "$path" ]]; then out+=("$name"); fi
  done
  shopt -u nullglob dotglob
  if ((${#out[@]} > 0)); then printf '%s\n' "${out[@]}"; fi
}

lower() {
  printf '%s\n' "$1" | tr '[:upper:]' '[:lower:]'
}

latest() {
  local err out name
  [[ -n "${GH_REPO:-}" ]] || usage "GH_REPO is not set"
  err=$(mktemp)
  if out=$(gh api "repos/$GH_REPO/releases/latest" --jq .tag_name 2>"$err"); then
    rm -f "$err"
    [[ "$out" =~ ^v[^[:space:]]+$ ]] || fail "unexpected Latest Release reply: '$out'"
    printf '%s\n' "$out"
    return 0
  fi
  if ! grep -q '(HTTP 404)' "$err"; then
    cat "$err" >&2
    rm -f "$err"
    fail "cannot read the Latest Release of $GH_REPO"
  fi
  rm -f "$err"
  # A repository that cannot be read also answers 404, so read it before taking the 404
  # as "no Latest Release".
  name=$(gh api "repos/$GH_REPO" --jq .full_name) || fail "cannot read the repository $GH_REPO"
  [[ "$(lower "$name")" == "$(lower "$GH_REPO")" ]] || fail "unexpected repository reply: '$name'"
}

supersedes() {
  local tag=$1 current
  if [[ "$tag" != v* ]] || ! is_semver "${tag#v}"; then usage "not a release tag: '$tag'"; fi
  current=$(latest) || exit 1
  if [[ -n "$current" && "$current" != "$tag" ]]; then
    semver_lt "${current#v}" "${tag#v}" ||
      fail "$tag is lower than the Latest Release $current; a release takes the next version after it"
  fi
}

cmd=${1:-}
[[ $# -gt 0 ]] && shift
case "$cmd" in
  semver)
    [[ $# -eq 1 ]] || usage "usage: release-check.sh semver VERSION"
    is_semver "$1" || fail "not a SemVer version (MAJOR.MINOR.PATCH, no leading zeros): '$1'"
    ;;
  tag)
    [[ $# -eq 2 ]] || usage "usage: release-check.sh tag TAG VERSION"
    is_semver "$2" || fail "VERSION must be MAJOR.MINOR.PATCH without leading zeros, found '$2'"
    [[ "$1" == "v$2" ]] || fail "Tag $1 does not match VERSION $2 (expected v$2)"
    ;;
  semver-lt)
    [[ $# -eq 2 ]] || usage "usage: release-check.sh semver-lt A B"
    semver_lt "$1" "$2"
    ;;
  marker)
    [[ $# -eq 2 ]] || usage "usage: release-check.sh marker NOTES PREFIX"
    read_block "$1"
    one_value "$2"
    ;;
  verify)
    [[ $# -eq 2 ]] || usage "usage: release-check.sh verify NOTES META"
    verify "$1" "$2"
    ;;
  sums)
    [[ $# -eq 2 ]] || usage "usage: release-check.sh sums LIST CONTEXT"
    sums "$1" "$2"
    ;;
  rows)
    [[ $# -eq 4 ]] || usage "usage: release-check.sh rows TSV PAIRS PLATFORM CONTEXT"
    rows "$1" "$2" "$3" "$4"
    ;;
  archives)
    [[ $# -eq 3 ]] || usage "usage: release-check.sh archives DIR PLATFORM CONTEXT"
    archives "$1" "$2" "$3"
    ;;
  latest)
    [[ $# -eq 0 ]] || usage "usage: release-check.sh latest"
    latest
    ;;
  supersedes)
    [[ $# -eq 1 ]] || usage "usage: release-check.sh supersedes TAG"
    supersedes "$1"
    ;;
  *)
    usage "usage: release-check.sh semver|tag|semver-lt|marker|verify|sums|rows|archives|latest|supersedes ..."
    ;;
esac
