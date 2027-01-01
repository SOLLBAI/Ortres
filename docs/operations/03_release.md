# Release Runbook

This fork (`SOLLBAI/Ortres`) releases through one workflow, `.github/workflows/release-windows.yml`. The release machinery inherited from upstream describes a pipeline that is disabled here; see [Inherited upstream workflows](#inherited-upstream-workflows).

## Windows release workflow

`.github/workflows/release-windows.yml` builds the Windows x64 NSIS installer on `windows-latest` and publishes it as a GitHub Release.

- **Trigger:** push to the `release` branch, or **Actions → Release Windows → Run workflow**.
  - A push to `release` builds that commit and publishes the next patch as a beta (`v0.1.2-beta.1` → `v0.1.3-beta.1`).
  - A manual run builds any branch and can raise `patch`, `minor`, or `major`, set an exact `version`, and choose whether it is a prerelease (default: yes).
- **Flow:** resolve the version from existing tags (and fail if the tag already exists, unless its release has no installer yet) → build the Linux ortresd for WSL against an old glibc → build the installer → create the tag on the built commit only after the build succeeds → create the GitHub Release with the `.exe` and generated notes. For a tag whose release has no installer, the run adds the `.exe` to that release and leaves its tag and notes alone. The installer is also kept as a run artifact.
- **Ship a build:** `git push origin origin/main:release`.
- **While repository rules restrict tag creation:** the workflow cannot create the tag, so its last step fails. Create the prerelease by hand first, without an installer, then run the workflow with that exact `version`.
- **Serialization:** one run at a time (`concurrency: release-windows`), so two pushes never pick the same version.

### Limits

- Unsigned: Windows SmartScreen shows "Unknown publisher".
- No auto-update feed.
- Windows x64 only. There is no macOS, Linux, npm, hosted web, or relay release here.
- Releases through `v0.1.2-beta.1` were uploaded by hand; the workflow was added later (#617).

## Native app installer (not released)

`.github/workflows/native-installer.yml`, started by hand, builds the Windows installer of the Rust app as an artifact of the run and installs, runs, updates and uninstalls it on the runner. It signs and publishes nothing. The constraints behind it:

- **It lives beside the Electron app.** Its name, app ID, folder, uninstall entry and shortcut are its own, and it registers no links or autostart: Windows gives those to whichever app asked last.
- **An update never replaces files in use.** Each version has its own folder and `state.json` names the one the launcher starts, so the swap is one rename, and running agents go on until the user quits the app. Windows does let a folder be renamed while a program runs from it; only opening the program for writing shows that it is in use.
- **A new version is on trial until it has drawn its window.** The launcher goes back to the last one otherwise. The app starts its server, and with it any migration, only after that point, because going back does not undo migrations. A start that an app already running took over (exit code 75) judges nothing.
- **A second process keeps the server.** Windows does not end a child with its parent, so the app starts `ortres-launcher --keep-server`, which starts ortresd and ends it when its stdin closes; the system closes that pipe for a crashed app too. Killing the keeper itself still leaves ortresd behind: only a job object would prevent that.
- **Its data is its own.** The default is `~/.ortres-native`, and `~/.ortres` and `~/.t3` are refused, so it can run beside the Electron app and cannot migrate its database.
- **An update is downloaded only after a click** on its entry in the tray menu.
- **An unsigned build has no update feed.** The updater trusts the certificate's publisher, not the feed. The feed files are `native-latest.yml` and `native-nightly.yml`, so neither app takes the other's installer.

### Server packages for SSH hosts

To connect to a computer without Ortres, the app has that computer download `t3-<version>-<platform>-<arch>.tar.gz` and `SHA256SUMS` from the release with the app's own version. A release with only the Windows installer makes every such connection fail. `.github/workflows/server-packages.yml`, started by hand with the version and the tag, builds the packages for Linux and macOS and adds them to that release.

## Inherited upstream workflows

These workflows belong to the upstream project, are gated on `github.repository == 'pingdotgg/t3code'`, and skip on this fork. Keep them only as reference; do not expect them to release anything here.

- `.github/workflows/release.yml` — stable/nightly/preview channels for Linux, macOS, npm, and the hosted web app. Its hourly schedule was removed here (#692).
- `.github/workflows/mobile-eas-production.yml` — mobile store builds.

`.github/workflows/release-desktop.yml` is a reusable packaging/signing helper rather than a scheduled workflow. Upstream's `release.yml` calls it, and the macOS preview workflows can too; signing works only with upstream's credentials.

`.github/workflows/upstream-sync.yml` was deleted (#692). It was written for another fork, depended on `scripts/check-fork-invariants.sh`, and would have merged `upstream/main` into `main` and pushed directly. This fork does not auto-merge upstream.

## Recovering a bad release

The version check refuses an existing tag. To replace a bad build, delete its GitHub Release and tag, fix the problem, and run the workflow again (or dispatch it with an explicit next version).
