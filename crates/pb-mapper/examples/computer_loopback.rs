//! Run an agent and a paired owner on a synthetic desktop. All traffic
//! stays on loopback. No native GUI, file service or shell is started.
//! cargo run -p pb-mapper --features computer-use --example computer_loopback
//!
//! With the additional computer-gateway feature and --gateway, expose
//! only this synthetic agent through the loopback gateway. Provide a
//! fresh PB_MAPPER_GATEWAY_TOKEN and close stdin to finish.
mod desktop_support;

use desktop_support::{LocalRelay, Panel, Synthetic};
use image::{ExtendedColorType, codecs::jpeg::JpegEncoder};
use pb_mapper::{
    ConnectOptions, PathPolicy,
    computer::{Driver, Target, Via, proto::MouseButton},
    desktop::{
        Button, Host, HostIdentity, HostOptions, Input, VideoCodec, Viewer, ViewerConfig,
        access::{Action, Command, Outcome, Role},
        cursors::Overlay,
    },
};
use std::{error::Error, sync::Arc, time::Duration};
use tokio::time::timeout;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let gateway_requested = std::env::args().any(|arg| arg == "--gateway");
    if gateway_requested && !cfg!(feature = "computer-gateway") {
        return Err(
            "--gateway requires building computer_loopback with --features computer-gateway".into(),
        );
    }
    let relay = LocalRelay::start("computer-loopback").await?;
    let client = relay.client()?;
    let via_relay = || ConnectOptions {
        path: PathPolicy::RelayOnly,
        ..Default::default()
    };
    let panel = Arc::new(Panel::default());
    let mode = panel.mode();
    let mut jpeg = Vec::new();
    JpegEncoder::new(&mut jpeg).encode(
        &vec![192; (mode.width * mode.height) as usize],
        mode.width,
        mode.height,
        ExtendedColorType::L8,
    )?;
    let mut options = HostOptions::new("desktop:computer-loopback");
    options.allow_direct = false;
    options.allow_control = true;
    let desktop = panel.clone();
    let host = Host::builder(options)
        .identity(HostIdentity::generate_paired()?)
        .backend(move || Ok(Synthetic::new(desktop.clone(), false).with_still(jpeg.clone())))
        .start(&client)
        .await?;

    // These invitations are secrets. Only the owner receives management access.
    let owner = host.issue_invitation(Role::Owner)?;
    host.set_control_limits(pb_mapper::desktop::access::ControlLimits {
        total: 3,
        humans: 1,
        agents: 2,
    })?;
    let (number, agent) = host.issue_numbered(Role::Agent)?;
    #[cfg(feature = "computer-gateway")]
    if gateway_requested {
        use pb_mapper::computer::{
            Fleet, Reach,
            fleet::Source,
            gateway::{Gateway, GatewayOptions},
        };

        let token = std::env::var("PB_MAPPER_GATEWAY_TOKEN")?;
        let fleet = Arc::new(Fleet::new());
        fleet.set_relay(client, via_relay()).await;
        let (_, second) = host.issue_numbered(Role::Agent)?;
        let pipe = std::env::args().any(|arg| arg == "--owner-pipe");
        let mock_agent = agent.encode();
        fleet
            .replace(vec![
                Reach::Desktop(agent).computer(
                    "synthetic".into(),
                    "Synthetic desktop".into(),
                    Source::Added,
                ),
                Reach::Desktop(second).computer("partner".into(), "Partner".into(), Source::Added),
            ])
            .await;
        let gateway = Gateway::start(fleet.clone(), GatewayOptions::new(0, token)).await?;
        if pipe {
            use std::io::IsTerminal;
            if std::io::stdout().is_terminal() {
                return Err("the synthetic owner fixture needs a private test pipe".into());
            }
            // No native service and no SSH on the synthetic desktop.
            host.enable_exchange(&std::env::temp_dir(), false)?;
            // Only for the SDK integration test. These ephemeral synthetic
            // credentials travel directly to the parent via its private pipe.
            println!(
                "{} {} {} {}",
                gateway.addr().port(),
                owner.encode(),
                host.issue_manager_invitation()?.encode(),
                mock_agent
            );
        } else {
            println!("{}", gateway.addr().port());
        }
        tokio::io::copy(&mut tokio::io::stdin(), &mut tokio::io::sink()).await?;
        gateway.stop().await;
        fleet.close().await;
        host.stop().await?;
        return Ok(());
    }
    let driver = Driver::new(client.clone(), via_relay(), None, Some(agent))?;
    let picture = driver.screenshot(Default::default(), Via::Desktop).await?;
    let roster = driver.operators().await?;
    if roster.me != Some(number) || roster.roster.limits != host.control_limits() {
        return Err("agent did not receive its own operator number and device limits".into());
    }
    let viewer = Viewer::connect(
        &client,
        &owner,
        via_relay(),
        ViewerConfig::new(vec![VideoCodec::H264]),
    )
    .await?;
    let renderer = desktop_support::render(&viewer, |_| true);
    let mut watching = viewer.watch(Duration::from_millis(50));
    timeout(Duration::from_secs(10), watching.wait_for(|v| v.fresh)).await??;
    println!(
        "Owner watching H.264, agent picture {}x{}, {} active path(s)",
        picture.width,
        picture.height,
        driver.session_state().participants.len()
    );

    // Use the capture that supplied the coordinates. A receipt alone does
    // not prove that the target application saw a click.
    let first = driver
        .submit(
            "select-row",
            driver.click(
                Target::Pixel { x: 50.0, y: 40.0 },
                MouseButton::Left,
                1,
                Some(picture.capture),
            ),
        )
        .await?;
    first.result.ok_or("this ID was already submitted")??;
    println!(
        "Input receipt {:?}",
        driver.action_result("select-row")?.status
    );
    timeout(Duration::from_secs(5), async {
        while !panel.inputs().iter().any(|i| {
            matches!(
                i,
                Input::Button {
                    button: Button::Left,
                    down: false,
                    ..
                }
            )
        }) {
            panel.applied.notified().await;
        }
    })
    .await?;

    // Draw relative to the shared display, independent of the video resolution.
    let marker = timeout(
        Duration::from_secs(5),
        watching.wait_for(|v| {
            v.agent_activity
                .is_some_and(|a| a.kind == pb_mapper::desktop::activity::Kind::Click)
        }),
    )
    .await??
    .agent_activity
    .ok_or("missing click marker")?;
    let point = marker.position.ok_or("missing click position")?;
    println!(
        "Agent {:?} at {}, {} on display {}",
        marker.kind, point.x, point.y, point.display
    );

    let overlay = Overlay::new(
        picture.full_display.ok_or("missing display")?,
        picture.width,
        picture.height,
    );
    let svg = timeout(
        Duration::from_secs(5),
        watching.wait_for(|v| {
            v.operators.as_ref().is_some_and(|view| {
                view.roster
                    .operators
                    .iter()
                    .any(|m| m.participant == number && m.position == Some(point))
            })
        }),
    )
    .await??
    .operators
    .as_ref()
    .and_then(|view| overlay.render(view))
    .ok_or("the viewer did not receive a visible agent pointer")?;
    println!(
        "Rendered the agent cursor locally in {} bytes of SVG",
        svg.len()
    );

    let current = Viewer::manage(
        &client,
        &owner,
        via_relay(),
        Command {
            action: Action::Status,
            expected: 0,
            request: 0,
        },
    )
    .await?;
    let taken = Viewer::manage(
        &client,
        &owner,
        via_relay(),
        Command {
            action: Action::TakeOver,
            expected: current.access.revision,
            request: 1,
        },
    )
    .await?;
    if taken.outcome != Outcome::Applied || !taken.access.controls() {
        return Err("owner takeover was not confirmed".into());
    }
    if driver
        .screenshot(Default::default(), Via::Desktop)
        .await
        .is_ok()
    {
        return Err("revoked agent received a picture".into());
    }
    driver.close().await;
    viewer.stop().await?;
    let presented = renderer
        .join()
        .map_err(|_| "renderer stopped unexpectedly")?;
    host.stop().await?;
    println!(
        "Confirmed synthetic click, owner takeover and agent revocation. Presented {presented} frames."
    );
    Ok(())
}
