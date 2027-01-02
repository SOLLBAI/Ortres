#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::io::{Cursor, Read as _, Write as _};
use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

use super::super::PullRequestListState;
use super::*;
use crate::forge::source_control_azure_devops::server_azure_dev_ops_cli::normalize_default_branch::{
    RunProcess, azure_cli_invocation,
};
use crate::server_pull_request_provider::ProviderListCursor;
use crate::server_pull_request_provider::provider_diff_file_contents::PullRequestAction;
use crate::server_source_control_host::SourceControlProcessInput;

const VCS_DEFAULT_MAX_OUTPUT_BYTES: usize = 1_000_000;

type Answer = Result<SourceControlProcessOutput, Value>;
type Calls = Arc<Mutex<Vec<SourceControlProcessInput>>>;

fn output(stdout: impl ToString) -> Answer {
    Ok(SourceControlProcessOutput {
        exit_code: json!(0),
        stdout: stdout.to_string(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
        stdout_invalid_utf8: None,
        stderr_invalid_utf8: None,
    })
}

fn truncated(stdout: &str) -> Answer {
    output(stdout).map(|output| SourceControlProcessOutput {
        stdout_truncated: true,
        ..output
    })
}

/// The answer cut at the call's own output limit.
fn output_within(max_output_bytes: Option<usize>, response: &str) -> Answer {
    let ceiling = max_output_bytes.unwrap_or(VCS_DEFAULT_MAX_OUTPUT_BYTES);
    if ceiling >= response.len() {
        output(response)
    } else {
        truncated(&response[..ceiling])
    }
}

fn not_logged_in() -> Answer {
    Err(json!({ "_tag": "VcsProcessExitError", "failureKind": "authentication" }))
}

/// `az` answering each call; the checkout has no remotes, so `--detect true` is left to it.
fn answering(
    answer: impl Fn(&SourceControlProcessInput) -> Answer + Send + Sync + 'static,
) -> (impl AzureDevOpsPullRequestCli, Calls) {
    let calls = Calls::default();
    let seen = Arc::clone(&calls);
    let run: RunProcess = Arc::new(move |input| {
        let answer = if input.command == "git" {
            output("")
        } else {
            let answer = answer(&input);
            seen.lock().unwrap().push(input);
            answer
        };
        Box::pin(async move { answer })
    });
    let invocation = azure_cli_invocation("linux", &HashMap::new(), &|_, _, _| None, &|_| None);
    (make(Arc::new(AzureDevOpsCli::make(run, invocation))), calls)
}

fn cli(answers: Vec<Answer>) -> (impl AzureDevOpsPullRequestCli, Calls) {
    let answers = Mutex::new(answers.into_iter());
    answering(move |_| answers.lock().unwrap().next().expect("an unexpected call"))
}

fn args_of(calls: &Calls, index: usize) -> Vec<String> {
    calls.lock().unwrap()[index].args.clone()
}

fn has(args: &[String], value: &str) -> bool {
    args.iter().any(|arg| arg == value)
}

fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
    let index = args.iter().position(|arg| arg == flag).unwrap();
    &args[index + 1]
}

fn cwd() -> String {
    "/w".to_string()
}

fn pull_request_row() -> Value {
    json!({
        "pullRequestId": 42,
        "title": "Add the page",
        "status": "active",
        "sourceRefName": "refs/heads/feat/page",
        "targetRefName": "refs/heads/main",
        "creationDate": "2026-07-01T00:00:00Z",
        "url": "https://dev.azure.com/acme/_apis/git/repositories/web/pullRequests/42",
        "repository": { "name": "web", "project": { "name": "platform" } },
    })
}

fn pull_request_rows(count: usize, first_number: usize) -> Vec<Value> {
    (first_number..first_number + count)
        .map(|number| {
            let mut row = pull_request_row();
            row["pullRequestId"] = json!(number);
            row["title"] = json!(format!("Pull request {number}"));
            row["url"] = json!(format!(
                "https://dev.azure.com/acme/_apis/git/repositories/web/pullRequests/{number}"
            ));
            row
        })
        .collect()
}

fn listing(state: PullRequestListState, limit: usize) -> ListPullRequestsInput {
    ListPullRequestsInput {
        cwd: cwd(),
        repository: "web".to_string(),
        state,
        involvement: PullRequestInvolvement::All,
        viewer: "bilal@acme.dev".to_string(),
        limit,
        author: None,
        cursor: None,
    }
}

fn location() -> AzureDevOpsRepositoryLocation {
    AzureDevOpsRepositoryLocation {
        project: "platform".to_string(),
        repository: "web".to_string(),
    }
}

