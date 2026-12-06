//! The computers agents may use: who each is, how it is reached, and a
//! driver of each, made when an agent first works it and kept for as long
//! as it is reached the same way.

use bytes::Bytes;
use pb_mapper_client::sdk::{Client, ConnectOptions};
use pb_mapper_computer_agent::{Driver, Tier, Via};
use pb_mapper_computer_mcp::{Reply, Roster};
use pb_mapper_computer_proto::{
    ComputerInvitation, Failure, FailureKind, HostInfo, ImageFormat, ScreenshotRequest,
    valid_service,
};
use pb_mapper_desktop_proto::Invitation;
use serde::Serialize;
use serde_json::json;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How long a check or a preview waits for each path.
const PROBE_WAIT: Duration = Duration::from_secs(30);
/// The longest side of the picture a check asks the remote desktop for.
const PROBE_SIZE: u32 = 320;

/// Where a computer of the fleet comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// This computer, while it serves computer use itself.
    This,
    /// A computer the remote desktop remembers.
    Remembered,
    /// One added for agents, by its invitation.
    Added,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::This => "this",
            Self::Remembered => "remembered",
            Self::Added => "added",
        }
    }
}

/// A computer agents may use.
#[derive(Debug, Clone)]
pub struct Computer {
    /// What agents and the REST paths name it by; unique in the fleet.
    pub id: String,
    pub name: String,
    pub source: Source,
    /// Its computer service, when that invitation is known.
    pub computer: Option<ComputerInvitation>,
    /// Its remote desktop, when that invitation is known: the fallback, and
    /// the computer service it implies (`computer_from_desktop`).
    pub desktop: Option<Invitation>,
}

impl Computer {
    /// Whether its computer service's invitation is known.
    pub fn native(&self) -> bool {
        self.computer.is_some()
    }

    /// Whether its remote desktop's invitation is known.
    pub fn desktop_known(&self) -> bool {
        self.desktop.is_some()
            || self
                .computer
                .as_ref()
                .is_some_and(|computer| computer.desktop.is_some())
    }

    /// What reaching it takes: the same invitations make the same driver.
    fn reach(&self) -> (Option<String>, Option<String>) {
        (
            self.computer.as_ref().map(ComputerInvitation::encode),
            self.desktop.as_ref().map(Invitation::encode),
        )
    }

    /// A driver that tries its computer service, the one its desktop
    /// implies when only that is known, then its remote desktop.
    fn driver(&self, relay: &Relay) -> Result<Driver, Failure> {
        let computer = self.computer.clone().or_else(|| {
            self.desktop
                .as_ref()
                .and_then(|desktop| computer_from_desktop(desktop).ok())
        });
        Driver::new(
            relay.client.clone(),
            relay.connect,
            computer,
            self.desktop.clone(),
        )
    }
}

/// The computer service of the machine `desktop` shares: `computer:` and
/// the same name, under the same certificate and token, with `desktop` for
/// the fallback. A machine that serves no computer use answers through that
/// desktop alone.
pub fn computer_from_desktop(desktop: &Invitation) -> Result<ComputerInvitation, Failure> {
    let name = desktop
        .service
        .strip_prefix("desktop:")
        .unwrap_or(&desktop.service);
    let service = format!("{}{name}", pb_mapper_computer_proto::SERVICE_PREFIX);
    if !valid_service(&service) {
        return Err(Failure::invalid(format!(
            "{} implies no computer service: {service} would be too long",
            desktop.service
        )));
    }
    Ok(ComputerInvitation {
        service,
        fingerprint: desktop.fingerprint,
        token: desktop.token_text(),
        desktop: Some(desktop.encode()),
    })
}

/// A computer as agents and the app list it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub source: Source,
    /// Its computer service's invitation is known.
    pub native: bool,
    /// Its remote desktop's invitation is known.
    pub desktop: bool,
    /// Agents hold a live connection to it now: to its computer service, or
    /// its remote desktop session.
    pub connected: bool,
}

/// How a check found a computer's two paths.
#[derive(Debug, Clone)]
pub struct Check {
    /// The computer service: what it says of itself, or why it did not.
    pub native: Result<HostInfo, Failure>,
    /// The remote desktop: a picture came, or why not.
    pub desktop: Result<(), Failure>,
}

