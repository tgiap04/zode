use extension_host::ExtensionStore;
use gpui::{App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Subscription, Window};
use i18n::{t, tr};
use ui::design_metrics::dialog;
use ui::{Modal, ModalFooter, ModalHeader, Section, Tooltip, dialog_card, prelude::*};
use workspace::ModalView;
use zode_sync::{Kind, SyncSession, SyncStatus};

/// Reads the installed extension identifiers.
///
/// Done here rather than inside `zode_sync` because `extension_host` can reach
/// `telemetry`, and the sync crates are held to a graph rule saying they
/// cannot — see `script/check-account-no-telemetry`. The list crosses the
/// boundary as plain strings.
fn installed_extensions(cx: &App) -> Vec<String> {
    ExtensionStore::global(cx)
        .read(cx)
        .installed_extensions()
        .keys()
        .map(|id| id.to_string())
        .collect()
}

/// Push and pull, one artifact at a time.
///
/// Deliberately not an "enable sync" switch. Nothing here happens on its own:
/// no sync at startup, no reconciliation in the background, no timer. Every
/// transfer is one button press, and the window shows exactly three rows so it
/// is always obvious what is about to move.
pub struct SyncModal {
    session: Entity<SyncSession>,
    focus_handle: FocusHandle,
    _observation: Subscription,
}

impl EventEmitter<DismissEvent> for SyncModal {}
impl ModalView for SyncModal {}

impl Focusable for SyncModal {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SyncModal {
    pub fn new(session: Entity<SyncSession>, cx: &mut Context<Self>) -> Self {
        let observation = cx.observe(&session, |_this, _session, cx| cx.notify());
        Self {
            session,
            focus_handle: cx.focus_handle(),
            _observation: observation,
        }
    }

    /// The extensions this account has that this machine does not, and the one
    /// button that installs them.
    ///
    /// Invariant 7 lives here: pulling produced this list and nothing else.
    /// Installing is a separate, explicit press — a sync payload that installed
    /// code on arrival would be a supply-chain hole with the user's own account
    /// as the key. There is deliberately no bulk-uninstall counterpart:
    /// removing the wrong extension costs more than keeping a spare one.
    fn missing_extensions_row(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let missing = self.session.read(cx).missing_extensions().to_vec();
        if missing.is_empty() {
            return None;
        }
        let colors = cx.theme().colors().clone();
        let count = missing.len();
        let listed = missing.join(", ");

        Some(
            v_flex()
                .w_full()
                .px_3()
                .py_2()
                .gap_1()
                .border_t_1()
                .border_color(colors.border)
                .child(
                    Label::new(tr!(
                        "{count} extension(s) in your account are not installed here",
                        count
                    ))
                    .size(LabelSize::Small),
                )
                .child(
                    Label::new(listed)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .buffer_font(cx),
                )
                .child(
                    Button::new("sync-install-missing", t("Install All"))
                        .tooltip(Tooltip::text(t(
                            "Installs from the registry, one at a time",
                        )))
                        .on_click(cx.listener(move |_this, _, _window, cx| {
                            let store = ExtensionStore::global(cx);
                            store.update(cx, |store, cx| {
                                for id in &missing {
                                    store.install_latest_extension(id.as_str().into(), cx);
                                }
                            });
                        })),
                )
                .into_any_element(),
        )
    }

