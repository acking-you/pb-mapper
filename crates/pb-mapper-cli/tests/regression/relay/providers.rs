//! Stale, slow and retired providers, and the replacements a subscribe waits for.
use super::*;

#[tokio::test]
async fn status_service_reports_registered_v2_control_connection() {
    let relay = InProcessRelay::start(auth_config()).await;

    let key = "sf-backend";
    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
    let (conn_id, generation) = register_v2_control(
        &mut reader,
        &mut writer,
        key,
        V2ControlSpec::new()
            .instance_id("regression-test-client")
            .response_timeout(READY),
    )
    .await;

    let request = PbConnStatusReq::Service {
        direct_query: None,
        key: key.to_string(),
    };
    let PbConnStatusResp::Service {
        direct: _,
        key: status_key,
        connections,
    } = read_status(relay.addr, request).await
    else {
        panic!("unexpected service status response");
    };

    assert_eq!(status_key, key);
    assert_eq!(connections.len(), 1);
    assert_eq!(connections[0].conn_id, conn_id);
    assert_eq!(connections[0].generation, generation);
    assert!(connections[0].healthy);

    relay.stop().await;
}

#[tokio::test]
async fn subscribe_retires_unacked_control_connection() {
    let relay = InProcessRelay::start(auth_config()).await;

    let key = "sf-backend";
    let (stale_ready_tx, stale_ready_rx) = oneshot::channel();
    let stale_task = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        stale_ready_tx,
        StaleEnd::IgnoreStream,
    ));
    stale_ready_rx.await.unwrap();

    let mut client = subscribe(relay.addr, key).await;
    let mut reader = get_header_msg_reader(&mut client).unwrap();
    let response = timeout(Duration::from_secs(4), reader.read_msg())
        .await
        .expect("subscribe did not finish after stale control timed out")
        .expect("the relay closed the subscriber's connection unanswered");
    assert_unavailable(response);

    // Subscribe failure and the manager's suspect sweep complete independently.
    timeout(Duration::from_secs(3), async {
        loop {
            let keys = read_status_keys(relay.addr).await;
            if !keys.iter().any(|candidate| candidate == key) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("unacked stale control connection kept key registered");

    stale_task.abort();
    relay.stop().await;
}

#[tokio::test]
async fn subscribe_waits_for_replacement_after_retiring_stale_control_connection() {
    let relay = InProcessRelay::start(auth_config()).await;

    let key = "sf-backend";
    let (stale_ready_tx, stale_ready_rx) = oneshot::channel();
    let (retired_tx, retired_rx) = oneshot::channel();
    let stale_task = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        stale_ready_tx,
        StaleEnd::IgnoreStreamUntilRetired(retired_tx),
    ));
    stale_ready_rx.await.unwrap();

    let (replacement_stream_tx, replacement_stream_rx) = oneshot::channel();
    let replacement_task = tokio::spawn({
        let addr = relay.addr;
        let key = key.to_string();
        async move {
            retired_rx.await.unwrap();
            serve_one_stream(
                addr,
                key,
                "replacement control",
                None,
                replacement_stream_tx,
            )
            .await;
        }
    });

    let mut client = subscribe(relay.addr, key).await;
    let mut reader = get_header_msg_reader(&mut client).unwrap();
    let response = timeout(Duration::from_secs(3), reader.read_msg())
        .await
        .expect("subscribe did not wait for replacement control connection")
        .unwrap();
    assert!(matches!(
        PbConnResponse::decode(response).unwrap(),
        PbConnResponse::Subcribe { .. }
    ));

    let stream = replacement_stream_rx.await.unwrap();
    drop(stream);
    stale_task.abort();
    replacement_task.abort();
    relay.stop().await;
}

