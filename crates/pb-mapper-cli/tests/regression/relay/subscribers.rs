//! Subscribers that give up or leave, and a subscribe that runs out its bound.
use super::*;

/// A subscriber that gives up, as a client does once its attempt runs out,
/// closes its connection while the relay still waits for a stream on its
/// behalf. The relay stops waiting then: a stream the provider opens for it
/// afterwards is dropped, not set up for a subscriber that has gone.
#[tokio::test]
async fn a_stream_is_not_set_up_for_a_subscriber_that_gave_up() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "late-backend";

    // A provider that acknowledges at once and opens its stream only later.
    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, key).await;
    }
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();

    let subscriber = subscribe(relay.addr, key).await;
    let (client_id, server_generation) = read_stream_request(&mut reader, "provider").await;
    let ack = PbServerRequest::StreamAck {
        client_id,
        server_generation,
    }
    .encode()
    .unwrap();
    writer.write_msg(&ack).await.unwrap();

    drop(subscriber);
    let mut data = TcpStream::connect(relay.addr).await.unwrap();
    let request = PbConnRequest::Stream {
        data_protocol: None,
        key: key.to_string(),
        dst_id: client_id,
        server_generation,
    }
    .encode()
    .unwrap();
    get_header_msg_writer(&mut data)
        .unwrap()
        .write_msg(&request)
        .await
        .unwrap();
    let mut data_reader = get_header_msg_reader(&mut data).unwrap();
    let answer = timeout(READY, data_reader.read_msg())
        .await
        .expect("the relay neither set the stream up nor dropped it");
    assert!(
        !answer.is_ok_and(|bytes| !bytes.is_empty()),
        "the relay set a stream up for a subscriber that had gone"
    );

    relay.stop().await;
}

/// A subscriber that leaves while the relay waits for its provider to
/// acknowledge the stream request does not take the relay's verdict on that
/// acknowledgement with it: one that comes after the subscriber left, inside
/// the provider's budget, keeps the registration in rotation (its stream,
/// which no one takes, is dropped), and one that never comes has it suspected
/// at the budget, so that later subscribes pass it over, as if the subscriber
/// had stayed.
#[tokio::test]
async fn a_subscriber_that_leaves_does_not_spare_a_silent_provider() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "silent-backend";

    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, key).await;
    }
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();

    // Each subscriber leaves as soon as the provider is asked, well inside
    // the relay's first acknowledgement budget of 300 ms.
    let mut subscriber = subscribe(relay.addr, key).await;
    let request = read_stream_request(&mut reader, "provider").await;
    subscriber.shutdown().await.unwrap();
    acknowledge(&mut writer, request).await;
    let _stream = open_stream(relay.addr, key, request).await;
    closed_by_relay(&mut subscriber).await;
    assert!(
        read_service_health(relay.addr, key)
            .await
            .iter()
            .all(|&(_, healthy)| healthy),
        "a provider that acknowledged in time was suspected because its subscriber had left"
    );

    let mut subscriber = subscribe(relay.addr, key).await;
    read_stream_request(&mut reader, "provider").await;
    subscriber.shutdown().await.unwrap();
    closed_by_relay(&mut subscriber).await;
    // Suspected, or, two seconds on, retired for its silence.
    assert!(
        !read_service_health(relay.addr, key)
            .await
            .iter()
            .any(|&(_, healthy)| healthy),
        "a provider that never acknowledged was not suspected because its subscriber had left"
    );

    relay.stop().await;
}

/// A subscriber that leaves after its provider acknowledged still has that
/// provider judged on the stream it owes: one that opens none is suspected
/// once the stream is due, as if the subscriber had stayed. No other
/// registration is asked for a stream on behalf of a subscriber that has gone.
#[tokio::test]
async fn a_subscriber_that_leaves_does_not_spare_a_provider_that_opens_no_stream() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "streamless-backend";

    // An older registration, which the relay would ask next.
    let sibling = TcpStream::connect(relay.addr).await.unwrap();
    let (mut sibling_read, mut sibling_write) = sibling.into_split();
    let mut sibling_reader = get_header_msg_reader(&mut sibling_read).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut sibling_write).unwrap();
        register_control_conn_parts(&mut sibling_reader, &mut writer, key).await;
    }
    // The newest, asked first: it acknowledges, and opens nothing.
    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    let provider = {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, key).await
    };
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();

    let mut subscriber = subscribe(relay.addr, key).await;
    let request = read_stream_request(&mut reader, "provider").await;
    acknowledge(&mut writer, request).await;
    subscriber.shutdown().await.unwrap();
    closed_by_relay(&mut subscriber).await;
    // Suspected, or, two seconds on, retired for its silence.
    assert!(
        !read_service_health(relay.addr, key)
            .await
            .contains(&(provider, true)),
        "a provider that opened no stream was not suspected because its subscriber had left"
    );
    assert!(
        timeout(Duration::from_millis(500), sibling_reader.read_msg())
            .await
            .is_err(),
        "another registration was asked for a stream after its subscriber had left"
    );

    relay.stop().await;
}

