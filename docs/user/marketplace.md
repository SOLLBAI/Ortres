# Marketplace

The Marketplace installs skills and MCP servers once into the app's shared library.
A library MCP server reaches Claude Code, Codex, Cursor, OpenCode, Muse, and every
ACP agent, so a server you install does not need setting up per harness.

## Scope

An MCP server installed with **Global** scope applies everywhere. **Project** scope
limits it to the projects you pick, and **Agent** scope limits it to the agents you
pick. A thread outside those choices does not receive the server, on any harness.

## Turning tools off

After you test a server, you can turn individual tools off. Claude Code and Codex
block a turned-off tool for the thread that uses the server. Cursor, OpenCode, Muse,
and ACP agents cannot block a single tool yet: they leave the server loaded with all
of its tools, so use scope or remove the server if you need a tool unavailable
there.
