//! Hiding and restoring the desktop windows of simulators and emulators, so a
//! device can stay running while its project is out of sight.

use i18n::{Message, mark};
use std::fmt;
use std::sync::Arc;

use crate::{Device, DeviceKey, DeviceKind};

/// The window a device draws into. Every simulator shares one `Simulator`
/// process, so a simulator's window is told apart only by its title.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WindowTarget {
    Simulator {
        name: String,
        /// The runtime, such as "iOS 26.4", when the device list said.
        detail: Option<String>,
    },
    Emulator {
        avd_name: String,
    },
}

impl WindowTarget {
    /// Physical devices have no window on this computer.
    pub fn for_device(device: &Device) -> Option<Self> {
        match (&device.key, device.kind) {
            (DeviceKey::Simulator(_), DeviceKind::IosSimulator) => Some(Self::Simulator {
                name: device.name.clone(),
                detail: device.detail.clone(),
            }),
            (DeviceKey::Avd(avd_name), DeviceKind::AndroidEmulator) => Some(Self::Emulator {
                avd_name: avd_name.clone(),
            }),
            _ => None,
        }
    }
}

/// Window position and size in screen points, origin at the top left of the
/// main display; secondary displays can put it at negative coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowFrame {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAccess {
    /// Accessibility is granted: each window can be minimized and placed.
    Full,
    /// No Accessibility: an emulator can still be hidden as a whole process,
    /// but simulators share one process and are left alone.
    ProcessOnly,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowError {
    /// The device has no window of its own, such as an emulator embedded in
    /// Android Studio, or its window was closed.
    NotFound,
    /// Two windows carry the same title, so either could be the device's.
    Ambiguous,
    NeedsAccess,
    Failed(Message),
}

impl WindowError {
    pub fn message(&self) -> Message {
        match self {
            Self::NotFound => mark("the device has no window of its own").into(),
            Self::Ambiguous => {
                mark("two devices share this name, so its window is left as is").into()
            }
            Self::NeedsAccess => {
                mark("Zode needs Accessibility permission to hide this window").into()
            }
            Self::Failed(message) => message.clone(),
        }
    }
}

impl fmt::Display for WindowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message().fmt(formatter)
    }
}

impl std::error::Error for WindowError {}

/// Every call talks to another process and may block for up to a quarter
/// second when that process hangs, so call it off the main thread.
pub trait DeviceWindows: Send + Sync {
    fn access(&self) -> WindowAccess;
    /// Shows the system prompt that sends the user to grant Accessibility.
    fn request_access(&self);
    /// Hides the device's window and returns where it was, when that could be
    /// read, so [`DeviceWindows::show`] can put it back.
    fn hide(&self, target: &WindowTarget) -> Result<Option<WindowFrame>, WindowError>;
    fn show(&self, target: &WindowTarget, frame: Option<WindowFrame>) -> Result<(), WindowError>;
}

pub fn system_device_windows() -> Arc<dyn DeviceWindows> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(crate::device_windows_macos::MacDeviceWindows)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(UnsupportedDeviceWindows)
    }
}

pub struct UnsupportedDeviceWindows;

impl DeviceWindows for UnsupportedDeviceWindows {
    fn access(&self) -> WindowAccess {
        WindowAccess::Unsupported
    }

    fn request_access(&self) {}

    fn hide(&self, _target: &WindowTarget) -> Result<Option<WindowFrame>, WindowError> {
        Err(WindowError::NeedsAccess)
    }

    fn show(&self, _target: &WindowTarget, _frame: Option<WindowFrame>) -> Result<(), WindowError> {
        Err(WindowError::NeedsAccess)
    }
}

/// Simulator.app titles a device window "<name> – <runtime>" with an en dash;
/// the emulator titles its window "Android Emulator - <avd>:<port>".
pub fn title_matches(target: &WindowTarget, title: &str) -> bool {
    match target {
        WindowTarget::Simulator {
            name,
            detail: Some(detail),
        } => title.strip_prefix(name.as_str()) == Some(&format!(" – {detail}")),
        WindowTarget::Simulator { name, detail: None } => title
            .strip_prefix(name.as_str())
            .is_some_and(|rest| rest.starts_with(" – ")),
        WindowTarget::Emulator { avd_name } => title
            .strip_prefix("Android Emulator - ")
            .and_then(|rest| rest.strip_prefix(avd_name.as_str()))
            .is_some_and(|rest| rest.starts_with(':')),
    }
}

/// The emulator launcher replaces itself with `qemu-system-*` and keeps its
/// arguments, which name the AVD as `-avd <name>` or `@<name>`.
pub fn is_emulator_for_avd(arguments: &[String], avd_name: &str) -> bool {
    arguments.iter().enumerate().any(|(index, argument)| {
        argument.strip_prefix('@') == Some(avd_name)
            || (argument == "-avd"
                && arguments.get(index + 1).map(String::as_str) == Some(avd_name))
    })
}