fn located() -> LocatedPullRequestInput {
    LocatedPullRequestInput {
        cwd: cwd(),
        location: location(),
        number: 42,
    }
}

#[tokio::test]
async fn reads_an_azure_pull_request_page_larger_than_the_default_output_limit() {
    let mut rows = pull_request_rows(100, 1);
    for row in &mut rows {
        row["description"] = json!("x".repeat(10_000));
    }
    let response = json!(rows).to_string();
    assert!(response.len() > VCS_DEFAULT_MAX_OUTPUT_BYTES);
    let (cli, _) = answering(move |input| output_within(input.max_output_bytes, &response));
    let batch = cli
        .list_pull_requests(listing(PullRequestListState::Merged, 99))
        .await
        .unwrap();
    assert_eq!(batch.items.len(), 99);
    assert!(batch.truncated);
}

#[tokio::test]
async fn steps_over_what_it_has_already_handed_over() {
    let (cli, calls) = cli(vec![output(json!(pull_request_rows(3, 1)))]);
    cli.list_pull_requests(ListPullRequestsInput {
        cursor: Some(ProviderListCursor {
            updated_before: "2026-07-02T00:00:00Z".to_string(),
            delivered: 20,
            seen_at: None,
            resume_after: None,
        }),
        ..listing(PullRequestListState::Open, 10)
    })
    .await
    .unwrap();
    let args = args_of(&calls, 0);
    assert_eq!(after(&args, "--skip"), "20");
    assert!(!has(&args, "2026-07-02T00:00:00Z"));
}

#[tokio::test]
async fn asks_azure_for_the_authors_pull_requests_by_creator() {
    let (cli, calls) = cli(vec![output(json!(pull_request_rows(1, 1)))]);
    cli.list_pull_requests(ListPullRequestsInput {
        involvement: PullRequestInvolvement::Reviewing,
        author: Some("ana@acme.dev".to_string()),
        ..listing(PullRequestListState::Open, 10)
    })
    .await
    .unwrap();
    let args = args_of(&calls, 0);
    assert_eq!(after(&args, "--creator"), "ana@acme.dev");
    assert_eq!(after(&args, "--reviewer"), "bilal@acme.dev");
}

#[tokio::test]
async fn advances_by_malformed_raw_rows_and_keeps_reading_until_the_page_is_full() {
    let (cli, calls) = cli(vec![
        output(json!([
            { "pullRequestId": "malformed" },
            pull_request_rows(1, 1)[0],
            { "pullRequestId": "also malformed" },
        ])),
        output(json!(pull_request_rows(2, 2))),
    ]);
    let batch = cli
        .list_pull_requests(listing(PullRequestListState::Open, 2))
        .await
        .unwrap();
    let numbers: Vec<_> = batch.items.iter().map(|item| item.number).collect();
    assert_eq!(numbers, [1, 2]);
    assert!(batch.truncated);
    assert_eq!(batch.cursor_advance, 4);
    let second = args_of(&calls, 1);
    assert_eq!(after(&second, "--skip"), "3");
    assert_eq!(after(&second, "--top"), "2");
}

#[tokio::test]
async fn reads_the_signed_in_account_which_az_reports_as_a_bare_value() {
    let account = json!({ "name": "bilal@acme.dev", "type": "user" });
    let (cli, calls) = cli(vec![output(account)]);
    assert_eq!(cli.get_viewer(cwd()).await.unwrap(), "bilal@acme.dev");
    assert_eq!(
        args_of(&calls, 0),
        [
            "account",
            "show",
            "--query",
            "user",
            "--only-show-errors",
            "--output",
            "json"
        ]
    );
}

#[tokio::test]
async fn names_a_token_sign_in_by_the_viewers_own_pull_request() {
    let mut own = pull_request_row();
    own["createdBy"] = json!({ "uniqueName": "bilal@acme.dev" });
    let (cli, calls) = cli(vec![
        not_logged_in(),
        output(json!([own])),
        output(""),
        output("[]"),
    ]);
    assert_eq!(cli.get_viewer(cwd()).await.unwrap(), "bilal@acme.dev");
    let args = args_of(&calls, 1);
    assert_eq!(after(&args, "--creator"), "me");
    assert_eq!(after(&args, "--top"), "1");
    let error = cli.get_viewer(cwd()).await.unwrap_err();
    assert_eq!(error.tag(), "AzureDevOpsViewerUnavailableError");
}

