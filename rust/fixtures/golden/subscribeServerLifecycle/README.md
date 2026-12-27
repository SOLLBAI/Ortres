# subscribeServerLifecycle (#1719)

`node.json` holds the chunks a running Node server sent to two subscribers: `early`, there before
`published` went through the server's `ServerLifecycleEvents`, and `late`, which came after. The
events the server published by itself have their payload replaced, since it names the machine.

Record again from the repository root with `node rust/fixtures/golden/subscribeServerLifecycle/record.mjs`.
