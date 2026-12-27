use ortres_orchestration::command_output_hub::CommandOutputFrame;
use pretty_assertions::assert_eq;

use super::*;
use crate::assets::attachment_upload::resolve_attachment_path_by_id;
use crate::mcp_apps::mcp_app_snapshot::create_attachment_id;

const FILE_TEXT: [&str; 3] = ["diffStr", "oldStr", "newStr"];

fn list_command() -> Value {
    json!({
        "type": "command_execution",
        "input": "ls /work/src",
        "output": "/work/src/auth.ts\n",
    })
}

fn failed_edit() -> Value {
    json!({
        "type": "file_change",
        "status": "failed",
        "fileName": "src/auth.ts",
        "diffStr": "-const token = 1;\n+const token = 2;\n",
    })
}

fn whole_output() -> [CommandOutputFrame; 1] {
    [CommandOutputFrame::Replace {
        text: "/work/src/auth.ts\n".to_owned(),
        truncated: false,
        running: false,
    }]
}

fn has_file_text(item: &Value) -> bool {
    FILE_TEXT.iter().any(|key| item.get(key).is_some())
}

#[tokio::test]
async fn serves_no_render_for_an_item_outside_the_shared_thread() {
    let world = World::new().await;
    let credential = world.share(THREAD).await;
    let guest = world.join(&credential, "Sam").await;
    let render = world.guests.render(&guest.session, "item:missing").await;
    assert_eq!(refusal(render), "unavailable");
    // The invite itself is not a session.
    let render = world.guests.render(&credential, "item:missing").await;
    assert_eq!(refusal(render), "invalid");
}

#[tokio::test]
async fn gives_the_guest_a_commands_detail_and_output_but_no_file_diffs() {
    let world = World::new().await;
    let credential = world.share(THREAD).await;
    let Joined { session, .. } = world.join(&credential, "Sam").await;
    let guests = &world.guests;
    world.write_item("item:command", list_command()).await;
    let detail = guests.item(&session, "item:command").await.unwrap();
    assert_eq!(detail["item"]["input"], "ls /work/src");
    assert_eq!(detail["item"]["output"], "/work/src/auth.ts\n");

    let edit = json!({
        "type": "file_change",
        "fileName": "src/auth.ts",
        "diffStr": "-const token = 1;\n+const token = 2;\n",
    });
    let write = json!({
        "type": "file_change",
        "fileName": "src/config.ts",
        "oldStr": "",
        "newStr": "export const key = 1;\n",
    });
    for (id, change) in [("item:edit", edit), ("item:write", write)] {
        let file_name = change["fileName"].clone();
        world.write_item(id, change).await;
        let item = guests.item(&session, id).await.unwrap()["item"].take();
        assert_eq!(item["type"], "file_change");
        assert_eq!(item["fileName"], file_name);
        assert!(!has_file_text(&item), "{item}");
    }
    let frames = guests.command_output(&session, "item:command").await;
    assert_eq!(collect(frames.unwrap()).await, whole_output());
    // Only with a session, and only for an item of this thread.
    let refused = guests.item(&credential, "item:command").await;
    assert_eq!(refusal(refused), "invalid");
    let refused = guests.command_output(&credential, "item:command").await;
    assert_eq!(refusal(refused), "invalid");
    let refused = guests.item(&session, "item:elsewhere").await;
    assert_eq!(refusal(refused), "unavailable");
    let refused = guests.command_output(&session, "item:edit").await;
    assert_eq!(refusal(refused), "unavailable");
}

#[tokio::test]
async fn gives_no_guest_an_item_of_another_thread() {
    let (world, _) = World::joined().await;
    world.write_item("item:command", list_command()).await;
    let other = world.share_and_join("thread:other").await;
    let item = world.guests.item(&other.session, "item:command").await;
    assert_eq!(refusal(item), "unavailable");
    let frames = world.guests.command_output(&other.session, "item:command");
    assert_eq!(refusal(frames.await), "unavailable");
}

#[tokio::test]
async fn gives_the_guest_a_failed_edit_without_the_text_it_tried_to_write() {
    let (world, guest) = World::joined().await;
    world.write_item("item:failed-before", failed_edit()).await;
    let events = world.guests.stream(&guest.session).await.unwrap();
    world.write_item("item:failed-during", failed_edit()).await;
    let detail = world.guests.item(&guest.session, "item:failed-before");
    let detail = detail.await.unwrap()["item"].take();
    world.close().await;

    let received = collect(events).await;
    let projection = &received[1]["item"]["projection"];
    let rows = projection["visibleTurnItems"].as_array().unwrap().iter();
    let failed: Vec<_> = (projection["turnItems"].as_array().unwrap().iter())
        .chain(rows.map(|row| &row["item"]))
        .chain(live_items(&received))
        .filter(|item| item["type"] == "file_change")
        .collect();
    for id in ["item:failed-before", "item:failed-during"] {
        assert!(failed.iter().any(|item| item["id"] == id), "{id}");
    }
    for change in failed.into_iter().chain([&detail]) {
        assert_eq!(change["status"], "failed");
        assert_eq!(change["fileName"], "src/auth.ts");
        assert!(!has_file_text(change), "{change}");
    }
}

