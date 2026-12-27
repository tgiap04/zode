//! The browser in a window of its own, floating above other applications, the
//! way the database opens in one.

use crate::browser_view::{BrowserView, BrowserViewEvent};
use crate::media_file::MediaFile;
use browser_data::profiles::ProfileId;
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, Render, TitlebarOptions, Window,
    WindowBounds, WindowKind, WindowOptions, px, size,
};
use i18n::t;
use ui::prelude::*;

/// `AlwaysOnTop` for the reasons `database_ui`'s floating window gives: an
/// ordinary window, so it stays in window cycling and the Window menu, kept
/// above other applications on macOS. The background is read here, before the
/// window opens, since the closure that builds it runs in the new window.
fn window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(1200.), px(800.)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(t("Browser").into()),
            ..Default::default()
        }),
        kind: WindowKind::AlwaysOnTop,
        window_min_size: Some(size(px(480.), px(320.))),
        window_background: cx.theme().window_background_appearance(),
        ..Default::default()
    }
}

/// A pane paints the surface and text colour a tab draws on; a window of its
/// own has to paint them itself.
struct BrowserWindow {
    view: Entity<BrowserView>,
}

impl Render for BrowserWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .text_color(cx.theme().colors().text)
            .bg(cx.theme().colors().editor_background)
            .child(self.view.clone())
    }
}

impl Focusable for BrowserWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view.focus_handle(cx)
    }
}

/// Opens `url` in a new floating window with a page of its own; the tab it
/// came from, if any, stays where it is. `media_file` is that tab's, so that a
/// copy of a remote file outlives the tab while this window shows it.
pub(crate) fn open_in_floating_window(
    url: String,
    zoom: f64,
    profile: ProfileId,
    media_file: Option<Entity<MediaFile>>,
    cx: &mut App,
) {
    let options = window_options(cx);
    let opened = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| {
            let mut view = BrowserView::new(url, zoom, window, cx).in_profile(profile);
            view.in_floating_window = true;
            view.media_file = media_file;
            view
        });
        window
            .subscribe(&view, cx, |_, event, window, _| {
                if matches!(event, BrowserViewEvent::Closed) {
                    window.remove_window();
                }
            })
            .detach();
        let root = cx.new(|_| BrowserWindow { view: view.clone() });
        view.focus_handle(cx).focus(window, cx);
        root
    });
    if let Err(error) = opened {
        log::error!("could not open the browser in a window of its own: {error}");
    }
}
