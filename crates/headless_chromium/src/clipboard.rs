//! What a page's user pastes, copies and cuts. Each takes a few exchanges with
//! the page, so what is typed meanwhile is held back until it is done.

use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow};
use futures::channel::oneshot;
use futures::executor::block_on;
use futures::stream::{FuturesUnordered, StreamExt as _};
use serde_json::{Value, json};

use crate::connection::{lock, within};
use crate::page_events::PageState;

/// The longest everything held may wait, however many steps are in it.
const QUEUE_LIMIT: Duration = Duration::from_secs(5);
/// Input nobody answers for this long is not waited for, and the frames have
/// this long between them to say where the focus is: a busy one can't.
const ANSWER_LIMIT: Duration = Duration::from_secs(1);
/// What the page's own `copy` or `cut` listener may take. Short, as the user
/// goes on to copy other things.
const LISTENER_LIMIT: Duration = Duration::from_secs(1);
/// For an answer that was sent in time to arrive.
const ANSWER_ON_ITS_WAY: Duration = Duration::from_millis(500);
/// Steps and input that wait behind a step; what comes after is dropped.
const HELD_LIMIT: usize = 256;
/// What a page may put on the clipboard, in the units JavaScript counts.
const COPY_LIMIT: usize = 16 * 1024 * 1024;
/// Closed roots inside one another that are looked through.
const NESTED_ROOTS: usize = 32;
/// The page's objects held while finding the focus.
const OBJECTS: &str = "zode-focus";

const TOO_LONG: &str = "The page took too long, so nothing was copied or cut.";
const TOO_LARGE: &str = "Too much is selected to copy. Nothing was taken from the page.";
/// A page that does its own cutting may have removed the text already.
const SLOW_CUT: &str = "The page was slow to cut. If text is missing from it, undo there.";
const UNSURE: &str =
    "The page changed meanwhile, so nothing was copied. If text is missing from it, undo there.";

type Step = Pin<Box<dyn Future<Output = ()> + Send>>;

enum Held {
    Input(&'static str, Value),
    Step(Step),
}

pub(crate) struct Turns {
    /// `Some` while a step runs: what came after it.
    held: Option<VecDeque<Held>>,
    /// The answer to the last input sent, which comes once the page handled it.
    last_input: Option<oneshot::Receiver<Result<Value>>>,
    /// What the newest copy that has not answered takes, for a paste after it.
    copying: Option<Arc<OnceLock<String>>>,
    /// When what is held has waited long enough.
    until: Instant,
}

impl Default for Turns {
    fn default() -> Self {
        Self {
            held: None,
            last_input: None,
            copying: None,
            until: Instant::now(),
        }
    }
}

/// What came of looking for the focus and handing it something.
enum Focus {
    Answered(Value),
    /// Something did not answer in time; `handed` when it was the element that
    /// had been given it.
    Late {
        handed: bool,
    },
    /// A call failed, or what had the focus could not be told.
    Unknown,
    /// Every frame answered and none has the focus.
    Elsewhere {
        page_answered: bool,
    },
}

fn object_of(answer: &Value) -> Option<String> {
    Some(answer["result"]["objectId"].as_str()?.to_string())
}

impl PageState {
    /// Sends input, after any paste, copy or cut still going on.
    pub(crate) fn input(&self, method: &'static str, params: Value) {
        let mut turns = lock(&self.turns);
        let turns = &mut *turns;
        match &mut turns.held {
            Some(held) => {
                if held.len() < HELD_LIMIT {
                    held.push_back(Held::Input(method, params));
                }
            }
            None => turns.last_input = Some(self.send_input(method, params)),
        }
    }

    fn send_input(&self, method: &str, params: Value) -> oneshot::Receiver<Result<Value>> {
        self.connection.request(Some(&self.session), method, params)
    }

    /// What waits was for a document or a page that is no more.
    pub(crate) fn drop_held(&self) {
        let mut turns = lock(&self.turns);
        if let Some(held) = &mut turns.held {
            held.clear();
        }
        turns.copying = None;
    }

    fn take_turn(self: &Arc<Self>, step: Step) {
        let mut turns = lock(&self.turns);
        if let Some(held) = &mut turns.held {
            if held.len() < HELD_LIMIT {
                held.push_back(Held::Step(step));
            }
            return;
        }
        turns.held = Some(VecDeque::new());
        turns.until = Instant::now() + QUEUE_LIMIT;
        drop(turns);
        let page = self.clone();
        let thread = std::thread::Builder::new()
            .name("headless-browser-clipboard".into())
            .spawn(move || page.run_turns(step));
        if let Err(error) = thread {
            log::error!("headless browser: couldn't start a thread: {error}");
            lock(&self.turns).held = None;
        }
    }

    fn time_left(&self) -> Duration {
        lock(&self.turns)
            .until
            .saturating_duration_since(Instant::now())
    }

