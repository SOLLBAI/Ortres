# Release Runbook

This fork (`SOLLBAI/Ortres`) releases through one workflow, `.github/workflows/release-windows.yml`. The release machinery inherited from upstream describes a pipeline that is disabled here; see [Inherited upstream workflows](#inherited-upstream-workflows).

## Windows release workflow

`.github/workflows/release-windows.yml` builds the Windows x64 NSIS installer on `windows-latest` and publishes it as a GitHub Release.

- **Trigger:** push to the `release` branch, or **Actions → Release Windows → Run workflow**.
  - A push to `release` builds that commit and publishes the next patch as a beta (`v0.1.2-beta.1` → `v0.1.3-beta.1`).
  - A manual run builds any branch and can raise `patch`, `minor`, or `major`, set an exact `version`, and choose whether it is a prerelease (default: yes).
- **Flow:** resolve the version from existing tags (and fail if the tag already exists, unless its release has no installer yet) → build the installer → create the tag on the built commit only after the build succeeds → create the GitHub Release with the `.exe` and generated notes. For a tag whose release has no installer, the run adds the `.exe` to that release and leaves its tag and notes alone. The installer is also kept as a run artifact.
- **Ship a build:** `git push origin origin/main:release`.
- **While repository rules restrict tag creation:** the workflow cannot create the tag, so its last step fails. Create the prerelease by hand first, without an installer, then run the workflow with that exact `version`.
- **Serialization:** one run at a time (`concurrency: release-windows`), so two pushes never pick the same version.

### Limits

- Unsigned: Windows SmartScreen shows "Unknown publisher".
- No WSL runtime bundle.
- No auto-update feed.
- Windows x64 only. There is no macOS, Linux, npm, hosted web, or relay release here.
- Releases through `v0.1.2-beta.1` were uploaded by hand; the workflow was added later (#617).

## Inherited upstream workflows

These workflows belong to the upstream project, are gated on `github.repository == 'pingdotgg/t3code'`, and skip on this fork. Keep them only as reference; do not expect them to release anything here.

- `.github/workflows/release.yml` — stable/nightly/preview channels for Linux, macOS, npm, and the hosted web app. Its hourly schedule was removed here (#692).
- `.github/workflows/mobile-eas-production.yml` — mobile store builds.

`.github/workflows/release-desktop.yml` is a reusable packaging/signing helper rather than a scheduled workflow. Upstream's `release.yml` calls it, and the macOS preview workflows can too; signing works only with upstream's credentials.

`.github/workflows/upstream-sync.yml` was deleted (#692). It was written for another fork, depended on `scripts/check-fork-invariants.sh`, and would have merged `upstream/main` into `main` and pushed directly. This fork does not auto-merge upstream.

## Recovering a bad release

The version check refuses an existing tag. To replace a bad build, delete its GitHub Release and tag, fix the problem, and run the workflow again (or dispatch it with an explicit next version).
