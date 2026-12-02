//! Standby sessions: taking a dead path's place, and upgrading a relayed session.
use super::*;

/// Runs of each standby measurement.
const STANDBY_RUNS: usize = 10;

/// When the live link goes dead, after the viewer began connecting.
const STANDBY_BLOCK_AT: Duration = Duration::from_secs(6);

/// How long the relay standby's own traffic is counted.
const STANDBY_TRAFFIC_SPAN: Duration = Duration::from_secs(5);

/// The median, 90th percentile and largest of `values`, in ms.
fn spread(values: &mut [f64]) -> (f64, f64, f64) {
    values.sort_by(f64::total_cmp);
    let at = |fraction: f64| {
        let rank = ((values.len() as f64 * fraction).ceil() as usize).clamp(1, values.len());
        values[rank - 1]
    };
    (at(0.5), at(0.9), at(1.0))
}

/// The viewer takes input of the generation it shows now: control is
/// granted, and a picture of that generation is fresh.
fn takes_input(viewer: &Viewer) -> bool {
    let status = viewer.status();
    status.controlling
        && status.fresh
        && viewer
            .input(status.generation, &[Input::Move { x: 1, y: 1 }])
            .is_ok()
}

/// A relayed session whose path dies while the relay lives: its link to the
/// relay holds every byte from 6 s after the viewer began connecting, while
/// its standby's link carries on. Per run: from the block to the first
/// picture of the session the standby took over, from the block to input
/// taken again, and the IDRs the host encoded in that time and the second
/// after. Run with:
/// cargo test --release -p pb-mapper-desktop-viewer --lib -- --ignored --nocapture --test-threads=1 slow_link::standby
#[test]
#[ignore = "explicit ~2-minute measurement of a standby taking a dead path's place, 10 runs"]
fn standby_takes_a_dead_paths_place() {
    const CASE: &str = "standby";
    traced(|_| async move {
        let (mut pictures, mut inputs) = (Vec::new(), Vec::new());
        let (mut outage_keyframes, mut switch_keyframes) = (Vec::new(), Vec::new());
        for run in 0..STANDBY_RUNS {
            let pair = crate::StandbyPair::start(&format!("standby-dead-{run}")).await;
            let connecting = Instant::now();
            let viewer = pair.viewer(true).await;
            let stop = Arc::new(AtomicBool::new(false));
            let (shown, renderer) = crate::render_noting(&viewer, stop.clone());
            first(|| viewer.status().fresh.then_some(())).await.unwrap();
            viewer.request_control(true).unwrap();
            first(|| takes_input(&viewer).then_some(())).await.unwrap();
            first(|| (pair.relayed() == 2).then_some(())).await.unwrap();
            tokio::time::sleep_until((connecting + STANDBY_BLOCK_AT).into()).await;
            let generation = viewer.status().generation;
            let blocked = Instant::now();
            pair.live.blocked.store(true, Ordering::Relaxed);
            let picture = first(|| {
                shown
                    .first_read_after(blocked + Duration::from_millis(100))
                    .map(|(at, _)| at)
            })
            .await
            .unwrap();
            let input = first(|| {
                let status = viewer.status();
                (status.generation != generation && takes_input(&viewer)).then(Instant::now)
            })
            .await
            .unwrap();
            tokio::time::sleep_until((picture + Duration::from_secs(1)).into()).await;
            // The dead session's own queue asks for one while it stalls; the
            // promotion's resume, one just before the picture.
            let switched = picture - Duration::from_millis(100);
            let outage = pair.keyframes.between(blocked, switched);
            let switch = pair
                .keyframes
                .between(switched, picture + Duration::from_secs(1));
            let status = viewer.status();
            println!(
                "{CASE} run={run} picture_after_block_ms={:.0} input_after_block_ms={:.0} keyframes_in_outage={outage} keyframes_at_switch={switch} state={:?} host_viewers={}",
                picture.duration_since(blocked).as_secs_f64() * 1000.0,
                input.duration_since(blocked).as_secs_f64() * 1000.0,
                status.state,
                pair.host.status().viewers.len(),
            );
            assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
            pictures.push(picture.duration_since(blocked).as_secs_f64() * 1000.0);
            inputs.push(input.duration_since(blocked).as_secs_f64() * 1000.0);
            outage_keyframes.push(outage);
            switch_keyframes.push(switch);
            viewer.stop().await.unwrap();
            stop.store(true, Ordering::Release);
            renderer.join().unwrap();
            pair.host.stop().await.unwrap();
        }
        let (picture_p50, picture_p90, picture_max) = spread(&mut pictures);
        let (input_p50, input_p90, input_max) = spread(&mut inputs);
        println!(
            "{CASE} summary runs={STANDBY_RUNS} picture_after_block_ms p50={picture_p50:.0} p90={picture_p90:.0} max={picture_max:.0} input_after_block_ms p50={input_p50:.0} p90={input_p90:.0} max={input_max:.0} keyframes_in_outage min={} max={} keyframes_at_switch min={} max={}",
            outage_keyframes.iter().min().unwrap(),
            outage_keyframes.iter().max().unwrap(),
            switch_keyframes.iter().min().unwrap(),
            switch_keyframes.iter().max().unwrap(),
        );
    });
}