#[tokio::test]
async fn fails_when_no_sign_in_can_read_pull_requests() {
    let (cli, _) = answering(|_| not_logged_in());
    let error = cli.get_viewer(cwd()).await.unwrap_err();
    assert_eq!(error.tag(), "AzureDevOpsCliAuthenticationError");
}

#[tokio::test]
async fn does_not_look_for_a_viewer_without_the_cli() {
    let missing = json!({
        "_tag": "VcsProcessSpawnError",
        "cause": { "_tag": "PlatformError", "reason": { "_tag": "NotFound" } },
    });
    let (cli, calls) = cli(vec![Err(missing)]);
    let error = cli.get_viewer(cwd()).await.unwrap_err();
    assert_eq!(error.tag(), "AzureDevOpsCliUnavailableError");
    assert_eq!(calls.lock().unwrap().len(), 1);
}

fn policy_row(name: &str, status: &str) -> Value {
    json!({
        "status": status,
        "configuration": {
            "url": "https://dev.azure.com/acme/platform/_apis/policy/configurations/54",
            "isBlocking": true,
            "type": { "id": "0609b952-1397-4640-95ec-e00a01b2c241" },
            "settings": { "displayName": name },
        },
    })
}

#[tokio::test]
async fn follows_every_page_of_policies_and_puts_failures_first() {
    let (cli, calls) = cli(vec![
        output(json!(vec![policy_row("Lint", "approved"); 100])),
        output(json!([policy_row("Tests", "rejected")])),
    ]);
    let checks = cli.list_policy_checks(cwd(), 42, false).await.unwrap();
    assert_eq!(
        args_of(&calls, 1)[..12],
        [
            "repos", "pr", "policy", "list", "--detect", "true", "--id", "42", "--top", "100",
            "--skip", "100",
        ]
    );
    assert_eq!(checks.checks.len(), 101);
    assert_eq!(checks.checks[0].name, "Tests");
}

#[tokio::test]
async fn fails_rather_than_report_a_cut_off_or_unreadable_policy_page_as_complete() {
    for result in [truncated("[]"), output(json!([{ "status": 7 }]))] {
        let (cli, _) = cli(vec![result]);
        let error = cli.list_policy_checks(cwd(), 42, false).await.unwrap_err();
        assert_eq!(error.tag(), "AzureDevOpsPullRequestReadError");
    }
}

#[tokio::test]
async fn sends_a_description_that_starts_with_a_dash_as_one_value() {
    let (cli, calls) = answering(|_| output("{}"));
    cli.update_pull_request(UpdatePullRequestInput {
        cwd: cwd(),
        number: 42,
        title: None,
        body: Some("- rewrote the page\n- kept the rest".to_string()),
    })
    .await
    .unwrap();
    assert!(has(
        &args_of(&calls, 0),
        "--description=- rewrote the page\n- kept the rest"
    ));
}

#[tokio::test]
async fn sends_a_title_or_description_that_looks_like_a_path_as_text() {
    let (cli, calls) = answering(|_| output("{}"));
    cli.update_pull_request(UpdatePullRequestInput {
        cwd: cwd(),
        number: 42,
        title: Some("@notes.txt".to_string()),
        body: Some("@notes.txt".to_string()),
    })
    .await
    .unwrap();
    // az reads a file for an argument that starts with `@`, or whose text after the first `=` does.
    for arg in args_of(&calls, 0) {
        let value = arg.split_once('=').map_or(arg.as_str(), |(_, value)| value);
        assert_ne!(value, "@notes.txt");
    }
    // Each `@` value goes over stdin, which reaches az wherever it runs; one per call.
    let calls = calls.lock().unwrap();
    let stdin: Vec<_> = calls.iter().map(|call| call.stdin.as_deref()).collect();
    assert_eq!(stdin, [Some("@notes.txt"), Some("@notes.txt")]);
}

fn change_entries(count: usize) -> Vec<Value> {
    let commit = "c".repeat(40);
    (0..count)
        .map(|index| {
            let path = format!(
                "/apps/server/src/generated/module-{index}/persisted-projection-{index}.ts"
            );
            json!({
                "changeType": "edit",
                "item": {
                    "path": path,
                    "objectId": "a".repeat(40),
                    "originalObjectId": "b".repeat(40),
                    "commitId": commit,
                    "gitObjectType": "blob",
                    "url": format!("https://dev.azure.com/acme/platform/_apis/git/repositories/6f9c9b7f-0000-0000-0000-000000000000/items{path}?versionType=Commit&version={commit}"),
                },
            })
        })
        .collect()
}

