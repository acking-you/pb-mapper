//! What a session's video starts from: the backend's description, its rate model, the codec and the controller.
use super::*;

/// A screen whose backend encodes H.265 until `broken`, then fails as a
/// GPU's H.265 encoder that stopped encoding does. It keeps the bitrate
/// each H.265 picture was encoded at.
struct Hevc {
    broken: Arc<AtomicBool>,
    bitrates: Arc<Mutex<Vec<u32>>>,
}

impl crate::Backend for Hevc {
    fn display(&mut self) -> Result<crate::Display> {
        crate::Backend::display(&mut Pixel)
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn capture_video(
        &mut self,
        _: &crate::DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        rate: crate::VideoRate,
    ) -> Result<Option<crate::EncodedFrame>> {
        if codec == VideoCodec::H265 && self.broken.load(Ordering::SeqCst) {
            return Err(crate::BackendError::new(
                crate::FailureKind::EncoderFailed { codec },
                "the encoder stopped",
            )
            .into());
        }
        if codec == VideoCodec::H265 {
            self.bitrates.lock().push(rate.bitrate);
        }
        Ok(Some(crate::EncodedFrame {
            format: crate::VideoFormat {
                codec,
                width: 10,
                height: 10,
                keyframe,
                ..crate::VideoFormat::default()
            },
            bytes: vec![1],
        }))
    }
    fn input(&mut self, _: &crate::Input) -> Result<()> {
        Err(error("read-only test backend"))
    }
    fn release(&mut self) {}
    /// It can lock, says nothing of its OS, and answers H.265 from a cache,
    /// whether asked or not: the host keeps H.265 off after a failure anyway.
    fn describe(&mut self, _: bool) -> Result<crate::Description> {
        Ok(crate::Description {
            display: self.display()?,
            caps: BackendCaps {
                h265: true,
                lock: true,
                ..BackendCaps::default()
            },
        })
    }
}

/// A backend slower to describe itself than `Accepted` waits leaves its
/// session with what its launcher falls back to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_description_falls_back_to_the_launcher() {
    struct Late;
    impl crate::Backend for Late {
        fn display(&mut self) -> Result<crate::Display> {
            crate::Backend::display(&mut Pixel)
        }
        fn input(&mut self, _: &crate::Input) -> Result<()> {
            Err(error("read-only test backend"))
        }
        fn release(&mut self) {}
        fn describe(&mut self, _: bool) -> Result<crate::Description> {
            std::thread::sleep(BACKEND_ANSWER_WAIT + Duration::from_millis(500));
            Ok(crate::Description {
                display: self.display()?,
                caps: BackendCaps::default(),
            })
        }
    }
    let relay = pb_mapper_testkit::Relay::start("desktop-late").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let fallback = BackendCaps {
        lock: true,
        os: Some(crate::HostOs::Windows),
        rate_model: RateModel::Timestamp,
        ..BackendCaps::default()
    };
    let host = Host::builder(options())
        .launch(Arc::new(Launcher::new(|| Ok(Late), fallback)))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let (mut viewer, answer) = authenticate(
        &client,
        &invitation,
        invitation.token_text(),
        vec![VideoCodec::Jpeg],
    )
    .await;
    let HostMessage::Accepted { capabilities, .. } = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(capabilities, ["lock", "os_windows"]);
    assert_eq!(rate_model(&mut viewer).await, RateModel::Timestamp);
    host.stop().await.unwrap();
}

/// Every viewer's QoS starts at the rate model its backend describes, a
/// viewer who joins the room included; a backend that names none starts
/// at `nominal`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_viewer_starts_at_the_backends_rate_model() {
    struct Stamped;
    impl crate::Backend for Stamped {
        fn display(&mut self) -> Result<crate::Display> {
            crate::Backend::display(&mut Pixel)
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            crate::Backend::capture(&mut Pixel)
        }
        fn input(&mut self, _: &crate::Input) -> Result<()> {
            Err(error("read-only test backend"))
        }
        fn release(&mut self) {}
        fn describe(&mut self, _: bool) -> Result<crate::Description> {
            Ok(crate::Description {
                display: self.display()?,
                caps: BackendCaps {
                    rate_model: RateModel::Timestamp,
                    ..BackendCaps::default()
                },
            })
        }
    }
    let relay = pb_mapper_testkit::Relay::start("desktop-rate-model").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let host = Host::builder(options())
        .backend(|| Ok(Stamped))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let (mut first, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::Jpeg]).await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    assert_eq!(rate_model(&mut first).await, RateModel::Timestamp);
    let (mut joined, answer) =
        authenticate(&client, &invitation, token, vec![VideoCodec::Jpeg]).await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    assert_eq!(rate_model(&mut joined).await, RateModel::Timestamp);
    drop((first, joined));
    host.stop().await.unwrap();

    let host = Host::builder(options())
        .backend(|| Ok(Pixel))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let (mut viewer, answer) = authenticate(
        &client,
        &invitation,
        invitation.token_text(),
        vec![VideoCodec::Jpeg],
    )
    .await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    assert_eq!(rate_model(&mut viewer).await, RateModel::Nominal);
    drop(viewer);
    host.stop().await.unwrap();
}

