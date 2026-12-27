use pretty_assertions::assert_eq;

use super::*;

#[tokio::test]
async fn spends_an_invite_once_and_ends_the_guest_stream_when_the_owner_stops_sharing() {
    let world = World::new().await;
    let credential = world.share(THREAD).await;
    let guests = &world.guests;
    let Joined { session, .. } = world.join(&credential, "Sam").await;
    assert_eq!(refusal(guests.redeem(&credential, "Eve").await), "used");
    // The browser that joined can come back without the spent invite.
    guests.check(&session).await.unwrap();
    // An invite token is not a session token.
    assert_eq!(refusal(guests.stream(&credential).await), "invalid");

    let events = guests.stream(&session).await.unwrap();
    world.close().await;
    let received = collect(events).await;
    assert_eq!(kinds(&received), ["view", "snapshot", "ended"]);
    assert_eq!(refusal(guests.stream(&session).await), "inactive");
    assert_eq!(refusal(guests.check(&session).await), "inactive");
}

#[tokio::test]
async fn streams_the_owners_thread_events_after_the_share_and_a_snapshot() {
    let (world, guest) = World::joined().await;
    let events = world.guests.stream(&guest.session).await.unwrap();
    world
        .owner_says(THREAD, "owner", "Fix the login bug", json!([]))
        .await;
    world.close().await;
    let received = collect(events).await;
    assert_eq!(received.last().unwrap()["type"], "ended");
    let items = live_items(&received).into_iter();
    let texts: Vec<_> = items
        .filter(|item| item["type"] == "user_message")
        .map(|item| item["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["Fix the login bug"]);
}

#[tokio::test]
async fn starts_a_stream_with_the_runs_and_items_already_in_the_thread() {
    let (world, guest) = World::joined().await;
    world
        .owner_says(THREAD, "before", "Fix the login bug", json!([]))
        .await;
    let mut events = world.guests.stream(&guest.session).await.unwrap();
    let [_, snapshot] = opening(&mut events).await;
    let projection = &snapshot["item"]["projection"];
    assert_eq!(projection["runs"].as_array().unwrap().len(), 1);
    let rows = projection["visibleTurnItems"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["item"]["type"] == "user_message"));
}

#[tokio::test]
async fn redeems_only_a_short_invite_whose_signature_and_share_id_are_both_current() {
    let world = World::new().await;
    let replaced = world.share(THREAD).await;
    let credential = world.link(THREAD).await;
    let (share_id, signature) = credential.split_once('.').unwrap();
    let short = |text: &str| text.len() == 22 && !text.contains(['+', '/', '=']);
    assert!(short(share_id) && short(signature), "{credential}");

    let other = if signature.starts_with('A') { "B" } else { "A" };
    let tampered = format!("{share_id}.{other}{}", &signature[1..]);
    let truncated = format!("{share_id}.{}", &signature[..20]);
    let longer = format!("{credential}.more");
    let tokens = [share_id, "", ".", &tampered, &replaced, &truncated, &longer];
    for rejected in tokens {
        let refused = world.guests.redeem(rejected, "Eve").await;
        assert_eq!(refusal(refused), "invalid", "{rejected}");
    }
    world.join(&credential, "Sam").await;
}

#[tokio::test]
async fn refuses_guest_requests_once_ortres_connect_no_longer_serves_the_links_host() {
    let (world, guest) = World::joined().await;
    for hostname in [None, Some("other.t3.test".to_owned())] {
        *world.hostname.lock().unwrap() = hostname;
        let submitted = world
            .guests
            .submit(&guest.session, hello(&guest.share_id), Vec::new())
            .await;
        assert_eq!(refusal(submitted), "inactive");
    }
    assert!(world.waiting().await.is_empty());
}

#[tokio::test]
async fn closes_an_open_guest_stream_when_ortres_connect_stops_serving_the_links_host() {
    let (world, guest) = World::joined().await;
    let guests = &world.guests;
    let mut events = guests.stream(&guest.session).await.unwrap();
    opening(&mut events).await;
    *world.hostname.lock().unwrap() = None;
    world.clock.advance(30_000);
    // No `ended`: the browser reconnects, and the host check refuses it while Connect is gone.
    assert!(collect(events).await.is_empty());
    assert_eq!(refusal(guests.stream(&guest.session).await), "inactive");
    *world.hostname.lock().unwrap() = Some(HOST.to_owned());
    assert!(guests.stream(&guest.session).await.is_ok());
}

#[tokio::test]
async fn refuses_new_links_and_every_guest_request_while_the_beta_is_off() {
    let (world, guest) = World::joined().await;
    let guests = &world.guests;
    let mut events = guests.stream(&guest.session).await.unwrap();
    opening(&mut events).await;
    let enable = |on| {
        world.enabled.store(on, std::sync::atomic::Ordering::SeqCst);
    };
    enable(false);
    // An open stream closes at the next access check.
    world.clock.advance(30_000);
    assert!(collect(events).await.is_empty());
    let created = guests.create(THREAD).await.err().unwrap();
    assert_eq!(created, GuestShareCreateError::Disabled);
    assert_eq!(refusal(guests.check(&guest.session).await), "inactive");
    // Turning it back on lets the same guest back in.
    enable(true);
    guests.check(&guest.session).await.unwrap();
}

#[tokio::test]
async fn ends_an_open_guest_stream_when_the_link_expires() {
    let (world, guest) = World::joined().await;
    let guests = &world.guests;
    let mut events = guests.stream(&guest.session).await.unwrap();
    opening(&mut events).await;
    world.clock.advance(DAY - 1);
    guests.check(&guest.session).await.unwrap();
    world.clock.advance(1);
    assert_eq!(kinds(&collect(events).await), ["ended"]);
    assert_eq!(refusal(guests.check(&guest.session).await), "inactive");
}

#[tokio::test]
async fn shows_the_guest_the_threads_new_model() {
    let (world, guest) = World::joined().await;
    let events = world.guests.stream(&guest.session).await.unwrap();
    let selection = json!({
        "modelSelection": { "instanceId": "codex", "model": "gpt-5.2-codex" },
    });
    world
        .dispatch(THREAD, "thread.model-selection.set", selection)
        .await;
    world.close().await;
    let received = collect(events).await;
    let views = received.iter().filter(|event| event["type"] == "view");
    let models: Vec<_> = views.map(|event| &event["view"]["model"]["name"]).collect();
    assert_eq!(models, ["gpt-5.1-codex", "gpt-5.2-codex"]);
}

#[tokio::test]
async fn refuses_a_message_a_page_sends_for_a_share_the_cookie_no_longer_opens() {
    let (world, guest) = World::joined().await;
    let submitted = world
        .guests
        .submit(&guest.session, hello("share:older"), Vec::new());
    assert_eq!(refusal(submitted.await), "stale_page");
    let empty = says(&guest.share_id, "");
    let submitted = world.guests.submit(&guest.session, empty, Vec::new());
    assert_eq!(refusal(submitted.await), "empty");
}

#[tokio::test]
async fn ends_the_guest_stream_when_the_thread_is_archived_or_the_link_is_replaced() {
    let (world, guest) = World::joined().await;
    let events = world.guests.stream(&guest.session).await.unwrap();
    let invite = world.link(THREAD).await;
    assert_eq!(kinds(&collect(events).await), ["view", "snapshot", "ended"]);
    assert_eq!(
        refusal(world.guests.check(&guest.session).await),
        "inactive"
    );

    let next = world.join(&invite, "Kim").await;
    let events = world.guests.stream(&next.session).await.unwrap();
    world.dispatch(THREAD, "thread.archive", json!({})).await;
    let received = collect(events).await;
    assert_eq!(kinds(&received), ["view", "snapshot", "ended"]);
    assert_eq!(refusal(world.guests.check(&next.session).await), "inactive");
}

/// Recorded in Node with a key of 32 bytes 7.
#[tokio::test]
async fn derives_the_tokens_node_derives() {
    let world = World::new().await;
    let access = &world.guests.access;
    let share_id = "AREhMUFRYXGBkaGxwdHh8Q";
    let invite = access.sign_invite(share_id).unwrap();
    assert_eq!(invite, "AREhMUFRYXGBkaGxwdHh8Q.UqaB-4LkAcBD-YbsDeAbcA");
    let session = access.sign_session("thread:café \u{2028}", share_id);
    assert_eq!(
        session.unwrap(),
        "eyJraW5kIjoic2Vzc2lvbiIsInRocmVhZElkIjoidGhyZWFkOmNhZsOpIOKAqCIsInNoYXJlSWQiOiJBUkVoTVVGUllYR0JrYUd4d2RIaDhRIn0.dthy3FkTqnn60_yl-OdDHiMIBYkSQHPYJDFNfRlkiYU"
    );
}

#[tokio::test]
async fn opens_only_the_thread_whose_session_was_signed() {
    let (world, guest) = World::joined().await;
    let other = world.share_and_join("thread:other").await;
    let (payload, signature) = guest.session.split_once('.').unwrap();
    let (other_payload, other_signature) = other.session.split_once('.').unwrap();
    for forged in [
        format!("{other_payload}.{signature}"),
        format!("{payload}.{other_signature}"),
        format!("{}.more", guest.session),
        payload.to_owned(),
    ] {
        assert_eq!(refusal(world.guests.check(&forged).await), "invalid");
    }
    // Signed claims that no share answers to: another thread's share, and a thread that is gone.
    let access = &world.guests.access;
    for thread_id in ["thread:other", "thread:missing"] {
        let session = access.sign_session(thread_id, &guest.share_id).unwrap();
        assert_eq!(refusal(world.guests.check(&session).await), "inactive");
    }
    // Before the guest has joined, a session for the share opens nothing.
    let invite = world.link(THREAD).await;
    let share_id = invite.split_once('.').unwrap().0;
    let session = access.sign_session(THREAD, share_id).unwrap();
    assert_eq!(refusal(world.guests.check(&session).await), "inactive");
}

#[test]
fn tells_the_owner_and_the_guest_what_node_tells_them() {
    use GuestShareAccessError as Access;
    use GuestShareCreateError as Create;
    let guest = [
        (Access::Invalid, "This guest link is not valid."),
        (Access::Inactive, "This guest link is no longer active."),
        (Access::Used, "This guest link was already used."),
        (
            Access::Busy,
            "Wait for the owner to answer your earlier messages.",
        ),
        (
            Access::StalePage,
            "This page is for an older guest link. Reload it to continue.",
        ),
        (Access::Unavailable, "This item is not available."),
        (
            Access::Rejected,
            "The owner's server rejected this request.",
        ),
        (Access::Empty, "Write a message or attach a file."),
        (Access::TooManyFiles, "Attach up to 4 files to a message."),
        (
            Access::TooLarge,
            "Attached files can total up to 10 MB per message.",
        ),
        (
            Access::UnsupportedFile,
            "This file cannot be attached. Images must be PNG, JPEG, GIF, or WebP.",
        ),
        (
            Access::FilesBusy,
            "Wait for the owner to answer your earlier messages before you attach more files.",
        ),
    ];
    for (error, message) in guest {
        assert_eq!(error.to_string(), message);
    }
    let owner = [
        (
            Create::Disabled,
            "Guest links are off. Turn them on in Settings > Labs.",
        ),
        (
            Create::ConnectUnavailable,
            "Guest links need a running Ortres Connect tunnel.",
        ),
        (Create::ThreadUnavailable, "This thread cannot be shared."),
        (Create::ReadFailed, "Failed to read the shared thread."),
        (
            Create::Changed,
            "The guest link changed while it was being created.",
        ),
    ];
    for (error, message) in owner {
        assert_eq!(error.to_string(), message);
    }
}

#[tokio::test]
async fn gives_no_link_without_connect_or_a_thread() {
    let world = World::new().await;
    let created = world.guests.create("thread:missing").await.err();
    assert_eq!(created, Some(GuestShareCreateError::ThreadUnavailable));
    *world.hostname.lock().unwrap() = None;
    let created = world.guests.create(THREAD).await.err();
    assert_eq!(created, Some(GuestShareCreateError::ConnectUnavailable));
}
