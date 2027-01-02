use std::sync::atomic::AtomicBool;

use pretty_assertions::assert_eq;

use super::*;
use crate::preview::server_browser_page::Error;

fn page_error(message: &str) -> Error {
    Error {
        name: "Error".to_owned(),
        message: message.to_owned(),
    }
}

/// The frame rate. NOT DONE: `bitsPerSecond` (2_500_000 for 30 fps, 3_072_000 for 60 fps at
/// 1280x800) is computed inside `ServerBrowserPage.recordingEncoderScript`, which is not ported;
/// `FakeOperations::recording_encoder_script` only receives the frame rate.
#[tokio::test]
async fn agent_recordings_encode_at_the_last_reported_frame_rate() {
    for (reports, frame_rate) in [
        (vec![], "30"),
        (vec![Some(30)], "30"),
        (vec![Some(60)], "60"),
        (vec![Some(60), None], "60"),
        (vec![Some(60), Some(30)], "30"),
    ] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let reporter = harness.browser.profile_reporter();
            for recording_frame_rate in reports {
                let report = reporter.report(PreviewReportProfilesInput {
                    profiles: Vec::new(),
                    default_profile_id: "default".to_owned(),
                    recording_frame_rate,
                });
                report.await;
            }
            harness.start_recording(&tab_id).await;
            assert_eq!(harness.world.state().encoder_frame_rates, [frame_rate]);
        })
        .await;
    }
}

impl Harness {
    async fn start_recording(&self, tab_id: &str) {
        let start = self.call(Operation::RecordingStart, json!({}));
        start.tab(tab_id).ok().await;
    }

    fn stop_recording(&self, tab_id: &str) -> Call {
        self.call(Operation::RecordingStop, json!({})).tab(tab_id)
    }
}

/// The session whose screencast feeds the recording.
fn recording_session(context: &FakeContext) -> Arc<FakeSession> {
    (0..)
        .map(|index| context.session(index))
        .find(|session| !session.calls_of("Page.startScreencast").is_empty())
        .expect("a recording session")
}

// Chrome stops sending screencast frames while too many are unacked.
#[tokio::test]
async fn recordings_ack_screencast_frames_without_waiting_for_the_encoder_to_decode_them() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.start_recording(&tab_id).await;
        let session = recording_session(&harness.world.context(0));
        let gate = Deferred::new();
        harness.world.state().decode_gate = Some(Arc::clone(&gate));
        for session_id in [1, 2, 3] {
            let data = base64(format!("frame {session_id}").as_bytes());
            session.emit(
                "Page.screencastFrame",
                json!({
                    "data": data,
                    "sessionId": session_id,
                    "metadata": { "deviceWidth": 1280 },
                }),
            );
        }
        until(|| session.calls_of("Page.screencastFrameAck").len() == 3).await;
        gate.resolve(());
    })
    .await;
}

#[tokio::test]
async fn saves_a_large_recording_as_a_binary_download_and_removes_its_staged_file() {
    for truncated in [false, true] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            let bytes: usize = 8 * 1024 * 1024;
            harness.world.state().encoder = EncoderScript::Download {
                bytes: bytes as u64,
                payload: vec![0x5a; bytes - usize::from(truncated)],
            };
            harness.start_recording(&tab_id).await;
            let stopped = harness.stop_recording(&tab_id).run().await;
            if truncated {
                let error = stopped.expect_err("a truncated transfer fails");
                assert_eq!(error.tag, Tag::PreviewAutomationExecutionError);
            } else {
                let artifact = stopped.expect("the recording is saved");
                assert_eq!(artifact["sizeBytes"], bytes);
                let path = artifact["path"].as_str().expect("a path");
                let saved = std::fs::read(path).expect("the recording");
                assert!(saved == vec![0x5a; bytes]);
            }
            let attachments = harness.dir.join("userdata/attachments");
            let staged = harness
                .world
                .state()
                .recording_download_save_paths
                .pop()
                .expect("a staged path");
            assert!(staged.starts_with(&attachments), "{staged:?}");
            assert_eq!(
                staged.extension().and_then(|extension| extension.to_str()),
                Some("partial"),
                "{staged:?}"
            );
            assert!(!staged.exists(), "{staged:?}");
            let kept = std::fs::read_dir(attachments).expect("the folder").count();
            assert_eq!(kept, usize::from(!truncated));
        })
        .await;
    }
}

