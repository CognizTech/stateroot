#!/bin/sh
# Read-only check from the standalone checkout after both hosts are published.
set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: sh packaging/verify-release-sync.sh vX.Y.Z <tested-commit>" >&2
    exit 2
fi
tag=$1
git_bin=${GIT:-git}
printf '%s\n' "$tag" | grep -Eq '^v[0-9]+\.[0-9]+\.[0-9]+$' || exit 2
"$git_bin" check-ref-format "refs/tags/$tag" || exit 2
expected=$("$git_bin" rev-parse --verify --end-of-options "$2^{commit}")
check() {
    if [ "$2" != "$expected" ]; then
        echo "$1 resolves to ${2:-no commit}, expected $expected" >&2
        exit 1
    fi
}
for ref in refs/heads/main refs/remotes/origin/main "refs/tags/$tag"; do
    actual=$("$git_bin" rev-parse --verify "$ref^{commit}")
    check "$ref" "$actual"
done
for repo in github.com/CognizTech/stateroot gitee.com/cogniz-tech/stateroot; do
    refs=$("$git_bin" ls-remote --exit-code "https://$repo.git" \
        refs/heads/main "refs/tags/$tag" "refs/tags/$tag^{}")
    head=$(printf '%s\n' "$refs" | awk '$2 == "refs/heads/main" { print $1 }')
    target=$(printf '%s\n' "$refs" | awk -v tag="refs/tags/$tag" '
        $2 == tag { direct=$1 }
        $2 == tag "^{}" { peeled=$1 }
        END { if (direct) print (peeled ? peeled : direct) }')
    check "$repo main" "$head"
    check "$repo $tag" "$target"
done
printf 'Local main, origin/main, GitHub and Gitee main and %s all match %s\n' "$tag" "$expected"
