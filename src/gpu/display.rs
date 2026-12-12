//! Which GPU an X server renders on, for a device that will present to its windows.
//!
//! An X server presents a window through its own render device (DRI3). A Vulkan driver on another
//! GPU may claim the window and then fail to make its swapchain: Mesa's on an integrated GPU beside
//! an X server rendering on a discrete one does, with `Surface::configure: Invalid surface`. Wayland
//! compositors, Windows, and macOS take a window's images from any GPU, so only an X server is
//! asked, and only for [`Gpu::for_windows`](super::Gpu::for_windows): nothing headless ever talks
//! to a display.
//!
//! Asking is bounded: [`DISCOVERY`] covers connecting, the connection's setup, and both replies, on
//! this thread, with no worker left behind. Only a local socket is tried, since a remote X server
//! can't hand over the descriptor that names its GPU. Anything that fails, or runs out of time,
//! leaves the device where it would have been.

use super::select::PciAddress;

/// The longest asking an X server takes, all of it.
#[cfg(all(feature = "window", target_os = "linux"))]
const DISCOVERY: std::time::Duration = std::time::Duration::from_secs(2);

/// The PCI address of the GPU the X server renders on, where windows would open on one: Linux, a
/// `DISPLAY` on a local socket, and no Wayland compositor for winit to prefer. `None` wherever that
/// can't be told in time.
#[cfg(all(feature = "window", target_os = "linux"))]
pub(super) fn x11_render_device() -> Option<PciAddress> {
    use x11rb::reexports::x11rb_protocol::parse_display::parse_display;

    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !opens_on_x11(set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"), set("DISPLAY")) {
        return None;
    }
    let deadline = std::time::Instant::now() + DISCOVERY;
    let parsed = parse_display(None).ok()?;
    local_sockets(&parsed)
        .iter()
        .find_map(|socket| x11::render_device_at(socket, parsed.display, usize::from(parsed.screen), deadline))
}

/// Nothing is asked where windows never open on an X server.
#[cfg(not(all(feature = "window", target_os = "linux")))]
pub(super) fn x11_render_device() -> Option<PciAddress> {
    None
}

/// Whether winit opens windows on X11: it prefers a Wayland compositor where there is one.
#[cfg(all(feature = "window", target_os = "linux"))]
fn opens_on_x11(wayland: bool, display: bool) -> bool {
    display && !wayland
}

/// The local sockets a display names: a TCP address, even `localhost`'s, can't pass descriptors.
#[cfg(all(feature = "window", target_os = "linux"))]
fn local_sockets(parsed: &x11rb::reexports::x11rb_protocol::parse_display::ParsedDisplay) -> Vec<String> {
    use x11rb::reexports::x11rb_protocol::parse_display::ConnectAddress;

    parsed
        .connect_instruction()
        .filter_map(|address| match address {
            ConnectAddress::Socket(path) => Some(path),
            _ => None,
        })
        .collect()
}

#[cfg(all(feature = "window", target_os = "linux"))]
mod x11 {
    use std::io::{self, IoSlice};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    use x11rb::connection::Connection;
    use x11rb::protocol::dri3::ConnectionExt;
    use x11rb::reexports::x11rb_protocol::xauth::get_auth;
    use x11rb::rust_connection::{DefaultStream, PollMode, RustConnection, Stream};
    use x11rb::utils::RawFdContainer;

    use super::PciAddress;

    /// The character devices' major number Linux gives DRM.
    const DRM_MAJOR: u32 = 226;

    /// The GPU the X server at `socket` renders on, asked before `deadline`.
    pub(super) fn render_device_at(socket: &str, display: u16, screen: usize, deadline: Instant) -> Option<PciAddress> {
        let stream = connect_local(socket).ok()?;
        let (stream, (family, address)) = DefaultStream::from_unix_stream(stream).ok()?;
        // No authority file, or no entry for this display, is a server that may need none.
        let (name, data) = get_auth(family, &address, display).ok().flatten().unwrap_or_default();
        let stream = Deadlined { inner: stream, deadline };
        let connection = RustConnection::connect_to_stream_with_auth_info(stream, screen, name, data).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        connection.dri3_query_version(1, 0).ok()?.reply().ok()?;
        let opened = connection.dri3_open(root, 0).ok()?.reply().ok()?;
        drm_pci_address(opened.device_fd)
    }

    /// A connection to the socket at `path`, in the abstract namespace first and then the file
    /// system, as Xlib looks. Never waits: a server whose backlog is full is one that didn't answer.
    fn connect_local(path: &str) -> io::Result<UnixStream> {
        connect_unix(path.as_bytes(), true).or_else(|_| connect_unix(path.as_bytes(), false))
    }

    fn connect_unix(name: &[u8], abstract_name: bool) -> io::Result<UnixStream> {
        // SAFETY: socket(2) with constant arguments; the result is checked and owned below.
        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a descriptor socket(2) just made, which nothing else owns.
        let socket = unsafe { OwnedFd::from_raw_fd(raw) };
        // SAFETY: an all-zero sockaddr_un is a valid one: no family, an empty path.
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).map_err(io::Error::other)?;
        // An abstract name starts with a NUL; a path ends with one, which the zeroing left.
        let start = usize::from(abstract_name);
        if start + name.len() + usize::from(!abstract_name) > address.sun_path.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        for (slot, byte) in address.sun_path[start..].iter_mut().zip(name) {
            *slot = libc::c_char::from_ne_bytes([*byte]);
        }
        let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + start + name.len() + usize::from(!abstract_name);
        let length = libc::socklen_t::try_from(length).map_err(io::Error::other)?;
        // SAFETY: `address` is a sockaddr_un of at least `length` bytes, alive for the call.
        if unsafe { libc::connect(socket.as_raw_fd(), (&raw const address).cast(), length) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(UnixStream::from(socket))
    }

