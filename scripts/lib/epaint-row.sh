# Ties the locked epaint to the epaint row of tasty, the contract row that names the copy
# tree id of the official plugin releases. Sourced by scripts/release-meta.sh, and run by
# crates/plugin-pin-check/tests/pin.rs and crates/repo-gates/tests/release_meta_epaint.rs.
# Each function prints "tree<TAB>X" or "bad<TAB>reason", as scripts/lib/min-tasty.sh does.
# shellcheck shell=bash

# Reads the row text $1 (a file, or - for stdin) and the Cargo.lock $2. The row is the one
# block from "pub const ACTIVE: ForkRow = ForkRow {" to the first "};", with exactly one
# version, source and vendor_tree line. Both the row source and the source of the one locked
# epaint must read git+<url>?rev=<sha>#<the same sha>, with a 40 digit sha; the two urls are
# not compared, the two commits and the versions are. Prints tree<TAB><vendor_tree>.
epaint_patch_tree_of() {
  local row
  if [ "$1" = - ]; then
    row=$(cat) || { printf 'bad\tcannot read the epaint row\n'; return 0; }
  else
    row=$(cat -- "$1") || { printf 'bad\tcannot read %s\n' "$1"; return 0; }
  fi
  [ -r "$2" ] && [ ! -d "$2" ] || { printf 'bad\tcannot read %s\n' "$2"; return 0; }
  ROW=$row awk '
    function is_sha(s) { return length(s) == 40 && s !~ /[^0-9a-f]/ }
    # The commit of git+<url>?rev=<sha>#<sha>, or "" for any other form.
    function sha_of(s,    rest, q, url, h, rev, frag) {
      if (substr(s, 1, 4) != "git+") return ""
      rest = substr(s, 5); q = index(rest, "?")
      if (q < 2) return ""
      url = substr(rest, 1, q - 1)
      if (index(url, "#")) return ""
      rest = substr(rest, q)
      if (substr(rest, 1, 5) != "?rev=") return ""
      rest = substr(rest, 6); h = index(rest, "#")
      if (!h) return ""
      rev = substr(rest, 1, h - 1); frag = substr(rest, h + 1)
      if (!is_sha(rev) || rev != frag) return ""
      return rev
    }
    # The text between the quotes of a line key: "value",
    function quoted(s) { sub(/^[^"]*"/, "", s); sub(/",[[:space:]]*$/, "", s); return s }
    function bad(why) { print "bad\t" why; done = 1; exit }
    BEGIN {
      n = split(ENVIRON["ROW"], L, "\n")
      for (i = 1; i <= n; i++) {
        line = L[i]
        if (!inside && line ~ /^[[:space:]]*pub const ACTIVE: ForkRow = ForkRow \{[[:space:]]*$/) {
          blocks++; inside = 1; continue
        }
        if (!inside) continue
        if (line ~ /^[[:space:]]*};/) { inside = 0; continue }
        if (line ~ /^[[:space:]]*version: "[^"]*",[[:space:]]*$/) { nv++; rv = quoted(line) }
        if (line ~ /^[[:space:]]*source: "[^"]*",[[:space:]]*$/) { ns++; rs = quoted(line) }
        if (line ~ /^[[:space:]]*vendor_tree: "[^"]*",[[:space:]]*$/) { nt++; rt = quoted(line) }
      }
      if (blocks != 1) bad("the row text has " blocks + 0 " ACTIVE blocks (one expected)")
      if (inside) bad("the ACTIVE block does not end")
      if (nv != 1 || ns != 1 || nt != 1) bad("the ACTIVE block has " nv + 0 " version, " ns + 0 " source and " nt + 0 " vendor_tree lines (one each expected)")
      if (!is_sha(rt)) bad("the vendor_tree of the row is not a 40 digit tree id: " rt)
      row_sha = sha_of(rs)
      if (row_sha == "") bad("the row source is not git+<url>?rev=<sha>#<the same sha>: " rs)
    }
    /^\[/ { in_pkg = ($0 == "[[package]]"); if (in_pkg) { pkg++; name[pkg] = ""; src[pkg] = ""; ver[pkg] = "" } next }
    in_pkg && /^name = "/ { name[pkg] = quoted($0 ",") }
    in_pkg && /^version = "/ { ver[pkg] = quoted($0 ",") }
    in_pkg && /^source = "/ { src[pkg] = quoted($0 ",") }
    END {
      if (done) exit
      for (i = 1; i <= pkg; i++) if (name[i] == "epaint") { hits++; at = i }
      if (hits != 1) bad("Cargo.lock has " hits + 0 " epaint packages (one expected)")
      if (src[at] == "") bad("the locked epaint has no source (a path dependency)")
      lock_sha = sha_of(src[at])
      if (lock_sha == "") bad("the locked epaint source is not git+<url>?rev=<sha>#<the same sha>: " src[at])
      if (ver[at] != rv) bad("the locked epaint is " ver[at] ", the row " rv)
      if (lock_sha != row_sha) bad("the locked epaint is at " lock_sha ", the row at " row_sha)
      print "tree\t" rt
    }' "$2"
}

# Reads the epaint row of tasty from the file crates/tasty-doc-guards/src/epaint_fork.rs of
# commit $2 in the git checkout $1, never from its work tree, and ties it to Cargo.lock $3.
release_epaint_patch_tree() {
  local row
  if ! row=$(git -C "$1" show "$2:crates/tasty-doc-guards/src/epaint_fork.rs" 2>/dev/null); then
    printf 'bad\tcannot read crates/tasty-doc-guards/src/epaint_fork.rs at %s in %s\n' "${2:0:8}" "$1"
    return 0
  fi
  printf '%s\n' "$row" | epaint_patch_tree_of - "$3"
}

# The epaint_patch_tree value of release-meta.sh: the tree id on stdout, or a message on
# stderr and exit code 1.
release_meta_epaint_value() {
  local r
  r=$(release_epaint_patch_tree "$1" "$2" "$3")
  case "$r" in
    tree$'\t'*) printf '%s\n' "${r#tree$'\t'}" ;;
    *)
      printf 'error: the locked epaint does not match the epaint row of tasty at %s: %s\n' \
        "$2" "${r#bad$'\t'}" >&2
      return 1
      ;;
  esac
}
