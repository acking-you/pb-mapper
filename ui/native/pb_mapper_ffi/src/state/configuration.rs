//! User-writable configuration storage and in-memory state initialization.
//!
//! ```text
//! app directory -> pb-mapper-ui/config.json -> AppConfig -> process credential
//!               -> services.json / clients.json -> remembered tunnel definitions
//! ```
//!
//! An explicit Flutter app directory wins on every platform. This same directory is
//! the root for relay authentication state, so desktop and mobile UI processes never
//! depend on root-owned `/var/lib` paths.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use parking_lot::Mutex as SyncMutex;
use pb_mapper_core::checksum::set_process_msg_header_key;
use pb_mapper_core::durable_file::{self, NewFileMode, ReplaceStep};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::stored::{Unknown, normalize_msg_header_key};
use super::{
    AppConfig, ClientConfigData, ClientConfigStore, ConnectSpec, DirectOptions, PbMapperState,
    ServiceConfigData, ServiceConfigStore, ShareSpec,
};
use crate::error::CtlError;

impl PbMapperState {
    pub(crate) fn desktop_config_dir(&self) -> PathBuf {
        self.config_dir.clone()
    }
    /// A state that has read nothing: the default configuration and no
    /// credential, until `set_app_directory_path` names its directory. Every
    /// client sends that first (the app an empty path on desktop, meaning the
    /// platform's own), so the FFI handle starts here rather than reading a
    /// directory it may never be pointed at.
    pub fn unloaded() -> Self {
        Self {
            embedded_relay: None,
            relay_client: SyncMutex::new(None),
            quic_offer: None,
            service_runtime: HashMap::new(),
            client_runtime: HashMap::new(),
            config: AppConfig::default(),
            awake: None,
            awake_error: None,
            config_dir: Self::get_config_dir(&None),
            app_directory_path: None,
            local_server_status: Arc::default(),
            registering: Arc::new(SyncMutex::new(HashSet::new())),
            connecting: Arc::new(SyncMutex::new(HashSet::new())),
        }
    }

    /// A state that loads the configuration in `app_directory_path` at once.
    #[cfg(test)]
    pub fn new(app_directory_path: Option<String>) -> Self {
        let mut state = Self::unloaded();
        if let Err(e) = state.set_app_directory_path(app_directory_path) {
            tracing::error!("Failed to apply MSG_HEADER_KEY during init: {}", e);
        }
        state
    }

    pub fn set_app_directory_path(&mut self, path: Option<String>) -> Result<(), CtlError> {
        let config_dir = Self::get_config_dir(&path);
        // Said here, where it is set, rather than on every load and save:
        // every file this state reads or writes is in it.
        let whose = if path.is_some() {
            "the app's"
        } else {
            "the platform's"
        };
        tracing::info!("Using {whose} config directory: {}", config_dir.display());
        self.app_directory_path = path;
        self.config_dir = config_dir;

        // Reload config from new location if exists
        match self.load_config() {
            Ok(config) => self.config = config,
            Err(e) => {
                tracing::warn!("Failed to reload config after setting app dir: {}", e);
            }
        }
        tracing::info!(
            "Loaded configuration: server_address={}, keep_alive={}, msg_header_key_set={}",
            self.config.server_address,
            self.config.keep_alive_enabled,
            !self.config.msg_header_key.is_empty()
        );
        self.apply_msg_header_key_env()?;

        Ok(())
    }

    pub(super) fn apply_msg_header_key_env(&self) -> Result<(), CtlError> {
        let key = (!self.config.msg_header_key.is_empty()).then_some(&*self.config.msg_header_key);
        // The library validates the key's length and shape; a rejection here is
        // the stored setting being wrong, not something going wrong.
        set_process_msg_header_key(key).map_err(CtlError::invalid_argument)
    }

