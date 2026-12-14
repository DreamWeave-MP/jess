//! Which adapter a device for windows opens on, decided apart from wgpu and the display so every
//! case can be tested without either.
//!
//! wgpu's power preferences sort adapters rather than name one, so what a preference "is" is
//! whatever wgpu returned for it on this machine: two preferences may return one adapter, and the
//! display's GPU may be neither's.

use super::{DeviceKind, Power};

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

/// What tells one adapter from another: its PCI address where its driver gives one (wgpu leaves it
/// empty otherwise), and everything else wgpu says about it where it doesn't.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AdapterKey {
    Pci {
        backend: &'static str,
        address: PciAddress,
    },
    Described {
        backend: &'static str,
        vendor: u32,
        device: u32,
        name: String,
        kind: DeviceKind,
    },
}

impl AdapterKey {
    fn at(&self, address: &PciAddress) -> bool {
        matches!(self, AdapterKey::Pci { address: own, .. } if own == address)
    }
}

/// Which of `candidates` a device for windows moves to: the one at the display's address, unless
/// the low-power adapter already is it, or none is.
pub(super) fn display_candidate(display: &PciAddress, low: &AdapterKey, candidates: &[AdapterKey]) -> Option<usize> {
    if low.at(display) {
        return None;
    }
    candidates.iter().position(|candidate| candidate.at(display))
}

/// The preference a device on `opened` answers to: the one whose adapter, as wgpu chose it here,
/// `opened` is, low power first; `None` when it is neither's, or high power couldn't be asked.
pub(super) fn reported(opened: &AdapterKey, low: &AdapterKey, high: Option<&AdapterKey>) -> Option<Power> {
    if low == opened {
        return Some(Power::Low);
    }
    (high == Some(opened)).then_some(Power::High)
}

/// Which of the adapters a device could open on it opened on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// The preferred one.
    Preferred,
    /// The one asked for.
    Original,
    /// Another, since neither opened a device.
    Other,
}

/// The adapter a device opened on, the device, and which adapter that is.
#[derive(Debug)]
pub(super) struct Chosen<A, D> {
    pub(super) adapter: A,
    pub(super) device: D,
    pub(super) place: Place,
}

/// Opens a device on `preferred` if there is one; on `original` if there isn't or it fails; and then
/// on each of `others` until one does. `original` is kept until then, so a GPU that won't open a
/// device costs nothing but the try, and none of `others` is looked for before it is needed.
///
/// # Errors
///
/// What opening `original` returned, when nothing opens one.
pub(super) fn open_preferred<A, D, E>(
    original: A,
    preferred: Option<A>,
    others: impl IntoIterator<Item = A>,
    mut open: impl FnMut(&A) -> Result<D, E>,
) -> Result<Chosen<A, D>, E> {
    let mut opened = |adapter: A, place| open(&adapter).map(|device| Chosen { adapter, device, place });
    if let Some(preferred) = preferred
        && let Ok(chosen) = opened(preferred, Place::Preferred)
    {
        return Ok(chosen);
    }
    opened(original, Place::Original).or_else(|problem| {
        others
            .into_iter()
            .find_map(|other| opened(other, Place::Other).ok())
            .ok_or(problem)
    })
}

