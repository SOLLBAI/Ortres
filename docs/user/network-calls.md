# Network calls Ortres makes

Ortres sends no product analytics, crash reports, traces, Clerk auth beacons, Expo OTA pings, or
background upstream catalog/price fetches anywhere. Nothing leaves your machine except the traffic
you or your tools explicitly initiate:

- **Provider traffic**: your prompts, replies, and file context go to the model providers you
  configure (Anthropic, OpenAI, local servers, and so on), under their own privacy policies.
- **Plan usage**: Ortres asks your signed-in Claude Code and Codex accounts how much of their
  plan is left, and, if you configure a CLIProxyAPI hub, asks the hub. Your Claude organization
  and ChatGPT account IDs go only to Anthropic, OpenAI or your hub. Your devices see only a
  one-way hash of them, used to tell your accounts apart.
- **Explicit update / release lookups**: if you explicitly trigger a provider CLI update check or
  open the update-track dialog, Ortres queries your configured npm registry.
- **Remote access**: when you link environments with Ortres Connect or open a pairing link, traffic
  goes through the Ortres Connect relay and the app.t3.codes pairing page. Both are run by
  T3 Tools, Inc. (upstream), not by Ortres, under their own privacy policy. Local network,
  Tailscale and SSH connections do not use them.
- **Desktop app updates**: packaged builds from this fork embed no update feed; set
  `ORTRES_DISABLE_AUTO_UPDATE=1` to guarantee auto-update checks stay off even with a custom feed.

Diagnostics such as process CPU and memory history, server logs, and local crash logs stay on your
devices until you copy or share them yourself.
