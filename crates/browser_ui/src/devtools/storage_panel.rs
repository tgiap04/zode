use editor::Editor;
use gpui::{
    ClickEvent, ClipboardItem, Context, Entity, Focusable as _, Render, Subscription, Task,
    WeakEntity, Window, uniform_list,
};
use i18n::{error_text, mark, t, tr, tr_message};
use ui::{ContextMenu, ContextMenuEntry, Tooltip, prelude::*, right_click_menu};

use crate::devtools::devtools_ui::{ROW_HEIGHT, empty_state, search_box, toolbar, toolbar_divider};

use crate::browser_view::BrowserView;
use crate::page_view::PageCookie;

/// More entries than this are not read: a page can hold thousands.
const MAX_ENTRIES: usize = 500;
const MAX_VALUE_CHARS: usize = 4096;
/// The browser's storage quota bounds a read; this bounds what a page that
/// answers for itself can send instead.
const MAX_READ_ANSWER_BYTES: usize = 32 * 1024 * 1024;
const MAX_WRITE_ANSWER_BYTES: usize = 4 * 1024;
const WRITTEN: &str = "ok";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum StorageArea {
    Local,
    Session,
    Cookies,
}

impl StorageArea {
    const ALL: [StorageArea; 3] = [
        StorageArea::Local,
        StorageArea::Session,
        StorageArea::Cookies,
    ];