/// The encoder bitrate of the next `Stats`, past a video unit's payload
/// record.
async fn encoder_bitrate(viewer: &mut Viewer) -> u32 {
    loop {
        match wire::read_header(&mut viewer.stream, Duration::from_secs(5))
            .await
            .unwrap()
            .unwrap()
        {
            HostMessage::Stats(stats) => return stats.encoder_bitrate,
            HostMessage::Video { .. } => {
                wire::read_payload(&mut viewer.stream).await.unwrap();
            }
            _ => {}
        }
    }
}

/// A one-pixel desktop whose encoder makes a byte of whatever codec it is
/// asked for.
struct Encoding;

impl crate::Backend for Encoding {
    fn display(&mut self) -> Result<crate::Display> {
        crate::Backend::display(&mut Pixel)
    }
    fn capture(&mut self) -> Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn capture_video(
        &mut self,
        _: &crate::DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        _: crate::VideoRate,
    ) -> Result<Option<crate::EncodedFrame>> {
        Ok(Some(crate::EncodedFrame {
            format: crate::VideoFormat {
                codec,
                width: 10,
                height: 10,
                keyframe,
                ..crate::VideoFormat::default()
            },
            bytes: vec![1],
        }))
    }
    fn input(&mut self, _: &crate::Input) -> Result<()> {
        Err(error("read-only test backend"))
    }
    fn release(&mut self) {}
}

/// A session whose viewer's connection closes leaves the host the rate it
/// ended at, which the next session of its preset that opens a room starts
/// from; one the host ended leaves nothing, one that joins a room starts at
/// its preset's start, and one the record started that measured nothing
/// leaves the record as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_connection_starts_the_next_session_no_higher() {
    let relay = pb_mapper_testkit::Relay::start("desktop-closing-rate").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let host = Host::builder(options())
        .backend(|| Ok(Encoding))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let connect = || authenticate(&client, &invitation, token.clone(), vec![VideoCodec::H264]);
    let record = || *host.shared.closing_rate.lock();

    // Disconnect, from the host, leaves nothing.
    let (mut first, answer) = connect().await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    let start = encoder_bitrate(&mut first).await;
    host.end_session();
    until(|| host.status().viewer.is_none()).await;
    assert_eq!(record(), None);
    drop(first);

    // A connection that closes leaves Balanced's start, at 1080p.
    let (second, answer) = connect().await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    until(|| host.status().viewer.is_some()).await;
    drop(second);
    until(|| record().is_some()).await;
    let closed = record().unwrap();
    assert_eq!(closed.preset, QualityPreset::Balanced);
    assert!((closed.bpf - 66_667.0).abs() < 1.0, "{closed:?}");

    // Had it ended at half that, the next session starts there; closing
    // before its own link moved anything, it leaves that record, end and
    // all, rather than renewing it.
    let half = ClosingRate {
        bpf: closed.bpf / 2.0,
        ..closed
    };
    *host.shared.closing_rate.lock() = Some(half);
    let (mut third, answer) = connect().await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    let lowered = encoder_bitrate(&mut third).await;
    assert!(
        (i64::from(lowered) * 2 - i64::from(start)).abs() <= 4,
        "{lowered} after {start}"
    );
    drop(third);
    until(|| host.status().viewer.is_none()).await;
    assert_eq!(record(), Some(half));

    // A viewer that joins a room starts at the preset's start: the room's
    // encoder runs at the least of its viewers' rates.
    let (mut opened, answer) = connect().await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    let lowered = encoder_bitrate(&mut opened).await;
    let (mut joined, answer) = connect().await;
    assert!(matches!(answer, HostMessage::Accepted { .. }), "{answer:?}");
    until(|| host.status().viewers.len() == 2).await;
    assert_eq!(encoder_bitrate(&mut joined).await, start);
    assert!(lowered < start, "{lowered} after {start}");
    drop((opened, joined));
    host.stop().await.unwrap();
}