/// As above, for a provider whose acknowledgements the relay has learned to
/// wait longer for: the subscriber's wait for a replacement runs from when
/// the relay gave up on the stale connection, which is later.
#[tokio::test]
async fn subscribe_waits_for_replacement_of_a_slow_provider() {
    let relay = InProcessRelay::start(auth_config()).await;

    let key = "slow-backend";
    let (stale_ready_tx, stale_ready_rx) = oneshot::channel();
    let (retired_tx, retired_rx) = oneshot::channel();
    let stale_task = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        stale_ready_tx,
        StaleEnd::AckLateThenIgnoreUntilRetired(retired_tx),
    ));
    stale_ready_rx.await.unwrap();

    // The first subscriber's acknowledgement comes late: the relay passes
    // over the provider for it, and it fails with nothing else to try. The
    // provider is readmitted, and acknowledgements from it are now awaited
    // for 825 ms.
    let mut first = subscribe(relay.addr, key).await;
    let mut reader = get_header_msg_reader(&mut first).unwrap();
    let refused = timeout(Duration::from_secs(5), reader.read_msg())
        .await
        .expect("the first subscriber was neither served nor refused");
    assert!(
        !refused.is_ok_and(|response| matches!(
            PbConnResponse::decode(response),
            Ok(PbConnResponse::Subcribe { .. })
        )),
        "a provider passed over for an acknowledgement served the stream anyway"
    );

    let (replacement_stream_tx, replacement_stream_rx) = oneshot::channel();
    let replacement_task = tokio::spawn({
        let addr = relay.addr;
        let key = key.to_string();
        async move {
            retired_rx.await.unwrap();
            serve_one_stream(
                addr,
                key,
                "replacement control",
                None,
                replacement_stream_tx,
            )
            .await;
        }
    });

    // The second is never acknowledged: 825 ms, then the two-second grace,
    // and the provider is retired, after which the replacement registers.
    let mut client = subscribe(relay.addr, key).await;
    let mut reader = get_header_msg_reader(&mut client).unwrap();
    let response = timeout(Duration::from_secs(6), reader.read_msg())
        .await
        .expect("subscribe did not wait for the slow provider's replacement")
        .unwrap();
    assert!(matches!(
        PbConnResponse::decode(response).unwrap(),
        PbConnResponse::Subcribe { .. }
    ));

    let stream = replacement_stream_rx.await.unwrap();
    drop(stream);
    stale_task.abort();
    replacement_task.abort();
    relay.stop().await;
}

