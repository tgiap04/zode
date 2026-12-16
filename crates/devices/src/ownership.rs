//! Which project a device window belongs to, so switching projects can hide
//! the windows of the project left and bring back those of the one entered.

use std::collections::{HashMap, HashSet};

use crate::DeviceKey;

/// Opaque id the UI layer hands out per project, so this crate stays free of
/// the UI framework.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OwnerId(pub u64);

/// What a project switch should do with device windows, each list sorted so
/// the work runs in the same order every time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwitchPlan {
    pub hide: Vec<DeviceKey>,
    pub show: Vec<DeviceKey>,
}

#[derive(Default)]
pub struct DeviceOwnership {
    /// Every project that booted, ran or showed the device, the latest last.
    /// One entry per open project at most, so a scan stays cheap.
    owners: HashMap<DeviceKey, Vec<OwnerId>>,
}

impl DeviceOwnership {
    /// A device used by several projects stays on screen in each of them.
    pub fn record(&mut self, device: DeviceKey, owner: OwnerId) {
        let owners = self.owners.entry(device).or_default();
        owners.retain(|existing| *existing != owner);
        owners.push(owner);
    }

    /// The project that used the device last.
    pub fn owner_of(&self, device: &DeviceKey) -> Option<OwnerId> {
        self.owners.get(device)?.last().copied()
    }

    /// Whether a project in `owners` used the device. An unowned device is
    /// owned by nobody, so this is false for it.
    pub fn is_owned_by_any(&self, device: &DeviceKey, owners: &HashSet<OwnerId>) -> bool {
        self.owners
            .get(device)
            .is_some_and(|device_owners| device_owners.iter().any(|owner| owners.contains(owner)))
    }

    /// Drops a closed project's claims and returns the devices no other
    /// project holds, which nobody owns from now on.
    pub fn release_owner(&mut self, owner: OwnerId) -> Vec<DeviceKey> {
        let mut released = Vec::new();
        self.owners.retain(|device, device_owners| {
            device_owners.retain(|device_owner| *device_owner != owner);
            let keep = !device_owners.is_empty();
            if !keep {
                released.push(device.clone());
            }
            keep
        });
        released.sort();
        released
    }

    pub fn forget(&mut self, device: &DeviceKey) {
        self.owners.remove(device);
    }

    /// Devices used by a project on screen in any window are shown; devices
    /// used only by projects out of sight are hidden; unowned devices are
    /// left alone.
    pub fn plan_switch(&self, visible_owners: &HashSet<OwnerId>) -> SwitchPlan {
        let mut plan = SwitchPlan::default();
        for device in self.owners.keys() {
            if self.is_owned_by_any(device, visible_owners) {
                plan.show.push(device.clone());
            } else {
                plan.hide.push(device.clone());
            }
        }
        plan.hide.sort();
        plan.show.sort();
        plan
    }
}
