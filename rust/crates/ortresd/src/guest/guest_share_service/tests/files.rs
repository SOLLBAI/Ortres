use pretty_assertions::assert_eq;

use super::*;
use crate::mcp_apps::mcp_app_snapshot::create_attachment_id;

const MIB: usize = 1024 * 1024;

fn big_png(world: &World, size: usize) -> GuestUpload {
    let mut bytes = vec![0; size];
    bytes[..PNG.len()].copy_from_slice(&PNG);
    world.upload("big.png", "image/png", &bytes)
}

fn notes(world: &World) -> GuestUpload {
    world.upload("notes.rtf", "application/rtf", br"{\rtf1 Available}")
}

fn file_of(message: &Value) -> &str {
    message["attachments"][0]["id"].as_str().unwrap()
}

fn holds(stored: &[String], id: &str) -> bool {
    stored.iter().any(|name| name.starts_with(id))
}

/// An image of the owner, stored as the owner's composer stores it.
fn owner_image(world: &World, name: &str) -> Value {
    let id = create_attachment_id(THREAD, None).unwrap();
    std::fs::write(format!("{}/{id}.png", world.attachments_dir), PNG).unwrap();
    json!({
        "type": "image", "id": id, "name": name, "mimeType": "image/png", "sizeBytes": PNG.len(),
    })
}

#[tokio::test]
async fn refuses_too_many_files_too_many_bytes_and_images_that_are_not_what_they_say() {
    let (world, Joined { session, share_id }) = World::joined().await;
    let guests = &world.guests;
    let before = world.stored();
    let missing = GuestUpload {
        path: format!("{}/missing", world.attachments_dir),
        ..world.png("missing.png")
    };
    let refused = [
        (
            "too_many_files",
            (1..=5)
                .map(|index| world.png(&format!("{index}.png")))
                .collect(),
        ),
        ("too_large", vec![big_png(&world, 10 * MIB + 1)]),
        (
            "unsupported_file",
            vec![world.upload("logo.svg", "image/svg+xml", &PNG)],
        ),
        (
            "unsupported_file",
            vec![world.upload("page.png", "image/png", b"<html>")],
        ),
        (
            "unsupported_file",
            vec![world.upload("empty.txt", "text/plain", b"")],
        ),
        ("rejected", vec![world.png("a.png"), missing]),
    ];
    for (reason, files) in refused {
        let submitted = guests
            .submit(&session, says(&share_id, "Look"), files)
            .await;
        assert_eq!(refusal(submitted), reason);
    }
    // Nothing is kept from a refused message, and no message waits.
    assert_eq!(world.stored(), before);
    assert!(world.waiting().await.is_empty());

    let files = vec![
        world.png("screen.png"),
        // A direction override would make this name read as a PDF.
        world.upload("notes\u{202e}fdp.html", "text/html", b"<b>"),
        notes(&world),
    ];
    guests
        .submit(&session, says(&share_id, ""), files)
        .await
        .unwrap();
    let waiting = world.waiting().await;
    let mut attachments = waiting[0]["attachments"].as_array().unwrap().clone();
    let document = format!(
        "{}/{}.rtf.txt",
        world.attachments_dir,
        attachments[2]["id"].as_str().unwrap()
    );
    for attachment in &mut attachments {
        attachment.as_object_mut().unwrap().shift_remove("id");
    }
    assert_eq!(
        Value::Array(attachments),
        json!([
            { "type": "image", "name": "screen.png", "mimeType": "image/png", "sizeBytes": 12 },
            { "type": "file", "name": "notes_fdp.html", "mimeType": "text/html", "sizeBytes": 3 },
            { "type": "file", "name": "notes.rtf", "mimeType": "application/rtf", "sizeBytes": 17 },
        ])
    );
    // Agents read a guest's documents through the same extracted text as the owner's uploads.
    let text = std::fs::read_to_string(document).unwrap();
    assert_eq!(text, r"{\rtf1 Available}");
}

