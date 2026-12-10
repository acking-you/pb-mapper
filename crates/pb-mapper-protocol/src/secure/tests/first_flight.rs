//! First flights: replays.
use super::*;

#[tokio::test]
async fn identical_initial_frames_are_admitted_only_once() {
    let credential = Credential::Admin(TEST_ADMIN_KEY_BYTES);
    let session = ClientHeaderSession::new_v2(&credential).unwrap();
    let bytes = encode_initial(&session, b"same-request").await;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(*credential.key(), config.clone())
        .await
        .unwrap();
    let security = ServerSecurity::new(auth);
    let mut first = std::io::Cursor::new(bytes.clone());
    let mut second = std::io::Cursor::new(bytes);

    let (first, second) = tokio::join!(
        security.read_initial(&mut first),
        security.read_initial(&mut second)
    );
    let results = [first, second];
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .unwrap()
            .failure
            .code,
        CONNECTION_SALT_REPLAYED
    );
    assert!(
        results
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .unwrap()
            .response_session
            .is_none()
    );
}
