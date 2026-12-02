//! First flights: temporary credentials, replays, and the errors a rotated or reset key reads.
use super::*;

#[tokio::test]
async fn temporary_credential_authenticates_without_storing_secret() {
    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } =
        pb_mapper_core::checksum::parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential")
    };
    assert_eq!(issued.credential, encode_temporary_credential(key_id, &key));
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let client_task = client.write_initial(&mut client_io, b"temporary");
    let server_task = security.read_initial(&mut server_io);
    let (client_result, server_result) = tokio::join!(client_task, server_task);
    client_result.unwrap();
    let initial = server_result.unwrap();
    assert_eq!(initial.payload, b"temporary");
    assert_eq!(initial.session.context().unwrap().namespace, key_id);
}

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

#[tokio::test]
async fn revoked_first_flights_do_not_consume_the_replay_filter() {
    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    let bytes = encode_initial(&client, b"revoked").await;
    auth.revoke(&admin_context, KeyId::from_u64(key_id))
        .await
        .unwrap();
    let security = ServerSecurity::new(auth);

    let first = match security
        .read_initial(&mut std::io::Cursor::new(bytes.clone()))
        .await
    {
        Ok(_) => panic!("revoked credential should fail"),
        Err(error) => error,
    };
    let second = match security
        .read_initial(&mut std::io::Cursor::new(bytes))
        .await
    {
        Ok(_) => panic!("revoked credential should fail again"),
        Err(error) => error,
    };
    assert_eq!(first.failure.code, "temporary_key_revoked");
    assert!(first.response_session.is_some());
    assert_eq!(second.failure.code, "temporary_key_revoked");
    assert!(
        second.response_session.is_none(),
        "a claimed revoked salt must not reuse nonce 0"
    );
}

#[tokio::test]
async fn accepted_then_revoked_replay_does_not_reuse_the_session_nonce() {
    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    let bytes = encode_initial(&client, b"accepted-then-revoked").await;
    let security = ServerSecurity::new(auth);
    security
        .read_initial(&mut std::io::Cursor::new(bytes.clone()))
        .await
        .expect("first flight should be accepted");
    security
        .auth()
        .revoke(&admin_context, KeyId::from_u64(key_id))
        .await
        .unwrap();
    let replayed = match security
        .read_initial(&mut std::io::Cursor::new(bytes))
        .await
    {
        Ok(_) => panic!("replay after revoke should fail"),
        Err(error) => error,
    };
    assert_eq!(replayed.failure.code, "temporary_key_revoked");
    assert!(
        replayed.response_session.is_none(),
        "a previously accepted salt must not reuse nonce 0 for the revoke error"
    );
}

#[tokio::test]
async fn rotated_temporary_first_flight_returns_a_readable_rotated_error() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let admin = TEST_ADMIN_KEY_BYTES;
    let new_admin = *b"abcdefghijklmnopqrstuvwxyz012345";
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    auth.rotate_root(&admin_context, new_admin).await.unwrap();

    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let client_task = async {
        client
            .write_initial(&mut client_io, b"stale-after-rotate")
            .await
            .unwrap();
        let mut reader = client.response_reader(&mut client_io).unwrap();
        reader.read_msg().await.unwrap().to_vec()
    };
    let server_task = async {
        let error = match security.read_initial(&mut server_io).await {
            Ok(_) => panic!("rotated credential should fail"),
            Err(error) => error,
        };
        assert_eq!(error.failure.code, "temporary_key_rotated");
        let session = error.response_session.expect("readable error session");
        let mut writer = session.response_writer(&mut server_io).unwrap();
        writer.write_msg(b"temporary_key_rotated").await.unwrap();
        error.failure.code
    };
    let (plaintext, code) = tokio::join!(client_task, server_task);
    assert_eq!(code, "temporary_key_rotated");
    assert_eq!(plaintext, b"temporary_key_rotated");
}

#[tokio::test]
async fn stale_root_replay_omits_the_rotated_error_session() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let admin = TEST_ADMIN_KEY_BYTES;
    let new_admin = *b"abcdefghijklmnopqrstuvwxyz012345";
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    let bytes = encode_initial(&client, b"stale-replay").await;
    auth.rotate_root(&admin_context, new_admin).await.unwrap();
    let security = ServerSecurity::new(auth);
    let first = match security
        .read_initial(&mut std::io::Cursor::new(bytes.clone()))
        .await
    {
        Ok(_) => panic!("rotated credential should fail"),
        Err(error) => error,
    };
    let second = match security
        .read_initial(&mut std::io::Cursor::new(bytes))
        .await
    {
        Ok(_) => panic!("rotated credential replay should fail"),
        Err(error) => error,
    };
    assert_eq!(first.failure.code, "temporary_key_rotated");
    assert!(first.response_session.is_some());
    assert_eq!(second.failure.code, "temporary_key_rotated");
    assert!(
        second.response_session.is_none(),
        "a claimed stale-root salt must not reuse nonce 0"
    );
}

#[tokio::test]
async fn reset_temporary_first_flight_returns_a_readable_rotated_error() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    auth.reset(&admin_context).await.unwrap();

    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let client_task = async {
        client
            .write_initial(&mut client_io, b"stale-after-reset")
            .await
            .unwrap();
        let mut reader = client.response_reader(&mut client_io).unwrap();
        reader.read_msg().await.unwrap().to_vec()
    };
    let server_task = async {
        let error = match security.read_initial(&mut server_io).await {
            Ok(_) => panic!("reset credential should fail"),
            Err(error) => error,
        };
        assert_eq!(error.failure.code, "temporary_key_rotated");
        let session = error.response_session.expect("readable error session");
        let mut writer = session.response_writer(&mut server_io).unwrap();
        writer.write_msg(b"temporary_key_rotated").await.unwrap();
        error.failure.code
    };
    let (plaintext, code) = tokio::join!(client_task, server_task);
    assert_eq!(code, "temporary_key_rotated");
    assert_eq!(plaintext, b"temporary_key_rotated");
}

#[tokio::test]
async fn mistyped_temporary_first_flight_does_not_send_an_unreadable_error() {
    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let admin_context = auth.authenticate_presented(ADMIN_KEY_ID, &admin).unwrap();
    let issued = auth
        .issue(&admin_context, std::time::Duration::from_secs(60), None)
        .await
        .unwrap();
    let Credential::Temporary { key_id, mut key } = parse_credential(&issued.credential).unwrap()
    else {
        panic!("expected temporary credential");
    };
    key[0] ^= 0x01;
    let client = ClientHeaderSession::new_v2(&Credential::Temporary { key_id, key }).unwrap();
    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let client_task = client.write_initial(&mut client_io, b"mistyped");
    let server_task = security.read_initial(&mut server_io);
    let (client_result, server_result) = tokio::join!(client_task, server_task);
    client_result.unwrap();
    let error = match server_result {
        Ok(_) => panic!("mistyped temporary credential should fail decryption"),
        Err(error) => error,
    };
    assert_eq!(error.failure.code, "protocol_v2_decrypt_failed");
    assert!(
        error.response_session.is_none(),
        "the presenter cannot open a session derived from the live key"
    );
    assert_eq!(error.presented_key_id, Some(KeyId::from_u64(key_id)));
}
