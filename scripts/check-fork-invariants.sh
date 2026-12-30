#!/usr/bin/env bash
# Checks that what this fork added is still there and what it removed has not come back.
# Run after merging upstream. Edit the lists below when the fork changes.
set -u
cd "$(git rev-parse --show-toplevel)"
bad=0

# Fork-only paths that must keep existing.
required=(
  packages/provider-omp
  packages/provider-noname
)
for p in "${required[@]}"; do
  if [ -z "$(git ls-files -- "$p")" ]; then echo "Missing fork path: $p"; bad=1; fi
done

# Telemetry removed by this fork must not return.
node scripts/telemetry-check.ts || bad=1
files=$(git ls-files -- 'packages/shared/src/observability.ts' 'packages/shared/src/otelEnvironment.ts' 'packages/shared/src/telemetryId.ts')
if [ -n "$files" ]; then echo "Telemetry modules present:"; echo "$files"; bad=1; fi

# Runtime downloads must not come from upstream's or a third party's releases: they share version
# numbers with this fork, so `t3 service install` / `t3 update` would silently install another
# product. `CLI_RELEASE_REPOSITORY` / `CLI_RELEASE_NPM_PACKAGE` in cliRelease.ts are the source of
# truth; the shell and npm-launcher copies below must match them.
release_repository="SOLLBAI/Ortres"
release_npm_package="ortres"
if ! grep -qE "^export const CLI_RELEASE_REPOSITORY = \"${release_repository}\";" packages/shared/src/cliRelease.ts; then
  echo "packages/shared/src/cliRelease.ts: CLI_RELEASE_REPOSITORY must be ${release_repository}"; bad=1
fi
if ! grep -qE "^export const CLI_RELEASE_NPM_PACKAGE = \"${release_npm_package}\";" packages/shared/src/cliRelease.ts; then
  echo "packages/shared/src/cliRelease.ts: CLI_RELEASE_NPM_PACKAGE must be ${release_npm_package}"; bad=1
fi
if ! grep -qE '^repo="'"${release_repository}"'"$' scripts/install.sh; then
  echo "scripts/install.sh: repo must be ${release_repository}"; bad=1
fi
if ! grep -qE "^\\\$repo = \"${release_repository}\"$" scripts/install.ps1; then
  echo "scripts/install.ps1: repo must be ${release_repository}"; bad=1
fi
if ! grep -qE "https://github.com/${release_repository}/releases/download" scripts/npm-launcher/t3.mjs; then
  echo "scripts/npm-launcher/t3.mjs: default release base must be ${release_repository}"; bad=1
fi
exit $bad