#[tokio::test]
async fn keeps_a_recording_when_stopping_the_encoder_fails_so_it_can_be_stopped_again() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.start_recording(&tab_id).await;
        let encoder = Arc::clone(&harness.world.state().encoders[0]);
        let failed = Arc::new(AtomicBool::new(false));
        let fail_once = Arc::clone(&failed);
        encoder.on_call(move |method, arguments| {
            let script = arguments["script"].as_str().unwrap_or_default();
            (method == "evaluate"
                && script.contains(".stop(")
                && !fail_once.swap(true, Ordering::Relaxed))
            .then(|| async move { Err(page_error("Stopping the encoder failed")) }.boxed())
        });
        let first = harness.stop_recording(&tab_id).err().await;
        assert!(first.message().contains("Stopping the encoder failed"));

        let artifact = harness.stop_recording(&tab_id).ok().await;
        let path = artifact["path"].as_str().expect("a path");
        assert_eq!(
            std::fs::read_to_string(path).expect("the recording"),
            "frame"
        );
    })
    .await;
}

#[tokio::test]
async fn keeps_a_recording_when_saving_its_frames_fails_so_it_can_be_stopped_again() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.start_recording(&tab_id).await;
        let encoder = Arc::clone(&harness.world.state().encoders[0]);
        let failed = Arc::new(AtomicBool::new(false));
        let fail_once = Arc::clone(&failed);
        encoder.on_call(move |method, arguments| {
            let script = arguments["script"].as_str().unwrap_or_default();
            (method == "evaluate"
                && script.contains(".chunk(")
                && !fail_once.swap(true, Ordering::Relaxed))
            .then(|| async move { Err(page_error("Reading the recording chunks failed")) }.boxed())
        });
        let first = harness.stop_recording(&tab_id).err().await;
        assert!(
            first
                .message()
                .contains("Reading the recording chunks failed")
        );

        let artifact = harness.stop_recording(&tab_id).ok().await;
        let path = artifact["path"].as_str().expect("a path");
        assert_eq!(
            std::fs::read_to_string(path).expect("the recording"),
            "frame"
        );
    })
    .await;
}

#[tokio::test]
async fn a_screencast_that_never_stops_does_not_block_the_tab() {
    in_time(async {
        let (harness, tab_id) = Harness::ready().await;
        harness.start_recording(&tab_id).await;
        let session = recording_session(&harness.world.context(0));
        let waiting = Deferred::<()>::new();
        session.on_send(move |method, _| {
            (method == "Page.stopScreencast").then(|| {
                let waiting = Arc::clone(&waiting);
                async move {
                    waiting.wait().await;
                    Ok(Value::Null)
                }
                .boxed()
            })
        });
        let stopping = harness.stop_recording(&tab_id).fork();
        harness.clock.sleeping(5_000.0).await;
        harness.clock.advance(5_000.0);
        let artifact = stopping.await.expect("the call finishes").expect("saved");
        assert_eq!(artifact["incomplete"], true);
        assert!(
            artifact["warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("end of the recording may be missing"))
        );
        let path = artifact["path"].as_str().expect("a path");
        assert_eq!(
            std::fs::read_to_string(path).expect("the recording keeps its frames"),
            "frame"
        );
    })
    .await;
}

#[tokio::test]
async fn saves_the_last_page_state_when_stopping_a_recording() {
    for (refresh_fails, expected) in [(false, "final frame"), (true, "frame")] {
        in_time(async {
            let (harness, tab_id) = Harness::ready().await;
            harness.start_recording(&tab_id).await;
            harness
                .world
                .context(0)
                .session(0)
                .on_send(move |method, _| {
                    (method == "Page.captureScreenshot").then(|| {
                        async move {
                            if refresh_fails {
                                Err("Page cannot capture a frame".to_owned())
                            } else {
                                Ok(json!({ "data": base64(b"final frame") }))
                            }
                        }
                        .boxed()
                    })
                });
            let artifact = harness.stop_recording(&tab_id).ok().await;
            let path = artifact["path"].as_str().expect("a path");
            let saved = std::fs::read_to_string(path).expect("the recording");
            assert_eq!(saved, expected);
        })
        .await;
    }
}
