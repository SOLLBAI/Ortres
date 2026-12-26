# Orchestrator goldens

What Node's real `Orchestrator` does with sequences of commands, recorded for the test
`rust/crates/ortres-orchestration/src/orchestrator/recorded`, which sends the same commands to the
Rust orchestrator and compares the whole database after each one.

`record.mts` writes `sequences.jsonl`; its header says how to run it. Run it again with `--check` to
see that a second recording gives the same bytes. Each sequence starts on a new database, with the
schema and rows of `../orchestration_writes/schema.json`.

## Adding a sequence

Sequences live in `sequences/<lot>.mts`. `from` names the TypeScript test that a sequence follows,
or the part of `Orchestrator.ts` it is there for when no test shows it alone. Every `w.` call that is `yield*`ed is one recorded operation. A command that must fail names the error it
fails with; any other error, and any warning the orchestrator logs, stops the recording. `uses` is
worked out from what the sequence did, so nothing needs a tag. `node record.mts --print "<name>"`
shows one sequence in full.

## What is recorded

The first line holds the capabilities of the `providers`. Each `sequence` line starts a new database
with its `options`: `settings` that differ from the defaults, and `maxRuntimeMode` of
an administrator's policy. Every other line is one operation:

- `dispatch`: a command, with a caller's `limit` (`DispatchModeLimit`) when it has one.
- `write`: events stored through the event sink, as the provider side stores them. They are not
  written out: `result` names their rows in `changes`.
- `project`: a project event stored through the event sink.
- `session`: what `ProviderSessionManager.get` answers from here on, null when it is not alive.
- `claim`, `succeed`, `fail`, `retry`: the outbox, as the effect worker uses it.
- `call`: another method of the service, with its `args`. `stopDescendants` of `cancelDelegatedTask`
  is a function in Node, written as the commands it dispatches.

`at` is the time of the operation in milliseconds after 2026-05-01T00:00:00Z. The clock stands still
while an operation runs. `result` or `error` is its outcome, `continuations` what it offered to
`ProviderContinuationRequests`, and `changes` the rows that differ once the orchestrator is idle
again, reactions included: `{table: {key: row}}`, with every cell that is not null of a new row, only
the changed cells of an old one, and null for a deleted one. Events, outbox effects and receipts are
rows like any other. A cell that holds an object or array is a text cell with that JSON.

To keep the file small (`shorten.mts` writes these, `recorded/fixture.rs` undoes them):

- `"$7"`, also as a key, is string 7 of the `names` in the first line.
- `{"$line": 12}` stands for a line that is the same as line 12.
- `{"$event": 7, "set": {…}, "unset": […]}` is the payload of event 7 of the same sequence, with the
  fields of `set` changed and those of `unset` left out.
- `{"$provider": true}` is the capabilities of the provider that the payload's `providerInstanceId`
  names.
- Cells under the key `"*"` belong to every other row of that table in the same operation, unless the
  row has the cell itself.

## What differs from production

- Ids count instead of being random. The count is per id without it, such as
  `event:thread:a:command:send:1`, so what other threads do meanwhile does not change an id.
- The providers in `world.mts` answer questions and never run. A model named `restart-*` needs a new
  session, every other model applies on the next turn.
- Projects have no extra workspace folders, and provider instances have no own runtime policy.
- `orchestration_v2_message_search*` is left out. Triggers fill it from the messages compared here,
  and `../orchestration_writes` compares it.
