#!/usr/bin/env bash
# Local only: never fetch, push, overwrite main or install on a speaker.
set -euo pipefail
die() { printf '%s\n' "$*" >&2; exit 1; }
[[ $(git branch --show-current) == orion-dev ]] || die 'Switch to orion-dev first.'
[[ -z $(git status --porcelain) ]] || die 'Commit or move local changes first.'
case ${1:-} in
  integrate)
    [[ ${2:-} =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die 'Expected a stable vX.Y.Z tag.'
    release=$(git rev-parse --verify "refs/tags/$2^{commit}")
    git merge-base --is-ancestor "$release" refs/heads/main || die 'Release not in the local upstream mirror.'
    last=$(git tag --merged HEAD --sort=-v:refname | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sed -n '1p')
    [[ -z $last ]] || git merge-base --is-ancestor "refs/tags/$last" "$release" || die 'Release is older or divergent.'
    git merge --no-edit "$release"
    printf 'Candidate: %s. Test, inspect and build before promotion.\n' "$(git rev-parse HEAD)"
    ;;
  promote)
    # The operator supplies the exact commit independently reviewed and tested.
    head=$(git rev-parse HEAD)
    [[ ${2:-} == "$head" ]] || die 'Supply the full verified candidate SHA.'
    ref=refs/heads/orion-stable
    if old=$(git rev-parse --verify --quiet "$ref"); then
      git merge-base --is-ancestor "$old" "$head" || die 'Refusing non-fast-forward promotion.'
      if git worktree list --porcelain | grep -Fx "branch $ref" >/dev/null; then die 'Stable branch is checked out.'; fi
    else
      old=''
    fi
    git update-ref -m 'Promote tested Orion candidate' "$ref" "$head" "$old"
    ;;
  *) die 'Usage: bash scripts/orion-release.sh integrate vX.Y.Z | promote VERIFIED_FULL_SHA' ;;
esac
