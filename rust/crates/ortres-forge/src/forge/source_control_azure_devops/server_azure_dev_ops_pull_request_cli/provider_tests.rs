//! `AzureDevOpsPullRequestProvider.test.ts`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use pretty_assertions::assert_eq;

use super::super::{AzureDevOpsPullRequestPage, CliFuture};
use super::*;
use crate::server_pull_request_provider::PullRequestCheck;

const ITERATION_ID: i64 = 3;

fn iteration(id: i64, head: &str) -> AzureDevOpsIteration {
    AzureDevOpsIteration {
        id,
        head_commit: head.to_owned(),
        merge_base_commit: "base".to_owned(),
    }
}

fn pull_request(number: i64) -> AzureDevOpsPullRequest {
    AzureDevOpsPullRequest {
        number,
        title: "Pull request 7".to_owned(),
        url: "https://dev.azure.com/acme/web/_git/web/pullrequest/7".to_owned(),
        author: None,
        head_branch: "feat/page".to_owned(),
        base_branch: "main".to_owned(),
        state: "open".to_owned(),
        is_draft: false,
        mergeability: "mergeable".to_owned(),
        created_at: "2026-07-01T00:00:00Z".to_owned(),
        updated_at: "2026-07-02T00:00:00Z".to_owned(),
        closed_at: None,
        body: String::new(),
        review_request_logins: Vec::new(),
        reviewers: Vec::new(),
        labels: Vec::new(),
        location: Some(AzureDevOpsRepositoryLocation {
            project: "acme".to_owned(),
            repository: "web".to_owned(),
        }),
        auto_merge_enabled: false,
        auto_merge_method: None,
    }
}

fn change(path: &str, kind: &'static str) -> AzureDevOpsChangeEntry {
    AzureDevOpsChangeEntry {
        path: path.to_owned(),
        old_path: path.to_owned(),
        change_kind: kind,
        object_id: Some("8f80".to_owned()),
        original_object_id: Some("0ca4".to_owned()),
    }
}

fn read_error(operation: &str) -> AzureDevOpsPullRequestCliError {
    AzureDevOpsPullRequestCliError::Read {
        cwd: "/w".to_owned(),
        operation: operation.to_owned(),
        cause: "unavailable".to_owned(),
    }
}

fn item(contents: String) -> AzureDevOpsItemContent {
    AzureDevOpsItemContent {
        contents,
        is_binary: false,
    }
}

type Item =
    Box<dyn Fn(&ReadItemContentInput) -> (usize, CliOutcome<AzureDevOpsItemContent>) + Send + Sync>;
type Blobs = Box<dyn Fn(&[String]) -> IndexMap<String, AzureDevOpsItemContent> + Send + Sync>;

/// Answers what the TS mocks answer; a `None` is a method the case never gives.
#[derive(Default)]
struct Mock {
    gate: Option<Semaphore>,
    iterations: Option<CliOutcome<Vec<AzureDevOpsIteration>>>,
    changes: Option<CliOutcome<Vec<AzureDevOpsChangeEntry>>>,
    checks: Option<CliOutcome<AzureDevOpsPolicyChecks>>,
    item: Option<Item>,
    /// A batch that returns nothing, so every file takes the per-file read.
    blobs: Option<Blobs>,
    pull_reads: Mutex<HashMap<i64, usize>>,
    iteration_reads: AtomicUsize,
    change_reads: AtomicUsize,
    batches: Mutex<Vec<Vec<String>>>,
    items: Mutex<Vec<String>>,
    in_flight: AtomicUsize,
    peak_in_flight: AtomicUsize,
}

fn ready<'a, T: Send + 'a>(value: T) -> CliFuture<'a, T> {
    Box::pin(async move { Ok(value) })
}

fn answered<'a, T: Send + 'a>(value: CliOutcome<T>) -> CliFuture<'a, T> {
    Box::pin(async move { value })
}