#[tokio::test]
async fn caps_the_bytes_of_files_waiting_in_one_share() {
    let (world, Joined { session, share_id }) = World::joined().await;
    let submit = |text: &str, files| world.guests.submit(&session, says(&share_id, text), files);
    for _ in 0..2 {
        let files = vec![big_png(&world, 9 * MIB)];
        submit("Look", files).await.unwrap();
    }
    let before = world.stored();
    let files = vec![big_png(&world, 9 * MIB), notes(&world)];
    assert_eq!(refusal(submit("Look", files).await), "files_busy");
    // The refused message keeps neither its files nor their extracted text.
    assert_eq!(world.stored(), before);
    // Text alone still goes through.
    submit("One more thing", Vec::new()).await.unwrap();
    assert_eq!(world.waiting().await.len(), 3);
    assert_eq!(refusal(submit("And another", Vec::new()).await), "busy");
}

#[tokio::test]
async fn keeps_the_files_of_a_message_whose_guest_left_while_it_was_sent() {
    let (world, Joined { session, share_id }) = World::joined().await;
    let files = vec![world.png("a.png")];
    let mut submit = Box::pin(
        world
            .guests
            .submit(&session, says(&share_id, "Look"), files),
    );
    // Up to where the message is on its way, which is where the request is dropped.
    while world.stored().is_empty() {
        assert!(futures::poll!(submit.as_mut()).is_pending());
        tokio::task::yield_now().await;
    }
    drop(submit);
    let waiting = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(message) = world.waiting().await.pop() {
                return message;
            }
            tokio::task::yield_now().await;
        }
    });
    let message = waiting.await.unwrap();
    assert!(holds(&world.stored(), file_of(&message)));
}

#[tokio::test]
async fn deletes_a_waiting_messages_files_when_the_owner_dismisses_it_or_stops_sharing() {
    let (world, Joined { session, share_id }) = World::joined().await;
    for (text, name) in [("First", "a.png"), ("Second", "b.png")] {
        let files = vec![world.png(name)];
        let submitted = world.guests.submit(&session, says(&share_id, text), files);
        submitted.await.unwrap();
    }
    let waiting = world.waiting().await;
    let [first, second] = waiting.as_slice() else {
        panic!("two messages wait");
    };
    assert!(holds(&world.stored(), file_of(first)));

    let dismissed = json!({ "guestMessageId": first["id"] });
    world
        .dispatch(THREAD, "thread.guest-message.dismiss", dismissed)
        .await;
    // A dismissed message's file is no longer the guest's to load, even before it is deleted.
    let file = world.guests.attachment(&session, file_of(first)).await;
    assert_eq!(refusal(file), "unavailable");
    world.drain().await;
    assert!(!holds(&world.stored(), file_of(first)));
    assert!(holds(&world.stored(), file_of(second)));

    world.close().await;
    world.drain().await;
    assert!(!holds(&world.stored(), file_of(second)));
}

async fn deletes_a_waiting_messages_files_on(command_type: &str) {
    let (world, Joined { session, share_id }) = World::joined().await;
    let before = world.stored();
    let files = vec![world.png("a.png")];
    let submitted = world
        .guests
        .submit(&session, says(&share_id, "Look"), files);
    submitted.await.unwrap();
    assert_eq!(world.stored().len(), before.len() + 1);
    world.dispatch(THREAD, command_type, json!({})).await;
    world.drain().await;
    assert_eq!(world.stored(), before);
}

#[tokio::test]
async fn deletes_a_waiting_messages_files_on_thread_archive() {
    deletes_a_waiting_messages_files_on("thread.archive").await;
}

#[tokio::test]
async fn deletes_a_waiting_messages_files_on_thread_delete() {
    deletes_a_waiting_messages_files_on("thread.delete").await;
}

