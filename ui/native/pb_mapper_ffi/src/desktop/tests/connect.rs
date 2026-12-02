//! Connecting and disconnecting: what a disconnect cancels, and what it leaves.
use super::*;

#[test]
fn disconnect_cancels_configuration_wait_without_cancelling_reconnect() {
    let root = TempRoot::new("desktop-config-cancel");
    let handle = new_handle(&root);
    handle.runtime.block_on(async {
        // Contend on the real app-state lock used by the FFI call. Setup
        // must be cancelled while the lock is still held, before loading
        // credentials or contacting a relay.
        let config = handle.state.lock().await;
        let connect_at = |invitation: String, max_fps| {
            call(
                &handle,
                Request::Connect(ConnectRequest {
                    invitation: Some(invitation),
                    computer_id: None,
                    relay_only: false,
                    quality: QualityPreset::Balanced,
                    refresh_hz: 60.0,
                    decoders: DecoderOffer {
                        h264: Some([3840, 2160]),
                        h265: Some([2560, 1440]),
                    },
                    resolution: Some(Resolution::P1440),
                    max_fps,
                }),
            )
        };
        let connect = |invitation| connect_at(invitation, 0);
        let invalid = tokio::time::timeout(Duration::from_secs(1), connect(String::new()))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(invalid.code(), ErrorCode::InvalidInvitation);
        let invitation = invitation().encode();
        // A frame rate no viewer asks for is refused before anything waits.
        let unbounded =
            tokio::time::timeout(Duration::from_secs(1), connect_at(invitation.clone(), 240))
                .await
                .unwrap()
                .unwrap_err();
        assert_eq!(unbounded.code(), ErrorCode::InvalidArgument);
        assert!(handle.desktop.connecting.lock().is_none());
        let mut first = std::pin::pin!(connect(invitation.clone()));
        let mut context = Context::from_waker(Waker::noop());
        assert!(first.as_mut().poll(&mut context).is_pending());
        tokio::time::timeout(Duration::from_secs(1), call(&handle, Request::Disconnect))
            .await
            .unwrap()
            .unwrap();

        // A new attempt can start before the cancelled call resumes.
        // Finishing the old call must not unregister the new token.
        let mut second = std::pin::pin!(connect(invitation));
        assert!(second.as_mut().poll(&mut context).is_pending());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), first)
                .await
                .unwrap()
                .is_err()
        );
        assert!(handle.desktop.connecting.lock().is_some());
        call(&handle, Request::Disconnect).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), second)
                .await
                .unwrap()
                .is_err()
        );
        drop(config);
        assert!(handle.desktop.viewer.read().is_none());
        assert!(handle.desktop.connecting.lock().is_none());
    });
}

/// Without a credential no retry can succeed: the attempt ends with a
/// reason the person can act on, not an IO failure the viewer retries.
#[test]
fn connect_without_a_credential_ends_the_attempt() {
    let root = TempRoot::new("desktop-no-credential");
    let handle = new_handle(&root);
    let _credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.blocking_lock();
    pb_mapper_core::checksum::set_process_msg_header_key(None).unwrap();
    let failure = handle
        .runtime
        .block_on(call(
            &handle,
            Request::Connect(ConnectRequest {
                invitation: Some(invitation().encode()),
                computer_id: None,
                relay_only: false,
                quality: QualityPreset::Balanced,
                refresh_hz: 60.0,
                decoders: DecoderOffer {
                    h264: None,
                    h265: None,
                },
                resolution: None,
                max_fps: 0,
            }),
        ))
        .unwrap_err();
    assert_eq!(failure.code(), ErrorCode::InvalidArgument);
}

#[tokio::test]
async fn disconnect_cancels_setup_while_the_last_viewer_stops() {
    let state = Arc::new(DesktopState::default());
    let (viewer, _host) = scripted_viewer().await;
    state
        .connect_viewer(|_| async { Ok((viewer, connected())) })
        .await
        .unwrap();
    // The last viewer's stop is held: its host never closes.
    let stopping = tokio::spawn({
        let state = state.clone();
        async move { state.disconnect_viewer().await }
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while state.viewer.read().is_some() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // A new attempt registers at once, and the next disconnect cancels it
    // without waiting for that stop.
    let (entered, started) = tokio::sync::oneshot::channel();
    let attempt = tokio::spawn({
        let state = state.clone();
        async move {
            state
                .connect_viewer(|_| async {
                    let _ = entered.send(());
                    std::future::pending::<Result<(Viewer, Connected), CtlError>>().await
                })
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), started)
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(1), state.disconnect_viewer())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), attempt)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(!stopping.is_finished());
    stopping.await.unwrap().unwrap();
    assert!(state.viewer.read().is_none());
    assert!(state.connecting.lock().is_none());
}

/// An attempt whose caller gave up on it does not hold the next one off.
#[test]
fn an_abandoned_connect_does_not_stay_pending() {
    let state = DesktopState::default();
    let mut attempt = Box::pin(
        state.connect_viewer(|_| std::future::pending::<Result<(Viewer, Connected), CtlError>>()),
    );
    assert!(
        attempt
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert!(state.connecting.lock().is_some());
    drop(attempt);
    assert!(state.connecting.lock().is_none());
}

#[tokio::test]
async fn disconnect_cancels_pending_setup_without_waiting_for_network() {
    let state = Arc::new(DesktopState::default());
    let (entered, started) = tokio::sync::oneshot::channel();
    let connecting = state.clone();
    let attempt = tokio::spawn(async move {
        connecting
            .connect_viewer(|stage| async move {
                stage.store(stage_code(ConnectStage::Identity), Ordering::Release);
                let _ = entered.send(());
                std::future::pending::<Result<(Viewer, Connected), CtlError>>().await
            })
            .await
    });
    started.await.unwrap();
    // The attempt reports how far it got.
    assert_eq!(
        state.viewer_status(None).unwrap(),
        json!({"state": "connecting", "stage": "identity"})
    );
    tokio::time::timeout(Duration::from_secs(1), state.disconnect_viewer())
        .await
        .unwrap()
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), attempt)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert!(state.viewer.read().is_none());
    assert!(state.connecting.lock().is_none());
    assert_eq!(state.viewer_status(None).unwrap(), Value::Null);
}

/// A blocking task that panicked hit a bug, which trying again would hit
/// again: `INTERNAL`, which ends a viewer's session, wherever it ran, never
/// `IO`, which has the viewer reconnect.
#[tokio::test]
async fn a_panicked_blocking_task_is_internal() {
    let panicked = blocking::<()>(|| panic!("a bug")).await;
    assert_eq!(panicked.unwrap_err().code(), ErrorCode::Internal);
}
