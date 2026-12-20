# X323 (#2047): windowsTcpListeners

Source: `apps/server/src/process/windowsTcpListeners.ts` (61 lines).
Target: `rust/crates/ortresd/src/process/windows_tcp_listeners.rs`; add a `mod process`
block in `rust/crates/ortresd/src/main.rs` beside the existing `process` directory
(`windows_verbatim_spawn.rs` is already a sibling file with its own path module).

## Dependency check

- Issue lists `#1971` (X838, `packages/shared/src/preview.ts`) as dependency. It is
  closed/merged via PR #3255; `rust/crates/ortres-shared/src/preview.rs` exports
  `LSOF_LOCAL_HOST_TOKENS` with the exact seven entries:
  `"localhost"`, `"127.0.0.1"`, `"0.0.0.0"`, `"::1"`, `"*"`, `"[::]"`, `"[::1]"`.
- The TS import `../processRunner.ts` is covered by the existing
  `rust/crates/ortresd/src/process_runner/mod.rs`: `ProcessRunner::run(ProcessRunInput)
  -> Result<ProcessRunOutput, ProcessRunError>`, with `ProcessRunOutput { stdout, code,
  timed_out, ... }` and `ProcessRunInput { command, args, timeout, max_output_bytes, ... }`.
  Process runner is already ported; no Rust change to it is needed.

## Types and constants

- `NETSTAT_TIMEOUT`: 5 seconds -> `ProcessRunInput.timeout = Some("5 seconds".into())`.
- `NETSTAT_MAX_OUTPUT_BYTES = 16 * 1024 * 1024` (comment: netstat lists every
  connection; ~80 bytes/row sized for ~200k rows).
- `WindowsTcpListener { port: u16 (or u32 restricted 1..=65535), pid: Option<u32> }`.
- `query_windows_tcp_listeners(process_runner: &ProcessRunner, netstat_command: &str)`
  returns `Result<Option<Vec<WindowsTcpListener>>, ProcessRunError>`: `Ok(None)` when
  either protocol query exits nonzero.

## Parsing semantics (`parseWindowsTcpListenerLine`, lines 16-31)

Implement exactly, including JS number edge cases:

- JS `line.trim()`: trim JS whitespace (reuse the project's JS whitespace helpers or
  `js_text` module rather than only ASCII `str::trim` if behavior matters).
- Split on `/\s+/`; require at least 4 fields; `fields[0].to_uppercase() == "TCP"`.
- `foreignEndpoint` must end with `":0"` (locale-independent listener marker).
- `lastColon = localEndpoint.lastIndexOf(":")`; require `lastColon > 0`.
- `host = localEndpoint[..lastColon]`; accept only `host == "::"` or host in
  `LSOF_LOCAL_HOST_TOKENS`. Note IPv6 endpoints look like `[::1]:5173` / `[::]:80`, so
  the bracket tokens are what match; `"::"` is a separate raw host allowance.
- Parse port from text after last colon with JS `Number(...)` semantics; require
  integer and `0 < port < 65536`; otherwise `None`. Use decimal parsing, reject
  non-digits/empty/overflow (netstat only emits decimal).
- `pid = Number(last field)`; return `Some(pid)` only when integer and `> 0`, else `None`.

`parseWindowsTcpListeners(raw)` splits on `\r?\n` and keeps non-null parsed lines in
order. Rust `raw.split('\n')` with `strip_suffix('\r')` mirrors `/\r?\n/` (do not use
`str::lines()` if a lone `\r` needs to remain inside the line).

`exitedWithError(result)` is `result.code.is_some() && result.code != 0`; note
`code == None` is not an error (matches TS `result.code !== null && result.code !== 0`).

## Query semantics (`queryWindowsTcpListeners`, lines 43-61)

- Run `netstat_command` with args `["-ano", "-p", "tcp"]` and `["-ano", "-p", "tcpv6"]`
  concurrently (`tokio::join!`), passing timeout and max output bytes.
- Propagate `ProcessRunError` if the runner call fails (TS `yield*` propagates).
- If either result `exitedWithError` -> `Ok(None)` (one failed query could hide a
  process sharing a port across IPv4/IPv6).
- Otherwise parse `format!("{}\n{}", tcp4.stdout, tcp6.stdout)` and return the vector.

## Tests (no TS test file; one test per branch from the code)

Write `#[cfg(test)]` tests from constants/messages, including:

- valid IPv4 line: `TCP  127.0.0.1:8080  0.0.0.0:0  LISTENING  1234` -> port 8080, pid Some(1234).
- valid IPv6 bracket line (`[::1]:5173`, `[::]:80`) and raw host `::` allowed.
- valid localhost/0.0.0.0/localhost host tokens; foreign port not `:0` rejected.
- protocol case-insensitive (`tcp` accepted via uppercase comparison).
- non-TCP protocol row rejected; fewer than 4 fields rejected.
- missing colon / colon at position 0 (`:80`) rejected; unknown host rejected.
- port `0`, `65536`, non-numeric rejected; valid port 1 and 65535 accepted.
- pid `0`, negative, non-numeric -> `None` while listener still returned.
- multiple lines with CRLF and blank lines parse in order.
- `exited_with_error`: code None/0 false, code Some(1) true.
- `query`: fake process runner records both commands and args; both success -> parsed
  combined list; one nonzero -> `None`.

Use an injected runner abstraction or construct a `ProcessRunner` test double matching
its existing public API; avoid actually invoking `netstat` in unit tests.