impl AzureDevOpsPullRequestCli for Mock {
    fn get_viewer(&self, _: String) -> CliFuture<'_, String> {
        panic!("getViewer")
    }

    fn list_pull_requests(
        &self,
        _: ListPullRequestsInput,
    ) -> CliFuture<'_, AzureDevOpsPullRequestPage> {
        panic!("listPullRequests")
    }

    fn get_pull_request(&self, _: String, number: i64) -> CliFuture<'_, AzureDevOpsPullRequest> {
        *locked(&self.pull_reads).entry(number).or_default() += 1;
        Box::pin(async move {
            if let Some(gate) = &self.gate {
                gate.acquire().await.unwrap().forget();
            }
            Ok(pull_request(number))
        })
    }

    fn list_policy_checks(
        &self,
        _: String,
        _: i64,
        _: bool,
    ) -> CliFuture<'_, AzureDevOpsPolicyChecks> {
        answered(self.checks.clone().expect("listPolicyChecks"))
    }

    fn list_threads(
        &self,
        _: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<crate::server_pull_request_provider::PullRequestComment>> {
        ready(Vec::new())
    }

    fn list_labels(
        &self,
        _: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<azure_json::PullRequestLabel>> {
        ready(Vec::new())
    }

    fn list_iterations(
        &self,
        _: LocatedPullRequestInput,
    ) -> CliFuture<'_, Vec<AzureDevOpsIteration>> {
        self.iteration_reads.fetch_add(1, SeqCst);
        answered(self.iterations.clone().expect("listIterations"))
    }

    fn list_iteration_changes(
        &self,
        _: LocatedPullRequestInput,
        _: i64,
    ) -> CliFuture<'_, AzureDevOpsIterationChanges> {
        self.change_reads.fetch_add(1, SeqCst);
        let changes = self.changes.clone().expect("listIterationChanges");
        answered(changes.map(|changes| AzureDevOpsIterationChanges {
            changes,
            truncated: false,
        }))
    }

    fn read_item_content(
        &self,
        input: ReadItemContentInput,
    ) -> CliFuture<'_, AzureDevOpsItemContent> {
        let (turns, answer) = (self.item.as_ref().expect("readItemContent"))(&input);
        locked(&self.items).push(format!("{}:{}", input.commit, input.path));
        Box::pin(async move {
            let now = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.peak_in_flight.fetch_max(now, SeqCst);
            // Yield like a subprocess to exercise concurrency.
            for _ in 0..turns {
                tokio::task::yield_now().await;
            }
            self.in_flight.fetch_sub(1, SeqCst);
            answer
        })
    }

    fn read_blobs(
        &self,
        input: ReadBlobsInput,
    ) -> CliFuture<'_, IndexMap<String, AzureDevOpsItemContent>> {
        let answer = self.blobs.as_ref().map(|blobs| blobs(&input.object_ids));
        locked(&self.batches).push(input.object_ids);
        ready(answer.unwrap_or_default())
    }

    fn run_pull_request_action(
        &self,
        _: RunPullRequestActionInput,
    ) -> CliFuture<'_, Option<AzureDevOpsPullRequest>> {
        panic!("runPullRequestAction")
    }

    fn update_pull_request(&self, _: UpdatePullRequestInput) -> CliFuture<'_, ()> {
        panic!("updatePullRequest")
    }

    fn set_pull_request_reviewers(&self, _: SetPullRequestReviewersInput) -> CliFuture<'_, ()> {
        panic!("setPullRequestReviewers")
    }
}

fn provider(mock: Mock) -> (AzureDevOpsPullRequestProvider, Arc<Mock>) {
    let mock = Arc::new(mock);
    (AzureDevOpsPullRequestProvider::make(mock.clone()), mock)
}

fn repository() -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: "/w".to_owned(),
        repository: "acme/web".to_owned(),
        host: "dev.azure.com".to_owned(),
    }
}

async fn diff(api: &AzureDevOpsPullRequestProvider, cursor: Option<&str>) -> ProviderDiffSlice {
    api.get_diff(&repository(), 7, cursor).await.unwrap()
}

fn side(prefix: &str, lines: usize, width: usize) -> String {
    let pad = "z".repeat(width);
    let rows: Vec<String> = (0..lines)
        .map(|line| format!("{prefix} {line} {pad}"))
        .collect();
    format!("{}\n", rows.join("\n"))
}

fn by_commit(commit: &str) -> &'static str {
    if commit == "head" { "new" } else { "old" }
}

fn patched_paths(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter_map(|line| line.strip_prefix("diff --git a/"))
        .filter_map(|rest| rest.split_once(" b/"))
        .map(|(path, _)| path.to_owned())
        .collect()
}

