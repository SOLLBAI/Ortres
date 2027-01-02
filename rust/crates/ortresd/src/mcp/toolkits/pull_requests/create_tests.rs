//! Over the checkouts and the fake `glab` of `fixtures/golden/git.runStackedAction/publish`.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use ortres_protocol::Exit;
use pretty_assertions::assert_eq;

use super::*;
use crate::project::project_clone_node::test_node::{self, FakeNode};
use crate::project::project_service::test_fixture::{git, temp_directory};
use crate::source_control::source_control_services::tests::services_for;

const REPOS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/golden/git.runStackedAction/publish/repos.sh"
);

struct Fixture {
    _folder: tempfile::TempDir,
    root: String,
    opens: ServerPullRequests,
    node: FakeNode,
}

async fn fixture() -> Fixture {
    let (folder, root) = temp_directory("mcp-create-");
    let built = Command::new("sh").args([REPOS, &root]).status().unwrap();
    assert!(built.success());
    let vcs = Arc::new(VcsState::default());
    let node = test_node::start_on(Arc::clone(vcs.node()), |tag, _| {
        Exit::Success(match tag {
            "vcsWriteLeaseRenew" => json!(true),
            "orchestrationDispatch" => json!({ "ok": null }),
            _ => Value::Null,
        })
    });
    let path = std::env::var("PATH").unwrap();
    let environment = HashMap::from([
        ("PATH".to_owned(), format!("{root}/bin:{path}")),
        ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
    ]);
    let source_control = services_for(Path::new(&root), Arc::clone(vcs.node()), environment).await;
    Fixture {
        _folder: folder,
        root,
        opens: ServerPullRequests {
            vcs,
            git: "git".to_owned(),
            source_control,
        },
        node,
    }
}

impl Fixture {
    fn input(&self, repo: &str) -> NewPullRequest {
        NewPullRequest {
            cwd: format!("{}/repos/{repo}", self.root),
            title: "Given title".to_owned(),
            body: "Given body.".to_owned(),
            base: None,
            draft: false,
            private: false,
        }
    }

    fn git(&self, folder: &str, args: &[&str]) -> String {
        git(format!("{}/{folder}", self.root), args)
            .trim()
            .to_owned()
    }

    async fn refusal(&self, input: &NewPullRequest) -> String {
        match self.opens.open(input).await {
            Err(Stop::Error(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn pushes_the_branch_and_opens_it_with_the_given_text_once() {
    let fixture = fixture().await;
    let input = NewPullRequest {
        base: Some("release".to_owned()),
        ..fixture.input("asked")
    };
    let opened = fixture.opens.open(&input).await.unwrap().pull_request;
    assert_eq!(
        opened,
        OpenedPullRequest {
            created: true,
            url: Some("https://gitlab.com/o/r/-/merge_requests/12".to_owned()),
            number: Some(12),
            base_branch: "release".to_owned(),
            head_branch: "eight".to_owned(),
            title: "Given title".to_owned(),
        }
    );
    assert_eq!(
        fixture.git("remotes/asked.git", &["rev-parse", "refs/heads/eight"]),
        fixture.git("repos/asked", &["rev-parse", "HEAD"])
    );
    let tags: Vec<String> = fixture
        .node
        .asked()
        .into_iter()
        .map(|(tag, _)| tag)
        .collect();
    assert!(tags.iter().any(|tag| tag == INVALIDATE_STATUS));

    let again = fixture.opens.open(&input).await.unwrap().pull_request;
    assert_eq!((again.created, again.number), (false, Some(12)));
    let created = std::fs::read_to_string(format!("{}/created", fixture.root)).unwrap();
    assert_eq!(created, "eight release Given title\nGiven body.\n");
}

#[tokio::test]
async fn words_its_refusals_as_node_does() {
    let fixture = fixture().await;
    assert_eq!(
        fixture.refusal(&fixture.input("detached")).await,
        "Git manager failed in runPrStep: Cannot create a pull request from detached HEAD."
    );
    let hooked = fixture.refusal(&fixture.input("hooked")).await;
    let expected = "Git manager failed in createPullRequest: Could not push topic: ";
    assert!(hooked.starts_with(expected), "{hooked}");

    let private = NewPullRequest {
        private: true,
        ..fixture.input("asked")
    };
    let refused = fixture.refusal(&private).await;
    let expected = "Nothing was pushed. Leave out private to open a public one.";
    assert!(refused.ends_with(expected), "{refused}");
    let pushed = ["for-each-ref", "refs/heads/eight"];
    assert_eq!(fixture.git("remotes/asked.git", &pushed), "");
}

#[tokio::test]
async fn leaves_what_it_cannot_read_to_node_before_it_writes() {
    let fixture = fixture().await;
    let mut input = fixture.input("asked");
    input.cwd = format!("{}/missing", fixture.root);
    let answer = fixture.opens.open(&input).await;
    assert_eq!(answer, Err(Stop::DeferredTool));
}
