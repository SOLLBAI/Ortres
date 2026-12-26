//! What a session has loaded natively, and when it lets a thread go.

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2ResumeThreadInput;

use super::super::test_fixture::*;
use super::*;

fn resume_input(thread_id: &str, provider_thread: &Value) -> ProviderAdapterV2ResumeThreadInput {
    ProviderAdapterV2ResumeThreadInput {
        provider_thread: provider_thread.clone(),
        thread_id: Some(thread_id.to_owned()),
        model_selection: Some(model_selection()),
        runtime_policy: Some(runtime_policy()),
        imported_native_session: None,
    }
}

#[tokio::test]
async fn resumes_a_thread_natively_again_after_its_start_failed() {
    let world = LayerTest {
        start_turn: Some(hook(|| async {
            Err(ProviderAdapterV2Error::Protocol {
                driver: DRIVER.to_owned(),
                detail: "startTurn failed".to_owned(),
                reason: None,
                payload: None,
            })
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-failed-start-resume";
    let session = world.create_thread(thread_id).await;
    let runtime = world.open(thread_id, &session).await;
    let provider_thread =
        world.provider_thread(thread_id, &session, &format!("native-{thread_id}"));
    let resume = || runtime.resume_thread(resume_input(thread_id, &provider_thread));
    resume().await.unwrap();
    resume().await.unwrap();
    assert_eq!(world.provider.state().resume_count, 1);
    let turn = world.turn_input(thread_id, &provider_thread, 1);
    runtime.start_turn(turn).await.unwrap_err();
    resume().await.unwrap();
    assert_eq!(world.provider.state().resume_count, 2);
}
