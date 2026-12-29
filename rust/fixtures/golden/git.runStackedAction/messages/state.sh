#!/bin/sh
# Prints what a case left in the repository $1, without what differs in every run.
cd "$1"
git status --porcelain=v1 --branch
git log -3 --format='%s|%b|%P' 2> /dev/null | sed -E 's/[0-9a-f]{40}/parent/g'
git show --format= --name-status --first-parent HEAD 2> /dev/null
git for-each-ref --format='%(refname)' refs/heads
exit 0