#[tokio::test]
async fn reads_a_full_page_of_change_entries() {
    let response = json!({ "changeEntries": change_entries(2_000) }).to_string();
    assert!(response.len() > VCS_DEFAULT_MAX_OUTPUT_BYTES);
    let (cli, _) = answering(move |input| output_within(input.max_output_bytes, &response));
    let page = cli.list_iteration_changes(located(), 1).await.unwrap();
    assert_eq!(page.changes.len(), 2_000);
    assert!(!page.truncated);
}

fn changed(paths: &[&str], next_skip: usize) -> Answer {
    let entries: Vec<Value> = paths
        .iter()
        .map(|path| json!({ "changeType": "edit", "item": { "path": path, "objectId": "8f80" } }))
        .collect();
    output(json!({ "changeEntries": entries, "nextSkip": next_skip }))
}

/// The three below are the reads behind `getFileRevisions`, whose own cases need the provider.
#[tokio::test]
async fn gives_up_following_changes_past_the_entry_limit() {
    let (cli, calls) = cli(vec![
        changed(&["/a.ts"], 5_000),
        changed(&["/b.ts"], 10_000),
    ]);
    let page = cli.list_iteration_changes(located(), 2).await.unwrap();
    let args = args_of(&calls, 1);
    assert!(has(&args, "$skip=5000"));
    assert!(has(&args, "iterationId=2"));
    let paths: Vec<_> = page.changes.iter().map(|it| it.path.as_str()).collect();
    assert_eq!(paths, ["a.ts", "b.ts"]);
    assert!(page.truncated);
}

#[tokio::test]
async fn stops_following_changes_by_what_azure_counts() {
    let (cli, calls) = answering(|input| {
        let skip = input.args.iter().find_map(|arg| arg.strip_prefix("$skip="));
        let from: usize = skip.unwrap().parse().unwrap();
        output(json!({
            "changeEntries": [{ "changeType": "add", "item": { "path": "/src", "isFolder": true } }],
            "nextSkip": from + 2_000,
        }))
    });
    let page = cli.list_iteration_changes(located(), 1).await.unwrap();
    assert_eq!(calls.lock().unwrap().len(), 5);
    assert!(page.changes.is_empty());
    assert!(page.truncated);
}

#[tokio::test]
async fn stops_following_changes_when_a_page_does_not_move_the_cursor_on() {
    let (cli, calls) = cli(vec![changed(&["/a.ts"], 2_000), changed(&["/b.ts"], 2_000)]);
    let page = cli.list_iteration_changes(located(), 1).await.unwrap();
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert_eq!(page.changes.len(), 2);
    assert!(page.truncated);
}

fn item(path: &str) -> ReadItemContentInput {
    ReadItemContentInput {
        cwd: cwd(),
        location: location(),
        path: path.to_string(),
        commit: "a".repeat(40),
    }
}

#[tokio::test]
async fn reads_a_file_whose_json_envelope_is_past_the_default_output_limit() {
    let file = "const value = 1;\n".repeat(57_000);
    let response = json!({ "content": file }).to_string();
    assert!(file.len() < VCS_DEFAULT_MAX_OUTPUT_BYTES);
    assert!(response.len() > VCS_DEFAULT_MAX_OUTPUT_BYTES);
    let (cli, _) = answering(move |input| output_within(input.max_output_bytes, &response));
    let read = cli.read_item_content(item("src/generated/schema.ts")).await;
    let read = read.unwrap();
    assert!(read.contents == file);
    assert!(!read.is_binary);
}

/// `data` as a zip entry holds it.
fn compressed(data: &[u8], method: CompressionMethod) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(method);
    writer.start_file("entry", options).unwrap();
    writer.write_all(data).unwrap();
    let mut archive = zip::ZipArchive::new(writer.finish().unwrap()).unwrap();
    let mut body = Vec::new();
    let mut entry = archive.by_index_raw(0).unwrap();
    entry.read_to_end(&mut body).unwrap();
    body
}

/// Little-endian fields, each a value and its width in bytes.
fn record(fields: &[(usize, usize)]) -> Vec<u8> {
    let bytes = |(value, width): &(usize, usize)| (*value as u64).to_le_bytes()[..*width].to_vec();
    fields.iter().flat_map(bytes).collect()
}

