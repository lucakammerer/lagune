#!/bin/bash
# Ends well only if gate.yml was green for this commit, and waits as long as it runs. A tag from v1.0.0 on also needs the
# gates that take long. The run of a pull request does not count, because it checks another commit.
set -euo pipefail
commit=$1
api=repos/$GITHUB_REPOSITORY
workflows=(gate.yml)
[[ ! $GITHUB_REF =~ ^refs/tags/v[1-9] ]] || workflows+=(simulation.yml many-files.yml)

# Whether nothing had gone wrong in the run $1 when it was cancelled. GitHub calls it cancelled too if a job had failed
# before that, and if one took too long. A job is cancelled too if that came after its failed step.
was_fine() {
  local jobs job says
  jobs=$(gh api "$api/actions/runs/$1/jobs?filter=all&per_page=100" \
    --jq '.jobs[] | "\(.conclusion) \(.id)", (.steps[]? | select(.conclusion == "failure") | "failure")') || return 1
  ! grep -qvE '^((success|skipped|cancelled) |$)' <<< "$jobs" || return 1
  for job in $(sed -n 's/^cancelled //p' <<< "$jobs"); do
    says=$(gh api "$api/check-runs/$job/annotations" --jq '.[].message') || return 1
    ! grep -q 'maximum execution time' <<< "$says" || return 1
  done
}

# Ends if a simulation in the run $1 found a violation, in any attempt. Nothing that comes later makes up for that: a
# repeated run may be slower and not get as far.
stop_at_violation() {
  local jobs job titles
  jobs=$(gh api "$api/actions/runs/$1/jobs?filter=all&per_page=100" --jq '.jobs[].id')
  for job in $jobs; do
    titles=$(gh api "$api/check-runs/$job/annotations" --jq '.[].title')
    if grep -qx violation <<< "$titles"; then
      echo "::error::a simulation of $commit found a violation, so it needs a new commit"
      exit 1
    fi
  done
}

for workflow in "${workflows[@]}"; do
  start=$SECONDS
  while :; do
    # The newest one first.
    runs=$(gh api "$api/actions/workflows/$workflow/runs?head_sha=$commit&per_page=100" --jq '.workflow_runs
      | sort_by(-.id)[] | select(.event != "pull_request") | "\(.status) \(.conclusion) \(.id) \(.html_url)"')
    # One that has just been asked for may not be there yet.
    if [ -z "$runs" ]; then
      [ $((SECONDS - start)) -lt 120 ] || { echo "::error::$workflow has not run for $commit"; exit 1; }
    elif ! grep -qv '^completed ' <<< "$runs"; then
      break
    fi
    sleep 30
  done
  echo "$runs"
  is_green=
  while read -r _ conclusion id _; do
    [ $workflow != simulation.yml ] || stop_at_violation "$id"
    if [ "$conclusion" = success ]; then
      is_green=1
    # A gate that was only cancelled says nothing if a later one is green. The others show only at the end what they found.
    elif [ "$conclusion" != cancelled ] || [ $workflow != gate.yml ] || [ -z "$is_green" ] || ! was_fine "$id"; then
      echo "::error::$workflow is not green for $commit"
      exit 1
    fi
  done <<< "$runs"
done
