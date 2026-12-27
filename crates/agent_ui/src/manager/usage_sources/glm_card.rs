//! The GLM Coding Plan card. Its words are Orca's (MIT), with Zode's name in
//! place of Orca's.

use agent_usage::{AgentUsageSettings, UsageSource, ZCODE_AGENT_ID};
use gpui::{Context, SharedString};
use i18n::{t, tr};
use settings::GlmPlanSite;
use ui::{ToggleButtonGroup, ToggleButtonSimple, prelude::*};

use super::{
    super::parts::{card, form, muted},
    UsageSources,
    cards::{header, link, refresh, secrets, standing, usage_row},
};

impl UsageSources {
    pub(super) fn glm_card(&self, settings: &AgentUsageSettings, cx: &mut Context<Self>) -> Div {
        let usage = agent_usage::usage_source(ZCODE_AGENT_ID, cx);
        let site = settings.glm_plan_site;
        let (site_name, console) = match site {
            GlmPlanSite::ZAi => (t("Z.AI (z.ai)"), "https://z.ai/manage-apikey"),
            GlmPlanSite::Bigmodel => (
                t("Zhipu · BigModel (open.bigmodel.cn)"),
                "https://open.bigmodel.cn/usercenter/proj-mgmt/apikeys",
            ),
        };
        let (title, detail): (SharedString, &str) = if self.glm_key.read(cx).is_saved() {
            (
                tr!("API key saved · {site}", site = site_name).into(),
                t(
                    "Stored locally and sent only to the selected site for usage refreshes. It takes \
                 priority over the ZCode CLI sign-in.",
                ),
            )
        } else if usage.as_ref().is_some_and(UsageSource::has_numbers) {
            (
                t("Using the ZCode CLI sign-in").into(),
                t(
                    "Zode reads the selected Coding Plan from the ZCode CLI credential store on this \
                 computer. Save an API key below to link the plan here instead.",
                ),
            )
        } else {
            (
                t("No GLM Coding Plan linked").into(),
                t("Save the plan API key below, or sign in with the ZCode CLI on this computer."),
            )
        };
        let sites = ToggleButtonGroup::single_row(
            "glm-plan-site",
            [
                ToggleButtonSimple::new("Z.AI (z.ai)", |_, _, cx| {
                    write_plan_site(GlmPlanSite::ZAi, cx)
                }),
                ToggleButtonSimple::new("Zhipu · BigModel (open.bigmodel.cn)", |_, _, cx| {
                    write_plan_site(GlmPlanSite::Bigmodel, cx)
                }),
            ],
        )
        .selected_index(usize::from(site == GlmPlanSite::Bigmodel))
        .tab_index(&mut 0);
        let actions = vec![
            link("glm-get-key", t("Get API key"), console),
            refresh(ZCODE_AGENT_ID, t("Refresh usage"), usage.as_ref()),
        ];
        let body = form()
            .child(standing(title, detail))
            .child(standing(
                t("Plan site"),
                t("Choose Z.AI for international plans or Zhipu BigModel for mainland China."),
            ))
            // In a group of their own: the two are numbered from 0.
            .child(div().tab_group().child(sites))
            .children(secrets(self.facts.plain_file, [self.glm_key.clone()]))
            .child(muted(t(
                "Use your coding tool’s plan key. Changing sites changes where Zode sends it.",
            )));
        let plan =
            usage.as_ref().and_then(|usage| {
                let row = usage_row(Some(usage), cx)?;
                Some(
                v_flex()
                    .w_full()
                    .child(
                        standing(
                            t("Plan usage"),
                            t("Live quota windows for the linked Coding Plan, refreshed with the \
                             status bar usage cycle."),
                        )
                        .px_4()
                        .pt_4()
                        .children(usage.plan().map(|level| muted(tr!("Plan: {level}", level)))),
                    )
                    .child(row),
            )
            });
        let rows = [header(
            IconName::AiZcode,
            t("GLM Coding Plan"),
            t("Show GLM Coding Plan usage in the status bar with a Z.AI or Zhipu API key. No ZCode \
             CLI required."),
            actions,
        ), body]
        .into_iter()
        .chain(plan);
        card(rows, cx)
    }
}

fn write_plan_site(site: GlmPlanSite, cx: &mut App) {
    settings::update_settings_file(<dyn fs::Fs>::global(cx), cx, move |content, _| {
        content
            .agent_usage
            .get_or_insert_default()
            .glm
            .get_or_insert_default()
            .plan_site = Some(site);
    });
}
