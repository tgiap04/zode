//! The `PATH` Windows would give a process started now.
//!
//! A Windows process keeps the environment it was started with, and so does
//! every shell it spawns. Installing a CLI adds its folder to the user's `PATH`
//! in the registry, which an editor already running never sees: looking the CLI
//! up again finds nothing until the editor restarts. Merging the registry's
//! `PATH` into a shell environment loaded afresh is how it is seen without one.

/// `current` followed by the entries of `fresh` it lacks, so what the running
/// process was started with keeps its order, and so its precedence.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn with_missing_entries(current: &str, fresh: &str) -> String {
    let key = |entry: &str| entry.trim().trim_end_matches(['\\', '/']).to_lowercase();
    let mut seen: collections::HashSet<String> = current
        .split(';')
        .filter(|entry| !entry.trim().is_empty())
        .map(key)
        .collect();
    let mut entries: Vec<&str> = current
        .split(';')
        .filter(|entry| !entry.trim().is_empty())
        .collect();
    for entry in fresh.split(';').filter(|entry| !entry.trim().is_empty()) {
        if seen.insert(key(entry)) {
            entries.push(entry);
        }
    }
    entries.join(";")
}

/// `text` with each `%NAME%` that `lookup` knows replaced by its value. An
/// unknown name is left as it is, the way Windows leaves it.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn expand_variables(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut expanded = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('%') {
        expanded.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('%') else {
            expanded.push_str(&rest[open..]);
            return expanded;
        };
        let name = &after_open[..close];
        match lookup(name).filter(|_| !name.is_empty()) {
            Some(value) => {
                expanded.push_str(&value);
                rest = &after_open[close + 1..];
            }
            // The closing `%` may open the next name, as in `%UNSET%%HOME%`.
            None => {
                expanded.push('%');
                expanded.push_str(name);
                rest = &after_open[close..];
            }
        }
    }
    expanded.push_str(rest);
    expanded
}

#[cfg(windows)]
const SYSTEM_ENVIRONMENT: windows::core::PCWSTR =
    windows::core::w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment");
#[cfg(windows)]
const USER_ENVIRONMENT: windows::core::PCWSTR = windows::core::w!("Environment");

/// The system `PATH` then the user's, as Windows builds it for a new process,
/// with `%VARIABLES%` expanded. `None` when neither can be read.
///
/// The variables are looked up in the registry before this process's own
/// environment: an installer that adds `%PNPM_HOME%` to `PATH` sets
/// `PNPM_HOME` at the same time, and this process started without it.
#[cfg(windows)]
pub(crate) fn registry_path() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let lookup = |name: &str| {
        read_value(HKEY_CURRENT_USER, USER_ENVIRONMENT, name, true)
            .or_else(|| read_value(HKEY_LOCAL_MACHINE, SYSTEM_ENVIRONMENT, name, true))
            .or_else(|| std::env::var(name).ok())
    };
    let system = read_value(HKEY_LOCAL_MACHINE, SYSTEM_ENVIRONMENT, "Path", false)
        .map(|path| expand_variables(&path, &lookup));
    let user = read_value(HKEY_CURRENT_USER, USER_ENVIRONMENT, "Path", false)
        .map(|path| expand_variables(&path, &lookup));
    match (system, user) {
        (Some(system), Some(user)) => Some(format!("{system};{user}")),
        (system, user) => system.or(user),
    }
}

/// A string value of `subkey`. With `expand`, its `%VARIABLES%` are filled in
/// from this process's environment; without, it is returned as stored.
#[cfg(windows)]
fn read_value(
    key: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
    name: &str,
    expand: bool,
) -> Option<String> {
    use windows::{
        Win32::{
            Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
            System::Registry::{RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW},
        },
        core::HSTRING,
    };

    // `RRF_RT_REG_SZ` alone takes `REG_EXPAND_SZ` too, and expands it; reading
    // one unexpanded has to ask for that type by name.
    let flags = if expand {
        RRF_RT_REG_SZ
    } else {
        RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND
    };
    let name = HSTRING::from(name);
    // The value can grow between asking its size and reading it, so ask again
    // then.
    let mut size = 0u32;
    for _ in 0..3 {
        // SAFETY: a size-only query; no buffer is written.
        let status =
            unsafe { RegGetValueW(key, subkey, &name, flags, None, None, Some(&mut size)) };
        if status != ERROR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: `buffer` holds `size` bytes, which the call is told.
        let status = unsafe {
            RegGetValueW(
                key,
                subkey,
                &name,
                flags,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status == ERROR_MORE_DATA {
            continue;
        }
        if status != ERROR_SUCCESS {
            return None;
        }
        let length = buffer
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(buffer.len());
        return Some(String::from_utf16_lossy(&buffer[..length]));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{expand_variables, with_missing_entries};

    fn lookup(name: &str) -> Option<String> {
        match name.to_lowercase().as_str() {
            "pnpm_home" => Some(r"C:\Users\me\AppData\Local\pnpm".into()),
            "systemroot" => Some(r"C:\Windows".into()),
            _ => None,
        }
    }

    #[test]
    fn a_variable_set_since_the_process_started_is_expanded() {
        assert_eq!(
            expand_variables(r"%SystemRoot%\system32;%PNPM_HOME%", lookup),
            r"C:\Windows\system32;C:\Users\me\AppData\Local\pnpm"
        );
    }

    #[test]
    fn an_unknown_or_unclosed_variable_is_left_as_written() {
        assert_eq!(expand_variables(r"%NOPE%\bin", lookup), r"%NOPE%\bin");
        assert_eq!(expand_variables(r"C:\100%", lookup), r"C:\100%");
        assert_eq!(expand_variables("%%", lookup), "%%");
    }

    /// The `%` closing an unknown name can open the next one.
    #[test]
    fn a_known_variable_right_after_an_unknown_one_is_still_expanded() {
        assert_eq!(
            expand_variables(r"%NOPE%%PNPM_HOME%", lookup),
            r"%NOPE%C:\Users\me\AppData\Local\pnpm"
        );
    }

    #[test]
    fn entries_the_process_lacks_are_added_after_its_own() {
        assert_eq!(
            with_missing_entries(r"C:\Windows;C:\Tools", r"C:\Windows;C:\Users\me\.local\bin"),
            r"C:\Windows;C:\Tools;C:\Users\me\.local\bin"
        );
    }

    #[test]
    fn an_entry_differing_only_in_case_or_a_trailing_slash_is_not_added_twice() {
        assert_eq!(
            with_missing_entries(r"C:\Windows\System32", r"c:\windows\system32\;C:\New"),
            r"C:\Windows\System32;C:\New"
        );
    }

    #[test]
    fn empty_entries_are_dropped() {
        assert_eq!(with_missing_entries(r";C:\A;;", r";;C:\B;"), r"C:\A;C:\B");
        assert_eq!(with_missing_entries("", r"C:\B"), r"C:\B");
    }

    /// Every Windows install has System32 on its system `PATH`, stored as
    /// `%SystemRoot%\system32`: finding it expanded shows the key is read and
    /// the variables in it filled in. Only that entry is checked: a user's
    /// `PATH` may name a variable that is set nowhere.
    #[cfg(windows)]
    #[test]
    fn the_registry_path_holds_system32_expanded() {
        let path = super::registry_path().expect("the registry holds a PATH");
        let system32 = std::env::var("SystemRoot").expect("SystemRoot is set") + r"\system32";
        assert!(
            path.split(';')
                .any(|entry| entry.eq_ignore_ascii_case(&system32)),
            "no {system32} in {path}"
        );
    }
}