fn hunks(patch: &str) -> usize {
    patch.lines().filter(|line| line.starts_with("@@ ")).count()
}

fn listed(paths: &[&str]) -> Vec<AzureDevOpsChangeEntry> {
    paths.iter().map(|path| change(path, "change")).collect()
}

fn mock(changes: Vec<AzureDevOpsChangeEntry>) -> Mock {
    Mock {
        iterations: Some(Ok(vec![iteration(ITERATION_ID, "head")])),
        changes: Some(Ok(changes)),
        ..Mock::default()
    }
}

struct Slice<'a> {
    paths: &'a [&'a str],
    lines: usize,
    width: usize,
    refused: &'a [&'a str],
    created: &'a [&'a str],
    cursor: Option<&'a str>,
}

impl<'a> Slice<'a> {
    fn of(paths: &'a [&'a str], lines: usize, width: usize) -> Self {
        Self {
            paths,
            lines,
            width,
            refused: &[],
            created: &[],
            cursor: None,
        }
    }

    async fn read(self) -> (ProviderDiffSlice, Arc<Mock>) {
        let owned = |values: &[&str]| -> Vec<String> {
            values.iter().map(|value| (*value).to_owned()).collect()
        };
        let (paths, refused, created) =
            (owned(self.paths), owned(self.refused), owned(self.created));
        let changes = paths
            .iter()
            .map(|path| {
                let kind = if created.contains(path) {
                    "new"
                } else {
                    "change"
                };
                change(path, kind)
            })
            .collect();
        let (lines, width) = (self.lines, self.width);
        let (api, mock) = provider(Mock {
            item: Some(Box::new(move |input| {
                let turns = paths.len() - paths.iter().position(|p| *p == input.path).unwrap();
                if refused.contains(&input.path) {
                    return (turns, Err(read_error("readItemContent")));
                }
                let old = input.commit != "head";
                if old && created.contains(&input.path) {
                    return (turns, Ok(item(String::new())));
                }
                let contents = side(by_commit(&input.commit), lines, width);
                (turns, Ok(item(contents)))
            })),
            ..mock(changes)
        });
        (diff(&api, self.cursor).await, mock)
    }
}

fn detail_mock() -> Mock {
    Mock {
        checks: Some(Ok(AzureDevOpsPolicyChecks::default())),
        ..Mock::default()
    }
}

#[tokio::test]
async fn preserves_the_newest_head_when_file_counting_fails() {
    let (api, _) = provider(Mock {
        iterations: Some(Ok(vec![
            iteration(ITERATION_ID, "head"),
            iteration(4, "new-head"),
        ])),
        changes: Some(Err(read_error("listIterationChanges"))),
        ..detail_mock()
    });
    let detail = api.get_change_request(&repository(), 7).await.unwrap();
    assert_eq!(detail.head_sha.as_deref(), Some("new-head"));
    assert_eq!(detail.changed_files, 0);
}

#[tokio::test]
async fn leaves_the_head_unavailable_when_the_iteration_read_is_missing_or_failed() {
    for iterations in [Ok(Vec::new()), Err(read_error("listIterations"))] {
        let (api, _) = provider(Mock {
            iterations: Some(iterations),
            ..detail_mock()
        });
        let detail = api.get_change_request(&repository(), 7).await.unwrap();
        assert_eq!(detail.head_sha, None);
        assert_eq!(detail.changed_files, 0);
    }
}

#[tokio::test]
async fn reads_the_pull_request_once_for_overlapping_detail_and_conversation_then_its_diff() {
    let (api, mock) = provider(Mock {
        gate: Some(Semaphore::new(0)),
        checks: Some(Ok(AzureDevOpsPolicyChecks::default())),
        item: Some(Box::new(|_| (0, Ok(item(side("new", 2, 4)))))),
        ..mock(listed(&["a.ts"]))
    });
    let input = repository();
    // Both start before the read returns.
    let (detail, activity, ()) = tokio::join!(
        api.get_change_request(&input, 7),
        api.get_change_request_activity(&input, 7),
        async { mock.gate.as_ref().unwrap().add_permits(8) },
    );
    detail.unwrap();
    activity.unwrap();
    diff(&api, None).await;
    assert_eq!(locked(&mock.pull_reads)[&7], 1);
}

