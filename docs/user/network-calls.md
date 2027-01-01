# Network calls Ortres makes

Ortres sends no product analytics, crash reports, traces, Clerk auth beacons, Expo OTA pings, or
background upstream catalog/price fetches anywhere. Nothing leaves your machine except the traffic
you or your tools explicitly initiate, and the calls listed here:

- **Provider traffic**: your prompts, replies, and file context go to the model providers you
  configure (Anthropic, OpenAI, local servers, and so on), under their own privacy policies.
- **Cloud dictation**: only after you choose OpenAI, Grok Voice Transcribe or OpenRouter under
  Settings → Voice, the environment you chose sends each recording to `api.openai.com`,
  `api.x.ai` or `openrouter.ai`, with the API key saved there. OpenAI and xAI also get your
  vocabulary hints; OpenRouter does not. For OpenRouter the environment also reads its public list
  of speech models, without your key.
- **Speech models**: when you choose to download a model under Settings → Voice, the environment gets
  it from `huggingface.co`, which can send it on to Hugging Face's download servers. With the first
  model, or with a recording that needs it, comes a small model that finds pauses. Ortres checks
  the SHA-256 of each and keeps them in its home folder. Recordings stay on the environment.
- **Plan usage**: Ortres asks your signed-in Claude Code and Codex accounts how much of their
  plan is left, and, if you configure a CLIProxyAPI hub, asks the hub. Your Claude organization
  and ChatGPT account IDs go only to Anthropic, OpenAI or your hub. Your devices see only a
  one-way hash of them, used to tell your accounts apart.
- **Cursor usage**: while a Cursor provider with an API key or a sign-in is turned on, the usage
  page asks `api2.cursor.sh` for that account's usage history, also for the teams it belongs to.
- **GitHub account**: when GitHub is connected (a GitHub CLI login, a token, or a sign-in),
  each GitHub check asks your GitHub host (github.com or your GitHub Enterprise server) which
  account is signed in. Your devices then load that account's profile picture from GitHub to
  show it in the app rail. Nothing is requested while GitHub is not connected.
- **GitHub API**: GitHub features call `api.github.com` over REST and GraphQL (your Enterprise
  host's own API paths instead). The Ortres for GitHub sign-in uses GitHub's device flow at
  `/login/device/code`, then polls or refreshes its token at `/login/oauth/access_token`. Tokens
  stay on the server and are never sent to your devices or to telemetry. Ortres does not bypass
  GitHub's rules: GitHub performs merges and refuses them when branch protection, required checks
  or reviews are unmet, and the app shows that error. Auto-merge runs only when you enable it (or
  when the repository's merge queue requires it). Commits come from `git push` in the checkout,
  not the Git Data API. A fine-grained PAT covers one resource owner, so use one when the
  repository belongs to an owner you manage: Issues and Pull requests read/write, Contents
  read/write, Checks read, Actions read, and Metadata read-only, with Actions write only to
  approve or re-run workflows. Prefer it over a classic `repo` token.
- **MCP webhooks**: when an [outside agent](./outside-agents.md) you signed in subscribes to
  milestones with a webhook, the server sends those milestones to the address the agent gave, until
  the subscription runs out or you revoke the agent. The address must be public HTTPS, unless you
  list its host in `ORTRES_MCP_WEBHOOK_ALLOWED_HOSTS`.
- **Marketplace star counts**: while the Marketplace is open in the native app, the environment
  downloads one small public file from `raw.githubusercontent.com`, at most once a day. Trending,
  Popular and New come from it. The request does not say who you are or what you installed. Without
  internet the last file is used.
- **Explicit update / release lookups**: if you explicitly trigger a provider CLI update check or
  open the update-track dialog, Ortres queries your configured npm registry.
- **Remote access**: Ortres Connect links your devices through a relay, and reaches your machine
  through a tunnel the relay sets up. HTTPS pairing links, including Tailscale HTTPS ones, open a
  page on app.t3.codes, which then connects to your machine directly. The relay, its tunnels and
  that page are run by T3 Tools, Inc. (upstream), not by Ortres, under their own privacy policy.
  Connections you add with a pairing code on a local network or Tailscale, and SSH connections, do
  not use them. To use other servers, see [your own relay and pairing page](./own-relay.md).
- **Headless browser**: the first time an agent needs a picture of a page or a browser on the
  server, Ortres downloads one version of Chrome's headless shell from `storage.googleapis.com`,
  checks its size and SHA-256, and keeps it in the `tools` folder of the Ortres home.
- **Desktop app updates**: packaged builds from this fork embed no update feed; set
  `ORTRES_DISABLE_AUTO_UPDATE=1` to guarantee auto-update checks stay off even with a custom feed.
- **Native Windows app updates**: a build that embeds an update feed asks that feed for a newer
  version 15 seconds after it starts and every 4 hours. It downloads the installer from there only
  after you choose the update in the tray menu. No published build embeds a feed.
  `ORTRES_DISABLE_AUTO_UPDATE=1`, and any policy an administrator has set on the machine, turn this
  off.

Diagnostics such as process CPU and memory history, server logs, and local crash logs stay on your
devices until you copy or share them yourself.
