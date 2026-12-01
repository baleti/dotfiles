#!/bin/sh
# Deterministic half of the rclone supply-chain check (run by
# check-aur-security.sh before the headless review).
#
# rclone is a Go library compiled into the Org Todo Android app
# (~/src/orgtodo-android/core), where it holds the Drive token and the crypt
# passwords. This mirrors upstream, picks a CANDIDATE release (newest vX.Y.Z tag
# at least $MIN_AGE_DAYS old) and writes into $RC/pending/:
#   rclone.diff  reviewed..candidate, only the packages the app compiles in
#   meta.txt     tags, authors, ancestry, dependency changes
#   candidate    the candidate tag, used for the marker
# $RC/reviewed-ok holds the last release the review judged CLEAN; the app's
# updater (tools/update.sh) will only ever install that exact release.
set -eu

STATEDIR="$HOME/.local/share/aur-security-check"
RC="$STATEDIR/rclone"
MIRROR="$RC/rclone.git"
OUT="$RC/pending"
CORE="$HOME/src/orgtodo-android/core"
MIN_AGE_DAYS=3
REPO=https://github.com/rclone/rclone

mkdir -p "$RC"
rm -rf "$OUT"
mkdir -p "$OUT"

if [ -d "$MIRROR" ]; then
  git -C "$MIRROR" fetch --quiet --prune --force origin '+refs/heads/*:refs/heads/*' '+refs/tags/*:refs/tags/*'
else
  git clone --quiet --mirror --filter=blob:none "$REPO" "$MIRROR"
fi

pinned=$(cd "$CORE" && go list -m -f '{{.Version}}' github.com/rclone/rclone)
reviewed=$(cat "$RC/reviewed-ok" 2>/dev/null || echo "$pinned")
cutoff=$(date -d "$MIN_AGE_DAYS days ago" +%s)
candidate=$(git -C "$MIRROR" for-each-ref --sort=-v:refname --format='%(refname:short) %(creatordate:unix)' 'refs/tags/v*' \
  | awk -v c="$cutoff" '$1 ~ /^v[0-9]+\.[0-9]+\.[0-9]+$/ && $2 <= c { print $1; exit }')
[ -n "$candidate" ] || { echo "no release older than $MIN_AGE_DAYS days"; exit 1; }
echo "$candidate" > "$OUT/candidate"

newest=$(printf '%s\n%s\n' "$reviewed" "$candidate" | sort -V | tail -1)
if [ "$candidate" = "$reviewed" ] || [ "$newest" != "$candidate" ]; then
  echo "nothing to review: baseline $reviewed is at or ahead of candidate $candidate" > "$OUT/nothing-to-review"
  exit 0
fi

# Directories of the rclone packages that end up in the app.
paths=$(cd "$CORE" && GOOS=android GOARCH=arm64 CGO_ENABLED=0 go list -deps \
  -f '{{with .Module}}{{if eq .Path "github.com/rclone/rclone"}}{{$.ImportPath}}{{end}}{{end}}' . \
  | sed -n 's#^github.com/rclone/rclone/##p' | sed 's#.*#:(glob)&/*#')
[ -n "$paths" ] || { echo "could not list the compiled rclone packages"; exit 1; }

if git -C "$MIRROR" merge-base --is-ancestor "$reviewed" "$candidate" 2>/dev/null; then
  ancestry="yes"
else
  # Point releases are cut from stable branches, so this can be legitimate.
  ancestry="no (normal only if one side is a point release on a stable branch)"
fi

# shellcheck disable=SC2086
(
  set -f
  IFS='
'
  git -C "$MIRROR" diff "$reviewed" "$candidate" -- $paths ':(exclude,glob)**/*_test.go' > "$OUT/rclone.diff"
  {
    echo "reviewed baseline: $reviewed"
    echo "candidate:         $candidate ($(git -C "$MIRROR" log -1 --format='%cI' "$candidate"))"
    echo "baseline is ancestor of candidate: $ancestry"
    echo "upstream repo expected: $REPO"
    echo
    echo "commits: $(git -C "$MIRROR" rev-list --count "$reviewed..$candidate")"
    echo "authors in range:"
    git -C "$MIRROR" log --format='%an <%ae>' "$reviewed..$candidate" | sort | uniq -c | sort -rn
    echo
    echo "compiled-in files changed:"
    git -C "$MIRROR" diff --stat "$reviewed" "$candidate" -- $paths ':(exclude,glob)**/*_test.go' | tail -80
    echo
    echo "go.mod changes (dependencies):"
    git -C "$MIRROR" diff "$reviewed" "$candidate" -- go.mod
    echo
    echo "commit log:"
    git -C "$MIRROR" log --format='%h %an: %s' "$reviewed..$candidate" | head -250
  } > "$OUT/meta.txt"
)
echo "prepared rclone review $reviewed..$candidate ($(wc -c < "$OUT/rclone.diff") bytes of diff)"
