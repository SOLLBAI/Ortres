#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Mutex;

use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;

/// What `ProjectStoreV2` fails with when SQLite cannot be read.
fn store_cause() -> Value {
    json!({ "name": "SqlError", "message": "Failed to execute statement" })
}

#[derive(Default)]
struct World {
    fail: bool,
    no_project: bool,
    clone_done: Option<bool>,
    /// Where that clone went, when not into the project's folder.
    cloned_elsewhere: bool,
    issued: Mutex<Vec<IssueAssetUrlInput>>,
}

fn ready<T: Send + 'static>(value: T) -> BoxFuture<'static, T> {
    std::future::ready(value).boxed()
}

impl World {
    fn read<T: Send + 'static>(&self, value: T) -> BoxFuture<'static, Result<T, Value>> {
        ready(if self.fail {
            Err(store_cause())
        } else {
            Ok(value)
        })
    }
}

impl AssetContext for World {
    fn find_active_by_workspace_root<'a>(
        &'a self,
        cwd: &'a str,
    ) -> BoxFuture<'a, Result<Option<ActiveProject>, Value>> {
        self.read((!self.no_project).then(|| ActiveProject {
            project_id: "p".to_owned(),
            workspace_root: cwd.to_owned(),
            favicon_path: Some("logo.png".to_owned()),
        }))
    }

    fn clone_state<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<CloneState>, Value>> {
        let destination = if self.cloned_elsewhere {
            "/elsewhere"
        } else {
            "/repo"
        };
        self.read(self.clone_done.map(|done| CloneState {
            destination_path: destination.to_owned(),
            done,
        }))
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadFolder, Value>> {
        self.read(ThreadFolder {
            project_id: "p".to_owned(),
            worktree_path: (thread_id == "in-worktree").then(|| "/worktree".to_owned()),
        })
    }

    fn get_by_id<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<String>, Value>> {
        self.read((!self.no_project).then(|| "/repo".to_owned()))
    }
}

impl AssetUrls for World {
    fn issue_asset_url<'a>(
        &'a self,
        input: IssueAssetUrlInput,
    ) -> BoxFuture<'a, Result<AssetCreateUrlResult, AssetAccessError>> {
        self.issued.lock().unwrap().push(input);
        ready(Ok(AssetCreateUrlResult {
            relative_url: "/api/assets/token/a.png".to_owned(),
            expires_at: 5,
            source_path: None,
            image_dimensions: None,
            file_revision: None,
        }))
    }
}

async fn asked(world: &World, resource: Value) -> (Option<String>, Option<String>) {
    let resource = read_create_url(&json!({ "resource": resource })).expect("resource");
    create_url(world, world, resource).await.expect("url");
    let input = world.issued.lock().unwrap().pop().expect("issued");
    (input.workspace_root, input.project_favicon_path)
}

#[tokio::test]
async fn resolves_each_resource_against_the_folder_node_uses() {
    let world = World::default();
    let root = |text: &str| Some(text.to_owned());
    let file =
        |thread: &str| json!({ "_tag": "workspace-file", "threadId": thread, "path": "a.png" });
    assert_eq!(asked(&world, file("t")).await, (root("/repo"), None));
    assert_eq!(
        asked(&world, file("in-worktree")).await,
        (root("/worktree"), None)
    );
    let media = |path: &str| json!({ "_tag": "media-file", "threadId": "t", "path": path });
    let absolute = if cfg!(windows) { "C:\\a.png" } else { "/a.png" };
    assert_eq!(asked(&world, media(absolute)).await, (None, None));
    assert_eq!(asked(&world, media("a.png")).await, (root("/repo"), None));
    assert_eq!(
        asked(&world, media("//host/share/a.png")).await,
        (root("/repo"), None)
    );
    let draft = json!({ "_tag": "draft-workspace-file", "cwd": "/draft", "path": "a.png" });
    assert_eq!(asked(&world, draft).await, (root("/draft"), None));
    let favicon = json!({ "_tag": "project-favicon", "cwd": "/repo" });
    assert_eq!(asked(&world, favicon).await, (None, root("logo.png")));
    let attachment = json!({ "_tag": "attachment", "attachmentId": "one" });
    assert_eq!(asked(&world, attachment).await, (None, None));
}

#[tokio::test]
async fn says_where_a_clone_of_the_projects_folder_stands() {
    for (done, expected) in [
        (false, ProjectCheckout::Pending),
        (true, ProjectCheckout::Cloned),
    ] {
        let world = World {
            clone_done: Some(done),
            ..World::default()
        };
        let resource = json!({ "resource": { "_tag": "project-favicon", "cwd": "/repo" } });
        let resource = read_create_url(&resource).expect("resource");
        create_url(&world, &world, resource).await.expect("url");
        let input = world.issued.lock().unwrap().pop().expect("issued");
        assert_eq!(input.project_checkout, Some(expected));
    }
}

#[tokio::test]
async fn a_clone_into_another_folder_says_nothing_about_this_project() {
    let world = World {
        clone_done: Some(false),
        cloned_elsewhere: true,
        ..World::default()
    };
    let resource = json!({ "resource": { "_tag": "project-favicon", "cwd": "/repo" } });
    let resource = read_create_url(&resource).expect("resource");
    create_url(&world, &world, resource).await.expect("url");
    let input = world.issued.lock().unwrap().pop().expect("issued");
    assert_eq!(input.project_checkout, None);
}

#[tokio::test]
async fn refuses_with_the_resource_and_the_cause() {
    let resource = json!({ "_tag": "workspace-file", "threadId": "t", "path": "a.png" });
    let refused = async |world: World| {
        let decoded = read_create_url(&json!({ "resource": resource })).expect("resource");
        match create_url(&world, &world, decoded).await {
            Err(Failure::Fail(error)) => error.to_string(),
            other => panic!("{other:?}"),
        }
    };
    let unread = World {
        fail: true,
        ..World::default()
    };
    assert_eq!(
        refused(unread).await,
        r#"{"_tag":"AssetWorkspaceContextResolutionError","resource":{"_tag":"workspace-file","threadId":"t","path":"a.png"},"cause":{"name":"SqlError","message":"Failed to execute statement"}}"#
    );
    let empty = World {
        no_project: true,
        ..World::default()
    };
    assert_eq!(
        refused(empty).await,
        r#"{"_tag":"AssetWorkspaceContextNotFoundError","resource":{"_tag":"workspace-file","threadId":"t","path":"a.png"}}"#
    );
}

#[test]
fn asks_for_the_filesystem_scope_only_for_a_resource_that_names_a_file() {
    let scope = |resource: Value| {
        required_scope(&read_create_url(&json!({ "resource": resource })).expect("resource"))
    };
    for named in [
        json!({ "_tag": "workspace-file", "threadId": "t", "path": "a.png" }),
        json!({ "_tag": "media-file", "threadId": "t", "path": "a.png" }),
        json!({ "_tag": "draft-workspace-file", "cwd": "/draft", "path": "a.png" }),
        json!({ "_tag": "native-app-icon", "app": { "_tag": "app-path", "path": "/a.app" } }),
    ] {
        assert_eq!(scope(named), "filesystem:read");
    }
    for other in [
        json!({ "_tag": "attachment", "attachmentId": "one" }),
        json!({ "_tag": "native-app-icon", "app": { "_tag": "app-id", "appId": "a.b" } }),
    ] {
        assert_eq!(scope(other), "orchestration:read");
    }
}
