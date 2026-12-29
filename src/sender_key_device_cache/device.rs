use super::*;
use std::sync::atomic::AtomicBool;
use wacore_binary::Server;

#[derive(Debug)]
pub(super) struct DeviceWarmState {
    pub(super) device_id: u16,
    pub(super) server: Server,
    has_key: AtomicBool,
}

impl DeviceWarmState {
    pub(super) fn new(jid: &Jid, warm: bool) -> Self {
        Self {
            device_id: jid.device,
            server: jid.server.user_server(),
            has_key: AtomicBool::new(warm),
        }
    }

    pub(super) fn warm(&self) -> bool {
        self.has_key.load(Ordering::Relaxed)
    }

    pub(super) fn forget(&self) -> bool {
        self.has_key.swap(false, Ordering::Relaxed)
    }
}

impl SenderKeyDeviceMap {
    #[inline]
    pub(super) fn bucket_device_and_primary_warm(
        bucket: Option<&StoredDevices>,
        jid: &Jid,
    ) -> bool {
        let states = match bucket {
            None => return false,
            Some(StoredDevices::One(state)) => {
                return jid.device == 0
                    && state.device_id == 0
                    && state.server == jid.server.user_server()
                    && state.warm();
            }
            Some(StoredDevices::Many(states)) => states,
        };
        let primary = states
            .iter()
            .take_while(|state| state.device_id == 0)
            .find(|state| state.server == jid.server.user_server());
        primary.is_some_and(DeviceWarmState::warm)
            && (jid.device == 0
                || device_state(states, jid, jid.device).is_some_and(DeviceWarmState::warm))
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

    #[test]
    fn a_bot_and_phone_with_the_same_digits_have_distinct_delivery_marks() {
        let bot = Jid::new("15550001111", Server::Bot);
        let pn = Jid::pn(bot.user.as_str());
        let map =
            SenderKeyDeviceMap::from_db_rows(&[(bot.to_string(), true), (pn.to_string(), false)]);
        assert!(map.device_and_primary_warm(&bot));
        assert!(!map.device_and_primary_warm(&pn));
        flip_devices_cold(&map, &mut std::iter::once(&bot));
        assert_eq!(map.key_status(&bot), Some(false));
    }

    #[test]
    fn consecutive_lookup_observes_primary_invalidation() {
        let map = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_owned(), true),
            ("111:2@lid".to_owned(), true),
            ("222:0@lid".to_owned(), true),
        ]);
        let a = Jid::lid_device("111", 2);
        let b = Jid::lid("222");
        let c = Jid::lid("111");
        let mut is_warm = map.consecutive_warm_device_lookup();

        assert!(is_warm(&a));
        let primary = device_state(map.devices.get("111").unwrap().as_slice(), &a, 0).unwrap();
        assert!(primary.forget());
        assert!(!is_warm(&a));
        assert!(is_warm(&b));
        assert!(!is_warm(&c));
    }

    #[test]
    fn warm_gate_requires_both_device_and_primary() {
        // WA Web's ParticipantStore gate: a device is warm only when it AND its
        // primary (device 0) both hold the key. This is the per-device SKDM
        // targeting decision, so pin every branch.
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_string(), true),  // primary warm
            ("111:5@lid".to_string(), true),  // secondary warm
            ("222:0@lid".to_string(), false), // primary cold
            ("222:7@lid".to_string(), true),  // secondary warm, primary cold
            ("333:9@lid".to_string(), true),  // secondary warm, no primary row
        ]);

        // Device and its primary both warm.
        assert!(m.device_and_primary_warm(&Jid::lid_device("111", 5)));
        assert!(m.device_and_primary_warm(&Jid::lid_device("111", 0)));
        // Secondary is warm but the primary is cold: the whole user is cold.
        assert!(!m.device_and_primary_warm(&Jid::lid_device("222", 7)));
        // The primary itself when cold.
        assert!(!m.device_and_primary_warm(&Jid::lid_device("222", 0)));
        // Secondary present but the primary row is absent: absent counts as cold.
        assert!(!m.device_and_primary_warm(&Jid::lid_device("333", 9)));
        // A user the map never saw is cold.
        assert!(!m.device_and_primary_warm(&Jid::lid_device("999", 0)));
    }

    /// Duplicate spellings of the same address must agree before a send can skip it.
    #[test]
    fn conflicting_duplicate_rows_collapse_to_cold() {
        for rows in [
            [
                ("111:0@lid".to_string(), true),
                ("111@lid".to_string(), false),
            ],
            [
                ("111:0@lid".to_string(), false),
                ("111@lid".to_string(), true),
            ],
        ] {
            let m = SenderKeyDeviceMap::from_db_rows(&rows);
            assert_eq!(
                m.device_has_key("111", 0),
                Some(false),
                "conflicting rows {rows:?} must read cold"
            );
            assert!(!m.device_and_primary_warm(&Jid::lid_device("111", 0)));
        }

        // Agreeing duplicates keep their value — the collapse must not turn a
        // genuinely warm device cold and redistribute on every send.
        let m = SenderKeyDeviceMap::from_db_rows(&[
            ("111:0@lid".to_string(), true),
            ("111@lid".to_string(), true),
        ]);
        assert_eq!(m.device_has_key("111", 0), Some(true));
        assert!(m.device_and_primary_warm(&Jid::lid_device("111", 0)));
    }
}
