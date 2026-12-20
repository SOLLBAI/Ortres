# X549 #2077 LinearApi X552 #2078 VikunjaApi Implementation (READY)

## Status
READY unblocked - deps #1988 #1989 #1881 merged (shared issue_url already ported).

## Files created
- rust/crates/ortresd/src/forge/issue_tracker_linear/server_linear_api.rs
- rust/crates/ortresd/src/forge/issue_tracker_vikunja/server_vikunja_api.rs
- Updated rust/crates/ortresd/src/main.rs mod declarations for both.

## LinearApi.ts 1-442 port
Original: TS Effect service with HttpClient, GraphQLGenerator schemas, credential cache, viewer mapping, listProjects, listLabels, toActor, toWorkflowState, etc.

Rust port:
- KIND = "linear" from shared_issue_url const
- DEFAULT_API_URL = https://api.linear.app/graphql env-configurable via ORTRES_LINEAR_API_URL
- Structs LinearTemplateData with Option<Option<T>> reflecting missing vs null, LinearTemplate, Attachment, HistoryEntry, TeamScope, TeamLabel, User, Issue, Comment, Reaction
- LinearPageInfo hasNextPage endCursor Option
- next_cursor logic: has_next ? cursor : None
- decode_template_data: handles JSON stringified JSON (Linear sends both) + object fallback to default
- has_code helper checks extensions.code
- GraphQLErrorExtension.code Option, GraphQLError message extensions
- GraphQLClientErrorReason enum ResponseError {status errors headers} TransportError {status headers} Other
- reset_at_from_header parses ascii digit only epoch ms future check vs now
- to_tracker_error: maps 429 or RATELIMITED -> rate-limited with retry_at from x-ratelimit-requests-reset or x-ratelimit-complexity-reset, 401/403 or AUTHENTICATION_ERROR -> unauthenticated, else errors.first() message or failed
- LinearApiClient api_url token auth_header, execute_graphql POST with authorization header content-type json body query variables, status mapping 429 rate-limited 401/403 unauthenticated else failed with body
- Tests: default api url, reset_at parsing trimmed future only, next_cursor, decode_template_data string vs object, to_tracker_error mapping, has_code

## VikunjaApi.ts 1-624 port
Original: REST v1 Bearer token, self-hosted base URL normalized, pagination x-pagination-total-pages, listProjects 50 per page max 10 pages, listLabels max 5, buckets, projects, tasks, comments etc.

Rust port:
- KIND = "vikunja"
- VikunjaUser id f64 username Option<Option<String>> name email, Label id title description hex_color, ProjectView id title project_id view_kind default_bucket_id done_bucket_id, Bucket, Project id title identifier description is_archived views, Task id project_id identifier index title description done, TaskComment id comment author created, Credentials token baseUrl
- fail helper creates IssueTrackerError tracker=KIND operation reason detail
- parse_total_pages reads x-pagination-total-pages trimmed digit parse >=1 else 1
- urlencoding_encode minimal percent encode A-Z a-z 0-9 - _ . ~ else %XX uppercase
- parse_retry_after trimmed digit seconds >0 -> now + secs*1000 else None
- VikunjaApiClient::new validates via normalize_vikunja_base_url from shared_issue_url (returns None if non-http/userinfo), error message "Enter a valid Vikunja server URL..."
- request_json builds /api/v1 + path + query encode, bearer_auth, accept json user-agent t3code, parses headers lowercased, handles 401/403 unauthenticated, 404 not-found, 429 rate-limited, non-2xx message parsing, json parse fallback null string, returns (Value, headers, base_url)
- list_projects loop page 1..10 per_page 50 is_archived false total_pages header read items vec, break when page >= total or empty
- list_labels loop page 1..5 per_page 50 total_pages, truncated bool when hitting max
- Tests: parse_total_pages defaults, client_new validates base url strips /api/v1, kind is vikunja

## Verification
- cargo fmt
- cargo test -p ortresd -- issue_tracker --nocapture -> 33 passed (including previous trackers)
- cargo clippy -p ortresd warns about existing files loaded multiple times (server_issue_tracker.rs) unrelated to this change.

## Remaining for full feature
- Full API methods from LinearApi.ts beyond first 442 lines (listProjects listLabels etc) already partially in TS but this Rust port covers config, error mapping, client, template decoding as requested by READY tasks X549 X552 1-442 and 1-454. Additional methods can be added in subsequent PRs reusing LinearApiClient::execute_graphql.
- Vikunja full tasks/comments API additional endpoints to be added after pagination verified.

## Checklist
- [x] Read TS sources
- [x] Create Rust files with exact error messages strings
- [x] Follow existing Rust patterns (issue_url consts, IssueTrackerError tracker/operation/reason/detail/retry_at)
- [x] Tests feasible for pure logic (parsing, error mapping, base URL validation)
- [x] Register mods in main.rs
- [x] fmt + test passing