    pub(crate) fn get_config_dir(app_directory_path: &Option<String>) -> PathBuf {
        // An explicit path wins everywhere. Mobile is where it normally comes
        // from — Flutter hands it over, because there is no OS config dir to
        // discover — but honouring it on desktop too is what lets a test point
        // a state at a temporary directory instead of the user's real config.
        if let Some(app_dir) = app_directory_path {
            return PathBuf::from(app_dir).join("pb-mapper-ui");
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            tracing::warn!("No app directory provided for mobile platform, using relative path");
            PathBuf::from("pb-mapper-ui")
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            // A Mac app sandboxed up to 0.11.0 left its data in its container.
            #[cfg(target_os = "macos")]
            super::container::adopt();
            if let Some(config_dir) = dirs::config_dir() {
                config_dir.join("pb-mapper-ui")
            } else if let Some(home_dir) = dirs::home_dir() {
                home_dir.join(".config").join("pb-mapper-ui")
            } else {
                tracing::warn!("Could not determine home directory, using current directory");
                std::env::current_dir()
                    .unwrap_or_else(|_| PathBuf::from("."))
                    .join("pb-mapper-ui-config")
            }
        }
    }

    /// `config.json` in the config directory, which is made if need be. One
    /// that cannot be made is an error: the file holds the credential, and
    /// belongs nowhere else, the directory the app runs in least of all.
    fn get_config_file_path(&self) -> Result<PathBuf, CtlError> {
        let config_dir = &self.config_dir;
        std::fs::create_dir_all(config_dir).map_err(|e| {
            CtlError::io(format!(
                "Failed to create config directory {}: {e}",
                config_dir.display()
            ))
        })?;
        Ok(config_dir.join("config.json"))
    }

    pub(crate) fn keep_awake(&self) -> Option<bool> {
        self.config.keep_awake
    }