fn check(status: &str) -> PullRequestCheck {
    PullRequestCheck {
        name: "PR validation".to_owned(),
        status: status.to_owned(),
        description: None,
        url: None,
        native_id: None,
        required: Some(true),
        placeholder: None,
    }
}

fn policies(checks: CliOutcome<Vec<PullRequestCheck>>) -> AzureDevOpsPullRequestProvider {
    let (api, _) = provider(Mock {
        checks: Some(checks.map(|checks| AzureDevOpsPolicyChecks {
            checks,
            waiting_for_approval: false,
        })),
        ..mock(Vec::new())
    });
    api
}

#[tokio::test]
async fn keeps_the_detail_readable_when_the_policies_are_not() {
    let api = policies(Err(read_error("listPolicyChecks")));
    let detail = api.get_change_request(&repository(), 7).await.unwrap();
    assert!(detail.checks.is_empty());
}

#[tokio::test]
async fn summarizes_the_statuses() {
    for (statuses, expected) in [
        (&["pending", "failure"][..], Some("failing")),
        (&[][..], None),
    ] {
        let api = policies(Ok(statuses.iter().copied().map(check).collect()));
        let (summary, checks_state) = api
            .get_change_request_summary(&repository(), 7)
            .await
            .unwrap();
        assert_eq!(checks_state, Some(expected.map(str::to_owned)));
        assert_eq!(summary.checks_state.as_deref(), expected);
    }
}

#[tokio::test]
async fn leaves_the_last_known_state_alone_when_the_policies_cannot_be_read() {
    let api = policies(Err(read_error("listPolicyChecks")));
    let (_, checks_state) = api
        .get_change_request_summary(&repository(), 7)
        .await
        .unwrap();
    assert_eq!(checks_state, None);
}

#[tokio::test]
async fn reports_unmet_reviewer_policies_as_waiting_for_approval() {
    let (api, _) = provider(Mock {
        checks: Some(Ok(AzureDevOpsPolicyChecks {
            checks: vec![check("success")],
            waiting_for_approval: true,
        })),
        ..mock(Vec::new())
    });
    let detail = api.get_change_request(&repository(), 7).await.unwrap();
    assert_eq!(detail.mergeability, "waiting-for-approval");
    assert_eq!(detail.checks[0].status, "success");
    assert_eq!(detail.checks[0].required, Some(true));

    let (summary, checks_state) = api
        .get_change_request_summary(&repository(), 7)
        .await
        .unwrap();
    assert_eq!(
        summary.mergeability.as_deref(),
        Some("waiting-for-approval")
    );
    assert_eq!(checks_state, Some(Some("passing".to_owned())));
}

#[tokio::test]
async fn holds_every_reader_together_to_one_requests_worth_of_processes() {
    let (api, mock) = provider(Mock {
        item: Some(Box::new(|_| (2, Ok(item(side("new", 2, 4)))))),
        ..mock(listed(&["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts"]))
    });
    let input = repository();
    let (first, second) =
        tokio::join!(api.get_diff(&input, 7, None), api.get_diff(&input, 8, None));
    first.unwrap();
    second.unwrap();
    assert!(mock.peak_in_flight.load(SeqCst) <= MAX_DIFF_SPAWNS);
}

#[tokio::test]
async fn reads_a_slices_files_in_one_blob_batch_and_per_file_only_what_it_missed() {
    let paths = ["a.ts", "b.ts", "c.ts", "gone.ts", "added.ts"];
    let mut changes: Vec<AzureDevOpsChangeEntry> = ["a.ts", "b.ts", "c.ts"]
        .iter()
        .map(|path| AzureDevOpsChangeEntry {
            object_id: Some(format!("{}-NEW", path.to_uppercase())),
            original_object_id: Some(format!("{}-OLD", path.to_uppercase())),
            ..change(path, "change")
        })
        .collect();
    changes.push(AzureDevOpsChangeEntry {
        object_id: None,
        original_object_id: Some("GONE-OLD".to_owned()),
        ..change("gone.ts", "deleted")
    });
    changes.push(AzureDevOpsChangeEntry {
        object_id: Some("ADDED-NEW".to_owned()),
        original_object_id: None,
        ..change("added.ts", "new")
    });
    let (api, mock) = provider(Mock {
        // Azure left one side of b.ts out, as it does for a file only it can decode.
        blobs: Some(Box::new(|ids| {
            ids.iter()
                .filter(|id| *id != "B.TS-OLD")
                .map(|id| {
                    let prefix = if id.ends_with("NEW") { "new" } else { "old" };
                    (id.to_lowercase(), item(side(prefix, 2, 4)))
                })
                .collect()
        })),
        item: Some(Box::new(|input| {
            (0, Ok(item(side(by_commit(&input.commit), 2, 4))))
        })),
        ..mock(changes)
    });
    let slice = diff(&api, None).await;
    assert_eq!(patched_paths(&slice.patch), paths);
    assert_eq!(hunks(&slice.patch), paths.len());
    assert_eq!(
        *locked(&mock.batches),
        [[
            "A.TS-OLD",
            "A.TS-NEW",
            "B.TS-OLD",
            "B.TS-NEW",
            "C.TS-OLD",
            "C.TS-NEW",
            "GONE-OLD",
            "ADDED-NEW",
        ]]
    );
    let mut reads = locked(&mock.items).clone();
    reads.sort();
    assert_eq!(reads, ["base:b.ts", "head:b.ts"]);
}

