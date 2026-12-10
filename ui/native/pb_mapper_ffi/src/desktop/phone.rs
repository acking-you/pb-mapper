//! What only a phone's hosts need (Android).
//!
//! **Kept identities.** A phone shares its screen only while its owner
//! agrees in Android's dialog, so nothing of a host is remembered the way a
//! computer's is (`trust`). Its identity still must not change with every
//! start: a viewer keeps the phone by its certificate, and an agent by its
//! invitation. So the phone keeps two, one for its shared screen and one
//! for its agents, beside the remembered computers' vault and sealed under
//! the same data key, which an Android Keystore key wraps and Dart unwraps
//! once per process. While that vault is locked they are this process's
//! own, and the next start after it is unlocked takes the kept ones.
//!
//! Two, not one: an invitation is a certificate's fingerprint and a bearer
//! token, and on a phone the agents' host runs whether or not viewers may
//! control the screen. Under one identity, whoever was invited only to
//! watch could have made the agents' invitation out of their own.
//!
//! **One screen share.** The desktop host rests on the screen-share
//! service, which holds the owner's consent. When the host goes, the
//! service is told to stop, so Android stops showing that the screen is
//! captured; when the owner or Android ends the consent, the host is
//! stopped and the window told.
//!
//! Nothing here is Android's API, so every platform builds and tests it.

use super::DesktopState;
use crate::ctl::Origin;
use crate::desktop::trust::write_private;
use crate::error::CtlError;
use crate::events::{self, ChangeKind};
use pb_mapper::desktop::{HostIdentity, StopReason};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

const FILE: &str = "phone-identity.bin";
#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
const AAD: &[u8] = b"pb-mapper/phone-identity/1";
/// A sealed identity is a certificate, a key and a token, and the file
/// holds two: far below this.
const LIMIT: u64 = 64 * 1024;

/// What seals the identities: the vault's data key, or nothing while it is
/// locked.
pub(crate) trait Sealing {
    fn seal(&self, plain: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>>;
    fn open(&self, sealed: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>>;
}

#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
impl Sealing for crate::desktop_computers::BesideVault<'_> {
    fn seal(&self, plain: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>> {
        crate::desktop_computers::BesideVault::seal(self, plain)
    }
    fn open(&self, sealed: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>> {
        crate::desktop_computers::BesideVault::open(self, sealed)
    }
}

/// The phone's two identities.
#[derive(Clone)]
pub(crate) struct Identities {
    /// The shared screen's: what a viewer's invitation is made of, and
    /// what names the phone.
    pub(crate) screen: HostIdentity,
    /// The agents': another certificate and another token.
    pub(crate) agents: HostIdentity,
}

impl Identities {
    fn generate() -> Result<Self, CtlError> {
        Ok(Self {
            screen: HostIdentity::generate().map_err(io)?,
            agents: HostIdentity::generate().map_err(io)?,
        })
    }

    /// Both secrets, each behind its length.
    fn encode(&self) -> Result<Vec<u8>, CtlError> {
        let mut plain = Vec::new();
        for identity in [&self.screen, &self.agents] {
            let secret = identity.encode_secret().map_err(io)?;
            let length = u32::try_from(secret.len()).map_err(io)?;
            plain.extend_from_slice(&length.to_be_bytes());
            plain.extend_from_slice(&secret);
        }
        Ok(plain)
    }

    fn decode(plain: &[u8]) -> Option<Self> {
        fn take(rest: &mut &[u8]) -> Option<HostIdentity> {
            let (length, after) = rest.split_first_chunk::<4>()?;
            let length = usize::try_from(u32::from_be_bytes(*length)).ok()?;
            let (secret, after) = after.split_at_checked(length)?;
            *rest = after;
            HostIdentity::decode_secret(secret).ok()
        }
        let mut rest = plain;
        let identities = Self {
            screen: take(&mut rest)?,
            agents: take(&mut rest)?,
        };
        rest.is_empty().then_some(identities)
    }
}

struct Kept {
    identities: Identities,
    /// They are the ones in the file: read from it, or written to it.
    sealed: bool,
}

/// The phone's identities as this process holds them.
#[derive(Default)]
pub(crate) struct Phone {
    kept: parking_lot::Mutex<Option<Kept>>,
}

#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
static PHONE: std::sync::LazyLock<Phone> = std::sync::LazyLock::new(Phone::default);

fn io(failure: impl std::fmt::Display) -> CtlError {
    CtlError::io(format!("the phone's identity: {failure}"))
}

fn read(path: &Path) -> Result<Option<Vec<u8>>, CtlError> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > LIMIT => Ok(None),
        Ok(_) => std::fs::read(path).map(Some).map_err(io),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(failure) => Err(io(failure)),
    }
}

impl Phone {
    /// The phone's identities. The kept ones, once `sealing` opens them;
    /// until then two made for this process, which are kept themselves
    /// when there are none to open and `sealing` seals.
    pub(crate) fn identities(
        &self,
        directory: &Path,
        sealing: &impl Sealing,
    ) -> Result<Identities, CtlError> {
        let mut kept = self.kept.lock();
        if let Some(kept) = kept.as_ref().filter(|kept| kept.sealed) {
            return Ok(kept.identities.clone());
        }
        let path = directory.join(FILE);
        if let Some(sealed) = read(&path)? {
            match sealing.open(sealed) {
                Some(Ok(plain)) => {
                    if let Some(identities) = Identities::decode(&plain) {
                        *kept = Some(Kept {
                            identities: identities.clone(),
                            sealed: true,
                        });
                        return Ok(identities);
                    }
                }
                // Another key sealed it (the Keystore's was reset), or it
                // is damaged: nobody opens it again, and the identities
                // made below take its place.
                Some(Err(_)) => {}
                // Locked: this process's own, until the vault is unlocked.
                None => return Self::own(&mut kept),
            }
        }
        let identities = Self::own(&mut kept)?;
        let sealed = match identities.encode().map(|plain| sealing.seal(plain)) {
            Ok(Some(Ok(sealed))) => match write_private(&path, &sealed) {
                Ok(()) => true,
                Err(failure) => {
                    tracing::warn!(event = "phone_identity_not_kept", %failure);
                    false
                }
            },
            Ok(Some(Err(_)) | None) | Err(_) => false,
        };
        if let Some(kept) = kept.as_mut() {
            kept.sealed = sealed;
        }
        Ok(identities)
    }