/// Entries as Azure streams them: data descriptors, with sizes only in the central directory.
fn streamed_zip(entries: &[(String, Vec<u8>, CompressionMethod)]) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut directory = Vec::new();
    for (name, data, method) in entries {
        let body = compressed(data, *method);
        let offset = archive.len();
        let code = if *method == CompressionMethod::Stored {
            0
        } else {
            8
        };
        let name = name.as_bytes();
        let (packed, size) = (body.len(), data.len());
        archive.extend(record(&[
            (0x0403_4b50, 4),
            (0, 2),
            (8, 2),
            (code, 2),
            (0, 8),
            (0, 8),
            (name.len(), 2),
            (0, 2),
        ]));
        archive.extend(name);
        archive.extend(body);
        archive.extend(record(&[(0x0807_4b50, 4), (0, 4), (packed, 4), (size, 4)]));
        directory.extend(record(&[
            (0x0201_4b50, 4),
            (0, 4),
            (8, 2),
            (code, 2),
            (0, 8),
            (packed, 4),
            (size, 4),
            (name.len(), 2),
            (0, 4),
            (0, 8),
            (offset, 4),
        ]));
        directory.extend(name);
    }
    let end = record(&[
        (0x0605_4b50, 4),
        (0, 4),
        (entries.len(), 2),
        (entries.len(), 2),
        (directory.len(), 4),
        (archive.len(), 4),
        (0, 2),
    ]);
    [archive, directory, end].concat()
}

fn id(digit: &str) -> String {
    digit.repeat(40)
}

fn blobs_input(object_ids: Vec<String>) -> ReadBlobsInput {
    ReadBlobsInput {
        cwd: cwd(),
        location: location(),
        object_ids,
    }
}

#[tokio::test]
async fn reads_a_batch_of_files_from_one_blobs_zip() {
    let deflated = CompressionMethod::Deflated;
    let zip = streamed_zip(&[
        (id("a"), b"plain text\n".to_vec(), deflated),
        (id("b"), "\u{feff}café ✓\n".as_bytes().to_vec(), deflated),
        (id("c"), vec![0x89, 0x50, 0x00, 0x01], deflated),
        // Windows-1252 "café" and UTF-16: Azure decodes these itself.
        (id("d"), vec![0x63, 0x61, 0x66, 0xe9], deflated),
        (id("e"), vec![0xff, 0xfe, 0x68, 0x00], deflated),
        (id("f"), b"stored\n".to_vec(), CompressionMethod::Stored),
        (id("9"), b"never asked for\n".to_vec(), deflated),
    ]);
    let sent = Arc::new(Mutex::new(String::new()));
    let recorded = Arc::clone(&sent);
    let (cli, calls) = answering(move |input| {
        let request = after(&input.args, "--in-file");
        *recorded.lock().unwrap() = std::fs::read_to_string(request).unwrap();
        std::fs::write(after(&input.args, "--out-file"), &zip).unwrap();
        output("")
    });
    let mut asked: Vec<String> = ["A", "b", "C", "d", "e", "f", "a"].map(id).to_vec();
    asked.push("../etc".to_string());
    let blobs = cli.read_blobs(blobs_input(asked)).await.unwrap();

    let sent: Value = serde_json::from_str(&sent.lock().unwrap()).unwrap();
    assert_eq!(sent, json!(["A", "b", "C", "d", "e", "f"].map(id)));
    let args = args_of(&calls, 0);
    for value in ["blobs", "POST", "application/zip", "project=platform"] {
        assert!(has(&args, value), "{value}");
    }
    let expected = [
        ("a", "plain text\n", false),
        ("b", "café ✓\n", false),
        ("c", "", true),
        ("f", "stored\n", false),
    ]
    .map(|(digit, contents, is_binary)| {
        let contents = contents.to_string();
        (
            id(digit),
            AzureDevOpsItemContent {
                contents,
                is_binary,
            },
        )
    });
    assert_eq!(blobs, IndexMap::from(expected));
}

#[tokio::test]
async fn leaves_blobs_past_the_batchs_total_size_to_per_file_reads() {
    let ids = ["1", "2", "3", "4", "5", "6"].map(id);
    // Compresses to a few KiB each, so only the inflated total can bound memory.
    let entries = ids.clone().map(|name| {
        (
            name,
            vec![0x61; 3 * 1024 * 1024],
            CompressionMethod::Deflated,
        )
    });
    let zip = streamed_zip(&entries);
    let (cli, _) = answering(move |input| {
        std::fs::write(after(&input.args, "--out-file"), &zip).unwrap();
        output("")
    });
    let blobs = cli.read_blobs(blobs_input(ids.to_vec())).await.unwrap();
    assert!(blobs.keys().eq(&ids[..5]));
}