#[tokio::test]
async fn sends_a_guests_files_as_the_guests_message_and_keeps_them_the_guests_to_load() {
    let (world, Joined { session, share_id }) = World::joined().await;
    let guests = &world.guests;
    let files = vec![world.png("a.png")];
    let submitted = guests.submit(&session, says(&share_id, "See this"), files);
    submitted.await.unwrap();
    let message = world.waiting().await.remove(0);
    let copied = message["attachments"][0].clone();
    // Served while it waits.
    let served = guests.attachment(&session, file_of(&message)).await;
    assert_eq!(served.unwrap().attachment["mimeType"], "image/png");

    // The day-old pending-upload sweep leaves a waiting guest's files alone: they are not pending.
    assert!(!file_of(&message).starts_with("pending-"));
    let sent = json!({
        "messageId": "message:guest-files",
        "guestMessageId": message["id"],
        "text": "",
        "attachments": [copied],
        "dispatchMode": { "type": "defer_start" },
        "createdBy": "user",
        "creationSource": "web",
    });
    world.dispatch(THREAD, "message.dispatch", sent).await;
    let mut events = guests.stream(&session).await.unwrap();
    let [_, snapshot] = opening(&mut events).await;
    let rows = snapshot["item"]["projection"]["visibleTurnItems"].clone();
    let mut items = rows.as_array().unwrap().iter().map(|row| &row["item"]);
    let sent = items.find(|item| item["context"]["guest"]["guestMessageId"] == message["id"]);
    let sent = sent.unwrap();
    assert_eq!(sent["attachments"], json!([copied]));
    assert_eq!(
        sent["context"]["guest"],
        json!({
            "guestMessageId": message["id"],
            "name": "Sam",
            "text": "See this",
            "shareId": share_id,
        })
    );
    // The guest loads the thread's copy from their own row.
    let from_row = guests.attachment(&session, file_of(&message)).await;
    assert_eq!(from_row.unwrap().attachment["id"], copied["id"]);

    // Still theirs after their share's message list has trimmed it away.
    for index in 0..21 {
        let note = says(&share_id, &format!("note {index}"));
        guests.submit(&session, note, Vec::new()).await.unwrap();
        let waiting = world.waiting().await;
        let mut waiting = waiting.iter().filter(|next| next["status"] == "pending");
        let dismissed = json!({ "guestMessageId": waiting.next().unwrap()["id"] });
        world
            .dispatch(THREAD, "thread.guest-message.dismiss", dismissed)
            .await;
    }
    let waiting = world.waiting().await;
    assert!(!waiting.iter().any(|next| next["id"] == message["id"]));
    let kept = guests.attachment(&session, file_of(&message)).await;
    assert_eq!(kept.unwrap().attachment["id"], copied["id"]);
}

#[tokio::test]
async fn serves_the_shared_threads_files_to_its_guest_never_another_threads() {
    let (world, Joined { session, .. }) = World::joined().await;
    let guests = &world.guests;
    // Another thread's guest attaches a file.
    let credential = world.share("thread:other-share").await;
    let other = world.join(&credential, "Eve").await;
    let files = vec![world.png("eve.png")];
    let submitted = guests.submit(&other.session, says(&other.share_id, "Mine"), files);
    submitted.await.unwrap();
    let thread = world.records("thread:other-share").await.thread;
    let others_file = file_of(&thread["guestShare"]["messages"][0]).to_owned();
    assert!(
        guests
            .attachment(&other.session, &others_file)
            .await
            .is_ok()
    );

    // The guest sees the thread as the owner does, the owner's files included.
    let image = owner_image(&world, "secret.png");
    world
        .owner_says(THREAD, "owner-image", "My screen", json!([image]))
        .await;
    let id = image["id"].as_str().unwrap();
    let served = guests.attachment(&session, id).await.unwrap();
    assert_eq!(served.attachment["id"], image["id"]);
    assert_eq!(std::fs::read(served.path).unwrap(), PNG);
    for id in [others_file.as_str(), "pending-missing", "../secret"] {
        assert_eq!(
            refusal(guests.attachment(&session, id).await),
            "unavailable"
        );
    }
    // Nor with the other share's id on this page.
    let submitted = guests.submit(&session, says(&other.share_id, "x"), Vec::new());
    assert_eq!(refusal(submitted.await), "stale_page");
}

#[tokio::test]
async fn gives_a_forks_guest_the_files_on_messages_the_fork_shows_from_its_source() {
    let world = World::new().await;
    world.share(THREAD).await;
    let inherited = owner_image(&world, "before.png");
    world
        .owner_says(THREAD, "before", "before.png", json!([inherited]))
        .await;
    world.fork("thread:guest-share-fork").await;
    let later = owner_image(&world, "after.png");
    world
        .owner_says(THREAD, "after", "after.png", json!([later]))
        .await;
    let credential = world.link("thread:guest-share-fork").await;
    let Joined { session, .. } = world.join(&credential, "Sam").await;

    let id = inherited["id"].as_str().unwrap();
    let served = world.guests.attachment(&session, id).await;
    assert_eq!(served.unwrap().attachment["id"], inherited["id"]);
    // The source's messages after the fork point are not part of the fork.
    let id = later["id"].as_str().unwrap();
    let refused = world.guests.attachment(&session, id).await;
    assert_eq!(refusal(refused), "unavailable");
}
