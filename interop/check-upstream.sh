#!/usr/bin/env bash
# Compare references without checking out or running unreviewed changes.
set -eu -o pipefail
cd "$(dirname "$0")/.."
pin=$(<interop/upstream.rev)
[[ "$pin" =~ ^[0-9a-f]{40}$ ]]
head=$(git ls-remote --exit-code --refs https://github.com/AFK-in-RL/tsubasa.git refs/heads/main | cut -f1)
[[ "$head" =~ ^[0-9a-f]{40}$ ]]
printf 'Tsubasa main %s\nLocal pin    %s\n' "$head" "$pin"
if [[ "$pin" != "$head" ]]; then
    echo "::warning::Upstream moved. Review https://github.com/AFK-in-RL/tsubasa/compare/$pin...$head"
    [[ ${1:-} != --strict ]] || exit 1
fi