#[tokio::test]
async fn an_archive_that_is_missing_or_unreadable_fails_and_no_ids_ask_for_nothing() {
    let (missing, _) = answering(|_| output(""));
    let (broken, _) = answering(|input| {
        std::fs::write(after(&input.args, "--out-file"), "not a zip").unwrap();
        output("")
    });
    let missing = missing.read_blobs(blobs_input(vec![id("a")])).await;
    let broken = broken.read_blobs(blobs_input(vec![id("a")])).await;
    for result in [missing, broken] {
        assert_eq!(result.unwrap_err().tag(), "AzureDevOpsPullRequestReadError");
    }
    let (unused, _) = cli(Vec::new());
    let none = unused.read_blobs(blobs_input(vec!["../etc".to_string()]));
    assert!(none.await.unwrap().is_empty());
}

#[tokio::test]
async fn escapes_characters_in_a_file_path_that_would_cut_the_query_string() {
    let (cli, calls) = cli(vec![output(json!({ "content": "x" }))]);
    cli.read_item_content(item("docs/C#/a&b.md")).await.unwrap();
    assert!(has(&args_of(&calls, 0), "path=%2Fdocs%2FC%23%2Fa%26b.md"));
}

#[tokio::test]
async fn reports_a_pull_request_it_cannot_place_as_its_own_outcome() {
    let (cli, _) = cli(vec![output(json!({
        "pullRequestId": 42,
        "title": "Add the page",
        "sourceRefName": "refs/heads/feat/page",
        "targetRefName": "refs/heads/main",
        "creationDate": "2026-07-01T00:00:00Z",
    }))]);
    let error = cli.get_pull_request(cwd(), 42).await.unwrap_err();
    assert_eq!(error.tag(), "AzureDevOpsPullRequestIncompleteError");
}

fn reviewers(name: &str, requested: bool) -> SetPullRequestReviewersInput {
    SetPullRequestReviewersInput {
        cwd: cwd(),
        number: 42,
        reviewers: vec![name.to_string()],
        requested,
    }
}