    /// Computer use's settings, the defaults until they are first saved.
    #[cfg(any(
        target_os = "macos",
        windows,
        target_os = "linux",
        target_os = "android"
    ))]
    pub(crate) fn computer_use(&self) -> super::ComputerUseConfig {
        self.config.computer_use.clone().unwrap_or_default()
    }

    #[cfg(any(
        target_os = "macos",
        windows,
        target_os = "linux",
        target_os = "android"
    ))]
    pub(crate) fn save_computer_use(
        &mut self,
        settings: super::ComputerUseConfig,
    ) -> Result<(), CtlError> {
        let config = AppConfig {
            computer_use: Some(settings),
            ..self.config.clone()
        };
        self.write_config_file(&config)?;
        self.config = config;
        Ok(())
    }

    pub(crate) fn save_control_limits(
        &mut self,
        control_limits: pb_mapper::desktop::access::ControlLimits,
    ) -> Result<(), CtlError> {
        if !control_limits.valid() {
            return Err(CtlError::invalid_argument("invalid control limits"));
        }
        let config = AppConfig {
            control_limits,
            ..self.config.clone()
        };
        self.write_config_file(&config)?;
        self.config = config;
        Ok(())
    }

    pub(crate) fn save_keep_awake(&mut self, enabled: bool) -> Result<(), CtlError> {
        let config = AppConfig {
            keep_awake: Some(enabled),
            ..self.config.clone()
        };
        self.write_config_file(&config)?;
        self.config = config;
        Ok(())
    }

    pub fn load_config(&self) -> Result<AppConfig, CtlError> {
        let config_path = self.get_config_file_path()?;
        if config_path.exists() {
            let contents =
                fs::read_to_string(config_path).map_err(|e| CtlError::io(e.to_string()))?;
            let mut config: AppConfig =
                serde_json::from_str(&contents).map_err(|e| CtlError::io(e.to_string()))?;
            config.msg_header_key = normalize_msg_header_key(config.msg_header_key)?;
            Ok(config)
        } else {
            Ok(AppConfig::default())
        }
    }

    pub(super) fn write_config_file(&self, config: &AppConfig) -> Result<(), CtlError> {
        let config_path = self.get_config_file_path()?;
        let contents =
            serde_json::to_string_pretty(config).map_err(|e| CtlError::io(e.to_string()))?;
        replace_contents(&config_path, contents.as_bytes())
            .map_err(|e| CtlError::io(e.to_string()))?;
        Ok(())
    }

    fn get_service_config_path(&self) -> PathBuf {
        self.config_dir.join("services.json")
    }

    fn get_client_config_path(&self) -> PathBuf {
        self.config_dir.join("clients.json")
    }

    pub fn load_service_configs(&self) -> Result<ServiceConfigStore, CtlError> {
        read_store(&self.get_service_config_path(), "config")
    }

    pub fn save_service_configs(&self, store: &ServiceConfigStore) -> Result<(), CtlError> {
        write_store(&self.get_service_config_path(), store, "config")
    }

    pub fn save_service_config(&self, spec: &ShareSpec) -> Result<(), CtlError> {
        let ShareSpec {
            service_key,
            local_address,
            protocol,
            enable_encryption,
            enable_keep_alive,
            direct:
                DirectOptions {
                    allow_direct,
                    port_mapping,
                },
        } = spec;
        let mut store = self.load_service_configs()?;
        let saved = store.services.remove(service_key);
        // What the entry saved before holds besides its settings is its own.
        let (created_at, updated_at, unknown) = kept(
            saved
                .as_ref()
                .map(|saved| (saved.created_at, saved.updated_at, &saved.unknown)),
        );

        let mut config = ServiceConfigData {
            service_key: service_key.to_string(),
            local_address: local_address.to_string(),
            protocol: protocol.to_string(),
            enable_encryption: *enable_encryption,
            enable_keep_alive: *enable_keep_alive,
            created_at,
            updated_at,
            allow_direct: *allow_direct,
            port_mapping: *port_mapping,
            unknown,
        };
        match &saved {
            Some(saved) if *saved == config => return Ok(()),
            Some(_) => config.updated_at = Some(SystemTime::now()),
            None => {}
        }

        store.services.insert(service_key.to_string(), config);
        self.save_service_configs(&store)
    }

    pub fn delete_service_config(&self, service_key: &str) -> Result<(), CtlError> {
        let mut store = self.load_service_configs()?;
        store.services.remove(service_key);
        self.save_service_configs(&store)
    }

    pub fn load_client_configs(&self) -> Result<ClientConfigStore, CtlError> {
        read_store(&self.get_client_config_path(), "client config")
    }

    pub fn save_client_configs(&self, store: &ClientConfigStore) -> Result<(), CtlError> {
        write_store(&self.get_client_config_path(), store, "client config")
    }

    pub fn save_client_config(&self, spec: &ConnectSpec) -> Result<(), CtlError> {
        let ConnectSpec {
            service_key,
            local_address,
            protocol,
            enable_keep_alive,
            namespace,
            direct:
                DirectOptions {
                    allow_direct,
                    port_mapping,
                },
        } = spec;
        let mut store = self.load_client_configs()?;
        let saved = store.clients.remove(service_key);
        let (created_at, updated_at, unknown) = kept(
            saved
                .as_ref()
                .map(|saved| (saved.created_at, saved.updated_at, &saved.unknown)),
        );

        let mut config = ClientConfigData {
            service_key: service_key.to_string(),
            local_address: local_address.to_string(),
            protocol: protocol.to_string(),
            enable_keep_alive: *enable_keep_alive,
            created_at,
            updated_at,
            namespace: *namespace,
            allow_direct: *allow_direct,
            port_mapping: *port_mapping,
            unknown,
        };
        match &saved {
            Some(saved) if *saved == config => return Ok(()),
            Some(_) => config.updated_at = Some(SystemTime::now()),
            None => {}
        }

        store.clients.insert(service_key.to_string(), config);
        self.save_client_configs(&store)
    }

    pub fn delete_client_config(&self, service_key: &str) -> Result<(), CtlError> {
        let mut store = self.load_client_configs()?;
        store.clients.remove(service_key);
        self.save_client_configs(&store)
    }
}

/// What a tunnel's entry keeps from the one `saved` before it, besides the
/// settings: when it was created and last changed, and the keys a later
/// build wrote; or, for a tunnel saved for the first time, now, never and
/// none. An entry that comes out as it was saved is not written again, so a
/// tunnel started as it was saved, as the window resumes one, starts on a
/// list that cannot be written; one that changed is written as changed now.
fn kept(
    saved: Option<(SystemTime, Option<SystemTime>, &Unknown)>,
) -> (SystemTime, Option<SystemTime>, Unknown) {
    saved.map_or_else(
        || (SystemTime::now(), None, Unknown::new()),
        |(created_at, updated_at, unknown)| (created_at, updated_at, unknown.clone()),
    )
}

