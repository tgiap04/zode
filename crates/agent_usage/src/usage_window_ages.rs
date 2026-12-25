//! How old each window on screen is, for numbers that did not all arrive at
//! once: a running session reports some windows and not others.

use chrono::{DateTime, Utc};
use gpui::SharedString;

use crate::{UsageWindow, WindowKind};

struct Aged {
    kind: WindowKind,
    label: Option<SharedString>,
    read_at: DateTime<Utc>,
    /// A report gave it, whatever has failed since.
    from_report: bool,
}

impl Aged {
    fn is(&self, window: &UsageWindow) -> bool {
        self.kind == window.kind && self.label == window.label
    }
}

/// The windows whose age is not that of the source they are in.
#[derive(Default)]
pub(crate) struct WindowAges(Vec<Aged>);

impl WindowAges {
    /// Every window is now as old as its source.
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn restored(&mut self, windows: &[UsageWindow], read_at: &[DateTime<Utc>]) {
        self.0 = windows
            .iter()
            .zip(read_at)
            .map(|(window, read_at)| Aged {
                kind: window.kind,
                label: window.label.clone(),
                read_at: *read_at,
                from_report: false,
            })
            .collect();
    }

    /// A report changed the window of `kind` that covers every model.
    pub(crate) fn reported(&mut self, kind: WindowKind, now: DateTime<Utc>) {
        self.0
            .retain(|aged| aged.kind != kind || aged.label.is_some());
        self.0.push(Aged {
            kind,
            label: None,
            read_at: now,
            from_report: true,
        });
    }

    pub(crate) fn read_at(&self, window: &UsageWindow) -> Option<DateTime<Utc>> {
        self.0
            .iter()
            .find(|aged| aged.is(window))
            .map(|aged| aged.read_at)
    }

    /// Whether `window` holds what a report gave.
    pub(crate) fn from_report(&self, window: &UsageWindow) -> bool {
        self.0
            .iter()
            .any(|aged| aged.from_report && aged.is(window))
    }
}
