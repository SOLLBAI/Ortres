# usage.claudeTranscriptFiles goldens

Node's real `listTranscriptFiles` and `readTranscriptRecords(…, claudeUsageFormat)`
(`apps/server/src/usage/usageTranscriptReader.ts`) on the synthetic transcripts of
`scenario.json` (fake ids only; no real transcript is read), step by step:

1. `list`: the walk from the temp root with `sinceMs` 0 and far in the future (paths relative,
   sizes, no mtimes), then a root that does not exist (`failedPaths: 1`).
2. `read`: each `.jsonl` file: a CRLF line, a line without `"usage"`, an empty line, a broken
   line, an unterminated tail (`tailRecords`), a fast-mode record, an empty file.
3. `resume`: `a/one.jsonl` after its tail is finished and a line is appended (resumes from step
   2's position, `resumed: true`); `z/three.jsonl` after its content is rewritten at the same
   size (the guard no longer matches, `resumed: false`).
4. `read-missing`: a file that does not exist (`null`).

`z/four.jsonl.zst` is listed but not read: Rust hands compressed transcripts back to Node.

## Recording

```sh
# from a directory whose node_modules is (a junction to) a checkout's apps/server/node_modules
ORTRES_SRC=file:///path/to/checkout/apps/server/src/ node record.mts scenario.json > node.ndjson
```
