# Development

## First checkout

Install [Vite+](https://viteplus.dev/guide/) (`vp` provides the pinned Node version from `package.json`):

```sh
curl -fsSL https://vite.plus | bash
# Windows PowerShell: irm https://vite.plus/ps1 | iex
```

On Windows, clone with long paths enabled so `.repos/` checks out cleanly:

```powershell
git clone -c core.longpaths=true https://github.com/SOLLBAI/Ortres.git
```

The server is `ortresd`, a Rust program that no task here builds. Build it, or take the one of a CI run:

```sh
(cd rust && cargo build -p ortresd)   # rust/target/debug/ortresd, also found in rust/target/release

# Without a Rust toolchain; the artifact is ortresd-Windows, ortresd-macOS or ortresd-Linux
gh run list --workflow rust-workspace.yml --branch main --status success --limit 1
gh run download <run-id> --name ortresd-Windows --dir <folder>
export ORTRES_ORTRESD_PATH=<folder>/ortresd.exe
```

macOS builds come from `rust-macos.yml`. The desktop app starts a Linux build in WSL: `rust/target/x86_64-unknown-linux-gnu/debug/ortresd`, or the file that `ORTRES_ORTRESD_LINUX_PATH` names.

From the repository root:

```sh
vp i
vp run dev
```

Open the pairing URL printed by the dev runner (the bare origin does not authenticate a new browser). Prefer a container? See [Dev container](./01_devcontainer.md).

## Running dev servers

- `vp run dev` (server + web), `vp run dev:desktop` (Electron), `vp run dev:server`, `vp run dev:web`. See [apps/mobile/README.md](../../apps/mobile/README.md) for mobile.
- Pass flags directly after the task name (e.g. `vp run dev --home-dir /tmp/t3code-dev`, `--browser`).
- **State and ports:** Linked worktrees default to `<worktree>/.t3/userdata` (outranking `ORTRES_HOME`) and seed on first start from a read-only snapshot of `~/.ortres/userdata/statev2.sqlite` (falling back to the legacy `~/.t3/userdata/statev2.sqlite` when the home has not migrated yet) when it is at most 500 MiB (`--no-seed` or `ORTRES_DEV_SEED=0` skips; `vp run migrate-dev-db` refreshes manually). Plain clones and the main checkout default to `~/.ortres/dev/userdata`. Never point a dev server at `~/.ortres/userdata` or the legacy `~/.t3/userdata`. Read actual ports from `[dev-runner]` output (`ORTRES_PORT_OFFSET` / `ORTRES_DEV_INSTANCE` override).
- **Resource monitor:** First start builds `native/resource-monitor` via Cargo when missing; without Rust, dev starts without process telemetry.
- **Sharing:** `vp run dev --share` exposes the web port over Tailscale and prints a pairing URL. Add `--built` to serve `apps/web/dist` via `vp build --watch` (no HMR, faster over slow links). Never set `VITE_HTTP_URL` or `VITE_WS_URL` in dev—Vite proxies `/api` and `/ws` single-origin.

### Dev server memory

The Vite dev server for `apps/web` runs with a 3 GiB V8 heap cap (`apps/web/scripts/dev-server.mjs`). Without the cap, its heap can grow up to Node's default limit, about 4 GiB on a 16 GiB machine. Vite keeps every module it has transformed, with its source map, for the whole session. A cold dependency scan of all routes peaked near 1.4 GB on its own. To raise the cap, set `NODE_OPTIONS=--max-old-space-size=<MiB>`: your value comes after the cap, so it wins. If the server stops with "JavaScript heap out of memory", restart it or raise the cap.

DevTools no longer open on their own in a dev desktop build. Set `ORTRES_DEVTOOLS=1` to open them.

### Dogfood mode (production build for daily use)

The dev stack is for changing code. Measured on 2026-12-08, it costs about 1 to 1.3 GB in renderers plus 3.7 GB of dev tooling. A production build of the same checkout used 117 MB for the renderer and nothing for tooling. To use Ortres every day from a checkout, build it once and run the built app:

```sh
vp i
vp run build:desktop   # builds apps/web and apps/desktop; ortresd comes from Cargo, see above
vp run start:desktop   # runs Electron on the build, with no Vite and no DevTools
```

- Run `vp run build:desktop` again after you pull or change code. Nothing rebuilds on its own in this mode.
- The built app counts as production, so it uses the same profile as an installed Ortres (`~/.ortres/userdata`). Quit the installed app first. To keep a separate profile, set `ORTRES_HOME=<dir>` and the app uses `<dir>/userdata`.
- If Electron does not start after an install that skipped scripts, run `vp run --filter @ortres/desktop ensure:electron`.
- To get an installer instead, see [Desktop artifacts](#desktop-artifacts).

### Many agent sessions

Every live provider session owns one agent process, so two environment variables bound what stays resident:

- `T3_PROVIDER_IDLE_TIMEOUT_MS` — how long a session with no turn keeps its process (default 120000 with native resume, 1800000 without).
- `T3_PROVIDER_MAX_LIVE_SESSIONS` — live processes allowed at once. Opening another releases the oldest idle session first; a session with a turn in flight is never evicted. Unset means no limit.

Both are read when the server starts. Use the resource monitor to confirm the per-process cost before lowering them.

### Reusable dev credential

Only use this on a hostname where you trust every service (browsers share cookies across ports on the same hostname). Generate one secret once and put it in the main checkout's gitignored `.env` (which `t3.json` links into worktrees):

```sh
openssl rand -hex 32
# Add to .env: ORTRES_DEV_AUTH_TOKEN=<value>
```

Restart `vp run dev --share` and open its printed pairing URL once per browser profile. Never commit or publish the token or startup URLs. Desktop and non-dev servers ignore it; see [environment auth](../internals/04_environment-auth.md#reusable-dev-credential).

### Replay agent

[dev-replay-agent.ts](../../scripts/dev-replay-agent.ts) is a local ACP agent that streams recorded transcripts without calling a paid model. Add it in Settings as an ACP provider with the command `node <repository>/scripts/dev-replay-agent.ts`. Add scenarios under `SCENARIOS` pointing at a generic ACP fixture (`registry_transcript.ndjson`) or a file in `scripts/dev-replay`.

## Checks

- `vp run check:changed` — CI's fast checks for your branch (format, lint, knip, affected typechecks, nearby tests, and React Compiler coverage).
- A pre-push hook runs `vp run check:changed` and blocks the push on failure, because no CI gate runs on pull requests. `vp i` (`prepare` → `vp config`) installs it in every checkout, including agent worktrees. For an emergency, skip one push with `VP_GIT_HOOKS=0 git push`.
- Focused iteration: `vp test run <files>`, `vp lint <files>`, `vp run --filter <pkg> typecheck`, `vp run knip:check`, `vp run lint:mobile`.
- `apps/web` uses real Chromium (`*.browser.test.{ts,tsx}`) for DOM/React tests (no jsdom) and Node for `*.test.ts`.
- Typechecking uses `effect-tsgo tsrs --noEmit` (`@effect/tsgo`), not `typescript` (except `apps/marketing` for Astro). On Windows, open the workspace through WSL for VS Code's `.vscode/tsdk/tsgo`.

## Desktop artifacts

Unsigned local builds write to `release/`:

```sh
vp run dist:desktop:dmg
vp run dist:desktop:linux
vp run dist:desktop:win
# Linux ARM64: vp run dist:desktop:artifact --platform linux --target AppImage --arch arm64
```

Run `vp run dist:desktop:artifact --help` for `--arch`, `--signed`, and `--keep-stage`.

### Linux AppImage prerequisites

Build on Linux (the browser-secret helper links against `libsecret`). Install Rust stable (`rustup`), C/C++ build tools, `libsecret` dev headers, `pkg-config`, ImageMagick, and Electron runtime libs (`gtk3`, `nss`, `alsa`, `gbm`):

```sh
# Ubuntu 24.04 / Debian 13 (on 22.04/Debian 12 use libgtk-3-0 and libasound2)
sudo apt-get install build-essential libsecret-1-dev pkg-config imagemagick libgtk-3-0t64 libnss3 libasound2t64 libgbm1

# Fedora
sudo dnf install gcc gcc-c++ make libsecret-devel pkgconf-pkg-config ImageMagick gtk3 nss alsa-lib mesa-libgbm

# Arch
sudo pacman -S base-devel libsecret pkgconf imagemagick gtk3 nss alsa-lib mesa
```

### macOS DMG prerequisites

Install Xcode Command Line Tools (`xcode-select --install`) and Rust. For cross-arch/universal builds:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

### Windows installer prerequisites

Install Rust, Python 3, and Visual Studio Build Tools (**Desktop development with C++**, Windows SDK, MSVC build tools, Spectre-mitigated libraries), then add the Rust target:

```powershell
rustup target add x86_64-pc-windows-msvc   # or aarch64-pc-windows-msvc
```

WSL support also needs a Linux ortresd, passed with `--linux-ortresd <file>`. [`scripts/build-linux-ortresd.sh`](../../scripts/build-linux-ortresd.sh) builds one with Docker against an old glibc. For signing and macOS passkeys, see [release](./03_release.md) and [Connect setup](./02_connect-setup.md#desktop-passkeys).
