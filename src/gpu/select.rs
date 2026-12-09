//! Which adapter a device for windows opens on, decided apart from wgpu and the display so every
//! case can be tested without either.

/// A PCI device's address, `domain:bus:device.function` in lowercase hex, as sysfs names it and
/// wgpu's Vulkan backend reports it: `0000:01:00.0`. The domain is four hex digits, or up to eight
/// where a bridge numbers its own (Intel VMD).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PciAddress(String);

impl PciAddress {
    /// `text` as a PCI address, if it is exactly one.
    pub(super) fn parse(text: &str) -> Option<PciAddress> {
        let (domain, rest) = text.split_once(':')?;
        let (bus, rest) = rest.split_once(':')?;
        let (device, function) = rest.split_once('.')?;
        let hex = |field: &str, from: usize, to: usize| {
            (from..=to).contains(&field.len())
                && field
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        };
        let valid = hex(domain, 4, 8)
            && hex(bus, 2, 2)
            && hex(device, 2, 2)
            && function.len() == 1
            && (b'0'..=b'7').contains(&function.as_bytes()[0]);
        valid.then(|| PciAddress(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pci_address_is_exactly_one() {
        for good in ["0000:00:02.0", "0000:01:00.0", "0000:0a:1f.7", "10000:e1:00.0"] {
            assert!(PciAddress::parse(good).is_some(), "{good}");
        }
        for bad in [
            "",
            "0000:0A:00.0",
            "0000:1:00.0",
            "0000:01:0.0",
            "000:01:00.0",
            "0000:01:00",
            "0000:01:00.8",
            "0000:01:00.00",
            "0000:01:00.0\n",
            "fd000000.gpu",
            "renderD128",
            "000000000:01:00.0",
        ] {
            assert!(PciAddress::parse(bad).is_none(), "{bad:?}");
        }
    }
}