    fn label(self) -> &'static str {
        match self {
            StorageArea::Local => "Local Storage",
            StorageArea::Session => "Session Storage",
            StorageArea::Cookies => "Cookies",
        }
    }

    fn global(self) -> Option<&'static str> {
        match self {
            StorageArea::Local => Some("localStorage"),
            StorageArea::Session => Some("sessionStorage"),
            StorageArea::Cookies => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entries {
    Loading,
    /// Key, value and whether the value was cut to `MAX_VALUE_CHARS`.
    Pairs(Vec<(String, String, bool)>),
    Cookies(Vec<PageCookie>),
    Failed(SharedString),
}

/// Reads the area as a JSON string of `[[key, value, cut], …]`; throws where
/// the page may not use it (a sandboxed frame, storage turned off).
pub(crate) fn read_script(global: &str) -> String {
    format!(
        "(() => {{ const s = window.{global}; const out = []; \
         for (let i = 0; i < s.length && i < {MAX_ENTRIES}; i++) {{ const k = String(s.key(i)); \
         const v = String(s.getItem(k)); out.push([k, v.slice(0, {MAX_VALUE_CHARS}), \
         v.length > {MAX_VALUE_CHARS}]); }} return JSON.stringify(out); }})()"
    )
}

/// Keys and values are the page's own text: they go in as JSON string
/// literals, never as code.
pub(crate) fn write_script(global: &str, key: &str, value: Option<&str>) -> Option<String> {
    let key = serde_json::to_string(key).ok()?;
    Some(checked_script(&match value {
        Some(value) => format!(
            "window.{global}.setItem({key}, {})",
            serde_json::to_string(value).ok()?
        ),
        None => format!("window.{global}.removeItem({key})"),
    }))
}

fn clear_script(global: &str) -> String {
    checked_script(&format!("window.{global}.clear()"))
}

/// Answers `"ok"` once `statement` ran, or why it threw: a full quota or a
/// storage the page may not use throws, and a throw alone answers nothing.
fn checked_script(statement: &str) -> String {
    format!(
        "(() => {{ try {{ {statement}; return '{WRITTEN}'; }}          catch (error) {{ return 'error:' + String(error && error.name || error); }} }})()"
    )
}

/// What a write script's answer says of the change.
fn write_result(answer: anyhow::Result<Option<String>>) -> anyhow::Result<()> {
    match answer?.as_deref() {
        Some(WRITTEN) => Ok(()),
        Some(answer) => {
            let reason = answer.strip_prefix("error:").unwrap_or(answer);
            anyhow::bail!(tr_message!("The page refused the change: {reason}", reason))
        }
        None => anyhow::bail!(mark("The page refused the change")),
    }
}

/// An entry as it is found again after the area was read anew: a cookie by
/// its name, domain and path, as two may share a name.
#[derive(Clone, Debug, PartialEq, Eq)]
enum RowKey {
    Pair(String),
    Cookie {
        name: String,
        domain: String,
        path: String,
    },
}

pub(crate) struct StoragePanel {
    tab: WeakEntity<BrowserView>,
    area: StorageArea,
    entries: Entries,
    selected: Option<usize>,
    name: Entity<Editor>,
    value: Entity<Editor>,
    filter: Entity<Editor>,
    /// Why the last change was not made.
    error: Option<SharedString>,
    _load: Task<()>,
    _subscription: Subscription,
}

impl StoragePanel {
    pub(crate) fn new(
        tab: WeakEntity<BrowserView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_translated_placeholder_text(placeholder, window, cx);
                editor
            })
        };
        // Made while the tab is being updated, so the page is asked once that
        // update is over.
        let first_read = cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.reload(cx)).ok();
        });
        let filter = editor(mark("Filter"), window, cx);
        let subscription = cx.subscribe(&filter, |_, _, event: &editor::EditorEvent, cx| {
            if matches!(event, editor::EditorEvent::BufferEdited) {
                cx.notify();
            }
        });
        Self {
            tab,
            area: StorageArea::Local,
            entries: Entries::Loading,
            selected: None,
            name: editor(mark("Key"), window, cx),
            value: editor(mark("Value"), window, cx),
            filter,
            error: None,
            _load: first_read,
            _subscription: subscription,
        }
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &Entries {
        &self.entries
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub(crate) fn show(&mut self, area: StorageArea, cx: &mut Context<Self>) {
        self.area = area;
        self.selected = None;
        self.reload(cx);
    }

    pub(crate) fn reload(&mut self, cx: &mut Context<Self>) {
        self.entries = Entries::Loading;
        cx.notify();
        let Some(tab) = self.tab.upgrade() else {
            self.entries = Entries::Failed(t("The tab is closed").into());
            cx.notify();
            return;
        };
        let area = self.area;
        self._load = match area.global() {
            Some(global) => {
                let answer =
                    tab.read(cx)
                        .run_page_script(&read_script(global), MAX_READ_ANSWER_BYTES, cx);
                cx.spawn(async move |this, cx| {
                    let entries = match answer.await {
                        Err(error) => Entries::Failed(error_text(&error).into()),
                        Ok(None) => Entries::Failed(t("The page may not use this storage").into()),
                        Ok(Some(json)) => {
                            match serde_json::from_str::<Vec<(String, String, bool)>>(&json) {
                                Ok(pairs) => Entries::Pairs(pairs),
                                Err(error) => {
                                    Entries::Failed(tr!("Unreadable answer: {error}", error).into())
                                }
                            }
                        }
                    };
                    this.update(cx, |this, cx| this.loaded(area, entries, cx))
                        .ok();
                })
            }
            None => {
                let cookies = tab.read(cx).page_cookies(cx);
                cx.spawn(async move |this, cx| {
                    let entries = match cookies.await {
                        Ok(cookies) => Entries::Cookies(cookies),
                        Err(error) => Entries::Failed(error_text(&error).into()),
                    };
                    this.update(cx, |this, cx| this.loaded(area, entries, cx))
                        .ok();
                })
            }
        };
    }

    fn loaded(&mut self, area: StorageArea, entries: Entries, cx: &mut Context<Self>) {
        if self.area == area {
            self.entries = entries;
            cx.notify();
        }
    }

    fn row(&self, index: usize) -> Option<(String, String)> {
        match &self.entries {
            Entries::Pairs(pairs) => pairs
                .get(index)
                .map(|(key, value, _)| (key.clone(), value.clone())),
            Entries::Cookies(cookies) => cookies
                .get(index)
                .map(|cookie| (cookie.name.clone(), cookie.value.clone())),
            Entries::Loading | Entries::Failed(_) => None,
        }
    }

    fn row_key(&self, index: usize) -> Option<RowKey> {
        match &self.entries {
            Entries::Pairs(pairs) => pairs
                .get(index)
                .map(|(key, _, _)| RowKey::Pair(key.clone())),
            Entries::Cookies(cookies) => cookies.get(index).map(|cookie| RowKey::Cookie {
                name: cookie.name.clone(),
                domain: cookie.domain.clone(),
                path: cookie.path.clone(),
            }),
            Entries::Loading | Entries::Failed(_) => None,
        }
    }

    fn index_of(&self, area: StorageArea, key: &RowKey) -> Option<usize> {
        if self.area != area {
            return None;
        }
        (0..self.row_count()).find(|index| self.row_key(*index).as_ref() == Some(key))
    }

    fn row_count(&self) -> usize {
        match &self.entries {
            Entries::Pairs(pairs) => pairs.len(),
            Entries::Cookies(cookies) => cookies.len(),
            Entries::Loading | Entries::Failed(_) => 0,
        }
    }

    /// The entries to list: those whose key or value has the filter's text.
    pub(crate) fn shown(&self, cx: &App) -> Vec<usize> {
        let query = self.filter.read(cx).text(cx).to_lowercase();
        (0..self.row_count())
            .filter(|index| {
                query.is_empty()
                    || self.row(*index).is_some_and(|(key, value)| {
                        key.to_lowercase().contains(&query) || value.to_lowercase().contains(&query)
                    })
            })
            .collect()
    }

    /// Selects the entry and puts the cursor in its value, as a double click
    /// on a browser's storage table does.
    pub(crate) fn edit(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.select(index, window, cx);
        window.focus(&self.value.focus_handle(cx), cx);
    }

    /// Empties the form for a new entry.
    pub(crate) fn add_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        self.name
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.value
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        window.focus(&self.name.focus_handle(cx), cx);
        cx.notify();
    }

    fn copy_row(&self, index: usize, part: CopyPart, cx: &mut Context<Self>) {
        let Some((key, value)) = self.row(index) else {
            return;
        };
        let text = match part {
            CopyPart::Key => key,
            CopyPart::Value => value,
            CopyPart::Pair => format!("{key}={value}"),
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    /// Deletes the entry without touching the form.
    pub(crate) fn delete(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        let change = match (&self.entries, self.area.global()) {
            (Entries::Pairs(pairs), Some(global)) => {
                let Some(script) = pairs
                    .get(index)
                    .and_then(|(key, _, _)| write_script(global, key, None))
                else {
                    return;
                };
                let answer = tab
                    .read(cx)
                    .run_page_script(&script, MAX_WRITE_ANSWER_BYTES, cx);
                cx.spawn(async move |_, _| write_result(answer.await))
            }
            (Entries::Cookies(cookies), None) => {
                let Some(cookie) = cookies.get(index).cloned() else {
                    return;
                };
                tab.read(cx).change_page_cookie(cookie, true, cx)
            }
            _ => return,
        };
        self.apply(change, cx);
    }

    /// Deletes every entry of the area: storage at once, cookies one by one.
    pub(crate) fn clear_all(&mut self, cx: &mut Context<Self>) {
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        let change = match (&self.entries, self.area.global()) {
            (_, Some(global)) => {
                let answer =
                    tab.read(cx)
                        .run_page_script(&clear_script(global), MAX_WRITE_ANSWER_BYTES, cx);
                cx.spawn(async move |_, _| write_result(answer.await))
            }
            (Entries::Cookies(cookies), None) => {
                let deletions: Vec<_> = cookies
                    .iter()
                    .map(|cookie| tab.read(cx).change_page_cookie(cookie.clone(), true, cx))
                    .collect();
                cx.spawn(async move |_, _| {
                    for deletion in deletions {
                        deletion.await?;
                    }
                    Ok(())
                })
            }
            _ => return,
        };
        self.apply(change, cx);
    }

    fn click_row(
        &mut self,
        index: usize,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.click_count() >= 2 {
            self.edit(index, window, cx);
        } else {
            self.select(index, window, cx);
        }
    }

    pub(crate) fn row_menu(
        panel: WeakEntity<Self>,
        index: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        // The entry by key, found again when an item is chosen: the area may
        // have been read again meanwhile, moving every entry after a change.
        let Some((area, key)) = panel.upgrade().and_then(|panel| {
            let panel = panel.read(cx);
            Some((panel.area, panel.row_key(index)?))
        }) else {
            return ContextMenu::build(window, cx, |menu, _, _| menu);
        };
        let cookies = area == StorageArea::Cookies;
        let act = move |action: fn(&mut Self, usize, &mut Window, &mut Context<Self>)| {
            let panel = panel.clone();
            let key = key.clone();
            move |window: &mut Window, cx: &mut App| {
                panel
                    .update(cx, |panel, cx| {
                        if let Some(index) = panel.index_of(area, &key) {
                            action(panel, index, window, cx)
                        }
                    })
                    .ok();
            }
        };
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.entry(
                t("Edit Value"),
                None,
                act(|this, index, window, cx| this.edit(index, window, cx)),
            )
            .entry(
                t("Copy Key"),
                None,
                act(|this, index, _, cx| this.copy_row(index, CopyPart::Key, cx)),
            )
            .entry(
                t("Copy Value"),
                None,
                act(|this, index, _, cx| this.copy_row(index, CopyPart::Value, cx)),
            )
            .when(cookies, |menu| {
                menu.entry(
                    t("Copy as name=value"),
                    None,
                    act(|this, index, _, cx| this.copy_row(index, CopyPart::Pair, cx)),
                )
            })
            .separator()
            .item(
                ContextMenuEntry::new(t("Delete"))
                    .handler(act(|this, index, _, cx| this.delete(index, cx))),
            )
            .destructive_entry()
            .separator()
            .entry(
                t("Add New Entry"),
                None,
                act(|this, _, window, cx| this.add_new(window, cx)),
            )
            .entry(t("Read Again"), None, act(|this, _, _, cx| this.reload(cx)))
            .item(
                ContextMenuEntry::new(t("Clear All"))
                    .handler(act(|this, _, _, cx| this.clear_all(cx))),
            )
            .destructive_entry()
        })
    }

    /// Reads the area again once `change` is made, or shows why it failed.
    /// Detached: neither reading again nor the next change may cancel one
    /// half made, such as a Clear All part way through the cookies.
    fn apply(&mut self, change: Task<anyhow::Result<()>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = change.await;
            this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.selected = None;
                    this.error = None;
                    this.reload(cx);
                }
                Err(error) => this.show_error(error_text(&error), cx),
            })
            .ok();
        })
        .detach();
    }

    fn show_error(&mut self, error: String, cx: &mut Context<Self>) {
        let mut error = error;
        crate::devtools::devtools_protocol::cut(&mut error, 512);
        self.error = Some(error.into());
        cx.notify();
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, value)) = self.row(index) else {
            return;
        };
        self.selected = Some(index);
        self.name
            .update(cx, |editor, cx| editor.set_text(name, window, cx));
        self.value
            .update(cx, |editor, cx| editor.set_text(value, window, cx));
        cx.notify();
    }

    /// Whether saving now would store a value that was only read in part.
    fn saves_a_cut_value(&self, cx: &App) -> bool {
        let Entries::Pairs(pairs) = &self.entries else {
            return false;
        };
        let name = self.name.read(cx).text(cx);
        self.selected
            .and_then(|index| pairs.get(index))
            .is_some_and(|(key, _, cut)| *cut && *key == name)
    }

    /// Saves the form's key and value, or deletes the key, then reads the
    /// area again.
    pub(crate) fn write(&mut self, delete: bool, cx: &mut Context<Self>) {
        if !delete && self.saves_a_cut_value(cx) {
            return;
        }
        let Some(tab) = self.tab.upgrade() else {
            return;
        };
        let name = self.name.read(cx).text(cx);
        if name.is_empty() {
            self.show_error(t("A name is needed").into(), cx);
            return;
        }
        self.error = None;
        let value = self.value.read(cx).text(cx);
        let change: Task<anyhow::Result<()>> = match self.area.global() {
            Some(global) => {
                let Some(script) = write_script(global, &name, (!delete).then_some(value.as_str()))
                else {
                    return;
                };
                let answer = tab
                    .read(cx)
                    .run_page_script(&script, MAX_WRITE_ANSWER_BYTES, cx);
                cx.spawn(async move |_, _| write_result(answer.await))
            }
            None => {
                let cookie = match self.form_cookie(&name, tab.read(cx).url()) {
                    Ok(cookie) => cookie,
                    Err(error) => {
                        self.show_error(error, cx);
                        return;
                    }
                };
                tab.read(cx)
                    .change_page_cookie(PageCookie { value, ..cookie }, delete, cx)
            }
        };
        self.apply(change, cx);
    }

    /// The cookie the form names: the one selected while its name is kept,
    /// else the only one by that name, else a new one for the page's host.
    fn form_cookie(&self, name: &str, page_url: &str) -> Result<PageCookie, String> {
        let Entries::Cookies(cookies) = &self.entries else {
            return Err(t("The cookies are not read yet").into());
        };
        if let Some(selected) = self
            .selected
            .and_then(|index| cookies.get(index))
            .filter(|cookie| cookie.name == name)
        {
            return Ok(selected.clone());
        }
        let mut named = cookies.iter().filter(|cookie| cookie.name == name);
        match (named.next(), named.next()) {
            (Some(only), None) => Ok(only.clone()),
            (Some(_), Some(_)) => Err(tr!(
                "More than one cookie is named {name}: select the one to change",
                name
            )),
            (None, _) => {
                let host = gpui::http_client::Url::parse(page_url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
                    .filter(|host| !host.is_empty())
                    .ok_or_else(|| t("The page has no host to set a cookie for").to_string())?;
                Ok(PageCookie {
                    name: name.to_string(),
                    domain: host,
                    path: "/".into(),
                    ..PageCookie::default()
                })
            }
        }
    }
}

