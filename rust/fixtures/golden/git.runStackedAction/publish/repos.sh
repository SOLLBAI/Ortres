#!/bin/sh
# Builds, in the empty folder $1, what `node.ndjson` was recorded over: checkouts with a bare
# repository each as their remote, and a fake `glab` and `ssh` that answer for the ones whose
# remote is a GitLab address. Nothing reaches the network.
set -eu
root=$1
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.test GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.test
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
mkdir -p "$root/bin" "$root/repos" "$root/remotes" "$root/mrs"
cd "$root"

git init -q -b main seed
echo one > seed/a.txt
git -C seed add a.txt
git -C seed commit -q -m one

# A checkout on main, with its own remote.
make() {
  git clone -q --bare seed "remotes/$1.git"
  git clone -q "remotes/$1.git" "repos/$1"
  git -C "repos/$1" remote set-url origin "../../remotes/$1.git"
  git -C "repos/$1" config user.name t
  git -C "repos/$1" config user.email t@example.test
  git -C "repos/$1" config commit.gpgsign false
  git -C "repos/$1" config core.autocrlf false
}

on_gitlab() {
  make "$1"
  git -C "repos/$1" remote set-url origin "git@gitlab.com:o/$1.git"
  git -C "repos/$1" config core.sshCommand "'$root/bin/ssh'"
}

# One commit on branch $2.
branch() {
  git -C "repos/$1" checkout -q --no-track -b "$2"
  echo "$2" > "repos/$1/b.txt"
  git -C "repos/$1" add b.txt
  git -C "repos/$1" commit -q -m "On $2"
}

hook() {
  printf '#!/bin/sh\n%s\n' "$3" > "repos/$1/.git/hooks/$2"
  chmod +x "repos/$1/.git/hooks/$2"
}

mr() {
  printf '{"iid":%s,"title":"Change %s","web_url":"https://gitlab.com/o/r/-/merge_requests/%s","source_branch":"%s","target_branch":"main","state":"opened","source_project_id":1,"target_project_id":1}\n' \
    "$1" "$1" "$1" "$2" > "mrs/$2.json"
}

make fresh
branch fresh topic

make base
branch base based
git -C repos/base branch -q --set-upstream-to origin/main

make default
echo two > repos/default/a.txt
git -C repos/default commit -q -a -m two

# Another checkout pushed to the same branch first.
make diverged
branch diverged shared
git -C repos/diverged push -q -u origin shared
git clone -q -b shared remotes/diverged.git other
echo theirs > other/c.txt
git -C other add c.txt
git -C other commit -q -m theirs
git -C other push -q origin shared
echo ours > repos/diverged/d.txt

make hooked
branch hooked topic
hook hooked pre-push 'echo "not today" >&2; exit 1'

make unhooked
branch unhooked topic
echo more > repos/unhooked/b.txt
hook unhooked pre-commit 'exit 3'

make detached
git -C repos/detached checkout -q --detach

make lonely
git -C repos/lonely remote remove origin

make both
branch both topic
echo more > repos/both/b.txt

# Pulls from one remote and pushes to another.
make triangle
git clone -q --bare seed remotes/mine.git
git -C repos/triangle remote add mine ../../remotes/mine.git
branch triangle topic
git -C repos/triangle push -q -u origin topic
git -C repos/triangle config remote.pushDefault mine

on_gitlab known
branch known seven
mr 7 seven

on_gitlab asked
branch asked eight

on_gitlab main

on_gitlab flaky
branch flaky flaky

on_gitlab written
branch written ten
echo more > repos/written/b.txt

on_gitlab featured
echo more > repos/featured/a.txt

cat > bin/glab <<SH
#!/bin/sh
root='$root'
case "\$1 \$2" in
  "mr list")
    if [ -f "\$root/mrs/\$4.json" ]; then echo "[\$(cat "\$root/mrs/\$4.json")]"; else echo "[]"; fi ;;
  "api projects/:fullpath")
    echo '{"id":1,"path":"r","path_with_namespace":"o/r","default_branch":"main"}' ;;
  "api --method")
    for field; do
      case "\$field" in
        source_branch=*) branch=\${field#*=} ;;
        target_branch=*) target=\${field#*=} ;;
        title=*) title=\${field#*=} ;;
      esac
    done
    if [ "\$branch" = flaky ] && [ ! -f "\$root/refused" ]; then
      : > "\$root/refused"
      echo "the host is down" >&2
      exit 1
    fi
    { echo "\$branch \$target \$title"; cat; echo; } >> "\$root/created"
    mkdir -p "\$(dirname "\$root/mrs/\$branch")"
    printf '{"iid":12,"title":"%s","web_url":"https://gitlab.com/o/r/-/merge_requests/12","source_branch":"%s","target_branch":"%s","state":"opened","source_project_id":1,"target_project_id":1}' \
      "\$title" "\$branch" "\$target" > "\$root/mrs/\$branch.json"
    echo '{}' ;;
  *) echo "unexpected: \$*" >&2; exit 1 ;;
esac
SH
cat > bin/ssh <<SH
#!/bin/sh
for last; do :; done
eval "set -- \$last"
exec git "\${1#git-}" '$root/remotes/'"\${2##*/}"
SH
chmod +x bin/glab bin/ssh
