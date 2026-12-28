#!/bin/bash
# Ends well only if gate.yml was green for this commit, and waits as long as it runs. One that was cancelled counts like
# a red one, so somebody has to run it again. That of a pull request does not count, because it checks another commit.
set -euo pipefail
commit=$1
while :; do
  runs=$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows/gate.yml/runs?head_sha=$commit&per_page=100" \
    --jq '.workflow_runs[] | select(.event != "pull_request") | "\(.status) \(.conclusion) \(.html_url)"')
  # One that has just been asked for may not be there yet.
  if [ -z "$runs" ]; then
    [ $SECONDS -lt 120 ] || { echo "::error::gate has not run for $commit"; exit 1; }
  elif ! grep -qv '^completed ' <<< "$runs"; then
    break
  fi
  sleep 15
done
echo "$runs"
if grep -qv '^completed success ' <<< "$runs"; then
  echo "::error::gate is not green for $commit"
  exit 1
fi