#[tokio::test]
async fn gives_a_forks_guest_the_commands_the_fork_shows_from_its_source_thread() {
    let world = World::new().await;
    world.share(THREAD).await;
    world.write_item("item:command", list_command()).await;
    let page = create_attachment_id(THREAD, Some("html")).unwrap();
    std::fs::write(
        format!("{}/{page}.html", world.attachments_dir),
        "<p>Plan</p>",
    )
    .unwrap();
    let reply = json!({ "htmlRender": { "attachmentId": page, "title": "Plan", "height": 300 } });
    let render = json!({
        "type": "dynamic_tool",
        "toolName": "mcp__t3-code__html_render",
        "input": {},
        "output": [{ "type": "text", "text": reply.to_string() }],
    });
    world.write_item("item:render", render).await;
    world.fork("thread:guest-share-fork").await;
    let credential = world.link("thread:guest-share-fork").await;
    let Joined { session, .. } = world.join(&credential, "Sam").await;

    let detail = world.guests.item(&session, "item:command").await.unwrap();
    assert_eq!(detail["item"]["input"], "ls /work/src");
    assert_eq!(detail["item"]["output"], "/work/src/auth.ts\n");
    let frames = world.guests.command_output(&session, "item:command").await;
    assert_eq!(collect(frames.unwrap()).await, whole_output());
    let render = world.guests.render(&session, "item:render").await;
    let render = render.unwrap();
    let path = resolve_attachment_path_by_id(&world.attachments_dir, &page);
    assert_eq!((Some(render.path), render.title.as_str()), (path, "Plan"));
}

#[tokio::test]
async fn ends_a_running_commands_output_once_the_owner_stops_sharing() {
    let (world, guest) = World::joined().await;
    let running = json!({
        "type": "command_execution", "status": "running", "input": "ls /work/src",
    });
    world.write_item("item:running", running).await;
    let output = world.guests.command_output(&guest.session, "item:running");
    let mut frames = output.await.unwrap();
    let first = frames.next().await.unwrap();
    // At once: the clock does not move.
    world.close().await;
    let frames = [vec![first], collect(frames).await].concat();
    assert!(frames.iter().all(|frame| matches!(
        frame,
        CommandOutputFrame::Append { running: true, .. }
            | CommandOutputFrame::Replace { running: true, .. }
    )));
    let output = world.guests.command_output(&guest.session, "item:running");
    assert_eq!(refusal(output.await), "inactive");
}

#[tokio::test]
async fn ends_a_running_commands_output_when_the_link_expires_or_connect_stops() {
    for (hostname, millis) in [(Some(HOST.to_owned()), DAY), (None, 30_000)] {
        let (world, guest) = World::joined().await;
        let running = json!({
            "type": "command_execution", "status": "running", "input": "ls /work/src",
        });
        world.write_item("item:running", running).await;
        let output = world.guests.command_output(&guest.session, "item:running");
        let mut frames = output.await.unwrap();
        frames.next().await.unwrap();
        *world.hostname.lock().unwrap() = hostname;
        world.clock.advance(millis);
        assert!(collect(frames).await.is_empty());
    }
}

#[tokio::test]
async fn pages_the_guest_back_through_turns_older_than_the_streams_snapshot() {
    let world = World::new().await;
    let credential = world.share(THREAD).await;
    let Joined { session, .. } = world.join(&credential, "Sam").await;
    let guests = &world.guests;
    let shot = world.file("old.png", &PNG);
    let run = world.owner_run(THREAD).await;
    let old_image = json!({
        "type": "assistant_message",
        "messageId": "item:old-image",
        "text": format!("![Old]({shot})"),
        "streaming": false,
    });
    let mut events = vec![
        world.item(&run, "item:old-edit", 1, failed_edit()),
        world.item(&run, "item:old-image", 2, old_image),
    ];
    for index in 0..30 {
        let id = format!("item:ask-{index}");
        let ask = json!({
            "type": "user_message",
            "messageId": id,
            "text": format!("Ask {index}"),
            "createdBy": "user",
            "creationSource": "web",
            "inputIntent": "turn_start",
            "attachments": [],
        });
        events.push(world.item(&run, &id, index + 3, ask));
    }
    world.write(events).await;

    let mut events = guests.stream(&session).await.unwrap();
    let [_, snapshot] = opening(&mut events).await;
    let ids = |rows: &Value| -> Vec<String> {
        let rows = rows.as_array().unwrap().iter();
        rows.map(|row| row["sourceItemId"].as_str().unwrap().to_owned())
            .collect()
    };
    let shown = ids(&snapshot["item"]["projection"]["visibleTurnItems"]);
    assert!(!shown.contains(&"item:old-image".to_owned()));
    let mut cursor = snapshot["item"]["historyCursor"].clone();
    // Only a session pages.
    let page = guests.history(&credential, cursor.as_str().unwrap()).await;
    assert_eq!(refusal(page), "invalid");
    let page = guests.history(&session, "not a cursor").await;
    assert_eq!(refusal(page), "unavailable");
    // The page has not shown the old reply yet, so its image does not load.
    #[cfg(unix)]
    assert_eq!(refusal(guests.media(&session, &shot).await), "unavailable");

    let mut older = Vec::new();
    while let Some(next) = cursor.as_str() {
        let page = guests.history(&session, next).await.unwrap();
        older.extend(ids(&page["items"]));
        let rows = page["items"].as_array().unwrap();
        assert!(!rows.iter().any(|row| has_file_text(&row["item"])));
        cursor = if page["hasMoreHistory"] == true {
            page["nextCursor"].clone()
        } else {
            Value::Null
        };
    }
    for id in ["item:old-image", "item:old-edit"] {
        assert!(older.contains(&id.to_owned()), "{id}");
    }
    #[cfg(unix)]
    {
        let media = guests.media(&session, &shot).await.unwrap();
        assert_eq!((media.path, media.mime_type), (shot, "image/png"));
    }
}
