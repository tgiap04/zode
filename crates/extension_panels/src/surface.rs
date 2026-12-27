//! One place an extension draws: a panel in one window, or one file view.
//!
//! The extension is called for one thing at a time and in order. A call that
//! fails or takes too long ends what is shown, with a way to start over; it
//! never blocks anything outside this surface.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use extension::{PanelElement, PanelEvent, PanelPart, PanelTree};
use futures::FutureExt as _;
use gpui::{
    AppContext as _, AsyncWindowContext, Context, Entity, ScrollHandle, Subscription, Task,
    WeakEntity, Window,
};
use language::Buffer;
use project::Project;
use ui::SharedString;
use ui_input::{ErasedEditorEvent, InputField};

use crate::clean_text::{clean_line, clean_text};
use crate::drawn::{Documents, Drawing, DrawnElement};
use crate::registry::{Registry, RegistryEvent};
use crate::storage::{ProjectStorage, project_keys};

/// At most twenty calls a second, however fast events come.
pub(crate) const MIN_CALL_INTERVAL: Duration = Duration::from_millis(50);
/// How often an extension may have itself redrawn without the user doing
/// anything.
pub(crate) const MIN_REDRAW_INTERVAL: Duration = Duration::from_millis(500);
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// When a call is worth telling the user about.
const SLOW_CALL: Duration = Duration::from_secs(1);
pub(crate) const MAX_WAITING_EVENTS: usize = 64;
/// The most a text field sends to the extension.
pub(crate) const MAX_FIELD_BYTES: usize = 16 * 1024;
/// The largest file an extension is asked to draw.
pub(crate) const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_ERROR_CHARACTERS: usize = 1_000;

pub(crate) enum Source {
    Panel,
    /// The extension gets the text of this buffer, and nothing that would let
    /// it find the file or another one.
    File(Entity<Buffer>),
}

pub(crate) enum View {
    /// Nothing was drawn yet.
    Waiting,
    Drawn(DrawnElement),
    Failed(SharedString),
}

#[derive(Debug, Clone, PartialEq)]
enum Call {
    Draw,
    Event(PanelEvent),
}

pub(crate) struct Field {
    pub input: Entity<InputField>,
    /// The value in the last tree, to tell a value the extension changed from
    /// one it merely repeats.
    drawn_value: String,
    drawn_placeholder: String,
    /// What the input held when it was last set or read, to tell typing from
    /// our own changes.
    known_text: String,
    _subscription: Subscription,
}

pub(crate) struct Surface {
    project: WeakEntity<Project>,
    registry: Entity<Registry>,
    extension_id: Arc<str>,
    id: Arc<str>,
    source: Source,
    pub(crate) view: View,
    /// A new tree is wanted the next time this is on screen.
    stale: bool,
    calls: VecDeque<Call>,
    runner: Option<Task<()>>,
    last_call: Option<Instant>,
    last_redraw: Option<Instant>,
    redraw_timer: Option<(Instant, Task<()>)>,
    pub(crate) is_slow: bool,
    pub(crate) ignored_events: bool,
    pub(crate) fields: HashMap<String, Field>,
    /// Checkboxes shown as the user left them until the extension answers.
    pub(crate) toggled: HashMap<String, bool>,
    documents: Documents,
    pub(crate) scroll_handle: ScrollHandle,
    /// What the last call used. Held so that what could not be written then is
    /// still there to be written later.
    storage: Option<Arc<ProjectStorage>>,
    _subscriptions: [Subscription; 2],
}

struct StartedCall {
    call: Call,
    storage: Arc<ProjectStorage>,
    answer: Task<Result<PanelTree>>,
}

