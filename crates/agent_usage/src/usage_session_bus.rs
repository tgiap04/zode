//! The environment a program needs to reach the Linux secret service. Ported
//! from Orca's `session-bus-environment.ts` (MIT).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::usage_parts::machine_variable;

/// Addresses that name no bus, as an unset one does.
const NO_ADDRESS: [&str; 4] = ["", "autolaunch:", "disabled:", "none:"];

/// What to add to this machine's environment. Blocking.
pub(crate) fn secret_service_environment() -> Vec<(&'static str, OsString)> {
    environment(
        machine_variable("DBUS_SESSION_BUS_ADDRESS"),
        machine_variable("XDG_RUNTIME_DIR")
            .filter(|folder| !folder.is_empty())
            .map(PathBuf::from)
            .or_else(runtime_folder),
        Path::exists,
    )
}

/// English messages, and the user's own bus where none is named: without it the
/// tools start a private one, which holds nothing.
fn environment(
    address: Option<OsString>,
    runtime_folder: Option<PathBuf>,
    exists: impl Fn(&Path) -> bool,
) -> Vec<(&'static str, OsString)> {
    let mut environment = vec![("LC_ALL", "C".into()), ("LANG", "C".into())];
    let address = address.unwrap_or_default();
    let named = !NO_ADDRESS.iter().any(|none| address == *none);
    if !named
        && let Some(bus) = runtime_folder.map(|folder| folder.join("bus"))
        && exists(&bus)
    {
        let mut address = OsString::from("unix:path=");
        address.push(bus);
        environment.push(("DBUS_SESSION_BUS_ADDRESS", address));
    }
    environment
}

/// The folder systemd makes for a user signed in.
#[cfg(target_os = "linux")]
fn runtime_folder() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let user = std::fs::metadata("/proc/self").ok()?.uid();
    Some(PathBuf::from(format!("/run/user/{user}")))
}

#[cfg(not(target_os = "linux"))]
fn runtime_folder() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bus(address: Option<&str>, folder: Option<&str>, exists: bool) -> Option<OsString> {
        let environment = environment(address.map(Into::into), folder.map(Into::into), |_| exists);
        assert_eq!(
            environment[..2],
            [("LC_ALL", "C".into()), ("LANG", "C".into())]
        );
        environment.get(2).map(|(name, address)| {
            assert_eq!(*name, "DBUS_SESSION_BUS_ADDRESS");
            address.clone()
        })
    }

    #[test]
    fn the_user_s_bus_is_named_where_the_environment_names_none() {
        let own = Path::new("/run/user/1000").join("bus");
        let expected = OsString::from(format!("unix:path={}", own.display()));
        for none in [
            None,
            Some(""),
            Some("autolaunch:"),
            Some("disabled:"),
            Some("none:"),
        ] {
            assert_eq!(
                bus(none, Some("/run/user/1000"), true).as_ref(),
                Some(&expected),
                "{none:?}"
            );
        }
        let named = Some("unix:path=/tmp/bus");
        assert_eq!(bus(named, Some("/run/user/1000"), true), None);
        assert_eq!(bus(None, Some("/run/user/1000"), false), None, "no socket");
        assert_eq!(bus(None, None, true), None);
    }
}
