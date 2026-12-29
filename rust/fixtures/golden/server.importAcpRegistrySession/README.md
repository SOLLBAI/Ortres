# `server.importAcpRegistrySession`

One sequence of imports, answered by Node alone on an empty home without network. Later cases
depend on earlier ones, so record them again as a whole:

```sh
node rust/fixtures/golden/server.importAcpRegistrySession/record.mjs
```

The agents are profiles of `../server.acpRegistryManagement/agent.cjs`: `storied` replays a short
history, `bare` cannot load a session and `forgetful` refuses to. `other` is a disabled Codex.

The scenario flow `acp-session-import` compares Node with ortresd on the same cases, and on the
threads they make.