#[tokio::test]
async fn starts_a_new_blob_batch_where_the_last_ones_files_run_out() {
    let changes: Vec<AzureDevOpsChangeEntry> = (0..BLOB_BATCH_FILES + 3)
        .map(|at| AzureDevOpsChangeEntry {
            object_id: Some(format!("f{at}.ts-new")),
            original_object_id: Some(format!("f{at}.ts-old")),
            ..change(&format!("f{at}.ts"), "change")
        })
        .collect();
    // Added lines that bring the slice near its edit budget by file 96, so the read batches there
    // narrow to 3 and the one from file 99 would reach past the blob batch.
    let added = |at: usize| match at {
        0..60 => 41,
        60..96 => 40,
        96..99 => 0,
        _ => 10,
    };
    let count = changes.len();
    let (api, mock) = provider(Mock {
        blobs: Some(Box::new(move |ids| {
            ids.iter()
                .map(|id| {
                    let at: usize = id[1..id.find('.').unwrap()].parse().unwrap();
                    let lines = if id.ends_with("-new") { added(at) } else { 0 };
                    let contents = if lines == 0 {
                        String::new()
                    } else {
                        side("+", lines, 1)
                    };
                    (id.clone(), item(contents))
                })
                .collect()
        })),
        item: Some(Box::new(|_| (0, Ok(item(String::new()))))),
        ..mock(changes)
    });
    let slice = diff(&api, None).await;
    assert_eq!(patched_paths(&slice.patch).len(), count);
    let sizes: Vec<usize> = locked(&mock.batches).iter().map(Vec::len).collect();
    assert_eq!(sizes, [2 * BLOB_BATCH_FILES, 6]);
    assert!(locked(&mock.items).is_empty());
}

#[tokio::test]
async fn serves_a_later_slice_from_the_iteration_and_change_list_the_first_one_read() {
    let (api, mock) = provider(Mock {
        item: Some(Box::new(|input| {
            (0, Ok(item(side(by_commit(&input.commit), 100, 900))))
        })),
        ..mock(listed(&["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts"]))
    });
    let first = diff(&api, None).await;
    let second = diff(&api, first.next_cursor.as_deref()).await;
    assert_eq!(patched_paths(&second.patch), ["c.ts", "d.ts"]);
    assert_eq!(mock.iteration_reads.load(SeqCst), 1);
    assert_eq!(mock.change_reads.load(SeqCst), 1);
}

#[tokio::test]
async fn leaves_a_run_of_files_it_could_not_diff_at_all_for_the_next_slice() {
    let names: Vec<String> = (0..MAX_DIFF_SLICE_FILES + 20)
        .map(|at| format!("gen/a{at}.bin"))
        .collect();
    let paths: Vec<&str> = names.iter().map(String::as_str).collect();
    let (slice, _) = Slice {
        refused: &paths,
        ..Slice::of(&paths, 2, 4)
    }
    .read()
    .await;
    assert_eq!(patched_paths(&slice.patch).len(), MAX_DIFF_SLICE_FILES);
    assert!(byte_length(&slice.patch) < MAX_DIFF_SLICE_BYTES);
    let next = parse_azure_dev_ops_diff_cursor(slice.next_cursor.as_deref()).unwrap();
    assert_eq!(next.file_index, MAX_DIFF_SLICE_FILES as i64);
}

