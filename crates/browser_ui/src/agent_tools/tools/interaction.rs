//! Acting on a page: clicks, typing, keys and scripts.

use super::{MAX_WAIT, POLL_INTERVAL, annotations, check, checked_ref, from_the_page, run, text};
use crate::agent_tools::{
    agent_tabs::{AgentTabs, settle},
    page_scripts,
};
use anyhow::Result;
use context_server::{
    listener::{McpServerTool, ToolResponse},
    types::ToolAnnotations,
};
use gpui::AsyncApp;
use schemars::JsonSchema;
use serde::Deserialize;
use std::{cell::Cell, rc::Rc, time::Duration};

/// Click an element of your current browser tab by its ref from browser_snapshot, then wait for any page it opens to load.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct ClickInput {
    /// The element's ref, such as e12.
    #[serde(rename = "ref")]
    reference: String,
}

#[derive(Clone)]
pub(crate) struct Click(pub(crate) AgentTabs);

impl McpServerTool for Click {
    type Input = ClickInput;
    type Output = ();
    const NAME: &'static str = "browser_click";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Click", false)
    }

    async fn run(&self, input: ClickInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let reference = checked_ref(&input.reference)?;
        let tab = self.0.shown(cx).await?;
        check(
            run(&tab, &page_scripts::click(reference), cx).await?,
            reference,
        )?;
        let page = settle(&tab, cx).await?;
        Ok(text(format!("Clicked {reference}.\n{}", page.describe())))
    }
}

/// Type into a field of your current browser tab by its ref from browser_snapshot, replacing what it holds. For a select, give the option's label or value. Set submit to press Enter afterwards, which sends the field's form.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct TypeInput {
    /// The field's ref, such as e12.
    #[serde(rename = "ref")]
    reference: String,
    /// The text to put in the field.
    text: String,
    /// Press Enter after typing.
    #[serde(default)]
    submit: bool,
}

#[derive(Clone)]
pub(crate) struct Type(pub(crate) AgentTabs);

impl McpServerTool for Type {
    type Input = TypeInput;
    type Output = ();
    const NAME: &'static str = "browser_type";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Type", false)
    }

    async fn run(&self, input: TypeInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let reference = checked_ref(&input.reference)?;
        let tab = self.0.shown(cx).await?;
        let script = page_scripts::fill(reference, &input.text, input.submit);
        check(run(&tab, &script, cx).await?, reference)?;
        if !input.submit {
            return Ok(text(format!("Typed into {reference}.")));
        }
        let page = settle(&tab, cx).await?;
        Ok(text(format!(
            "Typed into {reference} and pressed Enter.\n{}",
            page.describe()
        )))
    }
}

/// Press one key, such as Enter, Escape or ArrowDown, on whatever has focus in your current browser tab. The page's own key handlers see it; the browser's built-in behaviour for the key, such as Tab moving focus, does not run.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct PressKeyInput {
    /// The key's name as the web names it: Enter, Escape, Tab, ArrowDown, a, …
    key: String,
}

#[derive(Clone)]
pub(crate) struct PressKey(pub(crate) AgentTabs);

impl McpServerTool for PressKey {
    type Input = PressKeyInput;
    type Output = ();
    const NAME: &'static str = "browser_press_key";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Press a key", false)
    }

    async fn run(&self, input: PressKeyInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.0.shown(cx).await?;
        check(
            run(&tab, &page_scripts::press_key(&input.key), cx).await?,
            "",
        )?;
        let page = settle(&tab, cx).await?;
        Ok(text(format!("Pressed {}.\n{}", input.key, page.describe())))
    }
}

/// Run JavaScript in your current browser tab and answer with its result as JSON. Give an expression (await is allowed), a function to call, or statements that return a value. Waits up to 30 seconds for a promise. A page whose Content-Security-Policy forbids eval refuses it.
#[derive(Deserialize, JsonSchema)]
pub(crate) struct EvalInput {
    /// The JavaScript to run.
    expression: String,
}

#[derive(Clone)]
pub(crate) struct Eval {
    pub(crate) tabs: AgentTabs,
    pub(crate) next_id: Rc<Cell<u64>>,
}

impl McpServerTool for Eval {
    type Input = EvalInput;
    type Output = ();
    const NAME: &'static str = "browser_eval";

    fn annotations(&self) -> ToolAnnotations {
        annotations("Run JavaScript", false)
    }

    async fn run(&self, input: EvalInput, cx: &mut AsyncApp) -> Result<ToolResponse<()>> {
        let tab = self.tabs.shown(cx).await?;
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        check(
            run(&tab, &page_scripts::start_eval(id, &input.expression), cx).await?,
            "",
        )?;
        let mut waited = Duration::ZERO;
        while waited < MAX_WAIT {
            // An answer over the size limit is an error to report, not a
            // reason to keep waiting: the page has already let go of it.
            if let Some(result) = run(&tab, &page_scripts::eval_result(id), cx).await? {
                if let Some(error) = result.get("error").and_then(|error| error.as_str()) {
                    anyhow::bail!(from_the_page(
                        "The script threw; its error and stack",
                        error
                    ));
                }
                let value = result
                    .get("ok")
                    .and_then(|value| value.as_str())
                    .unwrap_or("undefined");
                let url = tab.read_with(cx, |tab, _| tab.url().to_string());
                return Ok(text(from_the_page(
                    &format!("Results of the script on {url}"),
                    value,
                )));
            }
            cx.background_executor().timer(POLL_INTERVAL).await;
            waited += POLL_INTERVAL;
        }
        anyhow::bail!(
            "The script gave no result within 30 seconds, or the page navigated away first"
        )
    }
}
