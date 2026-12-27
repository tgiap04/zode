//! What an idle CLI may have left running under it, which ending it would end
//! too. Its own servers are started as it starts; a command an agent left
//! behind is started during a turn.

use std::time::{SystemTime, UNIX_EPOCH};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// Whether a process started at or after `since` runs under `root`, or whether
/// that cannot be told. Blocking: it reads the machine's process table.
pub(crate) fn runs_something_newer(root: Pid, since: SystemTime) -> bool {
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let processes: Vec<(Pid, Option<Pid>, u64)> = system
        .processes()
        .values()
        .filter(|process| process.thread_kind().is_none())
        .map(|process| (process.pid(), process.parent(), process.start_time()))
        .collect();
    let since = since
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    newer_below(root, since, &processes)
}

/// `processes` are `(pid, parent, start in seconds)`. A start in the same
/// second as `since` counts as after it.
fn newer_below(root: Pid, since: u64, processes: &[(Pid, Option<Pid>, u64)]) -> bool {
    if !processes.iter().any(|(pid, _, _)| *pid == root) {
        return true;
    }
    let mut children: collections::HashMap<Pid, Vec<(Pid, u64)>> = Default::default();
    for (pid, parent, started) in processes {
        if let Some(parent) = parent {
            children.entry(*parent).or_default().push((*pid, *started));
        }
    }
    let mut waiting = vec![root];
    while let Some(parent) = waiting.pop() {
        // Taken out as it is walked, so that a table with a loop in it ends.
        for (pid, started) in children.remove(&parent).unwrap_or_default() {
            if started >= since {
                return true;
            }
            waiting.push(pid);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(rows: &[(u32, u32, u64)]) -> Vec<(Pid, Option<Pid>, u64)> {
        rows.iter()
            .map(|(pid, parent, started)| {
                (
                    Pid::from_u32(*pid),
                    (*parent != 0).then(|| Pid::from_u32(*parent)),
                    *started,
                )
            })
            .collect()
    }

    #[test]
    fn only_what_started_since_and_under_the_cli_counts() {
        let root = Pid::from_u32(10);
        // The CLI, a server it started with, and an unrelated newer process.
        let idle = [(10, 1, 100), (11, 10, 101), (12, 11, 101), (20, 1, 500)];
        assert!(!newer_below(root, 200, &table(&idle)));
        for left_behind in [(13, 10, 300), (13, 12, 200)] {
            let mut processes = idle.to_vec();
            processes.push(left_behind);
            assert!(
                newer_below(root, 200, &table(&processes)),
                "{left_behind:?}"
            );
        }
        assert!(
            newer_below(Pid::from_u32(99), 200, &table(&idle)),
            "no such CLI"
        );
        assert!(newer_below(root, 200, &[]), "no process table");
        assert!(
            !newer_below(root, 200, &table(&[(10, 10, 100)])),
            "a loop ends"
        );
    }
}
