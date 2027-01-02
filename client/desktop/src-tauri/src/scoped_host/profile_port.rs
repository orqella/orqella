//! Persisted private port and exclusive ownership for the native scoped host.
//!
//! The trusted origin is `http://trusted.orqella.localhost:<persisted port>`.
//! WebKit keys IndexedDB by full origin including port, so a missing port with
//! existing profile data, a port collision, or failed persistence must fail
//! closed rather than silently creating a new origin.

use crate::Profile;
use std::collections::HashSet;
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub(crate) const TRUSTED_HOST: &str = "trusted.orqella.localhost";
pub(crate) const TRUSTED_ORIGIN_PREFIX: &str = "http://trusted.orqella.localhost";
pub(crate) const WEBKIT_PROFILE_DIR_NAME: &str = "scoped-host-profile";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProfilePortError {
    ProfileUnavailable,
    InvalidPort,
    AlreadyOwned,
    MissingPortWithExistingData,
    PortUnavailable,
    LoopbackResolutionUnavailable,
    PersistenceFailed,
    ProfileDirectoryUnavailable,
    ProfileLockUnavailable,
}

impl fmt::Display for ProfilePortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProfileUnavailable => f.write_str("scoped host profile is unavailable"),
            Self::InvalidPort => f.write_str("scoped host persisted port is invalid"),
            Self::AlreadyOwned => f.write_str("scoped host profile is already owned"),
            Self::MissingPortWithExistingData => {
                f.write_str("scoped host port metadata is missing while profile data exists")
            }
            Self::PortUnavailable => f.write_str("scoped host port is unavailable"),
            Self::LoopbackResolutionUnavailable => {
                f.write_str("scoped host loopback localhost resolution is unavailable")
            }
            Self::PersistenceFailed => f.write_str("scoped host profile could not be persisted"),
            Self::ProfileDirectoryUnavailable => {
                f.write_str("scoped host WebKit profile directory is unavailable")
            }
            Self::ProfileLockUnavailable => f.write_str("scoped host profile lock is unavailable"),
        }
    }
}

impl std::error::Error for ProfilePortError {}

pub(crate) struct DualStdListener {
    pub(crate) port: u16,
    pub(crate) ipv4: TcpListener,
    pub(crate) ipv6: TcpListener,
}

static OWNERS: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

struct OwnershipToken {
    key: PathBuf,
    _lock: std::fs::File,
}

impl Drop for OwnershipToken {
    fn drop(&mut self) {
        if let Some(owners) = OWNERS.get()
            && let Ok(mut owners) = owners.lock()
        {
            owners.remove(&self.key);
        }
    }
}

fn acquire_ownership(
    key: PathBuf,
    profile_path: &Path,
) -> Result<OwnershipToken, ProfilePortError> {
    let owners = OWNERS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut owners = owners.lock().map_err(|_| ProfilePortError::AlreadyOwned)?;
    if !owners.insert(key.clone()) {
        return Err(ProfilePortError::AlreadyOwned);
    }
    let result = (|| -> Result<std::fs::File, ProfilePortError> {
        let parent = profile_path
            .parent()
            .ok_or(ProfilePortError::ProfileLockUnavailable)?;
        crate::create_private_dir(parent).map_err(|_| ProfilePortError::ProfileLockUnavailable)?;
        let lock_path = profile_path.with_extension("scoped-host.lock");
        match std::fs::symlink_metadata(&lock_path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(ProfilePortError::ProfileLockUnavailable);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ProfilePortError::ProfileLockUnavailable),
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options
            .open(&lock_path)
            .map_err(|_| ProfilePortError::ProfileLockUnavailable)?;
        if !file
            .metadata()
            .map(|metadata| metadata.is_file())
            .unwrap_or(false)
        {
            return Err(ProfilePortError::ProfileLockUnavailable);
        }
        let _ = crate::set_private_file(&lock_path);
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => Err(ProfilePortError::AlreadyOwned),
            Err(std::fs::TryLockError::Error(_)) => Err(ProfilePortError::ProfileLockUnavailable),
        }
    })();
    match result {
        Ok(lock) => Ok(OwnershipToken { key, _lock: lock }),
        Err(error) => {
            owners.remove(&key);
            Err(error)
        }
    }
}

