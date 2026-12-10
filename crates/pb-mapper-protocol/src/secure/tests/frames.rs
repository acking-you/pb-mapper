//! Secure frames: wire bytes and oversized first frames.
use super::*;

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
