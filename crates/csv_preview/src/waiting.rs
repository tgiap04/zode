//! What the table is asked for while it is behind a file too large to parse on the UI thread. It
//! waits for the parse, and is then done in the order it was asked for.

use std::{
    cell::RefCell,
    collections::VecDeque,
    future::poll_fn,
    mem,
    rc::Rc,
    task::{Poll, Waker},
};

use anyhow::Result;
use gpui::{App, AppContext as _, AsyncWindowContext, Context, EntityId, Task, WeakEntity, Window};
use workspace::item::ItemEvent;

use crate::{
    CsvPreviewView,
    delimiter::Delimiter,
    editing::{TextEdit, first_that_keeps_delimiter},
    history::HistoryStep,
    parser::off_ui_thread,
    table_writes::{Attempt, OwnWrite, TableChange, WriteEffect, WriteFailure},
    targets::RecordTarget,
    types::AnyColumn,
};

/// How often in a row the file may have changed again by the time it is parsed before what waits
/// for it is given up. Without an end, a file that something keeps writing to would hold a value
/// the user typed, and every save, for as long as that goes on.
pub(crate) const MAX_OVERTAKEN: usize = 10;

pub(crate) enum WaitingAction {
    Change(TableChange),
    Step(HistoryStep),
    PickDelimiter(Option<Delimiter>),
    Save(SaveTurn),
}

#[derive(Default)]
pub(crate) struct Waiting {
    actions: VecDeque<WaitingAction>,
    /// Parses the file and does what waits; there while anything does.
    task: Option<Task<()>>,
    overtaken: usize,
    /// Why a change that waited was not made: a save asked for meanwhile must not go ahead.
    refused: Option<WriteFailure>,
    /// Which of the changes that waited were made, as the undo history would have them, so that
    /// an undo meant for a refused one does not take back the change before it.
    made: Vec<bool>,
    undone: Vec<bool>,
}

impl Waiting {
    pub(crate) fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    pub(crate) fn is_running(&self) -> bool {
        self.task.is_some()
    }

    /// The changes to rows, columns and cells, and `None` for all else, the latest first.
    pub(crate) fn latest_changes(&self) -> impl Iterator<Item = Option<&TableChange>> {
        self.actions.iter().rev().filter_map(|action| match action {
            WaitingAction::Change(change) => Some(Some(change)),
            WaitingAction::Step(_) | WaitingAction::PickDelimiter(_) => Some(None),
            WaitingAction::Save(_) => None,
        })
    }

    fn changes_mut(&mut self) -> impl Iterator<Item = &mut TableChange> {
        self.actions.iter_mut().filter_map(|action| match action {
            WaitingAction::Change(change) => Some(change),
            _ => None,
        })
    }

    fn note_change(&mut self, is_made: bool) {
        self.made.push(is_made);
        self.undone.clear();
    }

    /// Whether the step is over a change that is in the buffer's history.
    fn has_step_to_take(&mut self, step: HistoryStep) -> bool {
        let (from, to) = match step {
            HistoryStep::Undo => (&mut self.made, &mut self.undone),
            HistoryStep::Redo => (&mut self.undone, &mut self.made),
        };
        // With none left, the step goes to what was done before anything waited.
        let Some(is_made) = from.pop() else {
            return true;
        };
        to.push(is_made);
        is_made
    }
}

/// The place of a save in the line. It is told why a change before it was refused, if one was.
#[derive(Clone, Default)]
pub(crate) struct SaveTurn(Rc<RefCell<SaveTurnState>>);

#[derive(Default)]
struct SaveTurnState {
    outcome: Option<Option<WriteFailure>>,
    waker: Option<Waker>,
}

