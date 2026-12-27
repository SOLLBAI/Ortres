#!/bin/sh
# Builds, in the empty folder $1, what `node.ndjson` was recorded over: bare repositories for a
# GitLab project and a fork of it, checkouts of the project, and a fake `glab` and `ssh` that
# answer from them. Nothing reaches the network.
set -eu
root=$1
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.test GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.test
export GIT_AUTHOR_DATE=2026-01-01T00:00:00Z GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
mkdir -p "$root/bin" "$root/repos" "$root/remotes"
cd "$root"

git init -q -b main seed
echo one > seed/a.txt
git -C seed add a.txt
git -C seed commit -q -m one
git init -q --bare -b main remotes/origin.git
git -C seed push -q ../remotes/origin.git main
git -C seed checkout -q -b feature/seven
echo seven > seed/seven.txt
git -C seed add seven.txt
git -C seed commit -q -m seven
git -C seed push -q ../remotes/origin.git feature/seven feature/seven:refs/merge-requests/7/head
seven=$(git -C seed rev-parse HEAD)
git clone -q --bare remotes/origin.git remotes/fork.git
git -C seed checkout -q main
echo eight > seed/eight.txt
git -C seed add eight.txt
git -C seed commit -q -m eight
git -C seed push -q ../remotes/fork.git main
git -C seed push -q ../remotes/origin.git main:refs/merge-requests/8/head
eight=$(git -C seed rev-parse HEAD)

mr() {
  printf '{"iid":%s,"title":"Change %s","web_url":"https://gitlab.com/o/r/-/merge_requests/%s","source_branch":"%s","target_branch":"main","sha":"%s","state":"opened","source_project_id":%s,"target_project_id":1}\n' \
    "$1" "$1" "$1" "$2" "$3" "$4" > "mr-$1.json"
}
mr 7 feature/seven "$seven" 1
mr 8 main "$eight" 2
printf '{"path_with_namespace":"fork-owner/r","http_url_to_repo":"https://gitlab.com/fork-owner/r.git","ssh_url_to_repo":"git@gitlab.com:fork-owner/r.git"}\n' > fork.json

cat > bin/glab <<SH
#!/bin/sh
case "\$1 \$2" in
  "mr view") for last; do :; done; cat "$root/mr-\$last.json" ;;
  "mr checkout")
    git fetch -q origin feature/seven
    git checkout -q feature/seven 2>/dev/null || git checkout -q -b feature/seven FETCH_HEAD ;;
  "api projects/2" | "api projects/fork-owner%2Fr") cat "$root/fork.json" ;;
  *) echo "unexpected: \$*" >&2; exit 1 ;;
esac
SH
cat > bin/ssh <<SH
#!/bin/sh
for last; do :; done
case "\$last" in
  *fork-owner/r.git*) exec git upload-pack "$root/remotes/fork.git" ;;
  *o/r.git*) exec git upload-pack "$root/remotes/origin.git" ;;
esac
exit 1
SH
chmod +x bin/glab bin/ssh

for name in local dirty worktree main fork; do
  git clone -q remotes/origin.git "repos/$name"
  git -C "repos/$name" remote set-url origin git@gitlab.com:o/r.git
  git -C "repos/$name" config core.sshCommand "'$root/bin/ssh'"
  git -C "repos/$name" config user.name t
  git -C "repos/$name" config user.email t@example.test
done
echo changed > repos/dirty/a.txt
git -C repos/main checkout -q feature/seven