/// The baseline of `standby_takes_a_dead_paths_place`: the same rig with
/// no standby, as every session had before. Per run: from the block to the
/// session ending, at the read timeout, and a timed reconnect over the
/// other link: to its first picture, and to input taken. An app waits its
/// reconnect backoff between the two, 1 s at first, which is not counted.
#[test]
#[ignore = "explicit ~2.5-minute baseline of a session whose path dies, 10 runs"]
fn standby_baseline_reconnects() {
    const CASE: &str = "standby_baseline";
    traced(|_| async move {
        let (mut ends, mut pictures, mut inputs) = (Vec::new(), Vec::new(), Vec::new());
        for run in 0..STANDBY_RUNS {
            let pair = crate::StandbyPair::start(&format!("standby-base-{run}")).await;
            let connecting = Instant::now();
            let viewer = pair.viewer(false).await;
            let stop = Arc::new(AtomicBool::new(false));
            let (_, renderer) = crate::render_noting(&viewer, stop.clone());
            first(|| viewer.status().fresh.then_some(())).await.unwrap();
            viewer.request_control(true).unwrap();
            first(|| takes_input(&viewer).then_some(())).await.unwrap();
            tokio::time::sleep_until((connecting + STANDBY_BLOCK_AT).into()).await;
            let blocked = Instant::now();
            pair.live.blocked.store(true, Ordering::Relaxed);
            let ended =
                first(|| (viewer.status().state == ViewerState::Stopped).then(Instant::now))
                    .await
                    .unwrap();
            stop.store(true, Ordering::Release);
            renderer.join().unwrap();
            let reconnecting = Instant::now();
            let again = Viewer::connect(
                &pair.clients[1],
                pair.host.invitation(),
                ConnectOptions {
                    path: PathPolicy::RelayOnly,
                    ..Default::default()
                },
                ViewerConfig::new(vec![VideoCodec::H264]),
            )
            .await
            .unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let (_, renderer) = crate::render_noting(&again, stop.clone());
            let picture = first(|| again.status().fresh.then(Instant::now))
                .await
                .unwrap();
            again.request_control(true).unwrap();
            let input = first(|| takes_input(&again).then(Instant::now))
                .await
                .unwrap();
            let end_ms = ended.duration_since(blocked).as_secs_f64() * 1000.0;
            let picture_ms = picture.duration_since(reconnecting).as_secs_f64() * 1000.0;
            let input_ms = input.duration_since(reconnecting).as_secs_f64() * 1000.0;
            println!(
                "{CASE} run={run} ended_after_block_ms={end_ms:.0} reconnect_picture_ms={picture_ms:.0} reconnect_input_ms={input_ms:.0} reason={:?}",
                viewer.status().reason,
            );
            ends.push(end_ms);
            pictures.push(picture_ms);
            inputs.push(input_ms);
            again.stop().await.unwrap();
            stop.store(true, Ordering::Release);
            renderer.join().unwrap();
            pair.host.stop().await.unwrap();
        }
        let (end_p50, end_p90, end_max) = spread(&mut ends);
        let (picture_p50, picture_p90, picture_max) = spread(&mut pictures);
        let (input_p50, input_p90, input_max) = spread(&mut inputs);
        println!(
            "{CASE} summary runs={STANDBY_RUNS} ended_after_block_ms p50={end_p50:.0} p90={end_p90:.0} max={end_max:.0} reconnect_picture_ms p50={picture_p50:.0} p90={picture_p90:.0} max={picture_max:.0} reconnect_input_ms p50={input_p50:.0} p90={input_p90:.0} max={input_max:.0}",
        );
    });
}

