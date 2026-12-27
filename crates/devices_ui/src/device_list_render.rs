use devices::{DeviceState, SectionState};
use gpui::{AnyElement, Context, Window};
use i18n::{mark, t, tr, translate};
use ui::design_metrics::panel;
use ui::prelude::*;

use crate::agent_access::AgentDeviceAccess;
use crate::device_row_render::missing_tool;
use crate::device_snapshot::{SectionId, memory_line};
use crate::devices_panel::DevicesPanel;

impl Render for DevicesPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("DevicesPanel")
            .track_focus(&self.focus_handle)
            .size_full()
            .children(self.render_summary(cx))
            .children(self.render_agent_uses(cx))
            .child(self.render_body(cx))
    }
}

fn note(id: &'static str, text: impl Into<SharedString>) -> AnyElement {
    div()
        .id(id)
        .debug_selector(|| id.to_string())
        .px(rems_from_px(panel::SECTION_PADDING_X))
        .py_2()
        .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
        .into_any_element()
}

impl DevicesPanel {
    /// What is running and how much memory is left, with the Reload button at
    /// the end of the same line.
    fn render_summary(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_supported(cx) {
            return None;
        }
        let reading = self.is_reading();
        let summary = self.snapshot.as_ref().map(|snapshot| {
            let (text, warn) = memory_line(&snapshot.memory, self.hidden_device_count(cx));
            div()
                .id("devices-memory")
                .debug_selector(|| "devices-memory".to_string())
                .min_w_0()
                .child(Label::new(text).size(LabelSize::Small).color(if warn {
                    Color::Warning
                } else {
                    Color::Muted
                }))
        });
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .items_center()
                .justify_between()
                .px(rems_from_px(panel::SECTION_PADDING_X))
                .pt(rems_from_px(panel::SUMMARY_PADDING_TOP))
                .pb(rems_from_px(panel::SUMMARY_PADDING_BOTTOM))
                .child(div().children(summary))
                .child(
                    div().debug_selector(|| "devices-reload".to_string()).child(
                        IconButton::new("devices-reload", IconName::RotateCw)
                            .icon_size(IconSize::Small)
                            .fixed_size(px(panel::RELOAD_BUTTON), px(panel::RELOAD_RADIUS))
                            .loading(reading)
                            .disabled(reading)
                            .tooltip(|_window, cx| ui::Tooltip::simple(t("Reload"), cx))
                            .on_click(cx.listener(|this, _, _window, cx| this.reload(cx))),
                    ),
                )
                .into_any_element(),
        )
    }

    /// Which agent may use which device, each with the button that takes it
    /// away. Apart from the device rows: a device can be in use before the
    /// list was read again, or by an agent of another project.
    fn render_agent_uses(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let uses = AgentDeviceAccess::global(cx)?.read(cx).uses();
        let own_project = self.project.upgrade().map(|project| project.entity_id());
        let rows: Vec<AnyElement> = uses
            .into_iter()
            .filter(|used| {
                self.find_device(&used.key)
                    .is_none_or(|device| device.state != DeviceState::Shutdown)
            })
            .enumerate()
            .map(|(index, used)| {
                let mut text = tr!(
                    "{agent} is using {device}",
                    agent = used.agent,
                    device = used.device
                );
                if Some(used.project) != own_project {
                    text.push_str(&format!(" · {}", used.project_name));
                }
                let (tab, key) = (used.tab, used.key);
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .child(Label::new(text).size(LabelSize::Small).truncate()),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("agent-take-away-{index}"))
                            .child(
                                Button::new(
                                    SharedString::from(format!("agent-take-away-{index}")),
                                    "Take away",
                                )
                                .label_size(LabelSize::Small)
                                .on_click(cx.listener(
                                    move |_, _, _window, cx| {
                                        if let Some(access) = AgentDeviceAccess::global(cx) {
                                            access.update(cx, |access, cx| {
                                                access.take_away(tab, &key, cx)
                                            });
                                        }
                                    },
                                )),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        (!rows.is_empty()).then(|| {
            v_flex()
                .flex_none()
                .w_full()
                .px(rems_from_px(panel::SECTION_PADDING_X))
                .pb_1()
                .gap_1()
                .children(rows)
                .into_any_element()
        })
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        if !self.is_supported(cx) {
            return note(
                "devices-remote-message",
                t("Devices works with projects on this computer only."),
            );
        }
        let Some(snapshot) = &self.snapshot else {
            let text = if self.is_reading() {
                t("Reading devices…")
            } else {
                t("Open this panel to read the devices.")
            };
            return note("devices-waiting", text);
        };
        // Physical devices come from two tools that fail apart; a tool state
        // identical to its simulator sibling's is said once, not twice.
        let physical_ios = (snapshot.physical_ios != snapshot.ios_simulators
            || !snapshot.physical_ios.devices().is_empty())
        .then_some((SectionId::PhysicalIos, &snapshot.physical_ios));
        let physical_android = (snapshot.physical_android != snapshot.android_emulators
            || !snapshot.physical_android.devices().is_empty())
        .then_some((SectionId::PhysicalAndroid, &snapshot.physical_android));
        let ios_hidden = matches!(snapshot.ios_simulators, SectionState::Unsupported { .. });
        v_flex()
            .id("devices-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .when(self.needs_window_access(cx), |list| {
                list.child(self.render_window_access_callout(cx))
            })
            .children(self.render_run_note(cx))
            .when(!ios_hidden, |list| {
                list.child(self.render_group(
                    mark("iOS Simulators"),
                    mark("No simulators installed."),
                    vec![(SectionId::IosSimulators, &snapshot.ios_simulators)],
                    panel::FIRST_SECTION_PADDING_TOP,
                    cx,
                ))
            })
            .child(self.render_group(
                mark("Android Emulators"),
                mark("No emulators created."),
                vec![(SectionId::AndroidEmulators, &snapshot.android_emulators)],
                panel::SECTION_PADDING_TOP,
                cx,
            ))
            .child(self.render_group(
                mark("Physical Devices"),
                mark("No physical devices. Connect one with USB debugging on, then Reload."),
                physical_ios.into_iter().chain(physical_android).collect(),
                panel::SECTION_PADDING_TOP,
                cx,
            ))
            .when(
                matches!(snapshot.physical_android, SectionState::Ready(_)),
                |list| list.child(self.render_wireless_button(cx)),
            )
            .into_any_element()
    }

    fn render_window_access_callout(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("devices-window-access")
            .debug_selector(|| "devices-window-access".to_string())
            .mx(rems_from_px(panel::SECTION_PADDING_X))
            .mb_2()
            .p_2()
            .gap_1()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(
                Label::new(
                    t("Allow Accessibility so Zode can hide each device's window when you switch projects."),
                )
                .size(LabelSize::Small),
            )
            .child(
                Button::new("devices-window-access-open", t("Open Settings"))
                    .label_size(LabelSize::Small)
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.request_window_access(cx)
                    })),
            )
            .into_any_element()
    }

    fn render_group(
        &self,
        title: &'static str,
        empty_text: &'static str,
        sections: Vec<(SectionId, &SectionState)>,
        top_padding: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let nothing_listed = sections.iter().all(|(_, state)| match state {
            SectionState::Ready(devices) => devices.is_empty(),
            _ => false,
        });
        let mut group = v_flex().w_full().child(
            div()
                .px(rems_from_px(panel::SECTION_PADDING_X))
                .pt(rems_from_px(top_padding))
                .pb(rems_from_px(4.))
                .child(Label::section_caption(translate(title))),
        );
        for (id, state) in sections {
            if let Some(message) = self.section_errors.get(&id) {
                group = group.child(
                    div()
                        .px(rems_from_px(panel::SECTION_PADDING_X))
                        .pb_1()
                        .child(
                            Label::new(tr!("Could not read this list again: {message}", message))
                                .size(LabelSize::Small)
                                .color(Color::Error),
                        ),
                );
            }
            match state {
                SectionState::Ready(devices) => {
                    for device in devices {
                        group = group.child(self.render_device_row(device, cx));
                    }
                }
                SectionState::ToolMissing { tool, hint } => {
                    group = group.child(missing_tool(title, tool, hint, cx));
                }
                SectionState::Failed { message } => {
                    group = group.child(
                        div()
                            .debug_selector(|| "devices-section-failed".to_string())
                            .px(rems_from_px(panel::SECTION_PADDING_X))
                            .pb_1()
                            .child(
                                Label::new(message.shown().to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Error),
                            ),
                    );
                }
                SectionState::Unsupported { .. } => {}
            }
        }
        if nothing_listed {
            group = group.child(
                div()
                    .px(rems_from_px(panel::SECTION_PADDING_X))
                    .pb_1()
                    .child(
                        Label::new(translate(empty_text))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            );
        }
        group.into_any_element()
    }
}
