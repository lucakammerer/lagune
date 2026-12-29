#!/bin/bash
# Says `latest` if the image of this commit may get that name. It only goes forward, also if an old run is started again:
# the commit has everything of main, and of the image that is `latest` now, which can be a release that is not in main yet.
set -euo pipefail
image=$1 commit=$2
# One label for each kind of processor. The image of v0.1.0 has none.
now=$(docker buildx imagetools inspect "$image:latest" --format '{{json .Image}}' |
  jq -r '[.. | objects | .Labels // empty | .["org.opencontainers.image.revision"] // empty] | unique[]')
for other in main $now; do
  behind=$(gh api "repos/$GITHUB_REPOSITORY/compare/$other...$commit" --jq .behind_by)
  if [ "$behind" != 0 ]; then
    echo "not latest, because $commit lacks $behind commits of $other" >&2
    exit
  fi
done
echo latest