    /// The PCI address of the DRM device `fd` is open on: told from the descriptor itself (a DRM
    /// character device, by its numbers), then sysfs, never from a device file's name.
    pub(super) fn drm_pci_address(fd: OwnedFd) -> Option<PciAddress> {
        let metadata = std::fs::File::from(fd).metadata().ok()?;
        if !metadata.file_type().is_char_device() {
            return None;
        }
        let (major, minor) = (libc::major(metadata.rdev()), libc::minor(metadata.rdev()));
        if major != DRM_MAJOR {
            return None;
        }
        let device = std::fs::canonicalize(format!("/sys/dev/char/{major}:{minor}/device")).ok()?;
        PciAddress::parse(device.file_name()?.to_str()?)
    }

    /// A stream whose waits all end by `deadline`, so nothing the X server does or doesn't do keeps
    /// the caller past it.
    pub(super) struct Deadlined {
        pub(super) inner: DefaultStream,
        pub(super) deadline: Instant,
    }

    impl Stream for Deadlined {
        fn poll(&self, mode: PollMode) -> io::Result<()> {
            let mut events = 0;
            if mode.readable() {
                events |= libc::POLLIN;
            }
            if mode.writable() {
                events |= libc::POLLOUT;
            }
            loop {
                let left = self.deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let wait = i32::try_from(left.as_micros().div_ceil(1000)).unwrap_or(i32::MAX);
                let mut descriptor = libc::pollfd {
                    fd: self.inner.as_raw_fd(),
                    events,
                    revents: 0,
                };
                // SAFETY: one pollfd, alive for the call.
                let ready = unsafe { libc::poll(&raw mut descriptor, 1, wait) };
                if ready > 0 {
                    return Ok(());
                }
                if ready < 0 {
                    let problem = io::Error::last_os_error();
                    if problem.kind() != io::ErrorKind::Interrupted {
                        return Err(problem);
                    }
                }
            }
        }

        fn read(&self, buf: &mut [u8], fd_storage: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.inner.read(buf, fd_storage)
        }

        fn write(&self, buf: &[u8], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.inner.write(buf, fds)
        }

        fn write_vectored(&self, bufs: &[IoSlice<'_>], fds: &mut Vec<RawFdContainer>) -> io::Result<usize> {
            self.inner.write_vectored(bufs, fds)
        }
    }

    #[cfg(test)]
    mod tests {
        use std::os::linux::net::SocketAddrExt;
        use std::os::unix::net::{SocketAddr, UnixListener};
        use std::time::Duration;

        use super::*;

        fn abstract_name(test: &str) -> String {
            format!("jess-test-{}-{test}", std::process::id())
        }

        /// A server that takes the connection and never answers: only the deadline ends the wait,
        /// so a call that returns at all returned because of it.
        #[test]
        fn an_x_server_that_never_answers_is_given_up_on() {
            let name = abstract_name("silent");
            let listener =
                UnixListener::bind_addr(&SocketAddr::from_abstract_name(name.as_bytes()).unwrap()).expect("a listener");
            let deadline = Instant::now() + Duration::from_millis(100);
            assert_eq!(render_device_at(&name, 0, 0, deadline), None);
            drop(listener);
        }

        #[test]
        fn no_x_server_is_no_answer() {
            let deadline = Instant::now() + Duration::from_secs(30);
            assert_eq!(render_device_at(&abstract_name("absent"), 0, 0, deadline), None);
        }

        #[test]
        fn a_wait_past_its_deadline_times_out() {
            let (ours, _theirs) = UnixStream::pair().unwrap();
            let (inner, _) = DefaultStream::from_unix_stream(ours).unwrap();
            let stream = Deadlined {
                inner,
                deadline: Instant::now(),
            };
            let problem = stream.poll(PollMode::Readable).unwrap_err();
            assert_eq!(problem.kind(), io::ErrorKind::TimedOut);
        }

        #[test]
        fn only_a_drm_device_names_a_gpu() {
            let null = std::fs::File::open("/dev/null").unwrap();
            assert_eq!(drm_pci_address(null.into()), None, "a character device, but not DRM's");
            let regular = tempfile::tempfile().unwrap();
            assert_eq!(drm_pci_address(regular.into()), None, "not a device");
        }
    }
}

#[cfg(all(test, feature = "window", target_os = "linux"))]
mod tests {
    use x11rb::reexports::x11rb_protocol::parse_display::parse_display;

    use super::{local_sockets, opens_on_x11};

    #[test]
    fn only_an_x_server_with_no_compositor_beside_it_is_asked() {
        assert!(opens_on_x11(false, true));
        assert!(!opens_on_x11(true, true), "winit prefers the compositor");
        assert!(!opens_on_x11(false, false), "no display at all");
        assert!(!opens_on_x11(true, false));
    }

    #[test]
    fn only_a_local_socket_is_tried() {
        let local = parse_display(Some(":0")).unwrap();
        assert_eq!(local_sockets(&local), ["/tmp/.X11-unix/X0"], "not localhost's TCP port");
        for remote in ["localhost:10.0", "remote:0", "tcp/remote:1"] {
            let parsed = parse_display(Some(remote)).unwrap();
            assert!(local_sockets(&parsed).is_empty(), "{remote}");
        }
    }
}
