<div align="center">

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/brand/ortres-wordmark.svg">
  <img src="assets/brand/ortres-wordmark-light.svg" alt="Ortres" width="60%">
</picture>

<br>
<br>

<img src="assets/brand/ortres-mark.svg" alt="Ortres logo: a neural-network wave in violet on a dark rounded tile" width="140">

<br>
<br>

**A multi-harness orchestration platform that unifies multiple AI coding harnesses into a single workspace to manage and orchestrate agents, sessions, and workflows.**

[![GitHub Release](https://img.shields.io/github/v/release/SOLLBAI/Ortres?include_prereleases&color=8B5CF6&labelColor=0B0A10&logo=github&style=flat-square)](https://github.com/SOLLBAI/Ortres/releases)
[![Downloads](https://img.shields.io/github/downloads/SOLLBAI/Ortres/total?color=6FD1A0&labelColor=0B0A10&label=downloads&style=flat-square)](https://github.com/SOLLBAI/Ortres/releases)
[![GitHub Stars](https://img.shields.io/github/stars/SOLLBAI/Ortres?color=EAAF55&labelColor=0B0A10&style=flat-square)](https://github.com/SOLLBAI/Ortres/stargazers)
[![Contributors](https://img.shields.io/github/contributors/SOLLBAI/Ortres?color=B9A3E9&labelColor=0B0A10&style=flat-square)](https://github.com/SOLLBAI/Ortres/graphs/contributors)
[![License](https://img.shields.io/github/license/SOLLBAI/Ortres?color=DDD7E9&labelColor=0B0A10&style=flat-square)](LICENSE)
[![Docs](https://img.shields.io/badge/docs-user%20guide-A78BFA?labelColor=0B0A10&style=flat-square)](docs/user/install.md)

**Ortres** lets you build a team of AI agents from different harnesses (Codex, Claude Code, Cursor, OpenCode, Pi and more) and run them as one.<br>
A manager agent splits the work and hands it out; members on different harnesses work in parallel and report back.<br>
Each agent runs on the subscription you already pay for, or on models on your own hardware.<br>
Open source, no telemetry. Ortres itself is built this way, by a team of agents from several platforms.

</div>

## 🎯 Mission

Ortres is an open source project to make AI coding agents work as a team.

Today most people run one agent at a time and pay for one big model to do everything. Ortres connects
the harnesses you already use (Codex, Claude Code, Cursor, OpenCode, Pi and more): a manager agent
splits the job, members on different harnesses build in parallel, and each task goes to the cheapest
agent that can do it well, including models on your own machine.

**Faster, more reliable and cheaper than one agent working alone.** That is the whole goal.

## 🤔 Why Ortres?

No single harness is best at everything, and nobody should pay top-model prices for every small task.
Ortres lets you mix them: every agent runs on the subscription or API key you already have, and the
team decides who does what. Ortres is built the same way, by a team of agents from several platforms.

## 🚀 What we are building next

We are a small team, and **we need developers.** These are the most important areas:

1. **Team orchestration:** manager hand-offs, task boards, retries, and many agents working at once
   without getting in each other's way.
2. **Harness adapters:** every harness starting, stopping, resuming, asking for approval and reporting
   back the same way.
3. **Cost and efficiency:** routing each task to the right model, local models first, and less memory
   per agent so hundreds fit on one machine.
4. **Rust rewrite:** porting the server to Rust for a small, fast app, already split into small, fully
   specified issues.
5. **Every surface:** the same workspace on desktop, web and mobile, locally or remotely.

## 🤝 How to contribute

Ortres is a community project, and we welcome developers of every level. Anyone can open and
comment on issues. Pull requests are open to collaborators, and
[you can ask to become one](CONTRIBUTING.md#become-a-collaborator). There are many ways to help:

- **Code:** pick an issue labeled [`good first issue`](https://github.com/SOLLBAI/Ortres/labels/good%20first%20issue),
  [`help wanted`](https://github.com/SOLLBAI/Ortres/labels/help%20wanted) or
  [`difficulty: easy`](https://github.com/SOLLBAI/Ortres/labels/difficulty%3A%20easy), comment to
  claim it and say how you would solve it. A maintainer invites you as a collaborator, then you open
  the pull request.
- **Ideas and design:** [open an issue](https://github.com/SOLLBAI/Ortres/issues/new?template=feature_request.yml) for anything
  bigger, so we agree on it before you build it.
- **Testing and feedback:** run Ortres with your own agents,
  [report bugs](https://github.com/SOLLBAI/Ortres/issues/new?template=bug_report.yml), and tell us what slows your
  team down.

Using your own coding agents for the work is welcome. For details, see [CONTRIBUTING.md](CONTRIBUTING.md).

<br>

## Install

**Windows:** download the installer from [Releases](https://github.com/SOLLBAI/Ortres/releases/latest).

**Linux:** build the desktop app from source (see **Install options** below).

[Command line and other options →](docs/user/install.md)

<br>

## What you get

- **A team, not a single chat.**<br>
  Put several agents in a team with one manager. You message the team; the manager splits the work,<br>
  hands it out, and asks you when it needs a decision.

- **Every agent you already use.**<br>
  Codex, Claude Code, Cursor, Grok, OpenCode, Antigravity, Kiro, Pi, Muse Code and fx, side by side.<br>
  Each one runs on your own login or API key; Ortres never resells a model.

- **Local models first.**<br>
  Ortres finds Ollama, LM Studio, llama.cpp, vLLM, SGLang and TensorFold on your machine and links an agent in one step.<br>
  Requests queue per server, runaway replies stop, and **Local models only** keeps your code off the cloud.

- **Web, desktop and mobile.**<br>
  The desktop app bundles the server. Open the same work from a browser or the mobile app.

- **Remote when you need it.**<br>
  Reach your machine over the local network, Tailscale or Ortres Connect, with optional end-to-end encryption.

- **Nothing phones home.**<br>
  All analytics, crash reporting and tracing were deleted from the code, not switched off.<br>
  The only traffic is what you start; see [every network call](docs/user/network-calls.md).

<br>

<div align="center">

### Team chat

<img src="assets/readme/team-chat.webp" alt="The Ortres desktop app in dark mode: the My Agents sidebar with Web Team and its manager Alex and members Bao and Chi, and the team chat where Alex answers a request with a summary, a code block and a table of the steps it ran" width="1000">

A request to the team goes to its manager, who replies with what it did and how it checked it.

[Download for Windows](https://github.com/SOLLBAI/Ortres/releases/latest) · [All releases →](https://github.com/SOLLBAI/Ortres/releases)

</div>

<br>

## Others

[Docs](docs/user/install.md) · [Local models](docs/user/local-models.md) · [Remote access](docs/user/remote-access.md) · [Network calls](docs/user/network-calls.md) · [Releases](https://github.com/SOLLBAI/Ortres/releases)

<details>
<summary><b>Install options</b></summary>

<br>

**Windows:** run the `.exe` from [Releases](https://github.com/SOLLBAI/Ortres/releases/latest).

**Command line** (installs the `t3` command once this project publishes CLI archives; until then it says so and stops):

```sh
curl -fsSL https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/SOLLBAI/Ortres/main/scripts/install.ps1 | iex
```

**Mobile:** the official T3 Code app from the App Store connects to Ortres servers.

Updating and troubleshooting: [Updating](docs/user/updating.md) · [FAQ](docs/user/faq.md).

### Build it

Linux desktop app (needs Node 26, pnpm, a recent Rust, `libsecret-1-dev` and ImageMagick):

```sh
vp i
scripts/build-remote-runtime.sh spark5   # optional: server archives for SSH machines
vp run dist:desktop:linux
```

`build-remote-runtime.sh` builds the server for x64 here and for arm64 on the host you name
(which needs Node 26 and Rust in its home directory and a checkout at `~/src/ortres`), both from
the committed `HEAD`. Without it, the app falls back to upstream's server on SSH machines.

The AppImage is written to `release/`. It does not auto-update; rebuild to update.

See [Local models](./docs/user/local-models.md) for setting up servers and providers.

</details>

<details>
<summary><b>Reference</b></summary>

<br>

### What's different

Local models come first. Cloud providers keep working, but models on your own hardware are the
default and the core of the app.

#### Local first

- **Use a local model**: one step from first run, Settings, the model picker, or the command
  palette. Ortres finds the model servers on your machine (Ollama, LM Studio, llama.cpp, vLLM,
  SGLang, TensorFold), links an agent to the one you pick, and makes its model the default for new
  threads. Running it again reuses what it set up.
- **Repair instead of "Unreachable"**: when a server stops answering, **Find server** looks on its
  machine for where it moved and moves it there, keeping its name, key and linked agents. A thread
  whose agent depends on it says so above the message box.
- **Never quietly cloud**: **Local models only** holds even before any local model is set up, and a
  Codex instance linked to a server waits for it instead of falling back to your OpenAI login.
- **Runs local models**: mark a provider instance as local. Local instances come first in the
  model picker and provider lists, and new threads default to them.
- **Background writing stays local**: thread titles, commit messages, PR text, branch names and
  voice cleanup use a local model. **Settings → Threads → Text generation fallback** defaults to
  **Local models only**, so your diffs never move to a cloud provider on their own.
- **Local is never priced**: local models show **Local** instead of a cloud price and never add to
  the cost total.
- **The picker says where a model runs**: a local model in the model picker and message box shows
  the machine and server it runs on.
- **No longer served**: when a server stops listing the model a thread is set to, the message box
  says so and offers the models it serves now, instead of failing on send.

#### Inference servers

- **Settings → Inference**: register your model servers (Ollama, LM Studio, llama.cpp, vLLM,
  SGLang, TensorFold, or anything OpenAI-compatible). Each shows its readiness, models, context
  windows, load, last failure and, on TensorFold, prompt cache health.
- **Fallback server**: a server can name another to take its requests when it is down. It is not
  for overflow, and a request that already started is never moved.
- **Link a provider to a server**: Pi, OpenCode and Codex (experimental) get a managed
  `t3-<server>` provider with every model the server reports, sized from what it serves. No
  `models.json` or `opencode.json` editing.

#### The inference gateway

Linked providers send their requests through Ortres, which:

- queues requests per server (**Max concurrent requests**) so parallel threads take turns instead
  of overloading the GPU. Chat goes ahead of background writing, and a waiting thread shows
  `Waiting for <server> · N ahead`.
- keeps each running session on the server and settings it started with, and keeps a Responses
  conversation on the server that produced it.
- records each request's prompt, cached, and output tokens, queue wait, time to first token and
  decode speed, never the prompt or response text.
- cancels the upstream request when a thread stops or Ortres restarts.
- stops a runaway reply so it no longer holds the GPU: one that keeps repeating the same text,
  reasons for about 128 KB without answering, or sends nothing for 5 minutes before its first
  token (2 minutes after). The thread says why, with **Continue** and **Choose model**. Turn it
  off per server with `"watchdog": { "enabled": false }`.

#### Images for local models

- **Check images**: on **Settings → Inference**, Ortres asks a model to name the colour of four
  test images and marks it **Reads images** or **Text only**. Ollama, LM Studio and llama.cpp
  report vision themselves, so their models are marked without a check.
- **Images reach the model**: Pi and OpenCode send your image attachments to a linked model unless
  it is known to read text only. Attaching an image to a model nobody has checked starts the check
  on its own, and the message box says when a model will not see the image.

#### Seeing what your hardware did

- **Usage → Local compute**: requests, failures, tokens, cache share, and median and p95 queue
  wait, time to first token and decode speed, per server, model and purpose.
- **Last request** in a thread's details: prompt size, cached share, time to first token, which
  server answered, and whether the instructions or tools changed since the previous request.
- The mobile app shows the same server and compute views, read-only.

#### Agents tuned for local models

- **Lean Ortres tools** for Pi on a linked server: a smaller tool set and shorter instructions, about
  40% fewer prompt tokens with the same eval results on GLM.
- **Cache-friendly compaction**: Pi compacts long threads from the server's prompt cache instead
  of re-reading the whole thread.
- **Codex on a local server**: Ortres's tool groups are flattened for servers that accept only plain
  function tools.
- **Local harness evals**: `evals/mcp-tool-use` runs a local model through Pi, Codex and OpenCode
  side by side (`--harness`), recording tool-call validity, tokens and time to first token.

#### Projects on any machine

- **Add project**: pick a machine, then click through its folders. Hosts in your `~/.ssh/config`
  are listed too; picking one connects it. Open it with the **New project** button next to
  **New thread** in the sidebar, or from **Ctrl+K**.
- **SSH machines run this fork**: the desktop app carries its own server for x64 and arm64 (such
  as a DGX Spark) and installs it on machines you add over SSH, so inference servers, the gateway
  and image checks work there too. Nothing is downloaded from upstream.
- **One model server, every machine**: Settings → Inference on a machine lists the servers on
  your other machines with **Add here**, with `localhost` already changed to the machine that runs
  them.

#### NoName as a provider

- **NoName runs in Ortres like Pi**: add **NoName** in Settings → Providers and pick it in the
  model picker. A thread drives the NoName server on the same machine (port 8890 by default, or
  any **Server URL**), in agent mode in the thread's folder. It works on SSH machines too.
- **Its models, its tools**: the picker lists every model of NoName's own providers. NoName's
  replies, reasoning, tool calls with their diffs, plans, approvals and questions show up as Ortres
  threads, and **Stop** stops NoName.
- See [NoName](./docs/user/providers-noname.md).

#### A calmer sidebar

- **Thread cards read title first**: the title with its status and time, then one quiet line with
  a short project name, the branch only when it is not the default, the pull request and the diff.
  Provider icons appear only when your threads use more than one.
- **Settled stays out of the way**: it collapses to one line, opens to the five most recent
  threads, and shows **Un-settle** when you hover a row.

#### Mobile

- The upstream mobile app from the App Store connects to Ortres servers: Ortres only adds to the
  protocol, it never renames or removes anything.

#### Encrypted remote control

- **Two optional switches**, both in **Settings → Sharing & access** and both off by default:
  **Private transports only** (refuse tunnels, proxies and plain LAN; allow this machine,
  Tailscale and SSH) and **End-to-end encryption** (the session itself is encrypted and the
  device checks the host's identity).
- **To use encryption**: switch it on, press **Create link**, and pair each device from that
  link. Devices paired earlier keep working, unencrypted, until you pair them again.
- **Known limits**: file and image transfers are not covered, `t3 pair` links do not carry the
  key yet, and turning it off disconnects devices paired while it was on. The upstream mobile app keeps
  working unless you set the mode to `require`.
- See [Encrypted remote control](./docs/user/encrypted-remote-control.md).

#### Appearance

- **Dark** is two-tone: gray sidebar and panels over a near-black main area. The original
  true-black dark is kept as **OLED**. Pick either in **Settings → Appearance** or the command
  palette.

### Latest local-model improvements

- **Upstream updates**: merged recent upstream changes.
- **Offline coding evals**: sample projects and tests for evaluating local models consistently.
- **Clearer failures**: diagnostics for timeouts, cancellations, repetitive loops, and invalid responses.
- **Better usage details**: reasoning-token tracking and actionable failure advice in the usage dashboard.
- **One safe retry for non-streaming replies**: at most one empty-reply retry and one retry that removes an explicitly rejected optional setting, for replies up to 1 MiB. Tool actions, cancelled requests, and network failures are not retried.
- **Reliable watchdog**: repetitive responses stop reliably, including when repetition is detected in the final chunk.
- **Correct worktree tools**: the base Git reference is required only for the worktree strategy, where it is needed.
- **Leaner prompts**: lean mode omits browser instructions and unnecessary device instructions.
- **Better Pi compaction**: preserves errors and unfinished work, and instructs the model not to copy secrets; this is not a secret filter.
- **Benchmarks not run**: no local inference server was reachable, so model-quality comparisons remain pending.

### Contributors

<a href="https://github.com/SOLLBAI/Ortres/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=SOLLBAI/Ortres" alt="Ortres contributors" />
</a>

</details>

## Credits

> **Built by** a group of students at [Ho Chi Minh City University of Technology and Engineering](https://hcmute.edu.vn/en) (HCMUTE), working with a team of AI agents.
>
> Agents from different platforms (Claude Code, Codex, Kilo Code, OpenCode and others) plan, write, review and ship Ortres side by side, coordinated by Ortres's own agent teams: a manager hands out the issues, members work in parallel, and the students steer and merge.
>
> <sub>Ortres is a fork of [T3 Code](https://github.com/pingdotgg/t3code), not affiliated with or endorsed by T3 Tools, Inc. It drops telemetry and connects Claude Code, Codex and the other harnesses on your machine automatically.</sub>

## License

The source code is released under the [MIT License](./LICENSE). The license covers code only: the T3 Code name and logos belong to T3 Tools, and Ortres uses its own. Ortres keeps upstream's copyright notice.
Third-party notices are in [third-party-licenses](./third-party-licenses).