/// The store saved at `path`, or an empty one when there is none or the file
/// holds nothing, as an interrupted in-place write can leave it (empty, or
/// zero-filled after a crash); `noun` names it in the errors. One that
/// cannot be read or does not parse is an error, never an empty store: a
/// save would then write over every tunnel in it.
fn read_store<T: DeserializeOwned + Default>(path: &Path, noun: &str) -> Result<T, CtlError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => {
            return Err(CtlError::io(format!(
                "Failed to read {noun} file {}: {e}",
                path.display()
            )));
        }
    };
    if content
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .is_empty()
    {
        return Ok(T::default());
    }
    serde_json::from_str(&content).map_err(|e| {
        CtlError::io(format!(
            "Failed to parse {noun} file {}: {e}; fix or remove it",
            path.display()
        ))
    })
}

/// Saves `store` at `path` as pretty JSON; `noun` names it in the errors.
fn write_store<T: Serialize>(path: &Path, store: &T, noun: &str) -> Result<(), CtlError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| CtlError::io(format!("Failed to create config dir: {e}")))?;
    }

    let content = serde_json::to_string_pretty(store)
        .map_err(|e| CtlError::io(format!("Failed to serialize {noun}: {e}")))?;

    replace_contents(path, content.as_bytes())
        .map_err(|e| CtlError::io(format!("Failed to write {noun} file: {e}")))?;
    Ok(())
}

/// Saves `bytes` at `path`, where the in-place write of 0.11.0 (`fs::write`)
/// saved them, and refuses what it refused. A symbolic link at `path` keeps
/// naming the file it points to, which is the one saved (or created, for a
/// dangling link).
///
/// - **Atomic**, so a crash leaves the old file or the new one, never a torn
///   one: core's `replace_contents`, a new file renamed over the old. The new
///   file keeps the old one's mode but is this user's, in this user's group
///   (or its directory's, which is then the same), and on Windows takes its
///   directory's inherited permissions. That is a new file, and an existing
///   one this user may write that has a single name and, on unix, is this
///   user's and in that group, in a directory that takes a new file and lets
///   it replace the old.
/// - **In place**, as 0.11.0 wrote, so a crash can cut the file short: a file
///   with more than one name (a hard link); on unix another user's that this
///   user may write, or one in another group (Windows replaces another
///   user's file, which becomes this user's); a directory that takes no new
///   file; and a file the rename may not replace (refused, a mount point, or
///   on another device).
/// - **Refused**: an existing file this user may not open for writing, such
///   as a read-only one or another user's.
///
/// Making the rename itself durable is best effort: by then the new contents
/// are in place, and a file system that cannot sync a directory should not
/// turn every save into a failure.
fn replace_contents(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = linked_file(path)?;
    // A bare file name is in the current directory, whose path is empty and
    // so names no directory to sync.
    let target = match target.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Path::new(".").join(target),
        _ => target,
    };
    // Opened for writing first, so a file `fs::write` refuses is refused
    // here too rather than replaced by one this user owns.
    match fs::OpenOptions::new().write(true).open(&target) {
        Ok(file) if stays_in_place(&file, &target)? => {
            drop(file);
            tracing::debug!(
                "Saving {} in place, a replacement would not be the same file",
                path.display()
            );
            return fs::write(&target, bytes);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    match durable_file::replace_contents(&target, bytes, NewFileMode::KeepExisting) {
        Err(failure) if failure.step == ReplaceStep::SyncParent => {
            tracing::debug!(
                "Saved {} without syncing its directory: {}",
                path.display(),
                failure.io()
            );
            Ok(())
        }
        Err(failure) if writes_in_place(&failure) => {
            tracing::debug!(
                "Saving {} in place, it cannot be replaced: {}",
                path.display(),
                failure.io()
            );
            fs::write(&target, bytes)
        }
        result => result.map_err(io::Error::from),
    }
}

/// Whether a failed atomic save is one an in-place write gets past: the
/// directory takes no new file, or the old file may not be replaced, being
/// protected, a mount point or on another device.
fn writes_in_place(failure: &durable_file::ReplaceError) -> bool {
    use io::ErrorKind::{CrossesDevices, PermissionDenied, ResourceBusy};
    match failure.step {
        ReplaceStep::Create => failure.io().kind() == PermissionDenied,
        ReplaceStep::Replace => matches!(
            failure.io().kind(),
            PermissionDenied | ResourceBusy | CrossesDevices
        ),
        ReplaceStep::SetPermissions | ReplaceStep::Write | ReplaceStep::SyncParent => false,
    }
}

/// Whether only an in-place write keeps `file`, at `path`, the same file: it
/// has a name besides the one it was opened by (a hard link), another user
/// owns it, whose file a replacement, being this user's, would take away, or
/// it is in a group a replacement would not take. A new file takes this
/// user's group, or on BSD and macOS, and in a set-group-ID directory, its
/// directory's.
#[cfg(unix)]
fn stays_in_place(file: &fs::File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    unsafe extern "C" {
        /// The effective user, which owns a file this process creates.
        safe fn geteuid() -> u32;
        /// The effective group, which a file this process creates takes
        /// unless its directory gives it its own.
        safe fn getegid() -> u32;
    }
    /// Whether a new file takes its directory's group whatever the
    /// directory's mode.
    const TAKES_DIRECTORY_GROUP: bool = cfg!(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ));
    /// The set-group-ID bit of a directory's mode.
    const SET_GROUP_ID: u32 = 0o2000;
    let metadata = file.metadata()?;
    let directory = path.parent().map(fs::metadata).transpose()?;
    let replacement_group = match directory {
        Some(directory) if TAKES_DIRECTORY_GROUP || directory.mode() & SET_GROUP_ID != 0 => {
            directory.gid()
        }
        _ => getegid(),
    };
    Ok(metadata.nlink() > 1 || metadata.uid() != geteuid() || metadata.gid() != replacement_group)
}