/// Owns the bound dual-stack loopback listeners and the process-local profile
/// ownership token until the listener is dropped or shut down.
pub(crate) struct ScopedHostPortGuard {
    port: u16,
    listeners: Option<DualStdListener>,
    webkit_dir: PathBuf,
    _ownership: OwnershipToken,
}

impl ScopedHostPortGuard {
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn webkit_dir(&self) -> &Path {
        &self.webkit_dir
    }

    pub(crate) fn take_listeners(&mut self) -> Result<DualStdListener, ProfilePortError> {
        self.listeners
            .take()
            .ok_or(ProfilePortError::PortUnavailable)
    }
}

fn normalized_key(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn directory_has_entries(path: &Path) -> Result<bool, ProfilePortError> {
    match std::fs::read_dir(path) {
        Ok(mut entries) => entries
            .next()
            .transpose()
            .map(|entry| entry.is_some())
            .map_err(|_| ProfilePortError::ProfileDirectoryUnavailable),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ProfilePortError::ProfileDirectoryUnavailable),
    }
}

fn bind_dual_stack(requested: u16) -> Result<DualStdListener, ProfilePortError> {
    let ipv4 = TcpListener::bind((Ipv4Addr::LOCALHOST, requested))
        .map_err(|_| ProfilePortError::PortUnavailable)?;
    let port = ipv4
        .local_addr()
        .map_err(|_| ProfilePortError::PortUnavailable)?
        .port();
    let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port))
        .map_err(|_| ProfilePortError::PortUnavailable)?;
    ipv4.set_nonblocking(true)
        .map_err(|_| ProfilePortError::PortUnavailable)?;
    ipv6.set_nonblocking(true)
        .map_err(|_| ProfilePortError::PortUnavailable)?;
    if port == 0 {
        return Err(ProfilePortError::PortUnavailable);
    }
    Ok(DualStdListener { port, ipv4, ipv6 })
}

fn validate_resolved_loopbacks(
    addresses: impl Iterator<Item = SocketAddr>,
) -> Result<(bool, bool), ProfilePortError> {
    let mut ipv4 = false;
    let mut ipv6 = false;
    for address in addresses {
        match address.ip() {
            std::net::IpAddr::V4(ip) if ip.is_loopback() => ipv4 = true,
            std::net::IpAddr::V6(ip) if ip.is_loopback() => ipv6 = true,
            _ => return Err(ProfilePortError::LoopbackResolutionUnavailable),
        }
    }
    if !ipv4 || !ipv6 {
        return Err(ProfilePortError::LoopbackResolutionUnavailable);
    }
    Ok((ipv4, ipv6))
}

/// Desktop-process startup validation only: resolve `host` through this
/// process's resolver and require every answer to be IPv4+IPv6 loopback. This
/// is not a WebKit network-process address pin and does not override or bypass
/// a system proxy; WebKit's connection behavior for `.localhost` remains under
/// the existing localhost/loopback environment assumption.
fn verify_resolution(host: &str, port: u16) -> Result<(), ProfilePortError> {
    let addresses: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|_| ProfilePortError::LoopbackResolutionUnavailable)?
        .collect();
    validate_resolved_loopbacks(addresses.into_iter())?;
    Ok(())
}

fn verify_loopback_hosts(port: u16) -> Result<(), ProfilePortError> {
    verify_resolution(TRUSTED_HOST, port)?;
    verify_resolution(
        "m-0123456789abcdef-0123456789abcdef01234567.w-00000000000000000000000000000000.modules.orqella.localhost",
        port,
    )
}