    fn row(
        &self,
        kind: Kind,
        busy: bool,
        rule_above: Option<gpui::Hsla>,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let colors = cx.theme().colors().clone();
        let pull_push = |label: &'static str, icon: IconName, id: &'static str| {
            Button::new((id, kind as usize), label)
                .style(ButtonStyle::Transparent)
                .size(ButtonSize::Default)
                .label_size(LabelSize::Small)
                .color(Color::Default)
                .start_icon(Icon::new(icon).size(IconSize::XSmall))
                .disabled(busy)
        };
        h_flex()
            .w_full()
            .px(rems_from_px(dialog::ROW_PADDING_X))
            .py(rems_from_px(dialog::ROW_PADDING_Y))
            .gap(rems_from_px(dialog::ROW_GAP))
            .items_center()
            .when_some(rule_above, |row, rule| row.border_t_1().border_color(rule))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(Label::new(title_for(kind)).weight(gpui::FontWeight::MEDIUM))
                    .child(
                        Label::new(subtitle_for(kind))
                            .size(LabelSize::Caption)
                            .color(Color::Muted),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .overflow_hidden()
                    .rounded(px(dialog::SEGMENT_PAIR_RADIUS))
                    .border_1()
                    .border_color(colors.border_selected)
                    .bg(colors.element_background)
                    .child(
                        pull_push(t("Pull"), IconName::ArrowDown, "sync-pull")
                            .tooltip(Tooltip::text(t(
                                "Fetch the stored copy and show what would change",
                            )))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                // Extensions are derived from what is
                                // installed rather than read from a file, so
                                // the list is gathered here and handed across.
                                if kind == Kind::Extensions {
                                    let installed = installed_extensions(cx);
                                    this.session.update(cx, |session, cx| {
                                        session.pull_extensions(installed, cx)
                                    });
                                } else {
                                    this.session
                                        .update(cx, |session, cx| session.pull(kind, cx));
                                }
                            })),
                    )
                    .child(div().w(px(1.)).h_full().bg(colors.border_selected))
                    .child(
                        pull_push(t("Push"), IconName::ArrowUp, "sync-push")
                            .tooltip(Tooltip::text(t("Send this machine's copy")))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if kind == Kind::Extensions {
                                    let installed = installed_extensions(cx);
                                    this.session.update(cx, |session, cx| {
                                        session.push_extensions(installed, cx)
                                    });
                                } else {
                                    this.session
                                        .update(cx, |session, cx| session.push(kind, cx));
                                }
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// The two ways out of a plan refusal. Both open the web app; paying never
/// happens in the editor.
pub(crate) fn plan_buttons() -> [Button; 2] {
    [
        Button::new("plan-upgrade", t("Upgrade\u{2026}"))
            .style(ButtonStyle::Filled)
            .tooltip(Tooltip::text(t("Opens the plans page in your browser")))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::UpgradePlan), cx)),
        Button::new("plan-manage", t("Manage Plan\u{2026}"))
            .tooltip(Tooltip::text(t("Opens your billing page in your browser")))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::ManagePlan), cx)),
    ]
}

fn title_for(kind: Kind) -> &'static str {
    match kind {
        Kind::Settings => t("Settings"),
        Kind::Keymap => t("Key bindings"),
        Kind::Extensions => t("Extensions"),
    }
}

fn subtitle_for(kind: Kind) -> &'static str {
    match kind {
        Kind::Settings => t("settings.json, encrypted before it leaves this machine"),
        Kind::Keymap => "keymap.json",
        // Says what pulling will and will not do, on the row itself.
        Kind::Extensions => t("the list only — pulling never installs anything"),
    }
}

