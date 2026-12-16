#!/usr/bin/env bash
# Fetch only reviewed public commits; no working tree or moving-ref fallback.
set -euo pipefail
export GIT_TERMINAL_PROMPT=0
dest=${1:?new destination required}
pins=${2:-shell-kit/conformance/products.json}
mkdir "$dest"
ids=$(jq -er 'keys | .[]' "$pins")
while IFS= read -r id; do
  [[ "$id" =~ ^[a-z0-9][a-z0-9-]*$ ]]
  repo=$(jq -er --arg id "$id" '.[$id].repository' "$pins")
  commit=$(jq -er --arg id "$id" '.[$id].commit' "$pins")
  [[ "$repo" =~ ^orqella/[a-z0-9-]+$ && "$commit" =~ ^[a-f0-9]{40}$ ]]
  url="https://github.com/$repo.git"
  git init --quiet --bare "$dest/$id"
  git -C "$dest/$id" fetch --quiet --no-tags --depth=1 "$url" "$commit"
  test "$(git -C "$dest/$id" rev-parse 'FETCH_HEAD^{commit}')" = "$commit"
  # Signal upstream drift without ever running unreviewed code.
  head=$(git ls-remote "$url" HEAD | awk '$2 == "HEAD" {print $1}')
  if [[ "$head" != "$commit" ]]; then
    echo "::notice::$repo has changed since the reviewed fixture. Review the pin before updating."
  fi
done <<< "$ids"
