//! Secure frames: nonces, wire bytes, cancellation, directional counters and oversized first frames.
use super::*;

#[tokio::test]
async fn interrupted_v2_writer_cannot_reuse_a_nonce_or_restart_a_partial_frame() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let material = derive_material(ADMIN_KEY_ID, &[7; 32], [3; CONNECTION_SALT_LEN]).unwrap();
    let (mut tx, mut rx) = tokio::io::duplex(1);
    {
        let mut writer =
            V2MessageWriter::new(&mut tx, material, Direction::ServerToClient, 0).unwrap();
        {
            let mut pending = std::pin::pin!(writer.write_msg(b"cancelled frame"));
            poll_fn(|cx| {
                assert!(pending.as_mut().poll(cx).is_pending());
                Poll::Ready(())
            })
            .await;
        }
        assert!(writer.write_msg(b"different frame").await.is_err());
    }
    drop(tx);
    let mut wire = Vec::new();
    rx.read_to_end(&mut wire).await.unwrap();
    assert_eq!(wire.len(), 1);
}

/// The bytes released peers write and read: the clear-text prefix, then for
/// each direction its key, nonce and authenticated data, over two counters.
#[tokio::test]
async fn v2_control_frames_keep_their_wire_bytes() {
    let material = derive_material(KeyId::from_u64(7), &[7; 32], [3; CONNECTION_SALT_LEN]).unwrap();
    assert_eq!(
        hex(&first_prefix(&material)),
        concat!(
            "50424d32",                         // magic
            "02",                               // version
            "00",                               // flags
            "0000",                             // reserved
            "0000000000000007",                 // key id
            "03030303030303030303030303030303", // salt
        )
    );
    for (direction, counter, expected) in [
        (
            Direction::ClientToServer,
            1,
            concat!(
                "0000000000000001",
                "00000016",
                "81a928bec6e5537e35d6497bd3328d7a1538af1b0770",
                "0000000000000002",
                "00000010",
                "38ce0080082c479293c605c62d245d2a",
            ),
        ),
        (
            Direction::ServerToClient,
            0,
            concat!(
                "0000000000000000",
                "00000016",
                "f63a46e9c35c0b779a0dbab36b91e6a318fec749497f",
                "0000000000000001",
                "00000010",
                "52b8a5d2df47834020e0d08728b0e894",
            ),
        ),
    ] {
        let mut wire = Vec::new();
        let mut writer =
            V2MessageWriter::new(&mut wire, material.clone(), direction, counter).unwrap();
        writer.write_msg(b"golden").await.unwrap();
        writer.write_msg(b"").await.unwrap();
        assert_eq!(hex(&wire), expected, "direction {direction:?}");
    }
}

#[tokio::test]
async fn exhausted_v2_writer_fails_before_emitting_any_ciphertext() {
    let material = derive_material(ADMIN_KEY_ID, &[7; 32], [3; CONNECTION_SALT_LEN]).unwrap();
    let mut wire = Vec::new();
    let mut writer =
        V2MessageWriter::new(&mut wire, material, Direction::ServerToClient, u64::MAX).unwrap();
    assert!(writer.write_msg(b"overflow").await.is_err());
    assert!(writer.write_msg(b"retry").await.is_err());
    assert!(wire.is_empty());
}

#[tokio::test]
async fn v2_fragmented_frame_survives_read_cancellation() {
    let material = derive_material(ADMIN_KEY_ID, &[7; 32], [3; CONNECTION_SALT_LEN]).unwrap();
    let mut wire = Vec::new();
    let mut writer =
        V2MessageWriter::new(&mut wire, material.clone(), Direction::ServerToClient, 0).unwrap();
    writer.write_msg(b"first fragmented message").await.unwrap();
    writer.write_msg(b"next message").await.unwrap();
    let first_len = FRAME_HEADER_LEN + b"first fragmented message".len() + AES_256_GCM.tag_len();
    for split in 1..first_len {
        let (mut tx, mut rx) = tokio::io::duplex(4096);
        let mut reader =
            V2MessageReader::new(&mut rx, material.clone(), Direction::ServerToClient, 0).unwrap();
        tx.write_all(&wire[..split]).await.unwrap();
        cancel_partial_read(&mut reader).await;
        tx.write_all(&wire[split..]).await.unwrap();
        drop(tx);
        assert_eq!(
            reader.read_msg().await.unwrap(),
            b"first fragmented message",
            "split {split}"
        );
        assert_eq!(
            reader.read_msg().await.unwrap(),
            b"next message",
            "split {split}"
        );
    }
}