/// Late for the relay's first acknowledgement budget of 300 ms, which it then
/// doubles to 600 ms; what the relay learns from it, a quarter of three
/// times this on top of three quarters of that, is about 1.6 s.
const SLOW_ACK: Duration = Duration::from_millis(1_500);

/// A subscriber that leaves before a slow provider's acknowledgement does not
/// take what that acknowledgement teaches the relay with it: one that comes
/// past its budget still lengthens the relay's wait for the next, as if the
/// subscriber had stayed, so the next subscribe that provider answers as
/// slowly is served.
#[tokio::test]
async fn a_subscriber_that_leaves_does_not_take_a_late_acknowledgement_with_it() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "late-ack-backend";

    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, key).await;
    }
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();

    let mut first = subscribe(relay.addr, key).await;
    let request = read_stream_request(&mut reader, "provider").await;
    first.shutdown().await.unwrap();
    tokio::time::sleep(SLOW_ACK).await;
    acknowledge(&mut writer, request).await;
    closed_by_relay(&mut first).await;

    // A second past the stream request: inside what the relay learned, and
    // 400 ms past the 600 ms it would wait without it.
    let mut second = subscribe(relay.addr, key).await;
    let request = read_stream_request(&mut reader, "provider").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    acknowledge(&mut writer, request).await;
    let _stream = open_stream(relay.addr, key, request).await;
    let mut second_reader = get_header_msg_reader(&mut second).unwrap();
    let response = timeout(READY, second_reader.read_msg())
        .await
        .expect("the second subscriber was neither served nor refused")
        .expect("the relay closed the second subscriber's connection unanswered");
    assert!(
        matches!(
            PbConnResponse::decode(response).unwrap(),
            PbConnResponse::Subcribe { .. }
        ),
        "the relay did not learn from an acknowledgement that came after its subscriber had left"
    );

    relay.stop().await;
}

/// A subscriber the relay has not served when its five-second setup bound
/// runs out gets the retryable refusal it would get from a relay with no
/// registration to serve it, not a closed connection, which its client counts
/// as a failed transport. Here the only provider is one the relay has learned
/// to wait about two seconds for, and it answers nothing: the wait for its
/// replacement would run past the bound.
#[tokio::test]
async fn a_subscribe_that_runs_out_its_setup_bound_is_refused() {
    let relay = InProcessRelay::start(auth_config()).await;
    let key = "slowest-backend";

    let control = TcpStream::connect(relay.addr).await.unwrap();
    let (mut reader_stream, mut writer_stream) = control.into_split();
    let mut reader = get_header_msg_reader(&mut reader_stream).unwrap();
    {
        let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();
        register_control_conn_parts(&mut reader, &mut writer, key).await;
    }
    let mut writer = get_header_msg_writer(&mut writer_stream).unwrap();

    // Acknowledged two seconds late, for a subscriber that has left: the
    // relay learns to wait 1.95 s, and then for the suspected provider's
    // replacement until twice that past it.
    let mut first = subscribe(relay.addr, key).await;
    let request = read_stream_request(&mut reader, "provider").await;
    first.shutdown().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    acknowledge(&mut writer, request).await;
    closed_by_relay(&mut first).await;

    let mut second = subscribe(relay.addr, key).await;
    let asked = tokio::time::Instant::now();
    read_stream_request(&mut reader, "provider").await;
    let mut second_reader = get_header_msg_reader(&mut second).unwrap();
    let response = timeout(Duration::from_secs(8), second_reader.read_msg())
        .await
        .expect("the subscriber was neither served nor refused")
        .expect("the relay closed the subscriber's connection unanswered");
    assert_unavailable(response);
    // Not the refusal that ends a shorter wait for a replacement, at about
    // 2.8 s, which a relay that had not learned the budget would send.
    assert!(
        asked.elapsed() >= Duration::from_secs(4),
        "refused after {:?}, before the setup bound",
        asked.elapsed()
    );

    relay.stop().await;
}

/// Wait for the relay to close `subscriber`'s connection, which it does once
/// it is done with the subscribe, verdicts included.
async fn closed_by_relay(subscriber: &mut TcpStream) {
    let mut byte = [0_u8; 1];
    let read = timeout(READY, subscriber.read(&mut byte))
        .await
        .expect("the relay kept the connection of a subscriber that had left");
    assert!(
        !read.is_ok_and(|read| read > 0),
        "the relay answered a subscriber that had left"
    );
}

#[tokio::test]
async fn subscribe_missing_key_closes_without_hanging() {
    let relay = InProcessRelay::start(auth_config()).await;

    let mut stream = subscribe(relay.addr, "missing-key").await;
    let mut reader = get_header_msg_reader(&mut stream).unwrap();
    // Well inside the 2.5 s a subscribe would wait for a provider to appear.
    let result = timeout(Duration::from_secs(1), reader.read_msg())
        .await
        .expect("missing-key subscribe hung instead of closing");
    let response = PbConnResponse::decode(result.unwrap()).unwrap();
    let PbConnResponse::Error(error) = response else {
        panic!("expected structured missing-service error");
    };
    assert_eq!(error.code, "service_not_available");

    relay.stop().await;
}
