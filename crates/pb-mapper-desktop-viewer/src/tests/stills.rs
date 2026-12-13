//! One room, two kinds of viewer. The synthetic encoder never touches a
//! system desktop. It can hold a readback open while the video continues.
use crate::{
    Backend, ConnectError, DesktopContext, Display, EncodedFrame, Host, HostOptions, Input,
    VideoCodec, VideoFormat, VideoRate, Viewer, ViewerConfig, ViewerState,
    test_support::{present, status_until, until},
};
use pb_mapper_client::sdk::{Client, ConnectOptions, PathPolicy};
use pb_mapper_desktop_proto::AdmissionReason;
use pb_mapper_testkit::{Relay, admin_credential};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
};

#[derive(Default)]
struct Counts {
    polls: AtomicU64,
    stills: AtomicU64,
    blocked: AtomicBool,
}

struct Screen(Arc<Counts>);

impl Backend for Screen {
    fn display(&mut self) -> crate::Result<Display> {
        Ok(Display {
            id: 1,
            name: "screen".into(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
        })
    }
    fn poll_still(&mut self, _: u64, _: &DesktopContext) -> crate::Result<Option<Vec<u8>>> {
        self.0.polls.fetch_add(1, SeqCst);
        if self.0.blocked.load(SeqCst) {
            return Ok(None);
        }
        self.0.stills.fetch_add(1, SeqCst);
        Ok(Some(vec![1; 64]))
    }
    fn capture_video(
        &mut self,
        _: &DesktopContext,
        codec: VideoCodec,
        keyframe: bool,
        _: VideoRate,
    ) -> crate::Result<Option<EncodedFrame>> {
        assert_eq!(codec, VideoCodec::H264);
        Ok(Some(EncodedFrame {
            format: VideoFormat {
                codec,
                width: 1280,
                height: 720,
                keyframe,
                ..Default::default()
            },
            bytes: vec![0x65; 64],
        }))
    }
    fn input(&mut self, _: &Input) -> crate::Result<()> {
        Ok(())
    }
    fn release(&mut self) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stills_and_live_video_share_a_room_in_either_order() {
    let relay = Relay::start("desktop-stills").await;
    let client = Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
    for agent_first in [false, true] {
        let counts = Arc::new(Counts::default());
        let source = counts.clone();
        let mut options = HostOptions::new(format!("desktop:stills-{agent_first}"));
        options.allow_control = true;
        options.allow_direct = false;
        let host = Host::builder(options)
            .backend(move || Ok(Screen(source.clone())))
            .start(&client)
            .await
            .unwrap();
        let opts = ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        };
        let open = async |stills| {
            if stills {
                Viewer::connect_stills(&client, host.invitation(), opts)
                    .await
                    .unwrap()
            } else {
                Viewer::connect(
                    &client,
                    host.invitation(),
                    opts,
                    ViewerConfig::new(vec![VideoCodec::H264, VideoCodec::Jpeg]),
                )
                .await
                .unwrap()
            }
        };
        let stop = Arc::new(AtomicBool::new(false));
        let first = open(agent_first).await;
        let first_sink = present(&first, stop.clone());
        if agent_first {
            first.request_still().unwrap();
        }
        status_until(&first, |s| s.fresh).await;
        first.request_control(true).unwrap();
        // A grant invalidates the old presentation. A still subscriber
        // asks for the first picture of its new generation explicitly.
        if agent_first {
            status_until(&first, |s| s.controlling).await;
            first.request_still().unwrap();
        }
        let before = status_until(&first, |s| s.controlling && s.fresh).await;
        let second = open(!agent_first).await;
        let second_sink = present(&second, stop.clone());
        let (agent, human) = if agent_first {
            (&first, &second)
        } else {
            (&second, &first)
        };
        let live = status_until(human, |s| {
            s.fresh && s.room.is_some_and(|room| room.seats_free == 2)
        })
        .await;
        assert_eq!(live.stats.codec, VideoCodec::H264);
        assert_eq!(counts.stills.load(SeqCst), 2 * u64::from(agent_first));
        assert!(!second.status().controlling);

        // Even a video viewer which advertised JPEG cannot be silently
        // restarted for a legacy, JPEG-only video request.
        let incompatible = Viewer::connect(
            &client,
            host.invitation(),
            opts,
            ViewerConfig::new(vec![VideoCodec::Jpeg]),
        )
        .await;
        let Err(ConnectError::Room(rejection)) = incompatible else {
            panic!("codec refusal")
        };
        assert_eq!(rejection.reason, AdmissionReason::NoCommonCodec);
        assert_eq!(rejection.room.video, Some(VideoCodec::H264));
        assert_eq!(rejection.room.seats_free, 2);
        let slow = open(true).await;
        let compatible = open(false).await;
        let compatible_sink = present(&compatible, stop.clone());
        status_until(&compatible, |s| s.fresh && !s.controlling).await;
        let Err(ConnectError::Room(full)) =
            Viewer::connect_stills(&client, host.invitation(), opts).await
        else {
            panic!("capacity refusal")
        };
        assert_eq!(full.reason, AdmissionReason::RoomFull);
        assert_eq!(full.room.seats_free, 0);

        // No subscriber produces a JPEG while idle. A delayed readback
        // doesn't delay the first viewer's video or restart the stream.
        let initial = counts.stills.load(SeqCst);
        assert_eq!(initial, 2 * u64::from(agent_first));
        let polls = counts.polls.load(SeqCst);
        counts.blocked.store(true, SeqCst);
        let id = agent.request_still().unwrap();
        until(|| counts.polls.load(SeqCst) > polls).await;
        let last_frame = human.status().presented.unwrap().frame_id;
        status_until(human, |s| {
            s.presented
                .as_ref()
                .is_some_and(|p| p.frame_id > last_frame + 2)
        })
        .await;
        counts.blocked.store(false, SeqCst);
        status_until(agent, |s| {
            s.fresh && s.presented.as_ref().is_some_and(|p| p.frame_id == id)
        })
        .await;
        assert_eq!(counts.stills.load(SeqCst), initial + 1);
        assert_eq!(first.status().generation, before.generation);
        assert!(first.status().controlling);
        assert_eq!(human.status().state, ViewerState::Streaming);
        assert_eq!(human.status().stats.codec, VideoCodec::H264);

        // A slow observer never pulls. All its queued demand collapses to
        // one slot while the agent and video continue making progress.
        for _ in 0..100 {
            slow.request_still().unwrap();
        }
        let requested = agent.request_still().unwrap();
        status_until(agent, |s| {
            s.presented
                .as_ref()
                .is_some_and(|p| p.frame_id >= requested)
        })
        .await;
        assert!(human.status().fresh);
        assert_eq!(host.status().viewers.len(), 4);
        stop.store(true, SeqCst);
        for viewer in [&slow, &compatible, &second, &first] {
            viewer.stop().await.unwrap();
        }
        for thread in [first_sink, second_sink, compatible_sink] {
            thread.join().unwrap();
        }
        host.stop().await.unwrap();
    }
}