impl Check {
    /// The path an agent's next screenshot takes: the computer service,
    /// else the remote desktop; none when neither answers.
    pub fn path(&self) -> Option<Tier> {
        if self.native.is_ok() {
            Some(Tier::Native)
        } else if self.desktop.is_ok() {
            Some(Tier::Desktop)
        } else {
            None
        }
    }
}

/// A small picture of a computer's screen.
#[derive(Debug, Clone)]
pub struct Preview {
    pub format: ImageFormat,
    pub bytes: Bytes,
    pub width: u32,
    pub height: u32,
    pub tier: Tier,
}

#[derive(Clone)]
struct Relay {
    client: Client,
    connect: ConnectOptions,
}

struct Slot {
    computer: Computer,
    driver: Option<Arc<Driver>>,
}

#[derive(Default)]
struct State {
    relay: Option<Relay>,
    slots: Vec<Slot>,
}

/// The computers agents may use, each with the driver an agent's calls go
/// through. A driver keeps the captures an agent points into and its
/// connections, so it lives as long as its computer is reached the same
/// way: a new relay or a new invitation makes another.
#[derive(Default)]
pub struct Fleet {
    state: Mutex<State>,
}

fn no_relay() -> Failure {
    Failure::new(
        FailureKind::Unreachable,
        "no relay is configured: set the relay and its credential in pb-mapper first",
    )
}

/// The slot `computer` names: by id, else by its one name.
fn position(slots: &[Slot], computer: &str) -> Result<usize, Failure> {
    let computer = computer.trim();
    if let Some(at) = slots.iter().position(|slot| slot.computer.id == computer) {
        return Ok(at);
    }
    let mut named = slots
        .iter()
        .enumerate()
        .filter(|(_, slot)| slot.computer.name.trim().eq_ignore_ascii_case(computer))
        .map(|(at, _)| at);
    match (named.next(), named.next()) {
        (Some(at), None) => Ok(at),
        (Some(_), Some(_)) => Err(Failure::invalid(format!(
            "more than one computer is named {computer:?}: name it by its id from list_computers"
        ))),
        (None, _) => Err(Failure::not_found(format!(
            "no computer {computer:?}: list_computers lists them"
        ))),
    }
}

fn take_drivers(slots: &mut [Slot]) -> Vec<Arc<Driver>> {
    slots
        .iter_mut()
        .filter_map(|slot| slot.driver.take())
        .collect()
}

/// Close the remote desktop sessions of drivers no longer in the fleet; a
/// call still running on one keeps it until it ends.
async fn close(drivers: Vec<Arc<Driver>>) {
    for driver in drivers {
        driver.close().await;
    }
}

/// `work`, or a timeout once `PROBE_WAIT` passed.
async fn bounded<T>(work: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    tokio::time::timeout(PROBE_WAIT, work)
        .await
        .unwrap_or_else(|_| {
            Err(Failure::new(
                FailureKind::Timeout,
                format!("no answer within {} s", PROBE_WAIT.as_secs()),
            ))
        })
}

impl Fleet {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reach computers through `client`, dialling as `connect` says, from
    /// now on. Drivers made before are closed; the next call makes them
    /// again.
    pub async fn set_relay(&self, client: Client, connect: ConnectOptions) {
        let dropped = {
            let mut state = self.state();
            state.relay = Some(Relay { client, connect });
            take_drivers(&mut state.slots)
        };
        close(dropped).await;
    }

    /// Reach no computer: no relay is configured. Calls say so.
    pub async fn clear_relay(&self) {
        let dropped = {
            let mut state = self.state();
            state.relay = None;
            take_drivers(&mut state.slots)
        };
        close(dropped).await;
    }

    /// The computers from now on, the first of each id. One reached as
    /// before keeps its driver, with its connections and the captures an
    /// agent points into; any other driver is closed.
    pub async fn replace(&self, computers: Vec<Computer>) {
        let dropped = {
            let mut state = self.state();
            let mut old = std::mem::take(&mut state.slots);
            for computer in computers {
                if state
                    .slots
                    .iter()
                    .any(|slot| slot.computer.id == computer.id)
                {
                    continue;
                }
                let reach = computer.reach();
                let driver = old
                    .iter_mut()
                    .find(|slot| slot.computer.id == computer.id && slot.computer.reach() == reach)
                    .and_then(|slot| slot.driver.take());
                state.slots.push(Slot { computer, driver });
            }
            take_drivers(&mut old)
        };
        close(dropped).await;
    }

