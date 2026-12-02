use super::*;
use crate::Input;

#[test]
fn input_reaches_only_the_desktop_the_host_expected() {
    /// The bound desktop, which the test changes under the host.
    struct Bound {
        context: DesktopContext,
        injected: u32,
    }
    impl Backend for Bound {
        fn display(&mut self) -> Result<crate::Display> {
            Ok(self.context.display.clone())
        }
        fn context(&mut self) -> Result<DesktopContext> {
            Ok(self.context.clone())
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            Ok(vec![])
        }
        fn input(&mut self, _: &Input) -> Result<()> {
            self.injected += 1;
            Ok(())
        }
        fn release(&mut self) {}
    }
    let expected = DesktopContext {
        display: crate::Display {
            id: 1,
            name: "bound".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        generation: 1,
        desktop: crate::DesktopKind::Ordinary,
    };
    let mut backend = Bound {
        context: expected.clone(),
        injected: 0,
    };
    let mut state = ServeState::new(|_| None);
    let mut send = |backend: &mut Bound, next| {
        let request = Request::Input {
            expected: expected.clone(),
            sequence: next,
            input: Input::Move { x: 1, y: 1 },
        };
        serve(backend, request, &mut state).map(|(response, _)| response)
    };
    // The host keeps the desktop an answer reports, for its pointer.
    let response = send(&mut backend, 1).unwrap();
    assert_eq!(response.context, Some(expected.clone()));
    assert!(send(&mut backend, 1).is_err(), "a repeated sequence");
    // The same generation on a resized display is another desktop.
    backend.context.display.width = 32;
    assert!(send(&mut backend, 2).is_err());
    assert_eq!(backend.injected, 1);
}

#[tokio::test(start_paused = true)]
async fn the_worker_waits_out_a_paused_host() {
    async fn answer(host: &mut tokio::io::DuplexStream) -> Result<Response> {
        let Record::Reply(response) = ipc::read_json(host).await? else {
            return Err(error("expected an answer"));
        };
        ipc::read_bytes(host, ipc::MAX_FRAME).await?;
        Ok(*response)
    }
    let (mut host, mut worker) = tokio::io::duplex(1 << 16);
    let (out, mut outgoing) = tokio::sync::mpsc::channel(4);
    let exchange = tokio::spawn(async move {
        exchange(
            &mut worker,
            1,
            None,
            |_| {
                out.try_send(Outgoing::Reply {
                    response: Box::default(),
                    image: vec![],
                    presented: None,
                })
                .map_err(error)
            },
            &mut outgoing,
        )
        .await
    });
    answer(&mut host).await.unwrap();
    // The viewer stays paused for a minute: its host sends nothing.
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    ipc::write_json(&mut host, &Request::Context {})
        .await
        .unwrap();
    answer(&mut host).await.unwrap();
    ipc::write_json(&mut host, &Request::Close {})
        .await
        .unwrap();
    answer(&mut host).await.unwrap();
    exchange.await.unwrap().unwrap();
}

/// A worker that is not answered within its bound ends the exchange,
/// as a call that outlives it ends the session.
#[tokio::test(start_paused = true)]
async fn an_answer_that_never_comes_ends_the_exchange() {
    let (_host, mut worker) = tokio::io::duplex(1 << 16);
    let (_out, mut outgoing) = tokio::sync::mpsc::channel(4);
    let ended = exchange(&mut worker, 1, None, |_| Ok(()), &mut outgoing).await;
    assert!(ended.is_err());
}

/// A worker builds its backend apart from any session, and no thread C
/// binds it: its video must still encode.
#[test]
fn a_worker_backend_encodes_without_a_session() {
    use crate::{
        VideoCodec, VideoLimits, VideoRate,
        native::PlatformBackend,
        platform::{
            Platform,
            synthetic::{Probe, Synthetic},
        },
    };
    let probe = Probe::default();
    let parts = Synthetic::<false>::open(&probe, &Probe::display()).unwrap();
    let display = probe.clone();
    let mut backend = PlatformBackend::from_parts(
        std::sync::Arc::new(probe),
        parts,
        crate::modes::Journal::default(),
    );
    let mut state = ServeState::new(|_| None);
    let mut serve = |request| serve(&mut backend, request, &mut state).unwrap();
    let (started, _) = serve(Request::Start {
        display_id: 1,
        display_device: None,
    });
    serve(Request::ConfigureVideo {
        limits: VideoLimits::for_viewer(60.0),
        nominal_fps: 60,
    });
    let video = |keyframe| Request::Video {
        expected: started.context.clone().unwrap(),
        codec: VideoCodec::H264,
        keyframe,
        rate: VideoRate {
            bitrate: crate::qos::ENCODER_BITRATE_MIN,
            pace_fps: 60,
        },
    };
    // The first submit fills the encoder; the next drains its unit.
    let (first, _) = serve(video(true));
    assert!(first.error.is_none() && first.video.is_none());
    let (second, bytes) = serve(video(false));
    assert_eq!(second.video.unwrap().codec, VideoCodec::H264);
    assert!(!bytes.is_empty());
    // Both took the tick, which goes unsaid; a capture of a still display
    // says it found nothing new.
    assert_eq!((first.submitted, second.submitted), (None, None));
    display.still(true);
    let (still, _) = serve(video(false));
    assert!(still.error.is_none());
    assert_eq!(still.submitted, Some(false));
}