/// The only test that breaks an H.265 encoder: that turns H.265 off for
/// the whole test process.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h265_needs_both_ends_and_ends_with_its_encoder() {
    let relay = pb_mapper_testkit::Relay::start("desktop-h265").await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let broken = Arc::new(AtomicBool::new(false));
    let bitrates = Arc::new(Mutex::new(Vec::new()));
    let (encoder, encoded) = (broken.clone(), bitrates.clone());
    let host = Host::builder(options())
        .backend(move || {
            Ok(Hevc {
                broken: encoder.clone(),
                bitrates: encoded.clone(),
            })
        })
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let token = invitation.token_text();
    let h265 = || vec![CAPABILITY_H265.to_string()];
    let codec = |answer: &HostMessage| match answer {
        HostMessage::Accepted {
            codec,
            capabilities,
            ..
        } => {
            // What this session's backend described, nothing more.
            assert_eq!(capabilities, &[crate::protocol::CAPABILITY_LOCK]);
            Some(*codec)
        }
        _ => None,
    };

    // A viewer that does not decode H.265 gets what every v2 host gives.
    let (viewer, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::H264]).await;
    assert_eq!(codec(&answer), Some(VideoCodec::H264));
    drop(viewer);
    until(|| host.status().viewer.is_none()).await;
    // H.265 is a capability, never a codec offered.
    let (_, answer) =
        authenticate(&client, &invitation, token.clone(), vec![VideoCodec::H265]).await;
    assert_eq!(rejected(&answer), Some(RejectReason::InvalidRequest));

    // Both ends can: H.265, and its video.
    let (mut viewer, answer) = authenticate_with(
        &client,
        &invitation,
        token.clone(),
        vec![VideoCodec::H264],
        h265(),
    )
    .await;
    assert_eq!(codec(&answer), Some(VideoCodec::H265));
    // The encoder fails once video flows: the session ends, and says so.
    let mut videos = 0;
    let reason = loop {
        match next(&mut viewer).await {
            Some(HostMessage::Video { seq, .. }) => {
                videos += 1;
                if videos == 3 {
                    broken.store(true, Ordering::SeqCst);
                }
                let receipt = ViewerMessage::Received { seq, at_us: None };
                wire::write_message(&mut viewer.stream, &receipt, None)
                    .await
                    .unwrap();
            }
            Some(HostMessage::Stopped { reason, .. }) => break reason,
            Some(_) => {}
            None => panic!("closed without Stopped"),
        }
    };
    assert_eq!(reason, StopReason::CaptureFailed);
    // Its first IDR was budgeted for the 10×10 display the backend
    // reported, not for the viewer's 1080p bounds: the first unit's size
    // changed nothing.
    let encoded = bitrates.lock().clone();
    assert!(
        encoded.len() >= 3 && encoded.iter().all(|bitrate| *bitrate == encoded[0]),
        "{encoded:?}"
    );
    drop(viewer);
    until(|| host.status().viewer.is_none()).await;
    // The reconnect gets H.264, from this process on.
    let (_viewer, answer) =
        authenticate_with(&client, &invitation, token, vec![VideoCodec::H264], h265()).await;
    assert_eq!(codec(&answer), Some(VideoCodec::H264));
    host.stop().await.unwrap();
}

/// A viewer that reaches the host directly gets its video under the
/// controller the host registered with, which the host's end of the session
/// names; the viewer's end sends under Cubic. This host asks for BBR, which
/// no end has by default, so the test fails if the host stops registering
/// with its own; outside tests that is `VIDEO_CONGESTION`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_video_goes_out_under_the_hosts_controller() {
    let relay = pb_mapper_testkit::Relay::start_with_direct(
        "desktop-direct-congestion",
        Some(pb_mapper_testkit::loopback_direct()),
    )
    .await;
    let client = Client::from_credential(
        relay.addr().to_string(),
        pb_mapper_testkit::admin_credential(),
        true,
        None,
    );
    let mut options = HostOptions::new("desktop:direct-congestion");
    options.allow_direct = true;
    options.sender_congestion = Some(CongestionControl::Bbr);
    let host = Host::builder(options)
        .backend(|| Ok(Pixel))
        .start(&client)
        .await
        .unwrap();
    let invitation = host.invitation().clone();
    let (socket, connection) = client
        .connect_tcp(
            invitation.service.clone(),
            ConnectOptions {
                path: PathPolicy::Auto,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // The handshake crosses the session, so both ends have opened it.
    let stream = security::client(invitation.fingerprint)
        .unwrap()
        .connect(
            quinn::rustls::pki_types::ServerName::try_from(security::NAME).unwrap(),
            socket,
        )
        .await
        .unwrap();
    let link = |diagnostics: pb_mapper_client::sdk::TunnelDiagnostics| {
        diagnostics
            .direct
            .and_then(|direct| direct.link)
            .map(|link| (link.transport, link.congestion))
    };
    let quic = pb_mapper_client::sdk::DirectTransport::Quic;
    assert_eq!(
        link(host.shared.registration.diagnostics()),
        Some((quic, Some(CongestionControl::Bbr)))
    );
    assert_eq!(
        link(connection.diagnostics()),
        Some((quic, Some(CongestionControl::Cubic)))
    );
    drop(stream);
    host.stop().await.unwrap();
}
