# thread-cards

What the cards of a thread ask: `secrets.answerRequest`, `mcpApps.*`, `provider.mcpSignIn.*` and
`server.acceptAcpRegistryUrlAuth`.

`cases.json` holds each request with the world it is asked in; `make-cases.mjs` writes it. The
answers in `node.ndjson` come from Node's own services over that world, encoded by the contract's
schemas. `seen` is what the thread or the model context was told, `stored` what the secret store
keeps. No server, agent, model or real sign-in takes part, and every secret is made up.

Record again from the repository root:

```sh
node rust/fixtures/golden/thread-cards/make-cases.mjs && vp fmt rust/fixtures/golden/thread-cards
node rust/fixtures/golden/thread-cards/record.mjs
```