/// Whether only an in-place write keeps `file` the same file: on Windows,
/// one with a name besides the one it was opened by (a hard link), as a
/// dotfiles tree makes them. Its owner and permissions a replacement does not
/// keep: stable Rust reads neither, and in the app's own directory a file
/// that is not this user's comes from a run as administrator, which a
/// replacement gives back to the user.
#[cfg(windows)]
fn stays_in_place(file: &fs::File, _: &Path) -> io::Result<bool> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    /// `BY_HANDLE_FILE_INFORMATION`: the attributes, three `FILETIME`s, the
    /// volume serial number and two halves of the size, all `DWORD`s, then the
    /// link count and two halves of the file index.
    #[repr(C)]
    struct FileInformation {
        _before: [u32; 10],
        links: u32,
        _index: [u32; 2],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(file: *mut c_void, information: *mut FileInformation) -> i32;
    }
    let mut information = std::mem::MaybeUninit::<FileInformation>::uninit();
    // SAFETY: `file` owns the handle for the call, and the call writes one
    // `BY_HANDLE_FILE_INFORMATION`, which `information` has room for.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) } == 0 {
        // A file system that does not say has no links to keep: replaced,
        // as before this was asked.
        tracing::debug!("Cannot read the link count: {}", io::Error::last_os_error());
        return Ok(false);
    }
    // SAFETY: the call succeeded, so it wrote every field.
    let information = unsafe { information.assume_init() };
    Ok(information.links > 1)
}

/// Whether only an in-place write keeps `file` the same file: nowhere else.
#[cfg(not(any(unix, windows)))]
fn stays_in_place(_: &fs::File, _: &Path) -> io::Result<bool> {
    Ok(false)
}

/// The file a write to `path` reaches: `path` itself, or the end of the
/// chain of symbolic links at it, a relative one taken from the link's own
/// directory. The end need not exist.
fn linked_file(path: &Path) -> io::Result<PathBuf> {
    /// Links followed before giving up, as Linux does, so a loop ends.
    const MAX_LINKS: usize = 40;
    let mut target = path.to_path_buf();
    for _ in 0..MAX_LINKS {
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let link = fs::read_link(&target)?;
                target = match target.parent() {
                    Some(directory) => directory.join(link),
                    None => link,
                };
            }
            _ => return Ok(target),
        }
    }
    Err(io::Error::other(format!(
        "{} leads through too many symbolic links",
        path.display()
    )))
}