    /// Forget the identities, here and in `directory`: the next hosts are
    /// given new ones, and no invitation made from these opens them.
    pub(crate) fn forget(&self, directory: &Path) -> Result<(), CtlError> {
        let mut kept = self.kept.lock();
        match std::fs::remove_file(directory.join(FILE)) {
            Ok(()) => {}
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(io(failure)),
        }
        *kept = None;
        Ok(())
    }

    /// The identities made for this process, made now if there are none.
    fn own(kept: &mut Option<Kept>) -> Result<Identities, CtlError> {
        if let Some(kept) = kept.as_ref() {
            return Ok(kept.identities.clone());
        }
        let identities = Identities::generate()?;
        *kept = Some(Kept {
            identities: identities.clone(),
            sealed: false,
        });
        Ok(identities)
    }
}

/// The phone's identities, kept in `directory` beside the remembered
/// computers' vault.
#[cfg(any(target_os = "android", all(test, any(target_os = "macos", windows))))]
pub(crate) fn identities(directory: &Path) -> Result<Identities, CtlError> {
    let sealing = crate::desktop_computers::BesideVault {
        directory,
        aad: AAD,
    };
    PHONE.identities(directory, &sealing)
}

/// The owner revoked the phone's invitations: its identities are forgotten,
/// so the hosts started next answer with other certificates and tokens.
#[cfg(target_os = "android")]
pub(crate) fn forget(directory: &Path) -> Result<(), CtlError> {
    PHONE.forget(directory)
}

/// The name a phone's services carry unless its owner gives another:
/// `android-` and eight hex digits of the fingerprint of its shared
/// screen's certificate (`screen`), the same for as long as the identities
/// are, and unlike any other phone's.
pub(crate) fn default_name(screen: &HostIdentity) -> Result<String, CtlError> {
    let fingerprint = screen
        .invitation("desktop:phone".into())
        .map_err(io)?
        .fingerprint;
    let digits: String = fingerprint
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(format!("android-{digits}"))
}

/// The host that rested on the screen share is gone: the service is told
/// to stop, and Android stops showing that the screen is captured.
#[cfg_attr(
    not(target_os = "android"),
    expect(
        dead_code,
        reason = "only a phone's host calls it; built here to be checked"
    )
)]
pub(crate) fn release_screen_share() {
    pb_mapper_android_bridge::shared().capture.release();
}