    /// Runs the step, then sends what waited for it, up to the next step.
    fn run_turns(&self, mut step: Step) {
        loop {
            let before = lock(&self.turns).last_input.take();
            block_on(async {
                if let Some(before) = before {
                    within(ANSWER_LIMIT.min(self.time_left()), before).await;
                }
                step.await;
            });
            let mut turns = lock(&self.turns);
            let turns = &mut *turns;
            loop {
                match turns.held.as_mut().and_then(VecDeque::pop_front) {
                    Some(Held::Input(method, params)) => {
                        turns.last_input = Some(self.send_input(method, params));
                    }
                    Some(Held::Step(next)) => {
                        step = next;
                        break;
                    }
                    None => {
                        turns.held = None;
                        return;
                    }
                }
            }
        }
    }

    /// Whether the page still shows the document it did.
    fn still_shows(&self, document: &str) -> bool {
        let data = lock(&self.data);
        data.signals.is_some() && data.document == document
    }

    /// `key` is the key that asked for this, if one did.
    pub(crate) fn paste(self: &Arc<Self>, text: String, key: Option<String>) {
        let page = self.clone();
        let document = lock(&self.data).document.clone();
        let frames = lock(&self.data).helper_contexts();
        let copying = lock(&self.turns).copying.clone();
        self.take_turn(Box::pin(async move {
            // What was cut a moment ago is what is to be pasted.
            let text = copying
                .and_then(|copied| copied.get().cloned())
                .unwrap_or(text);
            let function = "function(element, paste) { return zodePaste(element, paste) }";
            let argument = json!({"text": text, "key": key});
            let limit = page.time_left();
            let focus = within(limit, page.on_focused(function, argument, limit, &document)).await;
            // Typed where the keys go, when that is in a frame nothing of the
            // editor's runs in and the page is still the one asked for.
            if matches!(
                focus,
                Some(Focus::Elsewhere {
                    page_answered: true
                })
            ) && page.still_shows(&document)
                && lock(&page.data).still_has(&frames)
            {
                let typed = page.send_input("Input.insertText", json!({"text": text}));
                if let Some(Ok(Err(error))) = within(page.time_left(), typed).await {
                    log::warn!("headless browser: {error:#}");
                }
            }
        }));
    }

    pub(crate) fn copy(
        self: &Arc<Self>,
        cut: bool,
        key: Option<String>,
    ) -> oneshot::Receiver<Result<Option<String>>> {
        let (sender, receiver) = oneshot::channel();
        let page = self.clone();
        let document = lock(&self.data).document.clone();
        let taken = Arc::new(OnceLock::new());
        let earlier = lock(&self.turns).copying.replace(taken.clone());
        self.take_turn(Box::pin(async move {
            let result = page.take(cut, key, &document).await;
            let text = match &result {
                Ok(Some(text)) => Some(text.clone()),
                _ => earlier.and_then(|earlier| earlier.get().cloned()),
            };
            if let Some(text) = text {
                // Only this step fills it.
                taken.set(text).ok();
            }
            {
                let mut turns = lock(&page.turns);
                if turns
                    .copying
                    .as_ref()
                    .is_some_and(|newest| Arc::ptr_eq(newest, &taken))
                {
                    turns.copying = None;
                }
            }
            sender.send(result).ok();
        }));
        receiver
    }

    async fn take(&self, cut: bool, key: Option<String>, document: &str) -> Result<Option<String>> {
        let time_left = self.time_left();
        // A cut is waited for longer: a page that does its own cutting has
        // removed the text by the time it answers.
        let most_waited = time_left.saturating_sub(ANSWER_ON_ITS_WAY);
        let waited = if cut {
            most_waited
        } else {
            LISTENER_LIMIT.min(most_waited)
        };
        let until = SystemTime::now()
            .checked_add(waited)
            .and_then(|until| until.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |until| until.as_millis() as u64);
        let function = "function(element, copy) { return zodeCopy(element, copy) }";
        let argument = json!({
            "cut": cut,
            "key": key,
            "until": until,
            "listener": LISTENER_LIMIT.as_millis() as u64,
            "most": COPY_LIMIT,
        });
        let limit = waited + ANSWER_ON_ITS_WAY;
        let focus = within(
            time_left,
            self.on_focused(function, argument, limit, document),
        )
        .await;
        let slow = if cut { SLOW_CUT } else { TOO_LONG };
        let mut answer = match focus {
            Some(Focus::Answered(answer)) => answer,
            Some(Focus::Elsewhere { .. }) => return Ok(None),
            Some(Focus::Unknown) => return Err(anyhow!(UNSURE)),
            Some(Focus::Late { handed: false }) => return Err(anyhow!(TOO_LONG)),
            Some(Focus::Late { handed: true }) | None => return Err(anyhow!(slow)),
        };
        if answer["late"] == true {
            return Err(anyhow!(slow));
        }
        if answer["large"] == true {
            return Err(anyhow!(TOO_LARGE));
        }
        Ok(match answer["text"].take() {
            Value::String(text) if !text.is_empty() => Some(text),
            _ => None,
        })
    }