#[tokio::test]
async fn refuses_a_reviewer_az_would_read_as_a_flag_before_running_anything() {
    let (cli, calls) = cli(Vec::new());
    for name in ["--query", " "] {
        let error = cli
            .set_pull_request_reviewers(reviewers(name, true))
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "AzureDevOpsReviewerNameError");
    }
    assert!(calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn adds_and_removes_reviewers() {
    let (cli, calls) = answering(|_| output("[]"));
    for (requested, change) in [(true, "add"), (false, "remove")] {
        cli.set_pull_request_reviewers(reviewers("ana@acme.dev", requested))
            .await
            .unwrap();
        let args = calls.lock().unwrap().pop().unwrap().args;
        assert_eq!(args[..4], ["repos", "pr", "reviewer", change]);
        assert_eq!(after(&args, "--reviewers"), "ana@acme.dev");
    }
}

#[tokio::test]
async fn an_action_answers_with_the_pull_request_it_left_when_az_prints_one() {
    let (cli, calls) = cli(vec![output(pull_request_row()), output("")]);
    let close = || RunPullRequestActionInput {
        cwd: cwd(),
        number: 42,
        action: PullRequestAction::Close,
        merge_method: None,
    };
    let left = cli.run_pull_request_action(close()).await.unwrap();
    assert_eq!(left.map(|it| it.number), Some(42));
    assert_eq!(after(&args_of(&calls, 0), "--status"), "abandoned");
    assert_eq!(cli.run_pull_request_action(close()).await, Ok(None));
}

#[tokio::test]
async fn reads_threads_labels_and_iterations_by_their_pull_request_route() {
    let (cli, calls) = cli(vec![
        output(json!({ "value": [] })),
        output(json!({ "count": 1, "value": [{ "id": "4f1c", "name": "release-1.0" }] })),
        output(json!({
            "value": [{
                "id": 2,
                "sourceRefCommit": { "commitId": "c".repeat(40) },
                "commonRefCommit": { "commitId": "b".repeat(40) },
            }],
        })),
    ]);
    assert!(cli.list_threads(located()).await.unwrap().is_empty());
    let labels = cli.list_labels(located()).await.unwrap();
    assert_eq!(labels[0].name, "release-1.0");
    let iterations = cli.list_iterations(located()).await.unwrap();
    assert_eq!(iterations[0].head_commit, "c".repeat(40));
    for (index, resource) in [
        "pullRequestThreads",
        "pullRequestLabels",
        "pullRequestIterations",
    ]
    .into_iter()
    .enumerate()
    {
        let args = args_of(&calls, index);
        assert_eq!(after(&args, "--resource"), resource);
        assert_eq!(after(&args, "--api-version"), "7.1");
        assert!(has(&args, "repositoryId=web"));
        assert!(has(&args, "pullRequestId=42"));
        assert!(!has(&args, "--query-parameters"));
    }
}

// The cases that go through `AzureDevOpsPullRequestProvider.make`.

use super::super::provider::AzureDevOpsPullRequestProvider;
use crate::server_pull_request_provider::ProviderDiffSlice;
use crate::server_pull_request_provider::provider_diff_file_contents::ProviderRepositoryRef;

fn hosted(answers: Vec<Answer>) -> (AzureDevOpsPullRequestProvider, Calls) {
    let (cli, calls) = cli(answers);
    (AzureDevOpsPullRequestProvider::make(Arc::new(cli)), calls)
}

fn web(repository: &str) -> ProviderRepositoryRef {
    ProviderRepositoryRef {
        cwd: cwd(),
        repository: repository.to_string(),
        host: "dev.azure.com".to_string(),
    }
}

/// Iterations numbered from 1, each on the given source commit.
fn iterations(heads: &[&str]) -> Answer {
    let value: Vec<Value> = heads
        .iter()
        .enumerate()
        .map(|(index, head)| {
            json!({
                "id": index + 1,
                "sourceRefCommit": { "commitId": head.repeat(40) },
                "commonRefCommit": { "commitId": "b".repeat(40) },
            })
        })
        .collect();
    output(json!({ "value": value }))
}

fn entries(rows: &[(&str, &str, &str)]) -> Vec<Value> {
    rows.iter()
        .map(|(kind, path, object_id)| {
            json!({ "changeType": kind, "item": { "path": path, "objectId": object_id } })
        })
        .collect()
}

fn change_page(rows: Vec<Value>, next_skip: Option<usize>) -> Answer {
    let mut page = json!({ "changeEntries": rows });
    if let Some(next_skip) = next_skip {
        page["nextSkip"] = json!(next_skip);
    }
    output(page)
}

async fn revisions(api: &AzureDevOpsPullRequestProvider, paths: &[&str]) -> Vec<(String, String)> {
    let paths: Vec<String> = paths.iter().map(|path| (*path).to_string()).collect();
    api.get_file_revisions(&web("web"), 42, &paths)
        .await
        .unwrap()
        .revisions
        .into_iter()
        .collect()
}

fn pairs(rows: &[(&str, &str)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(path, revision)| (path.to_string(), revision.to_string()))
        .collect()
}

async fn slice(api: &AzureDevOpsPullRequestProvider) -> ProviderDiffSlice {
    api.get_diff(&web("web"), 42, None).await.unwrap()
}

#[tokio::test]
async fn reports_the_latest_pushed_source_commit_even_while_the_trial_merge_is_stale() {
    let mut row = pull_request_row();
    row["lastMergeSourceCommit"] = json!({ "commitId": "a".repeat(40) });
    let heads = json!({ "value": [
        {
            "id": 2,
            "sourceRefCommit": { "commitId": "c".repeat(40) },
            "commonRefCommit": { "commitId": "b".repeat(40) },
        },
        {
            "id": 1,
            "sourceRefCommit": { "commitId": "a".repeat(40) },
            "commonRefCommit": { "commitId": "b".repeat(40) },
        },
    ] });
    let (api, calls) = hosted(vec![
        output(row),
        output(heads),
        change_page(Vec::new(), None),
        output("[]"),
        output(json!({ "count": 1, "value": [{ "id": "4f1c", "name": "release-1.0" }] })),
    ]);
    let detail = api
        .get_change_request(&web("platform/web"), 42)
        .await
        .unwrap();
    assert_eq!(detail.head_sha, Some("c".repeat(40)));
    assert!(has(&args_of(&calls, 2), "iterationId=2"));
    assert!(has(&args_of(&calls, 4), "pullRequestLabels"));
    assert_eq!(
        serde_json::to_value(&detail.labels).unwrap(),
        json!([{ "name": "release-1.0", "color": null }])
    );
    assert_eq!(calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn names_the_heads_blob_as_what_a_cleared_file_was_cleared_at() {
    let (api, calls) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a", "c"]),
        change_page(
            entries(&[("edit", "/README.md", "8f80"), ("add", "/DEMO.md", "0ca4")]),
            None,
        ),
    ]);
    let answer = revisions(&api, &["README.md"]).await;
    assert!(has(&args_of(&calls, 2), "iterationId=2"));
    assert_eq!(answer, pairs(&[("README.md", "8f80")]));
}

#[tokio::test]
async fn answers_for_a_marked_file_no_longer_changed_as_the_empty_version() {
    let (api, _) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(Vec::new(), None),
    ]);
    assert_eq!(
        revisions(&api, &["GONE.md"]).await,
        pairs(&[("GONE.md", "")])
    );
}