/// Where `kind` comes among the adapters tried after the one `power` chose: hardware before
/// software, and of hardware, what that preference would rather have.
pub(super) fn rank(power: Power, kind: DeviceKind) -> u8 {
    match (power, kind) {
        (Power::Low, DeviceKind::Integrated) | (Power::High, DeviceKind::Discrete) => 0,
        (Power::Low, DeviceKind::Discrete) | (Power::High, DeviceKind::Integrated) => 1,
        (_, DeviceKind::Virtual) => 2,
        (_, DeviceKind::Other) => 3,
        (_, DeviceKind::Cpu) => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> PciAddress {
        PciAddress::parse(text).expect("a PCI address")
    }

    fn at(text: &str) -> AdapterKey {
        AdapterKey::Pci {
            backend: "vulkan",
            address: address(text),
        }
    }

    const INTEGRATED: &str = "0000:00:02.0";
    const DISCRETE: &str = "0000:01:00.0";
    const SECOND: &str = "0000:02:00.0";

    #[test]
    fn a_pci_address_is_exactly_one() {
        for good in [INTEGRATED, DISCRETE, "0000:0a:1f.7", "10000:e1:00.0"] {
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

    #[test]
    fn a_device_for_windows_moves_only_to_the_display_gpu_when_it_isnt_the_low_power_one() {
        let adapters = [at(INTEGRATED), at(DISCRETE)];
        assert_eq!(display_candidate(&address(DISCRETE), &adapters[0], &adapters), Some(1));
        assert_eq!(
            display_candidate(&address(INTEGRATED), &adapters[0], &adapters),
            None,
            "already on it"
        );
        assert_eq!(
            display_candidate(&address(SECOND), &adapters[0], &adapters),
            None,
            "no adapter is at the display's address"
        );
        let unaddressed = AdapterKey::Described {
            backend: "vulkan",
            vendor: 0x10de,
            device: 0x1e84,
            name: "discrete".to_owned(),
            kind: DeviceKind::Discrete,
        };
        assert_eq!(
            display_candidate(&address(DISCRETE), &adapters[0], &[adapters[0].clone(), unaddressed]),
            None,
            "an adapter whose driver gives no address is never the display's"
        );
    }

    #[test]
    fn three_gpus_report_the_preference_wgpu_actually_chose() {
        let (low, high, third) = (at(INTEGRATED), at(DISCRETE), at(SECOND));
        let adapters = [low.clone(), high.clone(), third];
        let moved = display_candidate(&address(SECOND), &low, &adapters).expect("moves to the third");
        assert_eq!(moved, 2);
        assert_eq!(reported(&adapters[moved], &low, Some(&high)), None, "neither's adapter");
        assert_eq!(reported(&high, &low, Some(&high)), Some(Power::High));
        assert_eq!(reported(&high, &low, None), None, "high power couldn't be asked");
        assert_eq!(
            reported(&high, &high, Some(&high)),
            Some(Power::Low),
            "both preferences chose it"
        );
    }

    #[test]
    fn an_adapter_is_told_apart_by_backend_and_whole_description() {
        let vulkan = at(DISCRETE);
        let other = AdapterKey::Pci {
            backend: "gl",
            address: address(DISCRETE),
        };
        assert_ne!(vulkan, other);
        assert!(other.at(&address(DISCRETE)), "matches the display, by address");
        let described = |name: &str| AdapterKey::Described {
            backend: "vulkan",
            vendor: 1,
            device: 2,
            name: name.to_owned(),
            kind: DeviceKind::Discrete,
        };
        assert_eq!(described("a"), described("a"));
        assert_ne!(described("a"), described("b"));
    }

    #[test]
    fn the_preferred_adapter_is_tried_first_and_the_original_kept_until_it_opens() {
        let tried = std::cell::RefCell::new(Vec::new());
        let open = |fails: &'static [&'static str]| {
            let tried = &tried;
            move |adapter: &&'static str| {
                tried.borrow_mut().push(*adapter);
                if fails.contains(adapter) {
                    Err(*adapter)
                } else {
                    Ok(format!("device on {adapter}"))
                }
            }
        };

        let none = std::iter::empty::<&str>;
        let chosen = open_preferred("low", Some("display"), none(), open(&[])).unwrap();
        assert_eq!((chosen.adapter, chosen.place), ("display", Place::Preferred));
        assert_eq!(chosen.device, "device on display");
        assert_eq!(tried.take(), ["display"]);

        let chosen = open_preferred("low", Some("display"), none(), open(&["display"])).unwrap();
        assert_eq!((chosen.adapter, chosen.place), ("low", Place::Original));
        assert_eq!(tried.take(), ["display", "low"], "the original, after the preferred failed");

        let chosen = open_preferred("low", None, none(), open(&[])).unwrap();
        assert_eq!((chosen.adapter, chosen.place), ("low", Place::Original));
        assert_eq!(tried.take(), ["low"]);

        let failed = open_preferred("low", Some("display"), none(), open(&["display", "low"])).unwrap_err();
        assert_eq!(failed, "low", "the original's error");
        assert_eq!(tried.take(), ["display", "low"]);

        let found = std::cell::Cell::new(0);
        let others = || ["high", "software", "gl"].into_iter().inspect(|_| found.set(found.get() + 1));
        let chosen = open_preferred("low", None, others(), open(&[])).unwrap();
        assert_eq!((chosen.adapter, found.get()), ("low", 0), "no other is looked for");
        assert_eq!(tried.take(), ["low"]);

        let chosen = open_preferred("low", Some("display"), others(), open(&["display", "low", "high"])).unwrap();
        assert_eq!((chosen.adapter, chosen.place), ("software", Place::Other));
        assert_eq!(found.get(), 2, "OpenGL is never reached");
        assert_eq!(tried.take(), ["display", "low", "high", "software"]);

        let failed = open_preferred("low", None, others(), open(&["low", "high", "software", "gl"])).unwrap_err();
        assert_eq!(failed, "low", "the original's error");
        assert_eq!(tried.take(), ["low", "high", "software", "gl"]);
    }

    #[test]
    fn hardware_is_tried_before_software_in_the_order_a_preference_has_it() {
        let ranked = |power| {
            let mut kinds = [
                DeviceKind::Cpu,
                DeviceKind::Virtual,
                DeviceKind::Discrete,
                DeviceKind::Other,
                DeviceKind::Integrated,
            ];
            kinds.sort_by_key(|kind| rank(power, *kind));
            kinds
        };
        let rest = [DeviceKind::Virtual, DeviceKind::Other, DeviceKind::Cpu];
        assert_eq!(ranked(Power::Low)[..2], [DeviceKind::Integrated, DeviceKind::Discrete]);
        assert_eq!(ranked(Power::High)[..2], [DeviceKind::Discrete, DeviceKind::Integrated]);
        assert_eq!(ranked(Power::Low)[2..], rest);
        assert_eq!(ranked(Power::High)[2..], rest);
    }
}
