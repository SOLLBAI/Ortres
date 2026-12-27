#![cfg(unix)]

use pretty_assertions::assert_eq;

use super::*;

fn reply(text: &str) -> Value {
    json!({
        "type": "assistant_message", "messageId": "reply", "text": text, "streaming": false,
    })
}

/// Reads a guest's stream until it has sent this item.
async fn sent_item(events: &mut GuestStream, id: &str) {
    let sent = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let event = events.next().await.unwrap();
            if live_items(&[event]).iter().any(|item| item["id"] == id) {
                return;
            }
        }
    });
    sent.await.unwrap();
}

#[tokio::test]
async fn serves_an_image_on_the_host_only_when_an_agent_reply_the_guest_sees_shows_it() {
    let world = World::new().await;
    world.share(THREAD).await;
    let guests = &world.guests;
    let [shot, file_url, from_user, unnamed, later] = [
        "my shot.png",
        "file-url.png",
        "from-user.png",
        "unnamed.png",
        "later.png",
    ]
    .map(|name| world.file(name, &PNG));
    let page = world.file("page.png", b"<script>alert(1)</script>");
    let missing = page.replace("page.png", "missing.png");
    let run = world.owner_run(THREAD).await;
    let images = format!("Done: ![Shot](<{shot}>) ![Other](file://{file_url}) ![Page]({page})");
    // A guest's sent message is a user message; it must not open files on the host.
    let guest_image = json!({
        "type": "user_message",
        "messageId": "guest",
        "text": format!("![Mine]({from_user})"),
        "createdBy": "user",
        "creationSource": "web",
        "inputIntent": "turn_start",
        "attachments": [],
    });
    let written = vec![
        world.item(&run, "item:agent-images", 1, reply(&images)),
        world.item(&run, "item:guest-image", 2, guest_image),
    ];
    world.write(written).await;
    // The guest watches a fork, which shows these replies as inherited history.
    let fork = "thread:guest-share-fork";
    world.fork(fork).await;
    let credential = world.link(fork).await;
    let Joined { session, .. } = world.join(&credential, "Sam").await;
    // The guest's page opens, and its stream sends the replies the fork inherits.
    let mut events = guests.stream(&session).await.unwrap();
    opening(&mut events).await;

    // The agent shows another screenshot live, then enough rows to push the first reply out of the
    // window, before the page asks for any image.
    world.owner_says(fork, "fork", "One more", json!([])).await;
    let run = world.records(fork).await.runs.pop().unwrap();
    let shown = reply(&format!("![Later]({later})"));
    let mut written = vec![world.item(&run, "item:later-image", 1, shown)];
    for index in 0..600 {
        let id = format!("item:filler-{index}");
        written.push(world.item(&run, &id, index + 2, reply("Working.")));
    }
    let sent = sent_item(&mut events, "item:later-image");
    futures::join!(world.write(written), sent);

    // The page still shows every reply it was sent, so each image loads.
    for path in [&shot, &file_url, &later] {
        let media = guests.media(&session, path).await.unwrap();
        assert_eq!((&media.path, media.mime_type), (path, "image/png"));
    }
    for path in [&page, &from_user, &unnamed, &missing] {
        assert_eq!(refusal(guests.media(&session, path).await), "unavailable");
    }

    // A reply edited to drop its image stops allowing it.
    let edited = world.item(&run, "item:later-image", 1, reply("Gone."));
    world.write(vec![edited]).await;
    sent_item(&mut events, "item:later-image").await;
    assert_eq!(refusal(guests.media(&session, &later).await), "unavailable");
}

#[tokio::test]
async fn keeps_a_connected_guests_images_while_other_shares_come_and_go() {
    let world = World::new().await;
    let guests = &world.guests;
    let shot = world.file("shot.png", &PNG);
    // A shared thread whose agent reply shows the screenshot, and its guest's session.
    let shared_with_image = async |thread_id: &str| {
        let guest = world.share_and_join(thread_id).await;
        let run = world.owner_run(thread_id).await;
        let shown = reply(&format!("![Shot]({shot})"));
        let id = format!("item:reply:{thread_id}");
        world.write(vec![world.item(&run, &id, 1, shown)]).await;
        guest.session
    };

    // This guest's page stays open while more guests than the record keeps open and close theirs.
    let connected = shared_with_image(THREAD).await;
    let mut open = guests.stream(&connected).await.unwrap();
    opening(&mut open).await;
    let mut closed = Vec::new();
    for index in 0..65 {
        let session = shared_with_image(&format!("thread:other-{index}")).await;
        let mut events = guests.stream(&session).await.unwrap();
        // The first is built but never read, as for a HEAD request; the rest open and close.
        if index > 0 {
            opening(&mut events).await;
        }
        closed.push(session);
    }
    let media = guests.media(&connected, &shot).await.unwrap();
    assert_eq!(media.mime_type, "image/png");
    // Records of guests with no open page were dropped to make room.
    for session in &closed[..2] {
        assert_eq!(refusal(guests.media(session, &shot).await), "unavailable");
    }
    assert!(guests.media(&closed[64], &shot).await.is_ok());

    // A new link on the thread starts empty: its guest gets nothing the last guest was sent.
    let credential = world.link(THREAD).await;
    let next = world.join(&credential, "Kim").await.session;
    assert_eq!(refusal(guests.media(&next, &shot).await), "unavailable");
    let mut events = guests.stream(&next).await.unwrap();
    opening(&mut events).await;
    assert!(guests.media(&next, &shot).await.is_ok());
}