fn persist_profile(profile_path: &Path, profile: &Profile) -> Result<(), ProfilePortError> {
    let parent = profile_path
        .parent()
        .ok_or(ProfilePortError::PersistenceFailed)?;
    crate::create_private_dir(parent).map_err(|_| ProfilePortError::PersistenceFailed)?;
    let bytes =
        serde_json::to_vec_pretty(profile).map_err(|_| ProfilePortError::PersistenceFailed)?;
    let tmp = profile_path.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        crate::write_private_file(&tmp, &bytes)?;
        std::fs::File::options()
            .write(true)
            .open(&tmp)?
            .sync_all()?;
        std::fs::rename(&tmp, profile_path)?;
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return Err(ProfilePortError::PersistenceFailed);
    }
    Ok(())
}

/// Resolve and bind the persisted scoped-host port.
///
/// The caller must drop the returned guard to close the listener and release
/// exclusive ownership; profile and WebKit data are never removed here.
pub(crate) fn prepare_profile_port(
    profile: &mut Profile,
    profile_path: &Path,
    webkit_dir: &Path,
) -> Result<ScopedHostPortGuard, ProfilePortError> {
    profile
        .require_loaded()
        .map_err(|_| ProfilePortError::ProfileUnavailable)?;
    let ownership = acquire_ownership(normalized_key(webkit_dir), profile_path)?;
    let existing_data = directory_has_entries(webkit_dir)?;
    let persisted = profile.scoped_host_port;
    let allocated = persisted.is_none();
    let requested = match persisted {
        Some(port) => {
            if port == 0 {
                return Err(ProfilePortError::InvalidPort);
            }
            port
        }
        None => {
            if existing_data {
                return Err(ProfilePortError::MissingPortWithExistingData);
            }
            0
        }
    };
    let listeners = bind_dual_stack(requested)?;
    let port = listeners.port;
    verify_loopback_hosts(port)?;
    if allocated {
        let previous = profile.scoped_host_port;
        profile.scoped_host_port = Some(port);
        if let Err(error) = persist_profile(profile_path, profile) {
            profile.scoped_host_port = previous;
            return Err(error);
        }
        crate::create_private_dir(webkit_dir)
            .map_err(|_| ProfilePortError::ProfileDirectoryUnavailable)?;
    } else if !webkit_dir.exists() {
        crate::create_private_dir(webkit_dir)
            .map_err(|_| ProfilePortError::ProfileDirectoryUnavailable)?;
    }
    Ok(ScopedHostPortGuard {
        port,
        listeners: Some(listeners),
        webkit_dir: webkit_dir.to_path_buf(),
        _ownership: ownership,
    })
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "orqella-scoped-port-{}",
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn profile_file(root: &Path) -> PathBuf {
        root.join("profile.json")
    }

    fn write_profile(path: &Path, value: &Profile) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    // Serialize tests that hold/release the process-wide lock file. A sibling
    // test spawns a child process with Command; without serialization a fork
    // can briefly inherit an open flock fd until exec, making immediate lock
    // reuse timing-dependent in the test binary only.
    fn test_guard() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().unwrap()
    }

    #[test]
    fn profile_port_field_is_additive_private_and_excluded_from_gateway_ports() {
        let mut profile = Profile::default();
        assert_eq!(profile.scoped_host_port, None);
        profile.scoped_host_port = Some(31000);
        let ports = profile.gateway_ports("local");
        assert!(!ports.contains(&31000));
        assert_eq!(ports.len(), 20);
        let parsed: Profile = serde_json::from_str(r#"{"shell_port":19477}"#).unwrap();
        assert_eq!(parsed.scoped_host_port, None);
        let round: Profile =
            serde_json::from_slice(&serde_json::to_vec(&profile).unwrap()).unwrap();
        assert_eq!(round.scoped_host_port, Some(31000));
    }

    #[test]
    fn missing_port_with_existing_webkit_data_fails_closed_without_mutation() {
        let _test = test_guard();
        let root = TempRoot::new();
        let profile_path = profile_file(root.path());
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        std::fs::create_dir_all(&webkit).unwrap();
        std::fs::write(webkit.join("data.marker"), b"keep").unwrap();
        let mut profile = Profile::default();
        profile.scoped_host_port = None;
        write_profile(&profile_path, &profile);
        let before = std::fs::read(&profile_path).unwrap();
        let error = prepare_profile_port(&mut profile, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(error, ProfilePortError::MissingPortWithExistingData);
        assert_eq!(std::fs::read(&profile_path).unwrap(), before);
        assert_eq!(std::fs::read(webkit.join("data.marker")).unwrap(), b"keep");
        assert_eq!(profile.scoped_host_port, None);
    }

    #[test]
    fn fresh_profile_allocates_persists_and_reuses_same_port_and_rejects_ownership() {
        let _test = test_guard();
        let root = TempRoot::new();
        let profile_path = profile_file(root.path());
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        let mut profile = Profile::default();
        write_profile(&profile_path, &profile);
        let guard = prepare_profile_port(&mut profile, &profile_path, &webkit).unwrap();
        let port = guard.port();
        assert!(port > 0);
        assert_eq!(profile.scoped_host_port, Some(port));
        let persisted: Profile =
            serde_json::from_slice(&std::fs::read(&profile_path).unwrap()).unwrap();
        assert_eq!(persisted.scoped_host_port, Some(port));
        assert!(webkit.is_dir());

        // A second live owner for the same profile fails closed without
        // rewriting metadata.
        let before = std::fs::read(&profile_path).unwrap();
        let mut second = profile.clone();
        let error = prepare_profile_port(&mut second, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(error, ProfilePortError::AlreadyOwned);
        assert_eq!(std::fs::read(&profile_path).unwrap(), before);
        drop(guard);

        // Reopening with the persisted port reuses exactly that origin.
        let mut third = profile.clone();
        let guard = prepare_profile_port(&mut third, &profile_path, &webkit).unwrap();
        assert_eq!(guard.port(), port);
        assert_eq!(
            std::fs::read(&profile_path).unwrap(),
            serde_json::to_vec_pretty(&profile).unwrap()
        );
    }

    #[test]
    fn occupied_persisted_port_fails_closed_and_preserves_profile_and_data() {
        let _test = test_guard();
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let root = TempRoot::new();
        let profile_path = profile_file(root.path());
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        std::fs::create_dir_all(&webkit).unwrap();
        let marker = webkit.join("checkpoint.marker");
        std::fs::write(&marker, b"existing-indexeddb").unwrap();
        let mut profile = Profile::default();
        profile.scoped_host_port = Some(port);
        write_profile(&profile_path, &profile);
        let before = std::fs::read(&profile_path).unwrap();
        let error = prepare_profile_port(&mut profile, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(error, ProfilePortError::PortUnavailable);
        assert_eq!(profile.scoped_host_port, Some(port));
        assert_eq!(std::fs::read(&profile_path).unwrap(), before);
        assert_eq!(std::fs::read(&marker).unwrap(), b"existing-indexeddb");
        drop(occupied);
    }

    #[test]
    fn only_ipv4_occupied_persisted_port_still_fails_closed() {
        let _test = test_guard();
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let root = TempRoot::new();
        let profile_path = profile_file(root.path());
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        let mut profile = Profile::default();
        profile.scoped_host_port = Some(port);
        write_profile(&profile_path, &profile);
        let before = std::fs::read(&profile_path).unwrap();
        let error = prepare_profile_port(&mut profile, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(error, ProfilePortError::PortUnavailable);
        assert_eq!(std::fs::read(&profile_path).unwrap(), before);
        assert!(!webkit.exists());
    }

    #[test]
    fn persistence_failure_stops_listener_and_preserves_old_profile() {
        let _test = test_guard();
        let root = TempRoot::new();
        let profile_path = root.path().join("profile.json");
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        // A directory at profile_path makes the final atomic rename fail.
        std::fs::create_dir(&profile_path).unwrap();
        let mut profile = Profile::default();
        let error = prepare_profile_port(&mut profile, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(error, ProfilePortError::PersistenceFailed);
        assert_eq!(profile.scoped_host_port, None);
        assert!(profile_path.is_dir());
        assert!(!webkit.exists());
        // Ownership was released: the same profile path can be attempted again
        // (still failing only at persistence, not AlreadyOwned).
        let second = prepare_profile_port(&mut profile, &profile_path, &webkit)
            .err()
            .unwrap();
        assert_eq!(second, ProfilePortError::PersistenceFailed);
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(root.path().join("probe"))
            .unwrap();
        file.write_all(b"ok").unwrap();
    }

    #[test]
    fn loopback_resolution_rejects_any_nonloopback_or_missing_family() {
        let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, 31940));
        let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, 31940));
        assert_eq!(
            validate_resolved_loopbacks([v4, v6].into_iter()),
            Ok((true, true))
        );
        let external_v4 = SocketAddr::from(([203, 0, 113, 10], 31940));
        let external_v6 = SocketAddr::from((
            std::net::Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1),
            31940,
        ));
        for bad in [
            vec![v4, v6, external_v4],
            vec![v4, v6, external_v6],
            vec![v4],
            vec![v6],
            vec![external_v4],
            vec![external_v6],
            vec![],
        ] {
            assert_eq!(
                validate_resolved_loopbacks(bad.into_iter()),
                Err(ProfilePortError::LoopbackResolutionUnavailable)
            );
        }
    }

    #[test]
    #[ignore = "helper process for cross_process_profile_lock_refuses_second_process"]
    fn profile_lock_child_probe() {
        let Ok(root) = std::env::var("ORQELLA_PROFILE_LOCK_CHILD_ROOT") else {
            panic!("helper process requires ORQELLA_PROFILE_LOCK_CHILD_ROOT");
        };
        let expect = std::env::var("ORQELLA_PROFILE_LOCK_CHILD_EXPECT").unwrap();
        let root = PathBuf::from(root);
        let profile_path = root.join("profile.json");
        let webkit = root.join(WEBKIT_PROFILE_DIR_NAME);
        let mut profile: Profile =
            serde_json::from_slice(&std::fs::read(&profile_path).unwrap()).unwrap();
        let result = prepare_profile_port(&mut profile, &profile_path, &webkit);
        match (expect.as_str(), result) {
            ("locked", Err(ProfilePortError::AlreadyOwned)) => println!("CHILD_LOCKED"),
            ("acquired", Ok(guard)) => {
                drop(guard);
                println!("CHILD_ACQUIRED");
            }
            (_, Err(error)) => panic!("unexpected child error: {error:?}"),
            (_, Ok(_)) => panic!("unexpected child lock acquisition"),
        }
    }

    #[test]
    fn cross_process_profile_lock_refuses_second_process_and_releases_on_drop() {
        let _test = test_guard();
        use std::process::Command;
        let root = TempRoot::new();
        let profile_path = profile_file(root.path());
        let webkit = root.path().join(WEBKIT_PROFILE_DIR_NAME);
        let mut profile = Profile::default();
        let guard = prepare_profile_port(&mut profile, &profile_path, &webkit).unwrap();
        let before_profile = std::fs::read(&profile_path).unwrap();
        let before_entries = std::fs::read_dir(&webkit).unwrap().count();
        let exe = std::env::current_exe().unwrap();
        let run = |expect: &str, held: bool| {
            let output = Command::new(&exe)
                .args([
                    "--ignored",
                    "--exact",
                    "scoped_host::profile_port::tests::profile_lock_child_probe",
                    "--nocapture",
                ])
                .env("ORQELLA_PROFILE_LOCK_CHILD_ROOT", root.path())
                .env("ORQELLA_PROFILE_LOCK_CHILD_EXPECT", expect)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains(if held {
                "CHILD_LOCKED"
            } else {
                "CHILD_ACQUIRED"
            }));
        };
        run("locked", true);
        assert_eq!(std::fs::read(&profile_path).unwrap(), before_profile);
        assert_eq!(std::fs::read_dir(&webkit).unwrap().count(), before_entries);
        drop(guard);
        run("acquired", false);
    }
}