#[tokio::test]
async fn says_nothing_about_the_files_past_the_end_of_a_change_it_gave_up_following() {
    let page = |from: usize| {
        (from..from + 5_000)
            .map(|at| {
                json!({
                    "changeType": "edit",
                    "item": { "path": format!("/src/f{at}.ts"), "objectId": format!("blob-{at}") },
                })
            })
            .collect()
    };
    let (api, calls) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(page(0), Some(5_000)),
        change_page(page(5_000), Some(10_000)),
    ]);
    let answer = revisions(&api, &["src/f1.ts", "src/f5001.ts", "src/past-the-cut.ts"]).await;
    assert!(has(&args_of(&calls, 3), "$skip=5000"));
    assert_eq!(
        answer,
        pairs(&[("src/f1.ts", "blob-1"), ("src/f5001.ts", "blob-5001")])
    );
}

#[tokio::test]
async fn stops_following_pages_by_what_azure_counts_not_by_what_survives_decoding() {
    let (cli, calls) = answering(|input| {
        let joined = input.args.join(" ");
        if joined.contains("repos pr show") {
            return output(pull_request_row());
        }
        if joined.contains("pullRequestIterations ") {
            return iterations(&["a"]);
        }
        let from: usize = input
            .args
            .iter()
            .find_map(|arg| arg.strip_prefix("$skip="))
            .map_or(0, |skip| skip.parse().unwrap());
        let folder = json!({ "changeType": "add", "item": { "path": "/src", "isFolder": true } });
        change_page(vec![folder], Some(from + 2_000))
    });
    let api = AzureDevOpsPullRequestProvider::make(Arc::new(cli));
    let answer = revisions(&api, &["src/page.ts"]).await;
    assert_eq!(calls.lock().unwrap().len(), 7);
    assert!(answer.is_empty());
}

fn command_failed(cause: &str) -> Answer {
    Err(json!({ "_tag": "VcsProcessExitError", "detail": cause }))
}

#[tokio::test]
async fn leaves_one_file_the_host_would_not_hand_over_listed_without_its_hunks() {
    let (api, _) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(
            entries(&[("add", "/huge.bin", "8f80"), ("add", "/DEMO.md", "0ca4")]),
            None,
        ),
        command_failed("the blob is past what the route will carry"),
        output(json!({ "content": "hello\n" })),
    ]);
    let slice = slice(&api).await;
    assert!(slice.truncated);
    assert!(slice.patch.contains("diff --git a/huge.bin b/huge.bin"));
    assert!(slice.patch.contains("+hello"));
}

#[tokio::test]
async fn fails_the_whole_read_when_it_is_the_connection_that_would_not_answer() {
    let (api, _) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(entries(&[("add", "/DEMO.md", "0ca4")]), None),
        Err(json!({ "_tag": "VcsProcessExitError", "failureKind": "rate-limited" })),
    ]);
    let error = api.get_diff(&web("web"), 42, None).await.unwrap_err();
    assert_eq!(error.reason, "rate-limited");
}

#[tokio::test]
async fn takes_azures_own_word_on_a_file_it_will_not_spell_out() {
    let (api, calls) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(entries(&[("add", "/logo.png", "8f80")]), None),
        output(json!({ "content": "iVBORw0KGgo=", "contentMetadata": { "isBinary": true } })),
    ]);
    let slice = slice(&api).await;
    assert!(has(&args_of(&calls, 3), "includeContentMetadata=true"));
    assert!(
        slice
            .patch
            .contains("Binary files a/logo.png and b/logo.png differ")
    );
    assert!(slice.truncated);
}

#[tokio::test]
async fn stops_following_pages_when_one_of_them_does_not_move_the_cursor_on() {
    let (api, calls) = hosted(vec![
        output(pull_request_row()),
        iterations(&["a"]),
        change_page(entries(&[("edit", "/a.ts", "8f80")]), Some(2_000)),
        change_page(entries(&[("edit", "/b.ts", "0ca4")]), Some(2_000)),
    ]);
    let answer = revisions(&api, &["a.ts", "b.ts", "unlisted.ts"]).await;
    assert_eq!(calls.lock().unwrap().len(), 4);
    assert_eq!(answer, pairs(&[("a.ts", "8f80"), ("b.ts", "0ca4")]));
}
