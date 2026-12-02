//! Temporary credentials at the relay: isolated, denied admin, and revoked live, streams included.
use super::*;

#[tokio::test]
async fn temporary_credentials_are_isolated_denied_admin_and_revoked_live() {
    let config = auth_config();
    let [first, second] = issue_before_start(&config, ["first", "second"]).await;
    let relay = InProcessRelay::start(config).await;
    let server_addr = relay.addr;

    let first_credential = parse_credential(&first.credential).unwrap();
    let second_credential = parse_credential(&second.credential).unwrap();
    let register_request = |service: &str| PbConnRequest::Register {
        direct: None,
        need_codec: false,
        is_datagram: false,
        key: service.to_string(),
        protocol_version: Some(2),
        client_instance_id: Some("temporary-auth-regression".to_string()),
        heartbeat_interval_ms: Some(50),
        heartbeat_tolerance_ms: Some(150),
    };
    let (mut first_control, _, first_register) = send_v2_request(
        server_addr,
        &first_credential,
        register_request("same-name"),
    )
    .await;
    let (_second_control, _, second_register) = send_v2_request(
        server_addr,
        &second_credential,
        register_request("same-name"),
    )
    .await;
    let first_conn_id = match first_register {
        PbConnResponse::RegisterV2 { conn_id, .. } => conn_id,
        response => panic!("unexpected first register response: {response:?}"),
    };
    let second_conn_id = match second_register {
        PbConnResponse::RegisterV2 { conn_id, .. } => conn_id,
        response => panic!("unexpected second register response: {response:?}"),
    };
    assert_ne!(first_conn_id, second_conn_id);

    let status_request = PbConnRequest::Status(PbConnStatusReq::Service {
        direct_query: None,
        key: "same-name".to_string(),
    });
    for (credential, expected_conn_id) in [
        (&first_credential, first_conn_id),
        (&second_credential, second_conn_id),
    ] {
        let (_, _, response) =
            send_v2_request(server_addr, credential, status_request.clone()).await;
        let PbConnResponse::Status(PbConnStatusResp::Service { connections, .. }) = response else {
            panic!("unexpected scoped status response: {response:?}");
        };
        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].conn_id, expected_conn_id);
    }

    for admin_request in [
        AdminRequest::AuthStatus,
        AdminRequest::NamespaceAllocate,
        AdminRequest::KeyIssueScoped {
            namespace: 1,
            ttl_seconds: 60,
            label: None,
        },
        AdminRequest::ServiceList {
            key_id: None,
            page: 0,
            page_size: 100,
        },
        AdminRequest::ConnectionList {
            key_id: None,
            page: 0,
            page_size: 100,
        },
    ] {
        let (_, _, denied) = send_v2_request(
            server_addr,
            &first_credential,
            PbConnRequest::Admin(admin_request),
        )
        .await;
        let PbConnResponse::Error(denied) = denied else {
            panic!("temporary credential unexpectedly received an admin response");
        };
        assert_eq!(denied.code, "admin_permission_required");
    }

    let (_, _, revoked) = send_v2_request(
        server_addr,
        &admin_credential(),
        PbConnRequest::Admin(AdminRequest::KeyRevoke {
            key_id: first.metadata.key_id.as_u64(),
        }),
    )
    .await;
    assert!(matches!(
        revoked,
        PbConnResponse::Admin(AdminResponse::KeyRevoked(_))
    ));
    let mut byte = [0_u8; 1];
    let closed = timeout(READY, first_control.read(&mut byte))
        .await
        .expect("revoked control connection was not closed")
        .unwrap();
    assert_eq!(closed, 0);

    let (_, _, second_still_active) =
        send_v2_request(server_addr, &second_credential, status_request).await;
    assert!(matches!(
        second_still_active,
        PbConnResponse::Status(PbConnStatusResp::Service { .. })
    ));

    relay.stop().await;
}