/// Whether a host of another handle still rests on the screen share, which
/// is then ended as its owner would end it. Android may tear the app's
/// window down and make it again with a new handle while the process, the
/// screen-share service and the old handle's host live on; that host hears
/// through its own hook and stops, and the owner shares again for this one.
/// Asked with this handle's host lock held and no host of its own.
#[cfg_attr(
    not(target_os = "android"),
    expect(
        dead_code,
        reason = "only a phone's host calls it; built here to be checked"
    )
)]
pub(crate) fn end_stale_share() -> bool {
    let capture = &pb_mapper_android_bridge::shared().capture;
    let stale = capture.claimed().is_some();
    if stale {
        capture.end();
    }
    stale
}

/// Stop `desktop`'s host when the owner or Android ends the screen share
/// under it, tell the window, and then run `stopped`, which puts what
/// rested on that host right. Set before a host starts: the host lock a
/// start holds makes a consent that ends meanwhile stop the host once it
/// is held. Set once for a handle's state, and kept for as long as that
/// state lives: the hook holds it weakly, and goes with it.
#[cfg_attr(
    not(target_os = "android"),
    expect(
        dead_code,
        reason = "only a phone's host calls it; built here to be checked"
    )
)]
pub(crate) fn follow_screen_share<S, F>(
    desktop: &Arc<DesktopState>,
    runtime: &tokio::runtime::Handle,
    stopped: S,
) where
    S: Fn() -> F + Send + Sync + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    if desktop.share_followed.swap(true, Ordering::AcqRel) {
        return;
    }
    let (desktop, runtime) = (Arc::downgrade(desktop), runtime.clone());
    let ended = move || {
        let Some(desktop) = desktop.upgrade() else {
            return false;
        };
        let stopped = stopped();
        runtime.spawn(async move {
            let mut slot = desktop.host.lock().await;
            // A host that holds a consent now started after the one that
            // ended: it is not the one this is about.
            if pb_mapper_android_bridge::shared()
                .capture
                .claimed()
                .is_some()
            {
                return;
            }
            if let Some(host) = slot.host.take()
                && let Err(failure) = host.stop_with(StopReason::HostStopped).await
            {
                tracing::warn!(event = "phone_host_stop_failed", %failure);
            }
            slot.identity = None;
            drop(slot);
            events::emit(ChangeKind::DesktopHost, None, Origin::Internal);
            stopped.await;
        });
        true
    };
    pb_mapper_android_bridge::shared()
        .capture
        .on_ended(Arc::new(ended));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempRoot;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A vault whose key is `key` once unlocked: XOR, tagged with the key,
    /// so another key opens nothing.
    struct Vault {
        unlocked: AtomicBool,
        key: u8,
    }

    impl Vault {
        fn new(unlocked: bool, key: u8) -> Self {
            Self {
                unlocked: AtomicBool::new(unlocked),
                key,
            }
        }
    }

    impl Sealing for Vault {
        fn seal(&self, plain: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>> {
            self.unlocked.load(Ordering::Relaxed).then(|| {
                let mut sealed: Vec<u8> = plain.iter().map(|byte| byte ^ self.key).collect();
                sealed.push(self.key);
                Ok(sealed)
            })
        }
        fn open(&self, sealed: Vec<u8>) -> Option<Result<Vec<u8>, CtlError>> {
            self.unlocked
                .load(Ordering::Relaxed)
                .then(|| match sealed.split_last() {
                    Some((&key, body)) if key == self.key => {
                        Ok(body.iter().map(|byte| byte ^ key).collect())
                    }
                    _ => Err(CtlError::io("sealed by another key")),
                })
        }
    }

    /// The fingerprints of both certificates.
    fn fingerprint(identities: &Identities) -> [[u8; 32]; 2] {
        [&identities.screen, &identities.agents].map(|identity| {
            identity
                .invitation("desktop:phone".into())
                .unwrap()
                .fingerprint
        })
    }

    /// The identities are the same for every host of a process, kept once
    /// the vault's key is there, and the same again in the next process.
    /// While the vault is locked a process has its own, which give way to
    /// the kept ones once the vault opens them. Ones sealed by a key that
    /// is gone are replaced.
    #[test]
    fn a_phone_keeps_its_identities_once_the_vault_is_unlocked() {
        let root = TempRoot::new("phone-identity");
        let vault = Vault::new(true, 0x5a);
        let first = Phone::default();
        let made = first.identities(root.path(), &vault).unwrap();
        assert_eq!(
            fingerprint(&first.identities(root.path(), &vault).unwrap()),
            fingerprint(&made)
        );
        assert!(root.path().join(FILE).exists());
        let name = default_name(&made.screen).unwrap();
        assert!(name.starts_with("android-") && name.len() == 16, "{name}");
        // The screen's and the agents' are two: an invitation to watch the
        // screen carries neither the agents' certificate nor their token,
        // so nothing an agent may do opens to it.
        let (screen, viewers_token) = made.screen.grant().unwrap();
        let (agents, agents_token) = made.agents.grant().unwrap();
        assert_ne!(screen, agents);
        assert!(made.agents.token_matches(&agents_token));
        assert!(!made.agents.token_matches(&viewers_token));
        assert!(!made.screen.token_matches(&agents_token));

        // The next process finds it locked, then unlocked.
        let next = Phone::default();
        vault.unlocked.store(false, Ordering::Relaxed);
        let own = next.identities(root.path(), &vault).unwrap();
        assert_ne!(fingerprint(&own), fingerprint(&made));
        assert_eq!(
            fingerprint(&next.identities(root.path(), &vault).unwrap()),
            fingerprint(&own)
        );
        vault.unlocked.store(true, Ordering::Relaxed);
        let kept = next.identities(root.path(), &vault).unwrap();
        assert_eq!(fingerprint(&kept), fingerprint(&made));
        assert_eq!(default_name(&kept.screen).unwrap(), name);

        // The Keystore's key was reset: what it sealed opens no more.
        let reset = Vault::new(true, 0x33);
        let replaced = Phone::default().identities(root.path(), &reset).unwrap();
        assert_ne!(fingerprint(&replaced), fingerprint(&made));
        assert_eq!(
            fingerprint(&Phone::default().identities(root.path(), &reset).unwrap()),
            fingerprint(&replaced)
        );
    }

    /// A process that made its own identities while nothing was kept keeps
    /// those once the vault is unlocked: the hosts already running on them
    /// stay reachable after the next start.
    #[test]
    fn an_identity_made_while_locked_is_the_one_kept_when_none_was() {
        let root = TempRoot::new("phone-identity-first");
        let vault = Vault::new(false, 0x5a);
        let phone = Phone::default();
        let own = phone.identities(root.path(), &vault).unwrap();
        assert!(!root.path().join(FILE).exists());
        vault.unlocked.store(true, Ordering::Relaxed);
        let kept = phone.identities(root.path(), &vault).unwrap();
        assert_eq!(fingerprint(&kept), fingerprint(&own));
        let next = Phone::default().identities(root.path(), &vault).unwrap();
        assert_eq!(fingerprint(&next), fingerprint(&own));
    }

    /// Revoking forgets the identities for good: this process and the next
    /// answer with others, which are kept in their turn.
    #[test]
    fn a_forgotten_identity_is_replaced_for_good() {
        let root = TempRoot::new("phone-identity-forgotten");
        let vault = Vault::new(true, 0x5a);
        let phone = Phone::default();
        let first = phone.identities(root.path(), &vault).unwrap();
        phone.forget(root.path()).unwrap();
        assert!(!root.path().join(FILE).exists());
        let second = phone.identities(root.path(), &vault).unwrap();
        assert_ne!(fingerprint(&second), fingerprint(&first));
        let next = Phone::default().identities(root.path(), &vault).unwrap();
        assert_eq!(fingerprint(&next), fingerprint(&second));
        // Nothing kept is nothing to forget.
        Phone::default()
            .forget(&root.path().join("absent"))
            .unwrap();
    }
}
