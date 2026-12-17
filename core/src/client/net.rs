//! Socket creation for the client, with optional binding to one Android `Network`.
//!
//! # Why
//!
//! The app reaches the camera over an app-only Wi-Fi link requested with
//! `WifiNetworkSpecifier` (D10, spikes/connect). That network is **not** the default network:
//! the phone keeps its own Wi-Fi or mobile data as default, and a plain `connect()` to
//! `192.168.1.1` would go out on the default network and fail (or reach the wrong
//! `192.168.1.1`). Every socket must therefore be bound to the camera's `Network` before it
//! connects.
//!
//! # How
//!
//! The app passes `Network.getNetworkHandle()` (a `long`, API 23+) as `network_handle`. Every
//! TCP socket this crate opens — HTTP requests through `ureq`, and the events WebSocket through
//! `tungstenite` — is created here by [`connect`]: a fresh `socket2::Socket`, then
//! `android_setsocknetwork(handle, fd)` from the NDK's `libandroid` (`<android/multinetwork.h>`,
//! API 23+), then `connect()`. `ureq` gets these sockets through a custom connector
//! (`super::BoundConnector`); `tungstenite` runs its handshake over a stream we connected.
//!
//! The camera address must then be an IP literal: DNS through `getaddrinfo` would use the
//! default network. (On home Wi-Fi the app resolves `dashcam.local` with `NsdManager` and
//! passes the address.) [`super::ClientConfig::validate`] enforces this.
//!
//! On every other OS a handle is refused with `Unsupported`, so desktop tests never silently
//! ignore it.

use std::io;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

/// Opens a TCP connection to `addr`, bound to `network_handle` first when one is given.
pub(crate) fn connect(
    addr: SocketAddr,
    timeout: Option<Duration>,
    network_handle: Option<u64>,
) -> io::Result<TcpStream> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if let Some(handle) = network_handle {
        bind_to_network(&socket, handle)?;
    }
    match timeout {
        Some(t) => socket.connect_timeout(&addr.into(), t)?,
        None => socket.connect(&addr.into())?,
    }
    socket.set_tcp_nodelay(true)?;
    Ok(socket.into())
}

#[cfg(target_os = "android")]
fn bind_to_network(socket: &Socket, handle: u64) -> io::Result<()> {
    android::set_sock_network(socket, handle)
}

#[cfg(not(target_os = "android"))]
fn bind_to_network(_socket: &Socket, _handle: u64) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "a network handle can only be used on Android",
    ))
}

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
mod android {
    use std::io;
    use std::os::fd::AsRawFd as _;
    use std::os::raw::c_int;

    use socket2::Socket;

    // `<android/multinetwork.h>`, libandroid.so, introduced in API 23:
    //     int android_setsocknetwork(net_handle_t network, int fd);
    // with `typedef uint64_t net_handle_t;`. Returns 0, or -1 with errno set.
    #[link(name = "android")]
    unsafe extern "C" {
        fn android_setsocknetwork(network: u64, fd: c_int) -> c_int;
    }

    /// Binds `socket` to the Android network `handle` (`Network.getNetworkHandle()`), so that
    /// its traffic uses that network whatever the default network is.
    pub(super) fn set_sock_network(socket: &Socket, handle: u64) -> io::Result<()> {
        let fd = socket.as_raw_fd();
        // SAFETY: `android_setsocknetwork` only reads its two integer arguments and calls
        // `setsockopt` on `fd`. `fd` is an open socket owned by `socket`, which outlives the
        // call; the function keeps no reference to it afterwards. An invalid `handle` is
        // reported through the return value and errno, not undefined behaviour.
        let rc = unsafe { android_setsocknetwork(handle, fd) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}
