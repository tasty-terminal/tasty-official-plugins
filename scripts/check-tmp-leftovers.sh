#!/usr/bin/env bash
# Lists what is left directly in a folder and fails when anything is. The check job of
# ci.yml runs its Linux tests with TMPDIR set to a new empty folder and runs this script on
# that folder afterwards, so a test that leaves a temporary file, folder, or socket behind
# fails the job. The job also runs it on the folder of the xvfb-run auth files.
#
#   bash scripts/check-tmp-leftovers.sh <dir>
#
# Every entry directly in <dir> counts: hidden ones too, and every kind (file, folder,
# socket, symbolic link, and others). The script follows no link and removes nothing; the
# caller removes the folder. To check a command the same way, run it with TMPDIR set to a
# new empty folder and then run this script on that folder.
#
# Output: one line per entry (kind and name), then a count per name pattern (the name
# with a tempfile ".tmp" suffix and every run of letters and digits that holds a digit
# replaced by *).
# Exit code: 0 nothing left, 1 something left, 2 usage error, or <dir> is not a folder
# (a link is not followed), cannot be read, or could not be listed.
set -euo pipefail

if [ "$#" -ne 1 ]; then
    echo "usage: bash scripts/check-tmp-leftovers.sh <dir>" >&2
    exit 2
fi
dir=$1

if [ -L "$dir" ] || [ ! -d "$dir" ]; then
    echo "::error::$dir is not a folder (a link is not followed); nothing was checked"
    exit 2
fi
if [ ! -r "$dir" ] || [ ! -x "$dir" ]; then
    echo "::error::$dir cannot be read; nothing was checked"
    exit 2
fi

entries=()
while IFS= read -r -d '' entry; do
    entries+=("$entry")
done < <(find "$dir" -mindepth 1 -maxdepth 1 -printf '%y %f\0')
# The exit status of find, which the loop above does not see.
if ! wait "$!"; then
    echo "::error::could not list $dir; nothing was checked"
    exit 2
fi

if [ "${#entries[@]}" -eq 0 ]; then
    echo "0 entries left in $dir"
    exit 0
fi

kind_name() {
    case "$1" in
        f) echo file ;;
        d) echo folder ;;
        l) echo link ;;
        s) echo socket ;;
        p) echo fifo ;;
        c) echo "char device" ;;
        b) echo "block device" ;;
        *) echo "other ($1)" ;;
    esac
}

name_pattern() {
    local name=$1
    if [[ $name =~ ^\.tmp[A-Za-z0-9]{6}(.*)$ ]]; then
        name=".tmp*${BASH_REMATCH[1]}"
    fi
    sed -E 's/[A-Za-z0-9]*[0-9][A-Za-z0-9]*/*/g; s/\*+/*/g' <<<"$name"
}

echo "${#entries[@]} entries left in $dir:"
patterns=()
for entry in "${entries[@]}"; do
    type=${entry%% *}
    name=${entry#* }
    printf '  %-12s %q\n' "$(kind_name "$type")" "$name"
    patterns+=("$(name_pattern "$(printf '%q' "$name")")")
done
echo "by name pattern:"
printf '%s\n' "${patterns[@]}" | LC_ALL=C sort | uniq -c | sed 's/^/ /'
echo "::error::${#entries[@]} entries left in $dir; the steps that used it must remove what they create"
exit 1