#[derive(Copy, Clone)]
enum CopyPart {
    Key,
    Value,
    Pair,
}

#[cfg(test)]
impl StoragePanel {
    pub(crate) fn select_for_test(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(index, window, cx);
    }

    pub(crate) fn set_filter_for_test(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    pub(crate) fn set_name_for_test(
        &mut self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.name
            .update(cx, |editor, cx| editor.set_text(name, window, cx));
    }

    pub(crate) fn set_value_for_test(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.value
            .update(cx, |editor, cx| editor.set_text(value, window, cx));
    }
}

impl Render for StoragePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let selected = self.selected;
        let shown = self.shown(cx);
        let nothing_shown = shown.is_empty();
        let list = match &self.entries {
            Entries::Loading => {
                empty_state(IconName::RotateCw, t("Loading…"), None).into_any_element()
            }
            Entries::Failed(message) => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_1p5()
                .p_4()
                .child(Icon::new(IconName::Warning).color(Color::Error))
                .child(
                    Label::new(message.clone())
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
                .into_any_element(),
            _ if nothing_shown => if self.row_count() == 0 {
                empty_state(
                    IconName::Database,
                    t("Empty"),
                    Some(t("Add an entry with + above")),
                )
            } else {
                empty_state(
                    IconName::MagnifyingGlass,
                    t("Nothing matches the filter"),
                    None,
                )
            }
            .into_any_element(),
            _ => uniform_list(
                "storage-rows",
                shown.len(),
                cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                    let colors = cx.theme().colors();
                    let panel = cx.weak_entity();
                    range
                        .filter_map(|row| {
                            let index = *shown.get(row)?;
                            let (name, value) = this.row(index)?;
                            let flags = match &this.entries {
                                Entries::Cookies(cookies) => cookies.get(index).map(|cookie| {
                                    let mut flags = Vec::new();
                                    if cookie.http_only {
                                        flags.push("HttpOnly");
                                    }
                                    if cookie.secure {
                                        flags.push("Secure");
                                    }
                                    flags.join(" ")
                                }),
                                _ => None,
                            };
                            let panel = panel.clone();
                            let row = h_flex()
                                .id(("storage-row", index))
                                .w_full()
                                .h(ROW_HEIGHT)
                                .px_3()
                                .gap_2()
                                .hover(|style| style.bg(colors.element_hover))
                                .border_b_1()
                                .border_color(colors.border_variant)
                                .when(selected == Some(index), |this| {
                                    this.bg(colors.element_selected)
                                })
                                .on_click(cx.listener(move |this, event, window, cx| {
                                    this.click_row(index, event, window, cx)
                                }))
                                .child(
                                    div().w(px(160.)).flex_none().child(
                                        Label::new(name)
                                            .size(LabelSize::Small)
                                            .single_line()
                                            .truncate(),
                                    ),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Label::new(value)
                                            .size(LabelSize::Small)
                                            .buffer_font(cx)
                                            .color(Color::Muted)
                                            .single_line()
                                            .truncate(),
                                    ),
                                )
                                .when_some(
                                    flags.filter(|flags| !flags.is_empty()),
                                    |this, flags| {
                                        this.child(
                                            Label::new(flags)
                                                .size(LabelSize::XSmall)
                                                .color(Color::Muted),
                                        )
                                    },
                                )
                                .into_any_element();
                            Some(
                                right_click_menu(("storage-row-menu", index))
                                    .trigger(move |_, _, _| row)
                                    .menu(move |window, cx| {
                                        StoragePanel::row_menu(panel.clone(), index, window, cx)
                                    })
                                    .into_any_element(),
                            )
                        })
                        .collect()
                }),
            )
            .size_full()
            .into_any_element(),
        };
        v_flex()
            .size_full()
            .child(
                toolbar(cx)
                    .children(StorageArea::ALL.iter().enumerate().map(|(index, area)| {
                        let area = *area;
                        Button::new(("storage-area", index), area.label())
                            .label_size(LabelSize::XSmall)
                            .toggle_state(self.area == area)
                            .on_click(cx.listener(move |this, _, _, cx| this.show(area, cx)))
                    }))
                    .child(toolbar_divider(cx))
                    .child(search_box(self.filter.clone(), px(160.), cx))
                    .child(div().flex_1())
                    .child(
                        IconButton::new("storage-add", IconName::Plus)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(t("Add New Entry")))
                            .on_click(cx.listener(|this, _, window, cx| this.add_new(window, cx))),
                    )
                    .child(
                        IconButton::new("storage-clear-all", IconName::Trash)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(t("Clear All")))
                            .on_click(cx.listener(|this, _, _, cx| this.clear_all(cx))),
                    )
                    .child(
                        IconButton::new("storage-reload", IconName::RotateCw)
                            .icon_size(IconSize::XSmall)
                            .tooltip(Tooltip::text(t("Read Again")))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .when(nothing_shown, |this| {
                        this.flex().items_center().justify_center()
                    })
                    .child(list),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(colors.border)
                    .child(
                        Icon::new(IconName::Pencil)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(div().w(px(140.)).child(self.name.clone()))
                    .child(div().flex_1().min_w_0().child(self.value.clone()))
                    .when_some(self.error.clone(), |this, error| {
                        this.child(
                            Label::new(error)
                                .size(LabelSize::XSmall)
                                .color(Color::Error)
                                .single_line()
                                .truncate(),
                        )
                    })
                    .child(
                        Button::new("storage-save", t("Save"))
                            .label_size(LabelSize::XSmall)
                            .disabled(self.saves_a_cut_value(cx))
                            .when(self.saves_a_cut_value(cx), |this| {
                                this.tooltip(Tooltip::text(t(
                                    "Too long to edit here: only its start was read",
                                )))
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.write(false, cx))),
                    )
                    .child(
                        Button::new("storage-delete", t("Delete"))
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _, cx| this.write(true, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostile_key_or_value_stays_a_string() {
        let script = write_script("localStorage", "a\"); alert(1); (\"", Some("x`${y}`"))
            .expect("encodable");
        assert!(
            script.contains(r#"window.localStorage.setItem("a\"); alert(1); (\"", "x`${y}`");"#),
            "{script}"
        );
        assert!(
            write_script("sessionStorage", "k", None)
                .is_some_and(|script| script.contains(r#"window.sessionStorage.removeItem("k");"#))
        );
    }

    #[test]
    fn a_write_succeeds_only_when_the_page_says_it_did() {
        assert!(write_result(Ok(Some("ok".into()))).is_ok());
        let quota = write_result(Ok(Some("error:QuotaExceededError".into())))
            .expect_err("the quota is full");
        assert!(format!("{quota:#}").contains("QuotaExceededError"));
        assert!(write_result(Ok(None)).is_err(), "a throw answers nothing");
        assert!(write_result(Err(anyhow::anyhow!("closed"))).is_err());
        assert!(checked_script("x()").contains("return 'ok'"));
    }
}
