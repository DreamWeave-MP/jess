//! Which GPU the display draws on, where a device must be on it to present to a window.
//!
//! An X server's windows are presented through its render device (DRI3), and a Vulkan driver on
//! another GPU may claim a window and then fail to make its swapchain: Mesa's on an integrated GPU
//! beside an X server rendering on a discrete one does. Wayland compositors, Windows, and macOS
//! take a window's images from any GPU, so only an X server is asked.

/// The PCI address (`0000:01:00.0`) of the GPU an X server renders on, when windows would open on
/// one: Linux, a `DISPLAY`, and no Wayland compositor for winit to prefer. `None` wherever that
/// can't be told: no X server, one without DRI3, or a render device sysfs doesn't place.
#[cfg(all(feature = "window", target_os = "linux"))]
pub(super) fn x11_render_device() -> Option<String> {
    use std::os::fd::AsRawFd;

    use x11rb::connection::Connection;
    use x11rb::protocol::dri3::ConnectionExt;

    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    if !opens_on_x11(set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"), set("DISPLAY")) {
        return None;
    }
    let (connection, screen) = x11rb::connect(None).ok()?;
    let root = connection.setup().roots.get(screen)?.root;
    connection.dri3_query_version(1, 0).ok()?.reply().ok()?;
    let opened = connection.dri3_open(root, 0).ok()?.reply().ok()?;
    let node = std::fs::read_link(format!("/proc/self/fd/{}", opened.device_fd.as_raw_fd())).ok()?;
    let device =
        std::fs::canonicalize(std::path::Path::new("/sys/class/drm").join(node.file_name()?).join("device")).ok()?;
    device.file_name()?.to_str().map(str::to_owned)
}

/// No X server is asked where windows never open on one.
#[cfg(not(all(feature = "window", target_os = "linux")))]
pub(super) fn x11_render_device() -> Option<String> {
    None
}

/// Whether winit opens windows on X11: it prefers a Wayland compositor where there is one.
#[cfg_attr(not(all(feature = "window", target_os = "linux")), allow(dead_code))]
fn opens_on_x11(wayland: bool, display: bool) -> bool {
    display && !wayland
}

/// Whether an adapter's PCI address, as wgpu gives it (empty where the driver doesn't say), is
/// `address`, as sysfs names it.
pub(super) fn at_address(adapter: &str, address: &str) -> bool {
    !adapter.is_empty() && adapter.eq_ignore_ascii_case(address)
}

#[cfg(test)]
mod tests {
    use super::{at_address, opens_on_x11};

    #[test]
    fn only_an_x_server_with_no_compositor_beside_it_is_asked() {
        assert!(opens_on_x11(false, true));
        assert!(!opens_on_x11(true, true), "winit prefers the compositor");
        assert!(!opens_on_x11(false, false), "no display at all");
        assert!(!opens_on_x11(true, false));
    }

    #[test]
    fn an_adapter_is_matched_by_its_pci_address() {
        assert!(at_address("0000:01:00.0", "0000:01:00.0"));
        assert!(at_address("0000:0A:00.0", "0000:0a:00.0"), "case aside");
        assert!(!at_address("0000:00:02.0", "0000:01:00.0"));
        assert!(!at_address("", ""), "a driver that doesn't say matches nothing");
        assert!(!at_address("", "0000:01:00.0"));
    }
}