impl SaveTurn {
    fn has_come(&self, refused: Option<WriteFailure>) {
        let waker = {
            let mut state = self.0.borrow_mut();
            state.outcome = Some(refused);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) async fn wait(self) -> Option<WriteFailure> {
        poll_fn(|context| {
            let mut state = self.0.borrow_mut();
            match state.outcome {
                Some(refused) => Poll::Ready(refused),
                None => {
                    state.waker = Some(context.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }
}

enum NextStep {
    CatchUp,
    Check(Task<Option<Vec<TextEdit>>>, WriteEffect),
    Finished,
}

/// A record the user pointed at and that is still to be acted on, with the column if there is one.
struct HeldTarget<'a> {
    record: &'a mut RecordTarget,
    column: Option<&'a mut AnyColumn>,
    /// Whether it is of no use without its column.
    needs_column: bool,
}

/// Where such a record is in what the table shows.
pub(crate) type HeldPlace = Option<(usize, Option<AnyColumn>)>;

impl CsvPreviewView {
    /// Has `action` done once all that waits before it was, with the table up to date.
    pub(crate) fn wait_with(
        &mut self,
        action: WaitingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.waiting.actions.push_back(action);
        if self.waiting.task.is_none() {
            self.waiting.task = Some(cx.spawn_in(window, async move |view, cx| {
                let Err(error) = Self::act_on_waiting(&view, cx).await else {
                    return;
                };
                log::debug!("What waited for the table was given up: {error:#}");
                // The window is gone; a table that is gone too has said so by itself.
                if let Some(view) = view.upgrade() {
                    view.update(cx, |view, cx| {
                        view.give_up_waiting(WriteFailure::TableClosed, cx);
                    });
                }
            }));
        }
        // What waits counts as unsaved.
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    async fn act_on_waiting(view: &WeakEntity<Self>, cx: &mut AsyncWindowContext) -> Result<()> {
        loop {
            let parse = view.update(cx, |view, cx| {
                let running = view.parsing_task.take();
                running.unwrap_or_else(|| view.parse_csv_in_background(false, cx))
            })?;
            parse.await?;
            match view.update_in(cx, Self::act_on_next)? {
                NextStep::CatchUp => {}
                NextStep::Check(checked, effect) => {
                    let edits = checked.await;
                    let is_running = view.update_in(cx, |view, window, cx| {
                        view.finish_checked(edits, effect, window, cx);
                        view.waiting.is_running()
                    })?;
                    // Given up, which leaves the parsing to the table.
                    if !is_running {
                        return Ok(());
                    }
                }
                NextStep::Finished => return Ok(()),
            }
        }
    }

    fn act_on_next(&mut self, window: &mut Window, cx: &mut Context<Self>) -> NextStep {
        while let Some(action) = self.waiting.actions.pop_front() {
            match action {
                WaitingAction::Step(step) => {
                    if self.waiting.has_step_to_take(step) {
                        self.take_history_step(step, window, cx);
                    }
                }
                WaitingAction::PickDelimiter(delimiter) => self.split_by(delimiter, cx),
                WaitingAction::Save(turn) => turn.has_come(self.waiting.refused),
                WaitingAction::Change(change) => {
                    if self.is_behind(cx) {
                        self.waiting
                            .actions
                            .push_front(WaitingAction::Change(change));
                        return NextStep::CatchUp;
                    }
                    let attempt = self.attempt(&change, window, cx);
                    if let Ok(Attempt::NeedsCheck(check)) = attempt {
                        self.waiting
                            .actions
                            .push_front(WaitingAction::Change(change));
                        let effect = check.effect;
                        let checked = cx.background_spawn(async move {
                            off_ui_thread(|| {
                                first_that_keeps_delimiter(
                                    &check.source.text(),
                                    check.candidates,
                                    check.delimiter,
                                    check.extension.as_deref(),
                                )
                            })
                        });
                        return NextStep::Check(checked, effect);
                    }
                    self.waiting.overtaken = 0;
                    match attempt {
                        Ok(Attempt::Made) => self.waiting.note_change(true),
                        Ok(_) => {}
                        Err(failure) => self.refuse_waiting_change(change, failure, cx),
                    }
                }
            }
        }
        self.stop_waiting(cx);
        NextStep::Finished
    }

    /// Makes the first change in the line, now that it is known which edits keep the delimiter.
    fn finish_checked(
        &mut self,
        edits: Option<Vec<TextEdit>>,
        effect: WriteEffect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_behind(cx) {
            self.note_overtaken(cx);
            return;
        }
        let Some(WaitingAction::Change(change)) = self.waiting.actions.pop_front() else {
            return;
        };
        self.waiting.overtaken = 0;
        let edits = self
            .require_writable(cx)
            .and_then(|()| edits.ok_or(WriteFailure::DelimiterWouldChange));
        match edits {
            Ok(edits) => {
                self.make_change(edits, effect, window, cx);
                self.waiting.note_change(true);
            }
            Err(failure) => self.refuse_waiting_change(change, failure, cx),
        }
    }

    fn refuse_waiting_change(
        &mut self,
        change: TableChange,
        failure: WriteFailure,
        cx: &mut Context<Self>,
    ) {
        self.waiting.refused = Some(failure);
        self.waiting.note_change(false);
        self.report_unwritten(failure, change.into_typed_value(), cx);
    }

    /// Called when the file had changed again by the time it was parsed.
    pub(crate) fn note_overtaken(&mut self, cx: &mut Context<Self>) {
        self.waiting.overtaken += 1;
        if self.waiting.overtaken >= MAX_OVERTAKEN {
            self.give_up_waiting(WriteFailure::KeepsChanging, cx);
        }
    }

    /// Reports all that waits as not done.
    pub(crate) fn give_up_waiting(&mut self, failure: WriteFailure, cx: &mut Context<Self>) {
        if self.waiting.is_running() {
            self.report_given_up(failure, cx.entity_id(), cx);
            self.stop_waiting(cx);
        }
    }

    /// [`Self::give_up_waiting`] for a table that is about to be gone.
    pub(crate) fn report_given_up(&mut self, failure: WriteFailure, view: EntityId, cx: &mut App) {
        let refused = self.waiting.refused.unwrap_or(failure);
        for action in mem::take(&mut self.waiting.actions) {
            let typed = match action {
                WaitingAction::Save(turn) => {
                    turn.has_come(Some(refused));
                    continue;
                }
                WaitingAction::Change(change) => change.into_typed_value(),
                WaitingAction::Step(_) | WaitingAction::PickDelimiter(_) => None,
            };
            self.show_unwritten(failure, typed, view, cx);
        }
    }

    /// Leaves the parsing to the task that does it while nothing waits.
    fn stop_waiting(&mut self, cx: &mut Context<Self>) {
        self.waiting = Waiting::default();
        self.parse_own_change(cx);
        cx.emit(ItemEvent::UpdateTab);
        cx.notify();
    }

    fn for_each_held_target(&mut self, mut act: impl FnMut(&Self, HeldTarget<'_>)) {
        let mut waiting = mem::take(&mut self.waiting);
        for change in waiting.changes_mut() {
            let needs_column = change.needs_column();
            let (record, column) = change.target_mut();
            act(
                self,
                HeldTarget {
                    record,
                    column,
                    needs_column,
                },
            );
        }
        self.waiting = waiting;

        if let Some(mut cell_editor) = self.cell_editor.take() {
            let target = &mut cell_editor.target;
            act(
                self,
                HeldTarget {
                    record: &mut target.record,
                    column: Some(&mut target.column),
                    needs_column: true,
                },
            );
            self.cell_editor = Some(cell_editor);
        }
        if let Some(mut context_menu) = self.context_menu.take() {
            act(
                self,
                HeldTarget {
                    record: &mut context_menu.target,
                    column: context_menu.column.as_mut(),
                    needs_column: true,
                },
            );
            self.context_menu = Some(context_menu);
        }
    }

    /// Taken while the table still shows what the targets were made on. One that no longer reads
    /// as it did has no place, and is left to be refused.
    pub(crate) fn held_places(&mut self) -> Vec<HeldPlace> {
        let mut places = Vec::new();
        self.for_each_held_target(|view, held| {
            places.push(view.find_record(held.record).ok().and_then(|record_index| {
                let column = held.column.map(|column| *column);
                if column.is_some() && held.needs_column {
                    view.require_same_columns(held.record).ok()?;
                }
                Some((record_index, column))
            }));
        });
        places
    }

    /// Takes the targets along with what the table itself wrote.
    pub(crate) fn move_held_targets(&mut self, places: Vec<HeldPlace>, own_write: &OwnWrite) {
        let mut places = places.into_iter();
        self.for_each_held_target(|view, held| {
            let Some((record_index, column)) = places.next().flatten() else {
                return;
            };
            let moved_column = column.and_then(|column| own_write.moved_column(column));
            if column.is_some() && moved_column.is_none() && held.needs_column {
                return;
            }
            let moved = own_write.moved_record(record_index);
            if let Some(target) = moved.and_then(|record_index| view.remember_record(record_index))
            {
                *held.record = target;
                if let Some((column, moved_column)) = held.column.zip(moved_column) {
                    *column = moved_column;
                }
            }
        });
    }

    /// Takes the targets along with a step through the history, which does not say what it moved,
    /// as far as they can be told from any other.
    pub(crate) fn recognize_held_targets(&mut self) {
        self.for_each_held_target(|view, held| {
            if held.column.is_some() && view.require_same_columns(held.record).is_err() {
                return;
            }
            let recognized = view.recognize_record(held.record);
            if let Some(target) =
                recognized.and_then(|record_index| view.remember_record(record_index))
            {
                *held.record = target;
            }
        });
    }
}