/// A subscribe waiting for a replacement is served by any registration it
/// has not passed over that becomes usable inside its window, not only by a
/// new one: here an older registration the relay suspected for another
/// subscriber, which then answers that subscriber late.
#[tokio::test]
async fn a_waiting_subscribe_is_served_by_a_registration_that_recovers() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "recovering-backend";

    // The older registration, asked for the first subscriber's stream, which
    // it acknowledges only later.
    let older = TcpStream::connect(relay.addr).await.unwrap();
    let (mut older_read, mut older_write) = older.into_split();
    let mut older_reader = get_header_msg_reader(&mut older_read).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut older_write).unwrap();
        register_control_conn_parts(&mut older_reader, &mut writer, key).await;
    }
    let mut older_writer = get_header_msg_writer(&mut older_write).unwrap();
    let mut first = subscribe(relay.addr, key).await;
    let first_request = read_stream_request(&mut older_reader, "older").await;

    // A newer one, which answers nothing.
    let (newer_ready_tx, newer_ready_rx) = oneshot::channel();
    let newer = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        newer_ready_tx,
        StaleEnd::IgnoreStream,
    ));
    newer_ready_rx.await.unwrap();

    // The second subscriber is asked of the newer, passes it over at its
    // acknowledgement budget and, the older being suspected for the first,
    // waits for a replacement.
    let mut second = subscribe(relay.addr, key).await;
    timeout(READY, async {
        while read_service_health(relay.addr, key)
            .await
            .iter()
            .any(|&(_, healthy)| healthy)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the relay did not suspect both registrations");

    // The older answers the first subscriber, late: it is back in rotation,
    // and serves the second.
    acknowledge(&mut older_writer, first_request).await;
    let second_request = read_stream_request(&mut older_reader, "older").await;
    acknowledge(&mut older_writer, second_request).await;
    let _stream = open_stream(relay.addr, key, second_request).await;
    let mut reader = get_header_msg_reader(&mut second).unwrap();
    let response = timeout(READY, reader.read_msg())
        .await
        .expect("the waiting subscriber was neither served nor refused")
        .expect("the relay closed the waiting subscriber's connection unanswered");
    assert!(matches!(
        PbConnResponse::decode(response).unwrap(),
        PbConnResponse::Subcribe { .. }
    ));

    first.shutdown().await.unwrap();
    newer.abort();
    relay.stop().await;
}

/// A real `connect` tunnel through its publisher's retire-and-replace: the
/// first provider leaves its stream request unanswered, the relay retires it,
/// and a real `register` started then carries the tunnel's connection. Within
/// the client's first attempt as a rule; past it, on the attempt after, as
/// the relay no longer serves one it has given up.
#[tokio::test]
async fn a_connect_tunnel_is_served_by_the_replacement_of_a_retired_provider() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "replaced-backend";

    let (stale_ready_tx, stale_ready_rx) = oneshot::channel();
    let (retired_tx, retired_rx) = oneshot::channel();
    let stale_task = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        stale_ready_tx,
        StaleEnd::IgnoreStreamUntilRetired(retired_tx),
    ));
    stale_ready_rx.await.unwrap();

    let echo = tcp_echo(None).await;
    let replacement = tokio::spawn({
        let (backend, relay_addr) = (echo.addr(), relay.addr);
        async move {
            retired_rx.await.unwrap();
            run_server_side_cli_with_pinned_credential::<TcpStreamProvider, _>(
                backend,
                relay_addr,
                Arc::from(key),
                ServerTunnelOptions {
                    need_codec: false,
                    is_datagram: false,
                    keep_alive: false,
                    namespace: None,
                    force_namespace: false,
                },
                None,
                admin_credential(),
            )
            .await;
        }
    });

    let local = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = local.local_addr().unwrap();
    let tunnel = tokio::spawn(with_bound_listener(
        local,
        run_client_side_cli_with_callback::<BoundListener, _>(
            local_addr,
            relay.addr,
            Arc::from(key),
            false,
            None,
        ),
    ));

    let mut app = TcpStream::connect(local_addr).await.unwrap();
    app.write_all(PROBE).await.unwrap();
    let mut echoed = vec![0; PROBE.len()];
    // A hang bound: the client gives a stream's setup five seconds, and the
    // relay retires the first provider about 2.3 s into it.
    timeout(Duration::from_secs(10), app.read_exact(&mut echoed))
        .await
        .expect("the tunnel's connection was not served")
        .expect("the tunnel closed its connection instead of serving it");
    assert_eq!(echoed, PROBE);

    tunnel.abort();
    replacement.abort();
    stale_task.abort();
    relay.stop().await;
}

#[tokio::test]
async fn subscribe_bypasses_acked_control_connection_without_stream() {
    let relay = InProcessRelay::start(auth_config()).await;

    let key = "sf-backend";
    let (healthy_ready_tx, healthy_ready_rx) = oneshot::channel();
    let (stream_tx, stream_rx) = oneshot::channel();
    let healthy_task = tokio::spawn(serve_one_stream(
        relay.addr,
        key.to_string(),
        "healthy control",
        Some(healthy_ready_tx),
        stream_tx,
    ));
    healthy_ready_rx.await.unwrap();

    let (stale_ready_tx, stale_ready_rx) = oneshot::channel();
    let stale_task = tokio::spawn(stale_control(
        relay.addr,
        key.to_string(),
        stale_ready_tx,
        StaleEnd::AckStream,
    ));
    stale_ready_rx.await.unwrap();

    let mut client = subscribe(relay.addr, key).await;
    let mut reader = get_header_msg_reader(&mut client).unwrap();
    let response = timeout(Duration::from_millis(2_000), reader.read_msg())
        .await
        .expect("subscribe did not bypass acked control without stream quickly")
        .unwrap();
    assert!(matches!(
        PbConnResponse::decode(response).unwrap(),
        PbConnResponse::Subcribe { .. }
    ));

    let stream = stream_rx.await.unwrap();
    drop(stream);
    healthy_task.abort();
    stale_task.abort();
    relay.stop().await;
}
