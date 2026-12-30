#!/usr/bin/env bash
set -euo pipefail
script=$(realpath "$(dirname "$0")/orion-release.sh")
tmp=$(mktemp -d "${TMPDIR:?}/orion-git.XXXXXXXX")
trap 'rm -rf -- "$tmp"' EXIT
cd "$tmp"
git init -q -b main
git config user.name test
git config user.email test@example.invalid
git commit -q --allow-empty -m base
git tag v0.11.9
git branch orion-dev
git commit -q --allow-empty -m upstream
git tag v0.11.10
git switch -q orion-dev
git commit -q --allow-empty -m native
bash "$script" integrate v0.11.10
git merge-base --is-ancestor v0.11.10 HEAD
if bash "$script" promote HEAD; then exit 1; fi
if bash "$script" promote "$(git rev-parse main)"; then exit 1; fi
bash "$script" promote "$(git rev-parse HEAD)"
test "$(git rev-parse orion-stable)" = "$(git rev-parse HEAD)"
touch dirty
if bash "$script" integrate v0.11.9; then exit 1; fi
rm dirty
if bash "$script" integrate v0.11.9; then exit 1; fi
test "$(git rev-parse main)" = "$(git rev-parse v0.11.10)"
printf 'Orion release flow passed\n'