impl Surface {
    pub(crate) fn new(
        project: WeakEntity<Project>,
        extension_id: Arc<str>,
        id: Arc<str>,
        source: Source,
        cx: &mut Context<Self>,
    ) -> Self {
        let registry = Registry::global(cx);
        let subscription = cx.subscribe(&registry, |this, _, event, cx| match event {
            RegistryEvent::Changed(extension_id) if *extension_id == this.extension_id => {
                this.reload(cx)
            }
            RegistryEvent::RedrawRequested {
                extension_id,
                id,
                after,
            } if *extension_id == this.extension_id && *id == this.id => {
                this.redraw_after(*after, cx)
            }
            _ => {}
        });
        let released = cx.on_release(|this, cx| {
            if let Some(storage) = &this.storage {
                storage.save(cx);
            }
        });
        Self {
            project,
            registry,
            extension_id,
            id,
            source,
            view: View::Waiting,
            stale: true,
            calls: VecDeque::new(),
            runner: None,
            last_call: None,
            last_redraw: None,
            redraw_timer: None,
            is_slow: false,
            ignored_events: false,
            fields: HashMap::default(),
            toggled: HashMap::default(),
            documents: Documents::default(),
            scroll_handle: ScrollHandle::new(),
            storage: None,
            _subscriptions: [subscription, released],
        }
    }

