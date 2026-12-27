//! Device windows through the macOS Accessibility API. Each call is a
//! synchronous message to another process, so every application element gets
//! a short messaging timeout: a hung simulator answers with an error in about
//! a quarter second instead of the default six.

use i18n::{Message, mark, tr_message};
use std::ffi::c_void;

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use objc::runtime::Object;
use objc::{class, msg_send, sel, sel_impl};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::device_windows::{
    DeviceWindows, WindowAccess, WindowError, WindowFrame, WindowTarget, is_emulator_for_avd,
    title_matches,
};

const MESSAGING_TIMEOUT_SECONDS: f32 = 0.25;
const AX_SUCCESS: i32 = 0;
const AX_VALUE_CG_POINT: u32 = 1;
const AX_VALUE_CG_SIZE: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct CgPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default)]
struct CgSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    fn AXUIElementCopyAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: CFTypeRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CFTypeRef, timeout_seconds: f32) -> i32;
    fn AXValueCreate(value_type: u32, value: *const c_void) -> CFTypeRef;
    fn AXValueGetValue(value: CFTypeRef, value_type: u32, out: *mut c_void) -> bool;
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

// NSRunningApplication lives in AppKit.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

pub struct MacDeviceWindows;

impl DeviceWindows for MacDeviceWindows {
    fn access(&self) -> WindowAccess {
        // SAFETY: takes no arguments and only reads the process's trust state.
        if unsafe { AXIsProcessTrusted() } {
            WindowAccess::Full
        } else {
            WindowAccess::ProcessOnly
        }
    }

    fn request_access(&self) {
        // SAFETY: the key is a framework constant, valid for the process's life.
        let prompt_key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
        let options = CFDictionary::from_CFType_pairs(&[(prompt_key, CFBoolean::true_value())]);
        // SAFETY: `options` is a live dictionary for the duration of the call.
        unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
    }

    fn hide(&self, target: &WindowTarget) -> Result<Option<WindowFrame>, WindowError> {
        match self.access() {
            WindowAccess::Full => {
                let window = locate(target)?;
                let frame = window.frame();
                window.set(
                    "AXMinimized",
                    CFBoolean::true_value().as_CFType(),
                    |status| {
                        tr_message!(
                            "could not minimize the device window (error {status})",
                            status
                        )
                    },
                )?;
                Ok(frame)
            }
            WindowAccess::ProcessOnly | WindowAccess::Unsupported => {
                set_process_hidden(target, true)?;
                Ok(None)
            }
        }
    }

    fn show(&self, target: &WindowTarget, frame: Option<WindowFrame>) -> Result<(), WindowError> {
        match self.access() {
            WindowAccess::Full => {
                // Hidden as a whole process before Accessibility was granted,
                // the emulator must be unhidden too, or un-minimizing shows nothing.
                if matches!(target, WindowTarget::Emulator { .. })
                    && let Err(error) = set_process_hidden(target, false)
                {
                    log::debug!("could not unhide the emulator process: {error}");
                }
                let window = locate(target)?;
                window.set(
                    "AXMinimized",
                    CFBoolean::false_value().as_CFType(),
                    |status| {
                        tr_message!(
                            "could not restore the device window (error {status})",
                            status
                        )
                    },
                )?;
                // No AXRaise: un-minimizing already puts the window on top of
                // its application's windows, and raising waits out the
                // restore animation (about a quarter second) for nothing.
                if let Some(frame) = frame {
                    window.place(frame)?;
                }
                Ok(())
            }
            WindowAccess::ProcessOnly | WindowAccess::Unsupported => {
                set_process_hidden(target, false)
            }
        }
    }
}

struct Element(CFType);

impl Element {
    fn application(process_id: u32) -> Option<Self> {
        let process_id = i32::try_from(process_id).ok()?;
        // SAFETY: returns a new element (create rule) or null.
        let reference = unsafe { AXUIElementCreateApplication(process_id) };
        if reference.is_null() {
            return None;
        }
        // SAFETY: non-null and owned by us under the create rule.
        let element = Self(unsafe { CFType::wrap_under_create_rule(reference) });
        // SAFETY: `element` is a live AXUIElement.
        unsafe { AXUIElementSetMessagingTimeout(element.reference(), MESSAGING_TIMEOUT_SECONDS) };
        Some(element)
    }

    fn reference(&self) -> CFTypeRef {
        self.0.as_CFTypeRef()
    }