#[tokio::test]
async fn keeps_the_patch_in_the_order_the_change_was_listed_whoever_answered_first() {
    let paths = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"];
    let (slice, _) = Slice::of(&paths, 2, 4).read().await;
    assert_eq!(patched_paths(&slice.patch), paths);
    assert_eq!(slice.next_cursor, None);
}

#[tokio::test]
async fn leaves_a_file_the_host_refused_listed_without_its_hunks_in_its_place() {
    let paths = ["a.ts", "b.ts", "c.ts"];
    let (slice, _) = Slice {
        refused: &["b.ts"],
        ..Slice::of(&paths, 2, 4)
    }
    .read()
    .await;
    assert_eq!(patched_paths(&slice.patch), paths);
    assert!(slice.truncated);
    assert!(slice.patch.contains("+++ b/b.ts\ndiff --git a/c.ts"));
    assert_eq!(hunks(&slice.patch), 2);
}

const SIX: [&str; 6] = ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts", "f.ts"];

#[tokio::test]
async fn stops_on_the_byte_ceiling_without_carrying_what_it_read_past_it() {
    let (slice, mock) = Slice::of(&SIX, 100, 900).read().await;
    assert!(slice.patch.len() > MAX_DIFF_SLICE_BYTES);
    assert_eq!(patched_paths(&slice.patch), ["a.ts", "b.ts"]);
    assert_eq!(slice.next_cursor.as_deref(), Some("3:2"));
    let read: std::collections::BTreeSet<String> = locked(&mock.items)
        .iter()
        .map(|entry| entry.split_once(':').unwrap().1.to_owned())
        .collect();
    assert!(read.iter().eq(["a.ts", "b.ts", "c.ts", "d.ts"]));
}

#[tokio::test]
async fn stops_once_the_diff_work_one_request_may_do_is_spent() {
    let names: Vec<String> = (0..12).map(|file| format!("file-{file}.ts")).collect();
    let paths: Vec<&str> = names.iter().map(String::as_str).collect();
    let (slice, _) = Slice::of(&paths, MAX_FILE_DIFF_EDITS / 4, 1).read().await;
    assert!(slice.patch.len() < MAX_DIFF_SLICE_BYTES);
    assert_eq!(patched_paths(&slice.patch), paths[..5]);
    assert_eq!(slice.next_cursor.as_deref(), Some("3:5"));
}

#[tokio::test]
async fn carries_a_whole_new_file_and_stops_the_slice_on_what_it_weighed() {
    let paths = ["new.ts", "b.ts", "c.ts", "d.ts"];
    let (slice, _) = Slice {
        created: &["new.ts"],
        ..Slice::of(&paths, 8_000, 30)
    }
    .read()
    .await;
    assert_eq!(patched_paths(&slice.patch), ["new.ts"]);
    assert!(slice.patch.contains("--- /dev/null"));
    assert!(slice.patch.contains("@@ -0,0 +1,8000 @@"));
    assert!(slice.patch.len() > MAX_DIFF_SLICE_BYTES);
    assert_eq!(slice.next_cursor.as_deref(), Some("3:1"));
}

#[tokio::test]
async fn carries_on_from_where_the_last_slice_stopped() {
    let (slice, _) = Slice {
        cursor: Some("3:2"),
        ..Slice::of(&SIX, 100, 900)
    }
    .read()
    .await;
    assert_eq!(patched_paths(&slice.patch), ["c.ts", "d.ts"]);
    assert_eq!(slice.next_cursor.as_deref(), Some("3:4"));
}

#[tokio::test]
async fn keeps_the_pull_request_being_read_not_the_one_looked_up_first() {
    const HOT: i64 = 7;
    let (api, mock) = provider(Mock {
        item: Some(Box::new(|_| (0, Ok(item(side("new", 2, 4)))))),
        ..mock(listed(&["a.ts"]))
    });
    let input = repository();
    api.get_diff(&input, HOT, None).await.unwrap();
    for filled in 0..LOCATION_CACHE_CAPACITY as i64 {
        api.get_diff(&input, HOT + 1 + filled, None).await.unwrap();
        api.get_diff(&input, HOT, None).await.unwrap();
    }
    assert_eq!(locked(&mock.pull_reads)[&HOT], 1);
}
