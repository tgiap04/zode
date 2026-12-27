//! The pure, cx-light half of the indicator: gating and cadence decisions,
//! rendering the numbers to text, gathering one tick's PIDs and labels from
//! the tracked workspaces, and building the popover. Split out of
//! `footprint_indicator.rs` purely to keep that file under the 200-line
//! guidance -- the poll loop it drives is what would otherwise push it over.

use std::collections::HashMap;
use std::path::PathBuf;

use gpui::{App, Entity, EntityId, SharedString, Task, WeakEntity, Window};
use i18n::t;
use project::{Project, ProjectGroupKey, path_suffix};
use ui::design_metrics::footprint;
use ui::{ContextMenu, IconName, rems_from_px};
use util::disambiguate::compute_disambiguation_details;
use workspace::MultiWorkspace;

use super::{
    FootprintRoots, Footprints, Pid, ProjectFootprint, footprint_panel, format_cpu, format_memory,
};

/// Every `DISCOVERY_EVERY`th tick is a discovery pass (10 x 3s = 30s), so one
/// timer drives both rhythms and they can never interleave on the sampler.
const DISCOVERY_EVERY: usize = 10;

/// Whether polling should be running at all. Off when the setting is off, or
/// when the window is not active: an unfocused window's footer is not being
/// read, and a background editor must not wake every 3s for it.
pub(crate) fn wants_polling(enabled: bool, window_active: bool) -> bool {
    enabled && window_active
}

/// Whether `ticks_since_discovery` names a discovery tick. A pure modulo, so
/// the counter never needs resetting on its own -- restarting the loop resets
/// it to 0 so re-activation always begins with a fresh discovery pass.
pub(crate) fn is_discovery_tick(ticks_since_discovery: usize) -> bool {
    ticks_since_discovery.is_multiple_of(DISCOVERY_EVERY)
}

/// The text drawn for one project's numbers, or the badge's combined total --
/// "not measured" where a value is `None`, never the lie of `"0 B"`. A
/// remote/guest project, or a sampler with no CPU baseline yet, has nothing
/// to report; that is not the same as reporting zero.
pub(crate) fn render_project_line(footprint: &ProjectFootprint) -> SharedString {
    let (memory, cpu) = footprint_parts(footprint);
    format!("RAM {memory} \u{b7} CPU {cpu}").into()
}

/// The memory and CPU halves separately, so the badge can put an icon in front
/// of each while `render_project_line` keeps producing the single string that
/// change-detection and the popover rows compare.
pub(crate) fn footprint_parts(footprint: &ProjectFootprint) -> (SharedString, SharedString) {
    let memory = footprint
        .memory_bytes
        .map(format_memory)
        .unwrap_or_else(|| t("not measured").into());
    let cpu = footprint
        .cpu_percent
        .map(format_cpu)
        .unwrap_or_else(|| t("not measured").into());
    (memory, cpu)
}

/// Not `Database`, which is the database tool everywhere else.
pub(crate) const MEMORY_ICON: IconName = IconName::Memory;

pub(crate) const CPU_ICON: IconName = IconName::Cpu;

/// The label/memory/cpu text a `Footprints` actually draws, one entry per row.
/// Change-detection compares *this*, not the raw `ProjectFootprint` values --
/// comparing raw floats would notify on every fractional CPU jiggle the
/// rounded, on-screen text can never show.
fn rendered_lines(footprints: &Footprints) -> Vec<(EntityId, SharedString, SharedString)> {
    footprints
        .0
        .iter()
        .map(|(key, label, footprint)| (*key, label.clone(), render_project_line(footprint)))
        .collect()
}

/// Whether applying `next` in place of `current` would change anything drawn
/// on screen. A free function, tested without an entity or a window, the same
/// trick `keep_awake`'s `needs_rereading` uses.
pub(crate) fn footprints_render_the_same(current: &Footprints, next: &Footprints) -> bool {
    rendered_lines(current) == rendered_lines(next)
}

/// Puts each remote project's own measurement in place of the local pass's.
/// `None` is a server that could not answer, which reads "not measured".
pub(crate) fn overlay_remote(
    footprints: &mut Footprints,
    remote: Vec<(EntityId, Option<ProjectFootprint>)>,
) {
    for (key, measured) in remote {
        if let Some((_, _, footprint)) = footprints.0.iter_mut().find(|(row, _, _)| *row == key) {
            *footprint = measured.unwrap_or_default();
        }
    }
}