    /// Starts over, giving up on a call that still runs.
    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.runner = None;
        self.calls.clear();
        self.redraw_timer = None;
        self.is_slow = false;
        self.ignored_events = false;
        self.fields.clear();
        self.toggled.clear();
        self.view = View::Waiting;
        self.stale = true;
        cx.notify();
    }

    /// What the Refresh button does.
    pub(crate) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.view {
            View::Failed(_) => self.reload(cx),
            _ => self.send(PanelEvent::Refresh, window, cx),
        }
    }

    /// Asks for a new tree when this is next on screen: right away if it is.
    pub(crate) fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.stale = true;
        cx.notify();
    }

    /// Called while drawing, which only happens to what is on screen. That is
    /// what keeps a hidden panel from being drawn over and over for nobody.
    pub(crate) fn draw_if_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.stale || matches!(self.view, View::Failed(_)) {
            return;
        }
        self.stale = false;
        self.last_redraw = Some(cx.background_executor().now());
        if !self.calls.contains(&Call::Draw) {
            self.calls.push_back(Call::Draw);
        }
        self.run(window, cx);
    }

    fn redraw_after(&mut self, after: Duration, cx: &mut Context<Self>) {
        if matches!(self.view, View::Failed(_)) {
            return;
        }
        let now = cx.background_executor().now();
        let earliest = self
            .last_redraw
            .map_or(now, |last| last + MIN_REDRAW_INTERVAL);
        let at = (now + after).max(earliest);
        if self
            .redraw_timer
            .as_ref()
            .is_some_and(|(waiting, _)| *waiting <= at)
        {
            return;
        }
        let timer = cx.background_executor().timer(at - now);
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                this.redraw_timer = None;
                this.mark_stale(cx);
            })
            .ok();
        });
        self.redraw_timer = Some((at, task));
    }

    pub(crate) fn send(&mut self, event: PanelEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.view, View::Drawn(_)) {
            return;
        }
        // Only the text a field ends up with matters, as long as nothing else
        // happened in between.
        if let PanelEvent::Changed { id, value } = &event
            && let Some(Call::Event(PanelEvent::Changed {
                id: waiting_id,
                value: waiting_value,
            })) = self.calls.back_mut()
            && waiting_id == id
        {
            waiting_value.clone_from(value);
            return;
        }
        if self.calls.len() >= MAX_WAITING_EVENTS {
            self.ignored_events = true;
            cx.notify();
            return;
        }
        self.calls.push_back(Call::Event(event));
        self.run(window, cx);
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.runner.is_some() || self.calls.is_empty() {
            return;
        }
        self.runner = Some(cx.spawn_in(window, async move |this, cx| {
            // An error means the surface or its window is gone.
            while let Ok(true) = Self::run_next(&this, cx).await {}
        }));
    }

    /// Whether to go on with the next call.
    async fn run_next(this: &WeakEntity<Self>, cx: &mut AsyncWindowContext) -> Result<bool> {
        let wait = this.update(cx, |this, cx| {
            this.last_call.map_or(Duration::ZERO, |last| {
                let passed = cx
                    .background_executor()
                    .now()
                    .saturating_duration_since(last);
                MIN_CALL_INTERVAL.saturating_sub(passed)
            })
        })?;
        if !wait.is_zero() {
            cx.background_executor().timer(wait).await;
        }

        let Some(started) = this.update(cx, |this, cx| {
            let Some(call) = this.calls.pop_front() else {
                this.runner = None;
                return None;
            };
            this.last_call = Some(cx.background_executor().now());
            Some(this.start(call, cx))
        })?
        else {
            return Ok(false);
        };
        let StartedCall {
            call,
            storage,
            answer,
        } = match started {
            Ok(started) => started,
            Err(error) => {
                this.update(cx, |this, cx| this.fail(&error, cx))?;
                return Ok(false);
            }
        };

        let mut answer = answer.fuse();
        let mut slow = cx.background_executor().timer(SLOW_CALL).fuse();
        let mut timeout = cx.background_executor().timer(CALL_TIMEOUT).fuse();
        let result = loop {
            futures::select_biased! {
                result = answer => break result,
                _ = timeout => break Err(anyhow!(
                    "It did not answer within {} seconds.",
                    CALL_TIMEOUT.as_secs()
                )),
                _ = slow => this.update(cx, |this, cx| {
                    this.is_slow = true;
                    cx.notify();
                })?,
            }
        };
        // Gives up on the call if it was too slow.
        drop(answer);

        this.update_in(cx, |this, window, cx| {
            storage.save(cx);
            this.is_slow = false;
            match result {
                Ok(tree) => {
                    this.show(&tree, &call, window, cx);
                    true
                }
                Err(error) => {
                    this.fail(&error, cx);
                    false
                }
            }
        })
    }

    fn start(&mut self, call: Call, cx: &mut Context<Self>) -> Result<StartedCall> {
        let extension = self
            .registry
            .read(cx)
            .extension(&self.extension_id)
            .context("The extension is not running.")?;
        let project = self.project.upgrade().context("The project was closed.")?;
        let project_keys = project_keys(&project, cx);
        let storage = self.registry.update(cx, |registry, cx| {
            registry.storage(&self.extension_id, project_keys, cx)
        });
        self.storage = Some(storage.clone());
        let id = self.id.clone();
        let event = match &call {
            Call::Draw => None,
            Call::Event(event) => Some(event.clone()),
        };
        // Apart from the foreground, as checking a tree takes time as well.
        let answer = match &self.source {
            Source::Panel => cx.background_spawn({
                let storage = storage.clone();
                async move { extension.draw_panel(id, event, storage).await }
            }),
            Source::File(buffer) => {
                let buffer = buffer.read(cx);
                anyhow::ensure!(
                    buffer.len() <= MAX_FILE_BYTES,
                    "The file is larger than {} MB. Open it as text instead.",
                    MAX_FILE_BYTES / 1024 / 1024
                );
                let text = buffer.text();
                cx.background_spawn({
                    let storage = storage.clone();
                    async move { extension.draw_file_view(id, text, event, storage).await }
                })
            }
        };
        Ok(StartedCall {
            call,
            storage,
            answer,
        })
    }

    fn fail(&mut self, error: &anyhow::Error, cx: &mut Context<Self>) {
        let message = clean_text(&util::truncate_and_trailoff(
            &format!("{error:#}"),
            MAX_ERROR_CHARACTERS,
        ));
        log::error!(
            "extension {} failed to draw {}: {message}",
            self.extension_id,
            self.id
        );
        self.view = View::Failed(message.into());
        self.calls.clear();
        self.redraw_timer = None;
        self.is_slow = false;
        self.ignored_events = false;
        self.fields.clear();
        self.toggled.clear();
        self.documents = Documents::default();
        // This runs inside the runner, whose last act it is.
        self.runner = None;
        cx.notify();
    }

    fn show(&mut self, tree: &PanelTree, call: &Call, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.project.upgrade() else {
            return;
        };
        self.update_fields(tree.root(), call, window, cx);
        let calls = &self.calls;
        self.toggled.retain(|id, _| {
            calls.iter().any(
                |call| matches!(call, Call::Event(PanelEvent::Toggled { id: waiting, .. }) if waiting == id),
            )
        });
        let mut drawing = Drawing {
            languages: project.read(cx).languages().clone(),
            previous: std::mem::take(&mut self.documents),
            next: Documents::default(),
            part_count: 0,
            cx,
        };
        let element = drawing.element(tree.root());
        self.documents = drawing.next;
        self.view = View::Drawn(element);
        if self.calls.is_empty() {
            self.ignored_events = false;
        }
        cx.notify();
    }

    fn update_fields(
        &mut self,
        root: &PanelElement,
        call: &Call,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut previous = std::mem::take(&mut self.fields);
        let mut waiting = vec![root];
        while let Some(element) = waiting.pop() {
            waiting.extend(&element.children);
            let PanelPart::TextField {
                id,
                value,
                placeholder,
                ..
            } = &element.part
            else {
                continue;
            };
            let mut field = match previous.remove(id) {
                Some(field) => field,
                None => Self::new_field(id.clone(), window, cx),
            };
            if field.drawn_placeholder != *placeholder {
                field.input.read(cx).editor().clone().set_placeholder_text(
                    &clean_line(placeholder),
                    window,
                    cx,
                );
                field.drawn_placeholder.clone_from(placeholder);
            }
            let is_typing = self.calls.iter().any(|call| {
                matches!(
                    call,
                    Call::Event(PanelEvent::Changed { id: waiting, .. }) if waiting == id
                )
            });
            // An extension that repeats a value it was not told to keep must
            // not undo what is being typed. After Enter the field is its own
            // to clear.
            let was_submitted = matches!(
                call,
                Call::Event(PanelEvent::Submitted { id: submitted, .. }) if submitted == id
            );
            let text = clean_line(value);
            if !is_typing
                && (field.drawn_value != *value || was_submitted)
                && field.known_text != text
            {
                let editor = field.input.read(cx).editor().clone();
                field.known_text.clone_from(&text);
                editor.set_text(&text, window, cx);
                editor.move_selection_to_end(window, cx);
            }
            field.drawn_value.clone_from(value);
            self.fields.insert(id.clone(), field);
        }
    }

    fn new_field(id: String, window: &mut Window, cx: &mut Context<Self>) -> Field {
        let input = cx.new(|cx| InputField::new(window, cx, ""));
        let editor = input.read(cx).editor().clone();
        let this = cx.weak_entity();
        let subscription = editor.subscribe(
            Box::new(move |event, window, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    this.update(cx, |this, cx| this.field_edited(&id, window, cx))
                        .ok();
                }
            }),
            window,
            cx,
        );
        Field {
            input,
            drawn_value: String::new(),
            drawn_placeholder: String::new(),
            known_text: String::new(),
            _subscription: subscription,
        }
    }

    fn field_edited(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get_mut(id) else {
            return;
        };
        let text = field.input.read(cx).text(cx);
        if text == field.known_text {
            return;
        }
        field.known_text.clone_from(&text);
        self.send(
            PanelEvent::Changed {
                id: id.to_string(),
                value: shortened(text),
            },
            window,
            cx,
        );
    }

    pub(crate) fn submit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(field) = self.fields.get(id) else {
            return;
        };
        let value = shortened(field.input.read(cx).text(cx));
        self.send(
            PanelEvent::Submitted {
                id: id.to_string(),
                value,
            },
            window,
            cx,
        );
    }

    pub(crate) fn toggle(
        &mut self,
        id: &str,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggled.insert(id.to_string(), checked);
        self.send(
            PanelEvent::Toggled {
                id: id.to_string(),
                checked,
            },
            window,
            cx,
        );
        cx.notify();
    }
}

fn shortened(mut text: String) -> String {
    if text.len() > MAX_FIELD_BYTES {
        let mut end = MAX_FIELD_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}
