# 2237 X277 AuthPairingLinks lines 1–452 analysis

## Dependency status

| Dependency | Status |
|---|---|
| #1820 X281 persistence/Errors | Done/merged |
| #2116 X830 nodeSqliteClient 1–314 | Done/merged |
| #2184 X831 nodeSqliteClient 315–640 | Done/merged |
| #2185 X832 nodeSqliteClient 641–1195 | Done/merged |

Ready. Part 2 of the TS file (lines 453–639, service wiring + `layer`) is tracked by X278 #2316 and is not in this issue.

## Ported (`rust/crates/ortres-store/src/auth_pairing_links/mod.rs` + `lib.rs` mod line)

- Constants: `MCP_APPROVAL_SUBJECT_PREFIX` (`mcp-approval:`), `PEER_LINK_PAIRING_SUBJECT_PREFIX` (`mcp-approval:peer-link:`).
- `SqliteFlag` (validated 0/1), `AuthPairingLinkMethod` literals (`desktop-bootstrap`, `one-time-token`).
- Records/inputs: `AuthPairingLinkRecord`, `CreateAuthPairingLinkInput`, `ConsumeAuthPairingLinkInput`, `ListActiveAuthPairingLinksInput`, `RevokeAuthPairingLinkInput`, `GetAuthPairingLinkByCredentialInput`, `GetActiveAuthPairingLinkByIdInput`, `FindPendingConnectPairingLinkInput`, `RevokeUnspentByProofKeyInput`, `RecordConnectRequestClientInput`.
- Raw row + decode: `AuthPairingLinkRawDbRow`, `decode_auth_pairing_link_db_row` (validates every column, method literals, scopes JSON array, 0/1 flags, requested client JSON), `decode_optional_row` with `pairingLinkId` correlation.
- Error mapping: `to_persistence_sql_or_decode_error` (schema errors carrying `issue` → `PersistenceDecodeError`, otherwise `PersistenceSqlError`).
- Repository: `AuthPairingLinkRepository`, `make`, `select_row`, and SQL builders `create_pairing_link_row`, `consume_available_pairing_link_row`, `list_active_pairing_link_rows`, `revoke_pairing_link_row`, `get_pairing_link_row_by_credential`, `get_active_pairing_link_row_by_id`, `find_pending_connect_pairing_link_row`, `record_connect_request_client_row`.
- 8 unit tests (no TS test exists): prefixes/method literals, raw decode valid + invalid fields, create/list/get/consume, scope + subject rules, connect approval/pending/revoke denial, active by id + record client keeps first, decode/optional correlation + error mapper, SQL error propagation.

## NOT DONE (lines 453–639, X278 #2316)

- `getActiveById`/`findPendingConnect`/`recordConnectRequestClient`/`revokeUnspentByProofKey`/`create`/`consumeAvailable`/`listActive`/`revoke`/`getByCredential` service method wiring and `revokeUnspentByProofKeyRows` query.
- `layer` (line 639).
- `NodeSqliteClient.readOnly` hint (sync rusqlite port).

## QUESTIONS

- `AuthEnvironmentScopes` and `AuthClientMetadata` are not in `rust/crates/ortres-types`; scopes are `Vec<String>` and requested client is `Option<Value>` instead of redefining those contracts. Scope values are not enum-validated.
- `DateTimeUtcFromString` fields are stored/validated as strings; ISO timestamp validation needs a date dependency in `ortres-store` (not present).

## Verify

```
cd rust
cargo fmt --check
cargo clippy -p ortres-store --all-targets -- -D warnings
cargo test -p ortres-store auth_pairing_links
```

Result: 8 tests pass; fmt and clippy clean.
