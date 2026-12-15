//! The `PATH` Windows would give a process started now.
//!
//! A Windows process keeps the environment it was started with, and so does
//! every shell it spawns. Installing a CLI adds its folder to the user's `PATH`
//! in the registry, which an editor already running never sees: looking the CLI
//! up again finds nothing until the editor restarts. Reading the registry is
//! how a lookup sees it without one.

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

/// The system `PATH` then the user's, as Windows builds it for a new process,
/// with `%VARIABLES%` expanded. `None` when neither can be read.
#[cfg(windows)]
pub(crate) fn registry_path() -> Option<String> {
    use windows::{
        Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
        core::w,
    };

    let system = read_path(
        HKEY_LOCAL_MACHINE,
        w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
    );
    let user = read_path(HKEY_CURRENT_USER, w!("Environment"));
    match (system, user) {
        (Some(system), Some(user)) => Some(format!("{system};{user}")),
        (system, user) => system.or(user),
    }
}

#[cfg(windows)]
fn read_path(
    key: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
) -> Option<String> {
    use windows::{
        Win32::{
            Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
            System::Registry::{RRF_RT_REG_SZ, RegGetValueW},
        },
        core::w,
    };

    // `RRF_RT_REG_SZ` takes `REG_EXPAND_SZ` too, and expands it. The value can
    // grow between asking its size and reading it, so ask again then.
    let mut size = 0u32;
    for _ in 0..3 {
        // SAFETY: a size-only query; no buffer is written.
        let status = unsafe {
            RegGetValueW(
                key,
                subkey,
                w!("Path"),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        // SAFETY: `buffer` holds `size` bytes, which the call is told.
        let status = unsafe {
            RegGetValueW(
                key,
                subkey,
                w!("Path"),
                RRF_RT_REG_SZ,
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
    use super::with_missing_entries;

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
    /// `%SystemRoot%\system32`: finding it expanded shows both keys are read
    /// and the variables in them filled in.
    #[cfg(windows)]
    #[test]
    fn the_registry_path_holds_system32_expanded() {
        let path = super::registry_path().expect("the registry holds a PATH");
        assert!(!path.contains('%'), "unexpanded: {path}");
        assert!(
            path.split(';')
                .any(|entry| entry.to_lowercase().ends_with(r"\system32")),
            "no System32 in {path}"
        );
    }
}
