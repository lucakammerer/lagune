#!/bin/bash
# Says `latest` if the image of this commit may get that name. It only goes forward, also if an old run is started again:
# the commit has everything of main, and of the image that is `latest` now, which can be a release that is not in main yet.
set -euo pipefail
image=$1 commit=$2
api=repos/$GITHUB_REPOSITORY

# Whether the commit $2 has everything of $1.
has() {
  local behind
  behind=$(gh api "$api/compare/$1...$2" --jq .behind_by) || exit 1
  [ "$behind" = 0 ]
}

# Whether main got $1 by squash or rebase, so that it has another commit instead, and this commit has that one.
has_instead() {
  local pulls head merged
  pulls=$(gh api "$api/commits/$1/pulls" --jq '.[] | select(.merged_at and .base.ref == "main")
    | "\(.head.sha) \(.merge_commit_sha)"') || exit 1
  while read -r head merged; do
    if [ -n "$head" ] && has "$1" "$head" && has "$merged" "$commit"; then return; fi
  done <<< "$pulls"
  return 1
}

# One label for each kind of processor. The image of v0.1.0 has none.
now=$(docker buildx imagetools inspect "$image:latest" --format '{{json .Image}}' |
  jq -r '[.. | objects | .Labels // empty | .["org.opencontainers.image.revision"] // empty] | unique[]')
for other in main $now; do
  if ! has "$other" "$commit" && { [ "$other" = main ] || ! has_instead "$other"; }; then
    echo "::warning::not latest, because $commit does not have everything of $other" >&2
    exit
  fi
done
echo latest