/// A relayed session that direct fell back from (a test hook says so of a
/// relay-only connection) gets a direct standby over the relay's loopback
/// direct coordination, which takes its place once it commits. Per run:
/// from the session's first picture to the session running direct, the
/// IDRs the host encoded from that picture to a second after, and the
/// longest the renderer went without a picture within a second either side
/// of the switch; then, with a relay standby beside the direct session, the
/// bytes it carries both ways over 5 s, as the host's tunnel counts them.
#[test]
#[ignore = "explicit ~1.5-minute measurement of a relayed session moving to direct, 10 runs"]
fn standby_upgrades_a_relayed_session() {
    const CASE: &str = "standby_upgrade";
    traced(|_| async move {
        let (mut directs, mut keyframes, mut gaps) = (Vec::new(), Vec::new(), Vec::new());
        let mut standbys = Vec::new();
        for run in 0..STANDBY_RUNS {
            let relay = Relay::start_with_direct(
                &format!("desktop-standby-upgrade-{run}"),
                Some(pb_mapper_testkit::loopback_direct()),
            )
            .await;
            let client =
                Client::from_credential(relay.addr().to_string(), admin_credential(), true, None);
            let counted = Arc::new(crate::Keyframes::default());
            let backend = counted.clone();
            let mut options = HostOptions::new(format!("desktop:standby-upgrade-{run}"));
            options.allow_control = true;
            let host = Host::builder(options)
                .backend(move || Ok(crate::Counting(backend.clone())))
                .start(&client)
                .await
                .unwrap();
            let viewer = Viewer::connect_with_hooks(
                &client,
                host.invitation(),
                ConnectOptions {
                    path: PathPolicy::RelayOnly,
                    ..Default::default()
                },
                ViewerConfig::new(vec![VideoCodec::H264]),
                crate::StandbyHooks {
                    relay: None,
                    fell_back: true,
                },
            )
            .await
            .unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let (shown, renderer) = crate::render_noting(&viewer, stop.clone());
            let fresh = first(|| viewer.status().fresh.then(Instant::now))
                .await
                .unwrap();
            let before = counted.count();
            let direct = first(|| (viewer.status().stats.path == "direct").then(Instant::now))
                .await
                .unwrap();
            tokio::time::sleep_until((direct + Duration::from_secs(1)).into()).await;
            let idrs = counted.count() - before;
            let shown_at: Vec<Instant> = shown
                .units
                .lock()
                .unwrap()
                .iter()
                .map(|(at, _, _, _)| *at)
                .filter(|at| {
                    *at + Duration::from_secs(1) >= direct && *at <= direct + Duration::from_secs(1)
                })
                .collect();
            let gap = shown_at
                .windows(2)
                .map(|pair| pair[1].duration_since(pair[0]).as_secs_f64() * 1000.0)
                .fold(0.0, f64::max);
            // Beside the direct session now stands a relay standby: what it
            // carries, both ways, as the host's tunnel counts it.
            first(|| {
                let sessions = host.metrics().sessions;
                (sessions.active_direct == 1 && sessions.active_relay == 1).then_some(())
            })
            .await
            .unwrap();
            let relayed = || {
                let traffic = host.metrics().traffic.relay;
                traffic.sent + traffic.received
            };
            let (from, at) = (relayed(), Instant::now());
            tokio::time::sleep(STANDBY_TRAFFIC_SPAN).await;
            let standby_bps = (relayed() - from) as f64 * 8.0 / at.elapsed().as_secs_f64();
            let status = viewer.status();
            let direct_ms = direct.duration_since(fresh).as_secs_f64() * 1000.0;
            println!(
                "{CASE} run={run} direct_after_first_picture_ms={direct_ms:.0} keyframes={idrs} longest_gap_ms={gap:.0} pictures={} relay_standby_bit_s={standby_bps:.0} state={:?} host_viewers={}",
                shown_at.len(),
                status.state,
                host.status().viewers.len(),
            );
            standbys.push(standby_bps);
            assert_eq!(status.state, ViewerState::Streaming, "{}", status.message);
            directs.push(direct_ms);
            keyframes.push(idrs);
            gaps.push(gap);
            viewer.stop().await.unwrap();
            stop.store(true, Ordering::Release);
            renderer.join().unwrap();
            host.stop().await.unwrap();
        }
        let (direct_p50, direct_p90, direct_max) = spread(&mut directs);
        let (gap_p50, gap_p90, gap_max) = spread(&mut gaps);
        let (standby_p50, standby_p90, standby_max) = spread(&mut standbys);
        println!(
            "{CASE} summary runs={STANDBY_RUNS} direct_after_first_picture_ms p50={direct_p50:.0} p90={direct_p90:.0} max={direct_max:.0} keyframes min={} max={} longest_gap_ms p50={gap_p50:.0} p90={gap_p90:.0} max={gap_max:.0} relay_standby_bit_s p50={standby_p50:.0} p90={standby_p90:.0} max={standby_max:.0}",
            keyframes.iter().min().unwrap(),
            keyframes.iter().max().unwrap(),
        );
    });
}