#[tokio::test]
async fn revoking_subscriber_credential_closes_cross_credential_data_stream() {
    let config = auth_config();
    let [issued] = issue_before_start(&config, ["active-stream"]).await;
    let relay = InProcessRelay::start(config).await;
    let server_addr = relay.addr;

    let credential = parse_credential(&issued.credential).unwrap();
    let admin = admin_credential();
    let service = "revoked-stream";
    let mut control = TcpStream::connect(server_addr).await.unwrap();
    let control_session = ClientHeaderSession::new_v2(&admin).unwrap();
    let register = PbConnRequest::RegisterScoped {
        direct: None,
        need_codec: false,
        is_datagram: false,
        key: service.to_string(),
        namespace: issued.metadata.key_id.as_u64(),
        force_namespace: true,
        protocol_version: Some(2),
        client_instance_id: Some("active-stream-test".to_string()),
        heartbeat_interval_ms: Some(5_000),
        heartbeat_tolerance_ms: Some(15_000),
    };
    control_session
        .write_initial(&mut control, &register.encode().unwrap())
        .await
        .unwrap();
    let (mut control_read, mut control_write) = control.into_split();
    let mut control_reader = control_session.response_reader(&mut control_read).unwrap();
    let register_response = timeout(READY, control_reader.read_msg())
        .await
        .expect("register response timed out")
        .unwrap();
    assert!(matches!(
        PbConnResponse::decode(register_response).unwrap(),
        PbConnResponse::RegisterV2 { .. }
    ));

    let mut subscriber = TcpStream::connect(server_addr).await.unwrap();
    let subscriber_session = ClientHeaderSession::new_v2(&credential).unwrap();
    subscriber_session
        .write_initial(
            &mut subscriber,
            &PbConnRequest::Subcribe {
                data_protocol: None,
                key: service.to_string(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();

    let stream_request = timeout(READY, control_reader.read_msg())
        .await
        .expect("stream request timed out")
        .unwrap();
    let LocalServer::Stream {
        client_id,
        server_generation,
    } = LocalServer::decode(stream_request).unwrap()
    else {
        panic!("unexpected local server stream request");
    };
    let mut control_writer = control_session
        .continuation_writer(&mut control_write)
        .unwrap();
    control_writer
        .write_msg(
            &PbServerRequest::StreamAck {
                client_id,
                server_generation,
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();

    let mut provider = TcpStream::connect(server_addr).await.unwrap();
    let provider_session = ClientHeaderSession::new_v2(&admin).unwrap();
    provider_session
        .write_initial(
            &mut provider,
            &PbConnRequest::StreamScoped {
                data_protocol: None,
                key: service.to_string(),
                namespace: issued.metadata.key_id.as_u64(),
                dst_id: client_id,
                server_generation,
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();
    {
        let mut subscriber_reader = subscriber_session.response_reader(&mut subscriber).unwrap();
        let response = timeout(READY, subscriber_reader.read_msg())
            .await
            .expect("subscribe response timed out")
            .unwrap();
        assert!(matches!(
            PbConnResponse::decode(response).unwrap(),
            PbConnResponse::Subcribe { .. }
        ));
    }
    {
        let mut provider_reader = provider_session.response_reader(&mut provider).unwrap();
        let response = timeout(READY, provider_reader.read_msg())
            .await
            .expect("provider stream response timed out")
            .unwrap();
        assert!(matches!(
            PbConnResponse::decode(response).unwrap(),
            PbConnResponse::Stream { .. }
        ));
    }

    subscriber.write_all(b"ready").await.unwrap();
    let mut ready = [0_u8; 5];
    timeout(READY, provider.read_exact(&mut ready))
        .await
        .expect("active data stream did not forward")
        .unwrap();
    assert_eq!(&ready, b"ready");

    let (_, _, revoked) = send_v2_request(
        server_addr,
        &admin,
        PbConnRequest::Admin(AdminRequest::KeyRevoke {
            key_id: issued.metadata.key_id.as_u64(),
        }),
    )
    .await;
    assert!(matches!(
        revoked,
        PbConnResponse::Admin(AdminResponse::KeyRevoked(_))
    ));

    let mut byte = [0_u8; 1];
    let read = timeout(READY, subscriber.read(&mut byte))
        .await
        .expect("revoked subscriber data stream was not closed")
        .unwrap();
    assert_eq!(read, 0, "revoked subscriber data stream remained open");

    match timeout(Duration::from_millis(200), control_reader.read_msg()).await {
        Err(_) | Ok(Ok(_)) => {}
        Ok(Err(error)) => panic!("administrator registration was cancelled too: {error}"),
    }

    relay.stop().await;
}