    pub fn list(&self) -> Vec<Summary> {
        self.state()
            .slots
            .iter()
            .map(|slot| Summary {
                id: slot.computer.id.clone(),
                name: slot.computer.name.clone(),
                source: slot.computer.source,
                native: slot.computer.native(),
                desktop: slot.computer.desktop_known(),
                connected: slot
                    .driver
                    .as_ref()
                    .is_some_and(|driver| driver.connected()),
            })
            .collect()
    }

    /// The driver of the computer `computer` names, by id or by name, made
    /// now if no agent worked it yet. Making one connects nothing.
    pub fn driver(&self, computer: &str) -> Result<Arc<Driver>, Failure> {
        let mut state = self.state();
        let at = position(&state.slots, computer)?;
        let relay = state.relay.clone();
        let slot = state
            .slots
            .get_mut(at)
            .ok_or_else(|| Failure::not_found("the computer left the fleet"))?;
        if let Some(driver) = &slot.driver {
            return Ok(Arc::clone(driver));
        }
        let driver = Arc::new(slot.computer.driver(&relay.ok_or_else(no_relay)?)?);
        slot.driver = Some(Arc::clone(&driver));
        Ok(driver)
    }

    /// A driver of its own for one look at `computer`: it shares no
    /// capture, connection or session with the agents', and is closed after.
    fn probe(&self, computer: &str) -> Result<Driver, Failure> {
        let state = self.state();
        let at = position(&state.slots, computer)?;
        let relay = state.relay.as_ref().ok_or_else(no_relay)?;
        state
            .slots
            .get(at)
            .ok_or_else(|| Failure::not_found("the computer left the fleet"))?
            .computer
            .driver(relay)
    }

    /// Connect to `computer` both ways and say which path works: the
    /// computer service's own account of itself, and a picture from its
    /// remote desktop.
    pub async fn check(&self, computer: &str) -> Result<Check, Failure> {
        let driver = self.probe(computer)?;
        let native = bounded(driver.info());
        let desktop = async {
            if !driver.has_desktop() {
                return Err(Failure::unsupported(
                    "no remote desktop invitation is known for this computer",
                ));
            }
            let request = ScreenshotRequest {
                max_size: Some(PROBE_SIZE),
                format: ImageFormat::Jpeg,
                ..Default::default()
            };
            bounded(driver.screenshot(request, Via::Desktop))
                .await
                .map(drop)
        };
        let (native, desktop) = tokio::join!(native, desktop);
        driver.close().await;
        Ok(Check { native, desktop })
    }

    /// A picture of `computer`'s screen, its longest side at most
    /// `max_size` where the computer service takes it; the remote desktop
    /// sends its pictures at the size its session has.
    pub async fn preview(&self, computer: &str, max_size: u32) -> Result<Preview, Failure> {
        let driver = self.probe(computer)?;
        let request = ScreenshotRequest {
            max_size: Some(max_size.max(1)),
            format: ImageFormat::Jpeg,
            quality: Some(70),
            ..Default::default()
        };
        let shot = bounded(driver.screenshot(request, Via::Auto)).await;
        driver.close().await;
        let shot = shot?;
        Ok(Preview {
            format: shot.format,
            bytes: shot.bytes,
            width: shot.width,
            height: shot.height,
            tier: shot.tier,
        })
    }

    /// Close every driver's remote desktop session and let its connections
    /// go; the computers stay, reached again when next worked.
    pub async fn close(&self) {
        let dropped = take_drivers(&mut self.state().slots);
        close(dropped).await;
    }
}

fn paths(summary: &Summary) -> &'static str {
    match (summary.native, summary.desktop) {
        (true, true) => "computer service, remote desktop as its fallback",
        (true, false) => "computer service",
        (false, true) => "remote desktop, and its computer service where it serves one",
        (false, false) => "no invitation",
    }
}

