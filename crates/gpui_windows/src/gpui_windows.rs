// The Windows platform itself only builds on Windows. The policy modules below
// hold no Windows calls, so their tests also run on the other platforms.
#[cfg(any(test, target_os = "windows"))]
mod clipboard_open_retry;
#[cfg(any(test, target_os = "windows"))]
mod file_dialog_owners;
#[cfg(any(test, target_os = "windows"))]
mod toast_availability;

#[cfg(target_os = "windows")]
mod clipboard;
#[cfg(target_os = "windows")]
mod destination_list;
#[cfg(target_os = "windows")]
mod direct_manipulation;
#[cfg(target_os = "windows")]
mod direct_write;
#[cfg(target_os = "windows")]
mod directx_atlas;
#[cfg(target_os = "windows")]
mod directx_devices;
#[cfg(target_os = "windows")]
mod directx_renderer;
#[cfg(target_os = "windows")]
mod dispatcher;
#[cfg(target_os = "windows")]
mod display;
#[cfg(target_os = "windows")]
mod events;
#[cfg(target_os = "windows")]
mod keyboard;
#[cfg(target_os = "windows")]
mod native_view_input;
#[cfg(target_os = "windows")]
mod notifications;
#[cfg(target_os = "windows")]
mod platform;
#[cfg(target_os = "windows")]
mod system_settings;
#[cfg(target_os = "windows")]
mod tray;
#[cfg(target_os = "windows")]
mod util;
#[cfg(target_os = "windows")]
mod vsync;
#[cfg(target_os = "windows")]
mod window;
#[cfg(target_os = "windows")]
mod wrapper;

#[cfg(target_os = "windows")]
pub(crate) use clipboard::*;
#[cfg(target_os = "windows")]
pub(crate) use destination_list::*;
#[cfg(target_os = "windows")]
pub(crate) use direct_write::*;
#[cfg(target_os = "windows")]
pub(crate) use directx_atlas::*;
#[cfg(target_os = "windows")]
pub(crate) use directx_devices::*;
#[cfg(target_os = "windows")]
pub(crate) use directx_renderer::*;
#[cfg(target_os = "windows")]
pub(crate) use dispatcher::*;
#[cfg(target_os = "windows")]
pub(crate) use display::*;
#[cfg(target_os = "windows")]
pub(crate) use events::*;
#[cfg(target_os = "windows")]
pub(crate) use keyboard::*;
#[cfg(target_os = "windows")]
pub(crate) use notifications::*;
#[cfg(target_os = "windows")]
pub(crate) use platform::*;
#[cfg(target_os = "windows")]
pub(crate) use system_settings::*;
#[cfg(target_os = "windows")]
pub(crate) use util::*;
#[cfg(target_os = "windows")]
pub(crate) use vsync::*;
#[cfg(target_os = "windows")]
pub(crate) use window::*;
#[cfg(target_os = "windows")]
pub(crate) use wrapper::*;

#[cfg(target_os = "windows")]
pub use platform::WindowsPlatform;

#[cfg(target_os = "windows")]
pub(crate) use windows::Win32::Foundation::HWND;
