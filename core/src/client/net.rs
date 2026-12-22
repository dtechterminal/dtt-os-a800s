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
//!
//! # Closing from another thread
//!
//! Long-lived reads (the events socket, live view) block in `recv`. A [`SocketCloser`] keeps a
//! duplicate of each such socket (`try_clone`, a `dup` of the descriptor, so it can never act
//! on a reused descriptor number) and `shutdown(Both)`s it on [`SocketCloser::close`]. That
//! wakes a `recv` blocked in another thread at once (it returns end-of-stream) on Linux,
//! Android and macOS, without any lock shared with the reader.

use std::io;
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

/// Opens a TCP connection to `addr`, bound to `network_handle` first when one is given.
/// `receive_buffer`: a fixed one instead of the size the kernel picks and grows.
pub(crate) fn connect(
    addr: SocketAddr,
    timeout: Option<Duration>,
    network_handle: Option<u64>,
    receive_buffer: Option<usize>,
) -> io::Result<TcpStream> {
    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if let Some(bytes) = receive_buffer {
        // Before the connection: it decides the window the phone offers. Best effort.
        let _ = socket.set_recv_buffer_size(bytes);
    }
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

/// Closes the sockets of one stream from any thread (see the module docs). Cloning shares the
/// handle.
#[derive(Debug, Clone, Default)]
pub struct SocketCloser {
    inner: Arc<CloserInner>,
}

#[derive(Debug, Default)]
struct CloserInner {
    closed: AtomicBool,
    sockets: Mutex<Vec<TcpStream>>,
}

impl SocketCloser {
    /// A handle with no sockets yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shuts every registered socket down; blocked reads return at once. Idempotent.
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        let sockets = self.inner.sockets.lock().unwrap_or_else(|p| p.into_inner());
        for s in sockets.iter() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }

    /// [`Self::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Tracks `stream` (a duplicate of it). Fails, after shutting it down, if already closed.
    pub(crate) fn register(&self, stream: &TcpStream) -> io::Result<()> {
        let dup = stream.try_clone()?;
        let mut sockets = self.inner.sockets.lock().unwrap_or_else(|p| p.into_inner());
        // Checked under the lock, so a concurrent `close` either sees this socket or is seen.
        if self.is_closed() {
            let _ = dup.shutdown(Shutdown::Both);
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "closed by the client",
            ));
        }
        sockets.push(dup);
        Ok(())
    }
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