    /// Calls `function` with the element that has the focus and `argument`, in
    /// whichever frame takes them, which has `limit` to answer.
    async fn on_focused(
        &self,
        function: &str,
        argument: Value,
        limit: Duration,
        document: &str,
    ) -> Focus {
        let (contexts, page_context) = {
            let data = lock(&self.data);
            (data.helper_contexts(), data.page_helper())
        };
        let mut sessions: Vec<String> = Vec::new();
        let mut asked: FuturesUnordered<_> = contexts
            .into_iter()
            .map(|(session, context)| {
                let element = self.connection.request(
                    Some(&session),
                    "Runtime.evaluate",
                    json!({
                        "expression": "globalThis.zodeFocused?.()",
                        "contextId": context,
                        "objectGroup": OBJECTS,
                    }),
                );
                sessions.push(session.clone());
                async move { (session, context, element.await) }
            })
            .collect();
        let until = Instant::now() + ANSWER_LIMIT;
        let mut focus = None;
        let mut unknown = false;
        let mut late = false;
        let mut page_answered = false;
        // The first to take it ends the search; no other frame has the focus.
        while focus.is_none() {
            let left = until.saturating_duration_since(Instant::now());
            let answered = within(left, asked.next()).await;
            late = answered.is_none();
            let Some(Some((session, context, element))) = answered else {
                break;
            };
            let Ok(Ok(element)) = element else {
                unknown = true;
                continue;
            };
            page_answered |= session == self.session && Some(context) == page_context;
            let Some(element) = object_of(&element) else {
                continue;
            };
            match self.look_into(&session, context, element).await {
                Some(element) if self.still_shows(document) => {
                    focus = self
                        .hand(&session, context, element, function, &argument, limit)
                        .await;
                }
                _ => unknown = true,
            }
        }
        sessions.sort_unstable();
        sessions.dedup();
        for session in sessions {
            self.connection.notify(
                Some(&session),
                "Runtime.releaseObjectGroup",
                json!({"objectGroup": OBJECTS}),
            );
        }
        focus.unwrap_or(if late {
            Focus::Late { handed: false }
        } else if unknown {
            Focus::Unknown
        } else {
            Focus::Elsewhere { page_answered }
        })
    }

    /// Looks into closed roots, which no script of the page can but the browser
    /// can, so that what is handed over goes to the element itself. `None` when
    /// one could not be looked into.
    async fn look_into(&self, session: &str, context: i64, mut element: String) -> Option<String> {
        let session = Some(session);
        for depth in 0..=NESTED_ROOTS {
            let node = self
                .connection
                .call(
                    session,
                    "DOM.describeNode",
                    json!({"objectId": element, "depth": 1, "pierce": true}),
                )
                .await
                .ok()?;
            let closed = node["node"]["shadowRoots"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|root| root["shadowRootType"] == "closed");
            let Some(root) = closed else {
                return Some(element);
            };
            if depth == NESTED_ROOTS {
                return None;
            }
            let root = self
                .connection
                .call(
                    session,
                    "DOM.resolveNode",
                    json!({
                        "backendNodeId": root["backendNodeId"],
                        "executionContextId": context,
                        "objectGroup": OBJECTS,
                    }),
                )
                .await
                .ok()?;
            let inner = self
                .connection
                .call(
                    session,
                    "Runtime.callFunctionOn",
                    json!({
                        "functionDeclaration": "function(root) { return zodeWithin(root) }",
                        "executionContextId": context,
                        "arguments": [{"objectId": root["object"]["objectId"]}],
                        "objectGroup": OBJECTS,
                    }),
                )
                .await
                .ok()?;
            if inner.get("exceptionDetails").is_some() {
                return None;
            }
            match object_of(&inner) {
                Some(inner) => element = inner,
                // Nothing in the root is focused: the element itself is.
                None => return Some(element),
            }
        }
        None
    }

    /// `None` when `element` does not hold the focus after all.
    async fn hand(
        &self,
        session: &str,
        context: i64,
        element: String,
        function: &str,
        argument: &Value,
        limit: Duration,
    ) -> Option<Focus> {
        let call = self.connection.call(
            Some(session),
            "Runtime.callFunctionOn",
            json!({
                "functionDeclaration": function,
                "executionContextId": context,
                "arguments": [{"objectId": element}, {"value": argument}],
                "returnByValue": true,
            }),
        );
        let Some(answer) = within(limit, call).await else {
            return Some(Focus::Late { handed: true });
        };
        let mut answer = match answer {
            Ok(answer) if answer.get("exceptionDetails").is_none() => answer,
            _ => return Some(Focus::Unknown),
        };
        match answer["result"]["value"].take() {
            Value::Null => None,
            value => Some(Focus::Answered(value)),
        }
    }
}
