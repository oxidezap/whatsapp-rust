use super::*;
use std::sync::atomic::AtomicU8;

#[derive(Debug)]
pub(super) struct DeviceWarmState {
    pub(super) device_id: u16,
    phone: AtomicU8,
    lid: AtomicU8,
}

// One byte per namespace fits the old four-byte slot. A retry needs
// to distinguish a cold key from a device never tracked in this group.
impl DeviceWarmState {
    const ABSENT: u8 = 2;
    const WARM: u8 = 1;
    const COLD: u8 = 0;

    pub(super) fn new(jid: &Jid, warm: bool) -> Self {
        let state = Self {
            device_id: jid.device,
            phone: AtomicU8::new(Self::ABSENT),
            lid: AtomicU8::new(Self::ABSENT),
        };
        state.record(jid, warm);
        state
    }

    fn mark(&self, jid: &Jid) -> Option<&AtomicU8> {
        match jid.server.user_server() {
            wacore_binary::Server::Pn => Some(&self.phone),
            wacore_binary::Server::Lid => Some(&self.lid),
            _ => None,
        }
    }

    pub(super) fn record(&self, jid: &Jid, warm: bool) {
        // Only the builder writes here. Conflicting duplicates within a
        // namespace stay cold in either database order.
        let Some(mark) = self.mark(jid) else { return };
        mark.store(
            mark.load(Ordering::Relaxed).min(u8::from(warm)),
            Ordering::Relaxed,
        );
    }

    pub(super) fn get(&self, jid: &Jid) -> Option<bool> {
        match self.mark(jid)?.load(Ordering::Relaxed) {
            Self::WARM => Some(true),
            Self::COLD => Some(false),
            _ => None,
        }
    }

    pub(super) fn forget(&self, jid: &Jid) -> bool {
        let Some(mark) = self.mark(jid) else {
            return false;
        };
        mark.compare_exchange(Self::WARM, Self::COLD, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    }

    #[cfg(test)]
    pub(super) fn unambiguous_mark(&self) -> bool {
        match (
            self.phone.load(Ordering::Relaxed),
            self.lid.load(Ordering::Relaxed),
        ) {
            (Self::ABSENT, value) | (value, Self::ABSENT) => value == Self::WARM,
            _ => panic!("specify the namespace for a shared device number"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_device_numbers_track_both_namespaces_independently() {
        assert_eq!(size_of::<DeviceWarmState>(), 4);
        let phone = Jid::pn("15550001111");
        let lid = Jid::lid(phone.user.as_str());
        let devices = [
            phone.clone(),
            lid.clone(),
            phone.with_device(5),
            lid.with_device(5),
        ];
        let mut rows = devices.each_ref().map(|jid| (jid.to_string(), true));
        for _ in 0..2 {
            let map = SenderKeyDeviceMap::from_db_rows(&rows);
            let mut lookup = map.consecutive_warm_device_lookup();
            assert!(devices.iter().all(&mut lookup));
            for _ in 0..2 {
                flip_devices_cold(&map, &mut std::iter::once(&phone));
                assert_eq!(map.generation(), 1);
                assert_eq!(
                    devices.each_ref().map(&mut lookup),
                    [false, true, false, true]
                );
            }
            flip_devices_cold(&map, &mut std::iter::once(&devices[3]));
            assert_eq!(map.generation(), 2);
            assert_eq!(
                devices.each_ref().map(&mut lookup),
                [false, true, false, false]
            );
            rows.reverse();
        }
    }
}
