#!/bin/sh
# Builds, in the empty folder $1, the repositories that `node.ndjson` was recorded over. They have
# no remote, so nothing reaches the network.
set -eu
root=$1
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.test GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.test
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
mkdir -p "$root/bin" "$root/repos"
cd "$root/repos"

empty() {
  git init -q -b main "$1"
  git -C "$1" config user.name t
  git -C "$1" config user.email t@example.test
  git -C "$1" config commit.gpgsign false
  git -C "$1" config core.autocrlf false
  git -C "$1" config merge.conflictStyle merge
}

make() {
  empty "$1"
  mkdir "$1/sub"
  echo one > "$1/a.txt"
  echo one > "$1/sub/b.txt"
  git -C "$1" add .
  git -C "$1" commit -q -m one
}

# A repository with two changed files and a new one.
changed() {
  make "$1"
  echo two > "$1/a.txt"
  echo two > "$1/sub/b.txt"
  echo new > "$1/new.txt"
}

hook() {
  printf '#!/bin/sh\n%s\n' "$3" > "$1/.git/hooks/$2"
  chmod +x "$1/.git/hooks/$2"
}

# main and side both changed a.txt; side also has c.txt.
forked() {
  make "$1"
  git -C "$1" checkout -q -b side
  echo theirs > "$1/a.txt"
  echo theirs > "$1/c.txt"
  git -C "$1" add .
  git -C "$1" commit -q -m theirs
  git -C "$1" checkout -q main
  echo ours > "$1/a.txt"
  git -C "$1" commit -q -a -m ours
}

changed written
changed picked
make clean
make broken
echo new > broken/broken.txt

changed named
changed numbered
git -C numbered branch feature/fix-the-thing
git -C numbered branch feature/fix-the-thing-2/deeper
changed nested
git -C nested branch feature
changed suggested
changed long
make unchanged
changed locked
mkdir -p locked/.git/refs/heads/feature
: > locked/.git/refs/heads/feature/held.lock
changed unswitched
hook unswitched post-checkout 'exit 1'
changed refused
hook refused pre-commit 'exit 3'

changed staged
git -C staged add a.txt
changed unselected
git -C unselected add a.txt
make undone
echo two > undone/a.txt
git -C undone add a.txt
echo one > undone/a.txt
changed folder

empty unborn
echo new > unborn/new.txt
echo other > unborn/other.txt
empty branchless
echo new > branchless/new.txt

for name in conflicted resolved partial; do
  forked $name
  git -C $name merge -q side > /dev/null 2>&1 || :
done
echo both > resolved/a.txt
echo both > partial/a.txt

forked ours
git -C ours merge -q -s ours --no-commit side > /dev/null 2>&1

forked picking
git -C picking cherry-pick side > /dev/null 2>&1 || :
echo both > picking/a.txt

make reverting
echo two > reverting/a.txt
git -C reverting commit -q -a -m two
echo three > reverting/a.txt
git -C reverting commit -q -a -m three
git -C reverting revert --no-edit HEAD~1 > /dev/null 2>&1 || :
echo both > reverting/a.txt

# A conflict that no merge is under way for.
for name in kept headed; do
  make $name
  echo stashed > $name/a.txt
  git -C $name stash push -q
  echo again > $name/a.txt
  git -C $name commit -q -a -m again
  git -C $name stash pop > /dev/null 2>&1 || :
  echo two > $name/sub/b.txt
done
printf 'Title\n=======\ntext\n' > headed/a.txt