/// One request per remote project, asking its server what the project's
/// processes there cost. Those processes are invisible from here: what this
/// machine sees of them is the `wsl.exe` or `ssh` that started them.
pub(crate) fn remote_footprint_requests(
    multi_workspace: Option<&WeakEntity<MultiWorkspace>>,
    cx: &App,
) -> Vec<(EntityId, Task<anyhow::Result<ProjectFootprint>>)> {
    let Some(multi_workspace) = multi_workspace.and_then(|weak| weak.upgrade()) else {
        return Vec::new();
    };
    multi_workspace
        .read(cx)
        .workspaces()
        .filter_map(|workspace| {
            let project = workspace.read(cx).project();
            let request = project.read(cx).request_remote_footprint(cx)?;
            Some((project.entity_id(), request))
        })
        .collect()
}

/// Foreground half of a tick: every tracked project's root PIDs and display
/// label. No syscalls -- `child_process_root_pids` only reads
/// already-maintained entity state, so this is safe to call every tick.
/// Re-offers the PIDs each project was last known to own as additional roots,
/// for the narrow ticks where `collect` cannot rediscover them. Extends rather
/// than replaces, so a terminal opened since the last discovery pass is still
/// measured (as its own root) instead of waiting up to 30s to appear.
///
/// De-duplication is not done here: `collect`'s `claim` already credits a PID
/// to exactly one project the first time it is seen, so a PID arriving both as
/// a real root and as a remembered one is counted once.
pub(crate) fn merge_known_pids(roots: &mut [FootprintRoots], known: &HashMap<EntityId, Vec<Pid>>) {
    for project in roots.iter_mut() {
        if let Some(remembered) = known.get(&project.key) {
            project.roots.extend_from_slice(remembered);
        }
    }
}

pub(crate) fn collect_roots(
    multi_workspace: Option<&WeakEntity<MultiWorkspace>>,
    cx: &App,
) -> Vec<FootprintRoots> {
    let Some(multi_workspace) = multi_workspace.and_then(|weak| weak.upgrade()) else {
        return Vec::new();
    };
    let projects: Vec<Entity<Project>> = multi_workspace
        .read(cx)
        .workspaces()
        .map(|workspace| workspace.read(cx).project().clone())
        .collect();

    // The sidebar's own disambiguation path (`project_list.rs`), reused
    // rather than a second path-shortening rule invented here.
    let keys: Vec<ProjectGroupKey> = projects
        .iter()
        .map(|project| project.read(cx).project_group_key(cx))
        .collect();
    let mut all_paths: Vec<PathBuf> = keys
        .iter()
        .flat_map(|key| key.path_list().paths().iter().cloned())
        .collect();
    all_paths.sort();
    all_paths.dedup();
    let details =
        compute_disambiguation_details(&all_paths, |path, detail| path_suffix(path, detail));
    let path_detail_map: HashMap<PathBuf, usize> = all_paths.into_iter().zip(details).collect();

    projects
        .iter()
        .zip(keys.iter())
        .map(|(project, key)| FootprintRoots {
            key: project.entity_id(),
            label: key.display_name(&path_detail_map),
            // A remote project's local processes are only the bridges into its
            // host; its server measures the real ones.
            roots: if project.read(cx).remote_client().is_some() {
                Vec::new()
            } else {
                project
                    .read(cx)
                    .child_process_root_pids(cx)
                    .into_iter()
                    .map(|pid| pid.as_u32())
                    .collect()
            },
        })
        .collect()
}

/// The popover: one row per tracked project. Built fresh on every open -- a
/// menu kept between opens would show the previous answer.
pub(crate) fn build_popover(
    footprints: Footprints,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    ContextMenu::build(window, cx, move |mut menu, _window, _cx| {
        menu = menu.fixed_width(rems_from_px(footprint::WIDTH).into());
        if footprints.0.is_empty() {
            return menu.label(t("No tracked projects"));
        }
        let largest = footprints
            .0
            .iter()
            .filter_map(|(_, _, footprint)| footprint.memory_bytes)
            .max()
            .unwrap_or(0);
        let header = footprints.clone();
        menu = menu
            .custom_row(move |_window, cx| footprint_panel::header(&header, cx))
            .custom_row(|_window, _cx| footprint_panel::captions());
        for (_, label, measured) in &footprints.0 {
            let (label, measured) = (label.clone(), *measured);
            menu = menu.custom_row(move |_window, cx| {
                footprint_panel::row(label.clone(), measured, largest, cx)
            });
        }
        menu.custom_row(|_window, cx| footprint_panel::note(cx))
    })
}