impl Roster for Fleet {
    fn listing(&self) -> Reply {
        let computers = self.list();
        let mut text = String::new();
        for computer in &computers {
            let _ = writeln!(
                text,
                "{} · {} · {} · {}{}",
                computer.id,
                computer.name,
                computer.source.as_str(),
                paths(computer),
                if computer.connected {
                    " · connected"
                } else {
                    ""
                }
            );
        }
        if computers.is_empty() {
            text = "no computers yet: add one on pb-mapper's Computer use page".into();
        }
        Reply::new(json!({ "computers": computers }), text)
    }

    fn driver(&self, computer: &str) -> Result<Arc<Driver>, Failure> {
        Fleet::driver(self, computer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pb_mapper_client::sdk::PathPolicy;

    fn desktop(name: &str, token: u8) -> Invitation {
        let invitation = Invitation::new(format!("desktop:{name}"), b"certificate", [token; 32]);
        invitation.unwrap()
    }

    fn added(id: &str, name: &str, desktop: Invitation) -> Computer {
        Computer {
            id: id.into(),
            name: name.into(),
            source: Source::Added,
            computer: None,
            desktop: Some(desktop),
        }
    }

    /// A desktop's machine is reached by its computer service first: same
    /// name, certificate and token, the desktop inside for the fallback.
    #[test]
    fn a_desktop_invitation_implies_its_computer_service() {
        let office = desktop("office", 7);
        let computer = computer_from_desktop(&office).unwrap();
        assert_eq!(computer.service, "computer:office");
        assert_eq!(computer.fingerprint, office.fingerprint);
        assert_eq!(computer.token, office.token_text());
        assert_eq!(computer.desktop.as_deref(), Some(office.encode().as_str()));
        assert_eq!(
            ComputerInvitation::decode(&computer.encode()).unwrap(),
            computer
        );
        // The longest desktop name has no computer service to match.
        let long = desktop(&"a".repeat(120), 7);
        assert_eq!(
            computer_from_desktop(&long).unwrap_err().kind,
            FailureKind::InvalidRequest
        );
    }

    /// Replacing the list keeps the driver of a computer reached as before,
    /// whatever it is called now, and drops one reached otherwise; ids and
    /// unique names both name a computer. A driver made connects nothing,
    /// and is not listed as connected.
    #[tokio::test]
    async fn a_new_list_keeps_the_drivers_of_computers_reached_as_before() {
        let fleet = Fleet::new();
        let client = Client::from_credential(
            "127.0.0.1:9".to_string(),
            pb_mapper_testkit::admin_credential(),
            false,
            None,
        );
        let connect = ConnectOptions {
            path: PathPolicy::RelayOnly,
            ..Default::default()
        };
        assert_eq!(
            fleet.driver("office").err().map(|failure| failure.kind),
            Some(FailureKind::NotFound)
        );
        fleet
            .replace(vec![
                added("a", "Office", desktop("office", 1)),
                added("b", "Lab", desktop("lab", 2)),
                added("c", "lab", desktop("lab2", 3)),
            ])
            .await;
        assert_eq!(
            fleet.driver("a").err().map(|failure| failure.kind),
            Some(FailureKind::Unreachable),
            "no relay, no driver"
        );
        fleet.set_relay(client, connect).await;
        let driver = fleet.driver("office").unwrap();
        assert!(Arc::ptr_eq(&driver, &fleet.driver("a").unwrap()));
        assert_eq!(
            fleet.driver("lab").err().map(|failure| failure.kind),
            Some(FailureKind::InvalidRequest),
            "two are named lab"
        );
        let lab = fleet.driver("b").unwrap();
        assert!(fleet.list().iter().all(|listed| !listed.connected));

        fleet
            .replace(vec![
                added("a", "Front office", desktop("office", 1)),
                added("b", "Lab", desktop("lab", 9)),
            ])
            .await;
        let listed = fleet.list();
        assert_eq!(listed.len(), 2);
        assert!(listed[0].desktop && !listed[0].native);
        assert_eq!(listed[0].name, "Front office");
        assert!(Arc::ptr_eq(&driver, &fleet.driver("a").unwrap()));
        assert!(
            !Arc::ptr_eq(&lab, &fleet.driver("b").unwrap()),
            "another invitation, another driver"
        );
    }
}
