#!/bin/sh
# Builds, in the empty folder $1, the repositories that `node.ndjson` was recorded over. They have
# no remote, so nothing reaches the network.
set -eu
root=$1
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z

make() {
  repo=$root/$1
  git init -q -b main "$repo"
  git -C "$repo" config user.name t
  git -C "$repo" config user.email t@example.test
  git -C "$repo" config commit.gpgsign false
  git -C "$repo" config core.autocrlf false
  mkdir "$repo/sub"
  echo one > "$repo/a.txt"
  echo one > "$repo/sub/b.txt"
  git -C "$repo" add .
  git -C "$repo" commit -q -m one
}

hook() {
  printf '#!/bin/sh\n%s\n' "$2" > "$root/$1/.git/hooks/pre-commit"
  chmod +x "$root/$1/.git/hooks/pre-commit"
}

make all
echo two > "$root/all/a.txt"
echo new > "$root/all/new file.txt"
rm "$root/all/sub/b.txt"

make selected
echo two > "$root/selected/a.txt"
echo two > "$root/selected/sub/b.txt"
echo new > "$root/selected/[new].txt"

make spaced
echo two > "$root/spaced/a.txt"
mkdir "$root/spaced/my folder"
echo new > "$root/spaced/my folder/new file.txt"
echo two > "$root/spaced/sub/b.txt"

make clean

make hooked
echo two > "$root/hooked/a.txt"
hook hooked 'sleep 1; echo "  checked  "; sleep 1; exit 0'

make refused
echo two > "$root/refused/a.txt"
hook refused 'sleep 1; echo "no good" >&2; sleep 1; exit 3'