#[tokio::test]
async fn v2_round_trip_uses_directional_counters() {
    let credential = Credential::Admin(TEST_ADMIN_KEY_BYTES);
    let client = ClientHeaderSession::new_v2(&credential).unwrap();
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(*credential.key(), config.clone())
        .await
        .unwrap();
    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);

    let client_task = async {
        client
            .write_initial(&mut client_io, b"request")
            .await
            .unwrap();
        let mut reader = client.response_reader(&mut client_io).unwrap();
        assert_eq!(reader.read_msg().await.unwrap(), b"response");
    };
    let server_task = async {
        let initial = security.read_initial(&mut server_io).await.unwrap();
        assert_eq!(initial.payload, b"request");
        assert!(initial.first_flight.is_some());
        let mut writer = initial.session.response_writer(&mut server_io).unwrap();
        writer.write_msg(b"response").await.unwrap();
    };
    tokio::join!(client_task, server_task);
}

#[tokio::test]
async fn oversized_initial_frame_is_rejected_before_reading_its_body() {
    let credential = Credential::Admin(TEST_ADMIN_KEY_BYTES);
    let session = ClientHeaderSession::new_v2(&credential).unwrap();
    let SessionKeys::V2(material) = &session.keys else {
        panic!("new clients speak protocol v2");
    };
    let mut bytes = first_prefix(material).to_vec();
    bytes.extend_from_slice(&0_u64.to_be_bytes());
    bytes.extend_from_slice(&(MAX_INITIAL_PLAINTEXT_LEN + 17).to_be_bytes());
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(*credential.key(), config.clone())
        .await
        .unwrap();
    let security = ServerSecurity::new(auth);
    let mut input = std::io::Cursor::new(bytes);

    let error = match security.read_initial(&mut input).await {
        Ok(_) => panic!("oversized initial frame was accepted"),
        Err(error) => error,
    };
    assert_eq!(error.failure.code, "protocol_v2_decrypt_failed");
    assert!(error.failure.message.contains("65536-byte limit"));
}

#[tokio::test]
async fn oversized_legacy_initial_frame_is_rejected_before_reading_its_body() {
    use pb_mapper_core::checksum::get_checksum_for_key;

    let admin = TEST_ADMIN_KEY_BYTES;
    let (config, _state) = temp_config();
    let auth = AuthRuntime::start(admin, config.clone()).await.unwrap();
    let datalen = MAX_INITIAL_CIPHERTEXT_LEN + 1;
    let checksum = get_checksum_for_key(datalen, &admin);
    let mut bytes = checksum.to_be_bytes().to_vec();
    bytes.extend_from_slice(&datalen.to_be_bytes());
    let security = ServerSecurity::new(auth);
    let error = match security
        .read_initial(&mut std::io::Cursor::new(bytes))
        .await
    {
        Ok(_) => panic!("oversized legacy frame was accepted"),
        Err(error) => error,
    };
    assert_eq!(error.failure.code, "legacy_frame_invalid");
}

#[tokio::test]
async fn legacy_initial_frame_validates_against_isolated_relay_key() {
    let _process_credential_guard = PROCESS_CREDENTIAL_TEST_LOCK.lock().await;
    let (config, _state) = temp_config();
    let isolated_admin = *b"isolated-admin-key-0123456789abc";
    std::fs::create_dir_all(&config.state_dir).unwrap();
    std::fs::write(config.state_dir.join("admin.key"), isolated_admin).unwrap();
    let auth = AuthRuntime::from_isolated_state(config.clone())
        .await
        .unwrap();

    let temporary_key_id = 1;
    let temporary_key = *b"temporary-remote-key-0123456789a";
    set_process_msg_header_key(Some(&encode_temporary_credential(
        temporary_key_id,
        &temporary_key,
    )))
    .unwrap();

    let security = ServerSecurity::new(auth);
    let (mut client_io, mut server_io) = tokio::io::duplex(4096);
    let client = ClientHeaderSession::new_legacy(isolated_admin);
    let client_task = async {
        client
            .write_initial(&mut client_io, b"legacy-isolated")
            .await
            .unwrap();
        let mut reader = client.response_reader(&mut client_io).unwrap();
        reader.read_msg().await.unwrap().to_vec()
    };
    let server_task = async {
        let initial = security.read_initial(&mut server_io).await.unwrap();
        assert_eq!(initial.payload, b"legacy-isolated");
        assert_eq!(initial.session.protocol(), HeaderProtocol::Legacy);
        assert!(initial.first_flight.is_none());
        let mut writer = initial.session.response_writer(&mut server_io).unwrap();
        writer.write_msg(b"legacy-response").await.unwrap();
    };
    let (response, _) = tokio::join!(client_task, server_task);
    assert_eq!(response, b"legacy-response");

    set_process_msg_header_key(None).unwrap();
}