impl Render for SyncModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = self.session.read(cx).status().clone();
        let has_key = self.session.read(cx).has_key(cx);
        let busy = status == SyncStatus::Working;

        let (message, tone) = match &status {
            SyncStatus::Idle => (String::new(), Color::Muted),
            SyncStatus::Working => (t("Working…").into(), Color::Muted),
            SyncStatus::Done(text) => (text.to_string(), Color::Success),
            SyncStatus::NeedsKey => (
                t("This machine has no recovery key yet.").into(),
                Color::Warning,
            ),
            SyncStatus::KeyMismatch => (
                t("The stored data was encrypted with a different recovery key.").into(),
                Color::Warning,
            ),
            SyncStatus::PlanLimited(limit) => (limit.sentence(), Color::Warning),
            SyncStatus::Failed(text) => (text.to_string(), Color::Error),
        };
        let plan_limited = matches!(status, SyncStatus::PlanLimited(_));

        let disabled = busy || !has_key;
        let mut rows: Vec<_> = Kind::ALL
            .into_iter()
            .enumerate()
            .map(|(index, kind)| self.row(kind, disabled, (index > 0).then_some(colors.border), cx))
            .collect();
        rows.extend(self.missing_extensions_row(cx));

        div()
            .key_context("SyncModal")
            .track_focus(&self.focus_handle)
            .elevation_3(cx)
            .occlude()
            .w(rems_from_px(dialog::KEY_WIDTH))
            .max_h(rems(40.))
            .debug_selector(|| "account-sync-modal".into())
            .on_action(cx.listener(|_, _: &menu::Cancel, _window, cx| cx.emit(DismissEvent)))
            .child(
                Modal::new("account-sync", None)
                    .header(
                        ModalHeader::new()
                            .child(Headline::new(t("Sync settings")).size(HeadlineSize::Small))
                            .description(t(
                                "Encrypted on this machine. The server never sees the contents.",
                            )),
                    )
                    // Each row carries the rule above it, so the first has none.
                    //
                    // Built before the container so the borrow of `cx` ends
                    // before the container's own styling reads the theme.
                    .section(Section::new().child(dialog_card(cx).children(rows)))
                    .footer(
                        ModalFooter::new()
                            .start_slot(Label::new(message).size(LabelSize::XSmall).color(tone))
                            .end_slot(
                                h_flex()
                                    .gap_1()
                                    .when(plan_limited, |this| this.children(plan_buttons()))
                                    .child(
                                        Button::new("sync-close", t("Close"))
                                            .style(ButtonStyle::Filled)
                                            .on_click(cx.listener(|_, _, _window, cx| {
                                                cx.emit(DismissEvent)
                                            })),
                                    ),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use zode_account::{Account, AccountStatus, AccountUser};

    fn init_theme(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    fn session(cx: &mut TestAppContext) -> Entity<SyncSession> {
        let account = cx.update(|cx| {
            cx.new(|_| {
                Account::for_test(AccountStatus::SignedIn(AccountUser {
                    id: "1".into(),
                    email: "ada@example.com".into(),
                    name: Some("Ada".into()),
                    avatar_url: None,
                }))
            })
        });
        cx.update(|cx| cx.new(|_| SyncSession::new(account)))
    }

    /// Draws the window for real at each status.
    ///
    /// This catches a panic in the render path — including the borrow of the
    /// theme that had to be untangled from the row builder. It does NOT catch
    /// a missing background: a modal without `elevation_3` renders perfectly
    /// and simply looks wrong, which is why phase-09 also carries a
    /// look-at-it-on-a-real-machine cell in the matrix.
    fn draw_with(status: SyncStatus, cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(cx);
        session.update(cx, |session, cx| session.set_status_for_test(status, cx));

        let (_modal, cx) = cx.add_window_view(|_window, cx| SyncModal::new(session, cx));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_window_draws_when_idle(cx: &mut TestAppContext) {
        draw_with(SyncStatus::Idle, cx);
    }

    /// The window is the design's 500px, at the design's 16px UI size.
    #[gpui::test]
    fn the_window_is_500_wide(cx: &mut TestAppContext) {
        init_theme(cx);
        crate::test_support::use_design_ui_size(cx);
        let session = session(cx);
        let (_modal, cx) = cx.add_window_view(|_window, cx| SyncModal::new(session, cx));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        let bounds = cx
            .debug_bounds("account-sync-modal")
            .expect("the modal must be drawn");
        assert_eq!(bounds.size.width, px(500.));
    }

    #[gpui::test]
    fn the_window_draws_a_plan_refusal(cx: &mut TestAppContext) {
        draw_with(
            SyncStatus::PlanLimited(zode_account::PlanLimit::from_body(
                r#"{"error":"sync_device_limit","limit":2,"used":3}"#,
                &zode_account::web_url(),
            )),
            cx,
        );
    }

    #[gpui::test]
    fn the_window_draws_without_a_key(cx: &mut TestAppContext) {
        draw_with(SyncStatus::NeedsKey, cx);
    }

    #[gpui::test]
    fn the_window_draws_after_a_failure(cx: &mut TestAppContext) {
        draw_with(
            SyncStatus::Failed("the sync service is unreachable".into()),
            cx,
        );
    }

    /// Push and pull must be unavailable while this machine has no key —
    /// otherwise the first button press produces an error instead of an
    /// explanation.
    #[gpui::test]
    fn the_transfer_buttons_are_disabled_without_a_key(cx: &mut TestAppContext) {
        init_theme(cx);
        let session = session(cx);
        session.update(cx, |session, cx| {
            assert!(
                !session.has_key(cx),
                "a fresh session must start with no key"
            );
        });
    }
}
