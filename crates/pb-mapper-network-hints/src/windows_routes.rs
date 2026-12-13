//! IP Helper calls us on its own threads. Leave only a wake there. All
//! table reads run serially, after coalescing, outside the runtime worker.
use super::{
    Debounce,
    egress::{Best, Egress, Exit},
};
use std::{io, net::IpAddr, ptr, sync::Arc};
use tokio::{sync::Notify, time::Instant};
use windows::Win32::{
    Foundation::HANDLE,
    NetworkManagement::IpHelper::{
        CancelMibChangeNotify2, FreeMibTable, GetIpForwardTable2, GetIpInterfaceEntry,
        MIB_IPFORWARD_ROW2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW, MIB_NOTIFICATION_TYPE,
        NotifyRouteChange2,
    },
    Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC},
};

// Process-wide as NetworkHints::shared is. There is no borrowed callback
// context, even during runtime shutdown or migration to another runtime.
static CHANGED: Notify = Notify::const_new();

unsafe extern "system" fn changed(
    _: *const core::ffi::c_void,
    _: *const MIB_IPFORWARD_ROW2,
    _: MIB_NOTIFICATION_TYPE,
) {
    CHANGED.notify_one();
}

struct Subscription(usize);

impl Subscription {
    fn open() -> io::Result<Self> {
        let mut handle = HANDLE::default();
        // SAFETY: the callback has static lifetime, does not dereference
        // either input pointer, and the out-parameter lives through the call.
        unsafe { NotifyRouteChange2(AF_UNSPEC, Some(changed), ptr::null(), false, &mut handle) }
            .ok()
            .map_err(io::Error::other)?;
        Ok(Self(handle.0 as usize))
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        // SAFETY: exactly one cancellation for a successful registration,
        // never from its callback, with no callback context to free.
        let _ = unsafe { CancelMibChangeNotify2(HANDLE(self.0 as *mut _)) };
    }
}

struct Table(*mut MIB_IPFORWARD_TABLE2);

impl Drop for Table {
    fn drop(&mut self) {
        // SAFETY: GetIpForwardTable2 allocated this complete table.
        unsafe { FreeMibTable(self.0.cast()) };
    }
}

fn read() -> io::Result<Best> {
    let mut raw = ptr::null_mut();
    // SAFETY: raw is writable and the table is used only on success.
    unsafe { GetIpForwardTable2(AF_UNSPEC, &mut raw) }
        .ok()
        .map_err(io::Error::other)?;
    if raw.is_null() {
        return Err(io::Error::other("empty IP Helper result"));
    }
    let table = Table(raw);
    // SAFETY: the variable-length trailing array holds NumEntries rows
    // and is owned by table until the loop completes.
    let rows = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*table.0).Table).cast::<MIB_IPFORWARD_ROW2>(),
            (*table.0).NumEntries as usize,
        )
    };
    let mut best = Best::default();
    for row in rows {
        let prefix = row.DestinationPrefix.PrefixLength;
        if prefix > 1 || row.Loopback || row.ValidLifetime == 0 {
            continue;
        }
        let target = &row.DestinationPrefix.Prefix;
        // SAFETY: both discriminants are the common si_family field.
        // Access the matching member of each union in network byte order.
        let (family, destination, next_hop) = unsafe {
            match (target.si_family, row.NextHop.si_family) {
                (AF_INET, AF_INET) => (
                    AF_INET,
                    IpAddr::from(target.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()),
                    IpAddr::from(row.NextHop.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes()),
                ),
                (AF_INET6, AF_INET6) if prefix == 0 => (
                    AF_INET6,
                    IpAddr::from(target.Ipv6.sin6_addr.u.Byte),
                    IpAddr::from(row.NextHop.Ipv6.sin6_addr.u.Byte),
                ),
                _ => continue,
            }
        };
        let mut interface = MIB_IPINTERFACE_ROW {
            Family: family,
            InterfaceLuid: row.InterfaceLuid,
            ..Default::default()
        };
        // SAFETY: initialized with the family and LUID of this table row.
        // Discard a partial snapshot if an interface disappeared mid-read.
        unsafe { GetIpInterfaceEntry(&mut interface) }
            .ok()
            .map_err(io::Error::other)?;
        if interface.Connected && (prefix != 0 || !interface.DisableDefaultRoutes) {
            best.consider_route(
                destination,
                prefix,
                u64::from(row.Metric) + u64::from(interface.Metric),
                Exit {
                    interface: row.InterfaceIndex,
                    next_hop,
                },
            );
        }
    }
    Ok(best)
}

pub(super) async fn watch(egress: Arc<Egress>) -> io::Result<()> {
    let _registration = Subscription::open()?;
    let mut debounce = Debounce::default();
    loop {
        // An interface can disappear while the table is being read.
        // Retry that burst once, without turning notifications into polling.
        for attempt in 0..2 {
            match tokio::task::spawn_blocking(read)
                .await
                .map_err(io::Error::other)?
            {
                Ok(snapshot) => {
                    egress.update(snapshot);
                    break;
                }
                Err(_) if attempt == 0 => tokio::time::sleep(super::BURST).await,
                Err(error) => {
                    tracing::debug!(target: "pb_mapper_client::network", %error, "route snapshot unavailable")
                }
            }
        }
        CHANGED.notified().await;
        // Combine delete/add notifications into one read after the burst.
        debounce.hold(Instant::now());
        if let Some(due) = debounce.due() {
            loop {
                tokio::select! {
                    biased;
                    () = tokio::time::sleep_until(due) => break,
                    () = CHANGED.notified() => {}
                }
            }
        }
    }
}
