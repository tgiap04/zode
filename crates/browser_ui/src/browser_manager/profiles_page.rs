use browser_data::profiles::{Profile, ProfileId};
use gpui::{Context, Entity, PromptLevel, Render, SharedString, Task, Window};
use i18n::{t, tr};
use ui::{Chip, prelude::*};
use ui_input::{
    InputField,
    manager_parts::{Fallible, card, form, glyph, muted, page, remove_button, row, section},
};

use crate::{browser_profiles, page_view::page_view_factory};

pub(super) struct ProfilesPage {
    pub(super) name: Entity<InputField>,
    /// The profile being renamed, and its new name.
    renaming: Option<(ProfileId, Entity<InputField>)>,
    problem: Option<SharedString>,
}

impl Fallible for ProfilesPage {
    fn problem(&mut self) -> &mut Option<SharedString> {
        &mut self.problem
    }
}

impl ProfilesPage {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = browser_profiles::global(cx);
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            name: cx.new(|cx| InputField::new(window, cx, t("Name, such as Work"))),
            renaming: None,
            problem: store.read(cx).problem().cloned(),
        }
    }

    /// Shows what a change came to, and goes on to `then` when it was made.
    fn finish<R: 'static>(
        &mut self,
        changing: Task<anyhow::Result<R>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let changed = changing.await;
            this.update_in(cx, |this, window, cx| {
                match changed {
                    Ok(_) => {
                        this.problem = None;
                        then(this, window, cx);
                    }
                    Err(error) => this.fail(error, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).text(cx);
        let adding = browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.create(&name), cx)
        });
        self.finish(adding, window, cx, |this, window, cx| {
            this.name.update(cx, |field, cx| field.clear(window, cx));
        });
    }

    fn start_renaming(&mut self, profile: Profile, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.new(|cx| InputField::new(window, cx, t("Name")));
        field.update(cx, |field, cx| field.set_text(&profile.name, window, cx));
        let focus = field.read(cx).editor().focus_handle(cx);
        window.focus(&focus, cx);
        self.renaming = Some((profile.id, field));
        cx.notify();
    }

    fn rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, field)) = &self.renaming else {
            return;
        };
        let (id, name) = (id.clone(), field.read(cx).text(cx));
        let renaming = browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.rename(&id, &name), cx)
        });
        self.finish(renaming, window, cx, |this, _, _| this.renaming = None);
    }

    fn use_for_new_tabs(&mut self, id: ProfileId, window: &mut Window, cx: &mut Context<Self>) {
        let changing = browser_profiles::global(cx).update(cx, |store, cx| {
            store.change(move |profiles| profiles.set_default(&id), cx)
        });
        self.finish(changing, window, cx, |_, _, _| {});
    }

    pub(super) fn remove(&mut self, profile: Profile, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &tr!("Remove the profile {name}?", name = profile.name),
            Some(t(
                "Its cookies, site data, passwords and extensions are deleted, and you are signed \
                 out of every site in it. Tabs that use it go on in the default profile.",
            )),
            &[
                gpui::PromptButton::new(t("Remove")),
                gpui::PromptButton::cancel(t("Cancel")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let removing = browser_profiles::global(cx)
                    .update(cx, |store, cx| store.remove(profile.id, cx));
                this.finish(removing, window, cx, |_, _, _| {});
            })
            .ok();
        })
        .detach();
    }

    fn render_profile(
        &self,
        profile: Profile,
        for_new_tabs: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let key = profile.id.to_string();
        if let Some((_, field)) = self.renaming.as_ref().filter(|(id, _)| *id == profile.id) {
            return h_flex()
                .gap_2()
                .px_4()
                .py_2()
                .on_action(
                    cx.listener(|this, _: &menu::Confirm, window, cx| this.rename(window, cx)),
                )
                .child(div().flex_1().min_w_0().child(field.clone()))
                .child(
                    Button::new("rename-save", t("Rename"))
                        .style(ButtonStyle::Filled)
                        .on_click(cx.listener(|this, _, window, cx| this.rename(window, cx))),
                )
                .child(
                    Button::new("rename-cancel", t("Cancel")).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.renaming = None;
                            cx.notify();
                        },
                    )),
                )
                .into_any_element();
        }
        let title = h_flex()
            .gap_2()
            .child(Label::new(profile.name.clone()).truncate())
            .when(for_new_tabs, |title| {
                title.child(Chip::new(t("New tabs")).label_color(Color::Success))
            });
        let is_default = profile.id.is_default();
        let detail =
            is_default.then(|| t("The profile every tab had before there were others").into());
        let actions = h_flex()
            .gap_1()
            .when(!for_new_tabs, |actions| {
                let id = profile.id.clone();
                actions.child(
                    Button::new(
                        SharedString::from(format!("use-{key}")),
                        t("Use for New Tabs"),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.use_for_new_tabs(id.clone(), window, cx)
                    })),
                )
            })
            .when(!is_default, |actions| {
                let (to_rename, to_remove) = (profile.clone(), profile);
                actions
                    .child(
                        Button::new(SharedString::from(format!("rename-{key}")), t("Rename"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_renaming(to_rename.clone(), window, cx)
                            })),
                    )
                    .child(
                        remove_button(&key).on_click(cx.listener(move |this, _, window, cx| {
                            this.remove(to_remove.clone(), window, cx)
                        })),
                    )
            });
        row(glyph(IconName::Person), title, detail, actions).into_any_element()
    }
}

impl Render for ProfilesPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = page(
            t("Profiles"),
            t(
                "Each profile has its own cookies, site data, passwords and extensions, so you can be signed in \
             to one site as several people. Switch a tab's profile in its toolbar.",
            ),
            self.problem.as_ref(),
        );
        if !page_view_factory(cx).is_some_and(|factory| factory.supports_profiles()) {
            return page.child(muted(t("Profiles need macOS 14 or later.")));
        }
        let store = browser_profiles::global(cx).read(cx);
        let (profiles, for_new_tabs) = (store.all(), store.list().default_profile());
        let rows: Vec<_> = profiles
            .into_iter()
            .map(|profile| {
                let for_new_tabs = profile.id == for_new_tabs;
                self.render_profile(profile, for_new_tabs, cx)
            })
            .collect();
        page.child(card(rows, cx)).child(
            section(t("Add a profile")).child(card(
                [form().child(
                    h_flex()
                        .gap_2()
                        .on_action(
                            cx.listener(|this, _: &menu::Confirm, window, cx| this.add(window, cx)),
                        )
                        .child(div().flex_1().min_w_0().child(self.name.clone()))
                        .child(
                            Button::new("add-profile", t("Add Profile"))
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
                        ),
                )],
                cx,
            )),
        )
    }
}
