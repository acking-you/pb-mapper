use super::*;

/// A native agent and a desktop controller share only the temporary
/// files and text the host elected to expose. Revocation ends both paths.
#[tokio::test]
async fn exchange_crosses_both_authenticated_channels_until_control_is_revoked() {
    use base64::engine::general_purpose::STANDARD;
    use pb_mapper_core::test_support::TempPath;
    use pb_mapper_desktop_viewer::{DesktopExchange as Endpoint, Viewer};
    use pb_mapper_exchange::MAX_CHUNK;
    let relay =
        Relay::start_with_direct("gateway-share", Some(pb_mapper_testkit::loopback_direct())).await;
    let options = ConnectOptions::default();
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    let machine = Machine::start(&client, "gw-share", options).await;
    let peer = Viewer::exchange_peer(
        client.clone(),
        machine.desktop.invitation().clone(),
        options,
    );
    let viewer = Endpoint::Remote(peer);
    let invitation = machine.computer.invitation().clone();
    let fleet = fleet_of(
        client,
        options,
        vec![Computer {
            id: "box".into(),
            name: "Box".into(),
            source: Source::Added,
            computer: Some(invitation),
            desktop: None,
        }],
    )
    .await;
    let token = generate_token().unwrap();
    let gateway = Gateway::start(fleet.clone(), GatewayOptions::new(0, token.clone()))
        .await
        .unwrap();
    let agent = Agent::new(&gateway, &token);
    let tool = async |name: &str, args: Value| {
        agent
            .post(&format!("/v1/computers/box/tools/{name}"), args)
            .await
            .json()
    };

    assert!(viewer.snapshot(None).await.is_err());
    assert_eq!(tool("exchange_status", json!({})).await["ok"], false);
    let dir = TempPath::new("exchange");
    std::fs::create_dir(&dir).unwrap();
    let room = machine.desktop.enable_exchange(&dir, false).unwrap();
    let host = Endpoint::Host(room.clone());
    host.publish(false, "ready").await.unwrap();
    let clipboard = tool("share_clipboard", json!({"text":"test 文本"})).await;
    assert_eq!(clipboard["ok"], true, "{clipboard}");
    let snap = viewer.snapshot(None).await.unwrap().unwrap();
    let original = viewer.clone().in_session(&snap.session).unwrap();
    assert_eq!(snap.messages[0].text, "ready");
    assert_eq!(snap.clipboard.unwrap().text, "test 文本");
    assert!(viewer.open_ssh().await.is_err());
    // While the host withholds SSH, from the start or later in the same
    // exchange, even an authenticated agent gets no account hint, profile
    // or local route.
    for offered in [false, true] {
        room.allow_ssh(offered);
        let pin = json!({"exchange_session":snap.session});
        assert_eq!(tool("ssh_profile", pin.clone()).await["ok"], offered);
        room.allow_ssh(false);
        for name in ["ssh_profile", "open_ssh"] {
            let denied = tool(name, pin.clone()).await;
            assert_eq!(denied["error"]["kind"], "disabled", "{denied}");
        }
    }

    // Nor does it take anyone's clipboard text once its owner withheld
    // that: what was shared is gone, each viewer is told before it sends
    // more, and files and messages stay.
    let current = async || viewer.snapshot(Some(0)).await.unwrap().unwrap();
    current().await;
    assert!(viewer.takes_clipboard());
    room.allow_clipboard(false);
    assert!(current().await.clipboard.is_none());
    assert!(!viewer.takes_clipboard());
    assert!(viewer.publish(true, "a password").await.is_err());
    let denied = tool("share_clipboard", json!({"text":"a password"})).await;
    assert_eq!(denied["error"]["kind"], "disabled", "{denied}");
    let left = current().await;
    assert!(left.clipboard.is_none() && left.messages.len() == 1);
    room.allow_clipboard(true);
    current().await;
    assert!(viewer.takes_clipboard());

    let first = vec![0xab; MAX_CHUNK];
    let begin = tool(
        "send_file",
        json!({"name":"a.bin","size":first.len()+3,"base64":STANDARD.encode(&first)}),
    )
    .await;
    let id = begin["result"]["id"].as_str().unwrap();
    assert!(
        viewer
            .snapshot(None)
            .await
            .unwrap()
            .unwrap()
            .files
            .is_empty()
    );
    let end = tool(
        "send_file",
        json!({"name":"a.bin","size":first.len()+3,"offset":first.len(),
        "id":id,"base64":STANDARD.encode([0,1,255])}),
    )
    .await;
    assert_eq!(end["result"]["file"]["id"], id, "{end}");
    let saved = TempPath::new("received");
    let file = viewer.save_file(id, &saved, |_, _| {}).await.unwrap();
    let mut expected = first;
    expected.extend_from_slice(&[0, 1, 255]);
    assert_eq!(std::fs::read(&saved).unwrap(), expected);
    // The viewer has only an exchange connection. Its transfer must
    // actually take the direct path when all three endpoints allow it.
    let path = machine.desktop.metrics();
    assert!(path.sessions.active_direct > 0);
    assert!(
        path.traffic.direct.sent >= expected.len() as u64,
        "{:?}",
        path.traffic
    );
    assert_eq!(file.sha256, end["result"]["file"]["sha256"]);
    // The raw HTTP form transfers multiple device blocks in one action.
    let mut request = format!(
        "PUT /v1/computers/box/files/a%20copy.bin HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nPb-Mapper-Action-Id: upload\r\nPb-Mapper-Exchange-Session: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        agent.host, agent.bearer, snap.session, expected.len()
    ).into_bytes();
    request.extend_from_slice(&expected);
    let sent = raw(agent.addr, &request).await;
    let result = sent.json();
    assert_eq!(
        result["result"]["receipt"]["action_id"], "upload",
        "{result}"
    );
    assert_eq!(result["result"]["file"]["name"], "a copy.bin");
    let streamed = result["result"]["file"]["id"].as_str().unwrap();
    let received = agent
        .get(&format!("/v1/computers/box/files/{streamed}"))
        .await;
    assert_eq!(
        received.header("pb-mapper-sha256"),
        Some(file.sha256.as_str())
    );
    assert!(received.body == expected);
    let reply = viewer
        .send_file(&saved, "copy.bin", |_, _| {})
        .await
        .unwrap();
    let tail = tool("receive_file", json!({"id":reply.id,"offset":MAX_CHUNK})).await;
    assert_eq!(tail["result"]["base64"], "AAH/");
    assert_eq!(tail["result"]["done"], true);
    assert_eq!(
        tool("send_message", json!({"text":"done"})).await["ok"],
        true
    );
    assert_eq!(
        host.snapshot(None).await.unwrap().unwrap().messages[1].text,
        "done"
    );

    // A withheld download and a cancelled download never overwrite or
    // leave a partial file in the recipient's chosen directory.
    assert!(viewer.save_file(id, &saved, |_, _| {}).await.is_err());
    assert_eq!(std::fs::read(&saved).unwrap(), expected);
    let interrupted = TempPath::new("interrupted");
    let (started, mut cancel) = tokio::sync::mpsc::channel(1);
    tokio::select! {
        biased;
        _ = cancel.recv() => (),
        _ = viewer.save_file(id, &interrupted, |_, _| { let _ = started.try_send(()); }) =>
            panic!("the download finished without a cancellation point"),
    }
    assert!(!interrupted.exists());

    // An automatic clipboard publisher that outlives a host restart
    // cannot write its old text into the replacement exchange.
    machine.desktop.disable_exchange();
    let next = machine.desktop.enable_exchange(&dir, false).unwrap();
    let fresh = Endpoint::Host(next);
    assert!(host.snapshot(None).await.is_err());
    assert!(original.publish(true, "previous clipboard").await.is_err());
    let new_state = fresh.snapshot(None).await.unwrap().unwrap();
    assert!(new_state.clipboard.is_none());
    assert!(new_state.messages.is_empty() && new_state.files.is_empty());
    assert_ne!(new_state.session, snap.session);
    // The agent must also honor the session returned by exchange_status.
    let status = tool("exchange_status", json!({})).await;
    assert_eq!(status["result"]["snapshot"]["session"], new_state.session);
    let stale = tool(
        "share_clipboard",
        json!({"exchange_session":snap.session,"text":"stale"}),
    )
    .await;
    assert_eq!(stale["ok"], false);
    assert_eq!(stale["error"]["kind"], "stale");
    assert_eq!(
        viewer.snapshot(None).await.unwrap().unwrap().session,
        new_state.session
    );
    assert!(original.publish(true, "previous clipboard").await.is_err());
    assert!(
        fresh
            .snapshot(None)
            .await
            .unwrap()
            .unwrap()
            .clipboard
            .is_none()
    );
    machine.desktop.set_control_allowed(false);
    assert!(fresh.snapshot(None).await.is_err());
    assert!(viewer.snapshot(None).await.is_err());
    assert_eq!(tool("exchange_status", json!({})).await["ok"], false);
    gateway.stop().await;
    fleet.close().await;
    machine.stop().await;
}
