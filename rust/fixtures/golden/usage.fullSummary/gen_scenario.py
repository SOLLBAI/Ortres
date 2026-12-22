"""Writes scenario.json for the full UsageService golden from the other usage goldens' synthetic
data (fake ids only): Claude, Codex (one session in two rollouts, so `sharedSessions` keys it;
malformed records; an unresolved service tier), Grok, Pi/Omp, OpenCode, Antigravity and Kilo.
`python gen_scenario.py > scenario.json`
"""

import json

def load(name):
    with open(f"../{name}/scenario.json", encoding="utf8") as file:
        return json.load(file)

claude = load("usage.claudeSummary")
codex = load("usage.codexTranscript")["scenarios"]
drivers = load("usage.transcriptDrivers")
scan = load("usage.scanDrivers")

def lines(items):
    return "".join(line + "\n" for line in items)

files = {
    "claude/projects/proj/s1.jsonl": lines([
        '{"type":"assistant","timestamp":"2026-01-01T10:00:00.000Z","requestId":"req_c1","sessionId":"claude-s","message":{"id":"msg_c1","model":"claude-fable-5","usage":{"input_tokens":2,"cache_read_input_tokens":30,"output_tokens":9}}}',
    ]),
    # One Codex session in two rollouts (a moved copy), so its records get cross-file keys.
    "home/.codex/sessions/2026/01/01/rollout-a.jsonl": lines(codex["basic-cumulative"]),
    "home/.codex/sessions/2026/01/02/rollout-a-moved.jsonl": lines(codex["basic-cumulative"]),
    "home/.codex/sessions/2026/01/01/rollout-malformed.jsonl": lines(codex["malformed"]),
    "home/.codex/sessions/2026/01/01/rollout-tier.jsonl": lines(codex["unresolved-tier"]),
    "home/.codex/sessions/2026/01/01/rollout-speeds.jsonl": lines(codex["speeds"]),
    "home/.codex/sessions/2026/01/01/rollout-shapes.jsonl": lines(codex["shapes"]),
    "home/grok/sessions/g1/updates.jsonl": lines(drivers["grok"]),
    "home/grok/sessions/g1/chat_history.jsonl": lines(drivers["grok"]),
    "home/pi/sessions/--proj--/pi.jsonl": lines(drivers["pi"]),
}
databases = {}
for path, target in [
    ("oc1/opencode.db", "home/opencode/opencode.db"),
    ("kilo1/kilo.db", "home/data/kilo/kilo.db"),
    ("ag1/conversations/conv1.db", "home/antigravity/conversations/conv1.db"),
    ("ag1/conversations/sub/conv2.db", "home/antigravity/conversations/sub/conv2.db"),
]:
    databases[target] = scan["databases"][path]

scenario = {
    "files": files,
    "databases": databases,
    "settings": {
        "providerInstances": {
            "claudeAgent": {"driver": "claudeAgent", "enabled": True, "config": {"homePath": "claude"}},
            **{driver: {"driver": driver, "enabled": True} for driver in ["codex", "grok", "pi", "omp", "opencode", "antigravity"]},
            "kilo": {"driver": "acpRegistry", "enabled": True, "config": {"agentId": "kilo"}},
        },
        "usageModelAliases": {"gpt-5-fake": "claude-fable-5"},
    },
    "ratesFetchedAtMs": claude["ratesFetchedAtMs"],
    "rates": claude["rates"],
    "steps": [
        {"name": "all-days", "input": {"timeZone": "UTC", "sinceDay": "2025-12-31", "untilDay": "2026-08-02"}},
        {"name": "new-year", "input": {"timeZone": "Asia/Tokyo", "sinceDay": "2026-01-01", "untilDay": "2026-01-02"}},
        {"name": "hourly", "input": {"timeZone": "UTC", "sinceDay": "2026-01-01", "untilDay": "2026-01-01", "resolution": "hour",
                                      "sinceTime": "2026-01-01T00:00:00.000Z", "untilTime": "2026-01-01T12:00:00.000Z"}},
        {"name": "malformed-only", "input": {"timeZone": "UTC", "sinceDay": "2026-01-01", "untilDay": "2026-01-01", "resolution": "hour",
                                              "sinceTime": "2026-01-01T00:00:05.000Z", "untilTime": "2026-01-01T00:00:05.500Z"}},
        {"name": "filtered", "input": {"timeZone": "UTC", "sinceDay": "2025-12-31", "untilDay": "2026-08-02",
                                        "modelFilter": {"include": [{"provider": "codex", "model": "gpt-5-fake"}, {"model": "fake-model-3"}]}}},
    ],
}
print(json.dumps(scenario, indent=1))