    fn attribute(&self, name: &'static str) -> Option<CFType> {
        let name = CFString::from_static_string(name);
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: both references are live; on success `value` is a new
        // reference we own under the copy rule.
        let status = unsafe {
            AXUIElementCopyAttributeValue(self.reference(), name.as_concrete_TypeRef(), &mut value)
        };
        if status != AX_SUCCESS || value.is_null() {
            return None;
        }
        // SAFETY: non-null and owned by us, see above.
        Some(unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn set(
        &self,
        name: &'static str,
        value: CFType,
        failure: fn(i32) -> Message,
    ) -> Result<(), WindowError> {
        let name = CFString::from_static_string(name);
        // SAFETY: all three references are live for the call.
        let status = unsafe {
            AXUIElementSetAttributeValue(
                self.reference(),
                name.as_concrete_TypeRef(),
                value.as_CFTypeRef(),
            )
        };
        if status == AX_SUCCESS {
            Ok(())
        } else {
            Err(WindowError::Failed(failure(status)))
        }
    }

    fn windows(&self) -> Vec<Element> {
        let Some(windows) = self
            .attribute("AXWindows")
            .and_then(|value| value.downcast::<CFArray>())
        else {
            return Vec::new();
        };
        windows
            .iter()
            .filter(|window| !window.is_null())
            // SAFETY: each item is a live element kept alive by the array; the
            // get rule retains it for our own copy.
            .map(|window| Element(unsafe { CFType::wrap_under_get_rule(*window) }))
            .collect()
    }

    fn title(&self) -> Option<String> {
        self.attribute("AXTitle")?
            .downcast::<CFString>()
            .map(|title| title.to_string())
    }

    fn frame(&self) -> Option<WindowFrame> {
        let mut position = CgPoint::default();
        let mut size = CgSize::default();
        let position_value = self.attribute("AXPosition")?;
        let size_value = self.attribute("AXSize")?;
        // SAFETY: both values are live AXValues; the out pointers match the
        // requested value types.
        let read = unsafe {
            AXValueGetValue(
                position_value.as_CFTypeRef(),
                AX_VALUE_CG_POINT,
                (&mut position as *mut CgPoint).cast(),
            ) && AXValueGetValue(
                size_value.as_CFTypeRef(),
                AX_VALUE_CG_SIZE,
                (&mut size as *mut CgSize).cast(),
            )
        };
        read.then_some(WindowFrame {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
        })
    }

    /// Only the position: a minimized window keeps its size, and Simulator.app
    /// refuses AXSize only after the full messaging timeout.
    fn place(&self, frame: WindowFrame) -> Result<(), WindowError> {
        let position = CgPoint {
            x: frame.x,
            y: frame.y,
        };
        self.set(
            "AXPosition",
            ax_value(AX_VALUE_CG_POINT, (&position as *const CgPoint).cast())?,
            |status| tr_message!("could not move the device window (error {status})", status),
        )
    }
}

fn ax_value(value_type: u32, value: *const c_void) -> Result<CFType, WindowError> {
    // SAFETY: `value` points at a live struct of the layout `value_type` names.
    let reference = unsafe { AXValueCreate(value_type, value) };
    if reference.is_null() {
        return Err(WindowError::Failed(
            mark("could not describe the window frame").into(),
        ));
    }
    // SAFETY: non-null and owned by us under the create rule.
    Ok(unsafe { CFType::wrap_under_create_rule(reference) })
}

/// The single window whose title names the device, across every process that
/// could own it.
fn locate(target: &WindowTarget) -> Result<Element, WindowError> {
    let mut found = None;
    for process_id in candidate_processes(target) {
        let Some(application) = Element::application(process_id) else {
            continue;
        };
        for window in application.windows() {
            if window
                .title()
                .is_some_and(|title| title_matches(target, &title))
            {
                if found.is_some() {
                    return Err(WindowError::Ambiguous);
                }
                found = Some(window);
            }
        }
    }
    found.ok_or(WindowError::NotFound)
}

struct RunningProcess {
    id: u32,
    name: String,
    arguments: Vec<String>,
}

fn running_processes() -> Vec<RunningProcess> {
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );
    system
        .processes()
        .values()
        .map(|process| RunningProcess {
            id: process.pid().as_u32(),
            name: process.name().to_string_lossy().into_owned(),
            arguments: process
                .cmd()
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect(),
        })
        .collect()
}

fn candidate_processes(target: &WindowTarget) -> Vec<u32> {
    running_processes()
        .into_iter()
        .filter(|process| match target {
            WindowTarget::Simulator { .. } => process.name == "Simulator",
            WindowTarget::Emulator { .. } => process.name.starts_with("qemu-system"),
        })
        .map(|process| process.id)
        .collect()
}

/// Without Accessibility only a whole application can be hidden. Every
/// emulator runs in its own process, so that still hides just one device;
/// simulators share one and are left alone.
fn set_process_hidden(target: &WindowTarget, hidden: bool) -> Result<(), WindowError> {
    let WindowTarget::Emulator { avd_name } = target else {
        return Err(WindowError::NeedsAccess);
    };
    let matching: Vec<u32> = running_processes()
        .into_iter()
        .filter(|process| {
            process.name.starts_with("qemu-system")
                && is_emulator_for_avd(&process.arguments, avd_name)
        })
        .map(|process| process.id)
        .collect();
    let [process_id] = matching.as_slice() else {
        return Err(if matching.is_empty() {
            WindowError::NotFound
        } else {
            WindowError::Ambiguous
        });
    };
    let Ok(process_id) = i32::try_from(*process_id) else {
        return Err(WindowError::NotFound);
    };
    objc::rc::autoreleasepool(|| {
        // SAFETY: NSRunningApplication is thread safe; the returned object is
        // autoreleased into the pool above, or nil.
        let application: *mut Object = unsafe {
            msg_send![class!(NSRunningApplication), runningApplicationWithProcessIdentifier: process_id]
        };
        if application.is_null() {
            return Err(WindowError::NotFound);
        }
        // The result is false even when the application did hide, so it is
        // not a signal of failure.
        // SAFETY: `application` is a live NSRunningApplication.
        let _: bool = unsafe {
            if hidden {
                msg_send![application, hide]
            } else {
                msg_send![application, unhide]
            }
        };
        Ok(())
    })
}
