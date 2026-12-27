//! The two versions of a changed image: side by side, swiped or onion-skinned.

use std::sync::Arc;

use git::repository::{FileBytes, FileVersion, MAX_LOADED_FILE_BYTES, RepoPath};
use gpui::{
    App, Bounds, DragMoveEvent, Empty, Entity, EventEmitter, FocusHandle, Focusable, ImageFormat,
    ImageSource, ObjectFit, RenderImage, SMOOTH_SVG_SCALE_FACTOR, SharedString, Subscription,
    SvgRenderer, Task, Window, img, prelude::*, relative,
};
use i18n::{error_text, mark, t, tr};
use project::git_store::{Repository, RepositoryEvent};
use ui::{ToggleButtonGroup, ToggleButtonSimple, Tooltip, prelude::*};
use util::size::format_file_size;
use workspace::{Workspace, item::Item};

/// The format of the image a file holds, by its name. Those the image viewer
/// reads.
pub(crate) fn image_format(path: &RepoPath) -> Option<ImageFormat> {
    Some(match path.extension()?.to_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        "pbm" | "ppm" | "pgm" => ImageFormat::Pnm,
        _ => return None,
    })
}

/// Whether `path` is an image with nothing to read as text. An SVG has both.
pub(crate) fn is_only_a_picture(path: &RepoPath) -> bool {
    image_format(path).is_some_and(|format| format != ImageFormat::Svg)
}

/// The most pixels of a picture that is decoded, four bytes each.
const MAX_PIXELS: u64 = 64 << 20;

/// What Git keeps in place of a file that Git LFS stores.
const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/v1\n";

/// One of the two versions.
#[derive(Clone)]
pub(crate) enum Side {
    Loading,
    /// The file is not in this version.
    Absent,
    TooLarge(u64),
    TooManyPixels {
        width: u32,
        height: u32,
    },
    /// Only its pointer is in the repository.
    InLfs,
    Unreadable(SharedString),
    Picture {
        image: Arc<RenderImage>,
        bytes: u64,
        width: u32,
        height: u32,
    },
}

impl Side {
    /// What is written under the version's name.
    pub(crate) fn describe(&self, absent: &str) -> String {
        match self {
            Side::Loading => t("Loading\u{2026}").to_string(),
            Side::Absent => absent.to_string(),
            Side::TooLarge(bytes) => tr!(
                "{size}, too large to show (the limit is {limit})",
                size = format_file_size(*bytes, false),
                limit = format_file_size(MAX_LOADED_FILE_BYTES, false)
            ),
            Side::TooManyPixels { width, height } => tr!(
                "{width} \u{d7} {height} px, too large to show (the limit is {limit} megapixels)",
                width,
                height,
                limit = MAX_PIXELS / 1_000_000
            ),
            Side::InLfs => t("Stored in Git LFS, so it cannot be compared here").to_string(),
            Side::Unreadable(reason) => reason.to_string(),
            Side::Picture {
                bytes,
                width,
                height,
                ..
            } => tr!(
                "{width} \u{d7} {height} px, {size}",
                width,
                height,
                size = format_file_size(*bytes, false)
            ),
        }
    }

    fn image(&self) -> Option<&Arc<RenderImage>> {
        match self {
            Side::Picture { image, .. } => Some(image),
            Side::Loading
            | Side::Absent
            | Side::TooLarge(_)
            | Side::TooManyPixels { .. }
            | Side::InLfs
            | Side::Unreadable(_) => None,
        }
    }
}

fn decode(content: gpui::Image, svg_renderer: SvgRenderer) -> Side {
    if content.bytes().starts_with(LFS_POINTER) {
        return Side::InLfs;
    }
    let format = content.format();
    let bytes = content.bytes().len() as u64;
    match content.dimensions() {
        // An SVG is drawn larger than it says it is, which is counted too.
        Ok((width, height)) => {
            let scale = if format == ImageFormat::Svg {
                (SMOOTH_SVG_SCALE_FACTOR * SMOOTH_SVG_SCALE_FACTOR) as u64
            } else {
                1
            };
            let pixels = u64::from(width) * u64::from(height);
            if pixels.saturating_mul(scale) > MAX_PIXELS {
                return Side::TooManyPixels { width, height };
            }
        }
        Err(error) => {
            return Side::Unreadable(
                tr!(
                    "Not a readable image: {error}",
                    error = format!("{:#}", error)
                )
                .into(),
            );
        }
    }
    match content.to_image_data(svg_renderer) {
        Ok(image) => {
            // An SVG is drawn larger than it says it is, to stay sharp.
            let scale = if format == ImageFormat::Svg {
                SMOOTH_SVG_SCALE_FACTOR
            } else {
                1.
            };
            let size = image.size(0);
            Side::Picture {
                width: (size.width.0 as f32 / scale).round() as u32,
                height: (size.height.0 as f32 / scale).round() as u32,
                image,
                bytes,
            }
        }
        Err(error) => Side::Unreadable(
            tr!(
                "Not a readable image: {error}",
                error = format!("{:#}", error)
            )
            .into(),
        ),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    SideBySide,
    Swipe,
    OnionSkin,
}

/// Dragged across the picture to swipe or fade between the versions.
struct DragAcross;

/// How far along `area` the pointer is, kept off the very edges.
fn fraction_along(pointer: gpui::Pixels, area: Bounds<gpui::Pixels>) -> f32 {
    if area.size.width <= px(0.) {
        return 0.5;
    }
    ((pointer - area.origin.x) / area.size.width).clamp(0.01, 0.99)
}

pub(crate) struct ImageDiffView {
    repository: Entity<Repository>,
    path: RepoPath,
    /// `None` when the old version is known to have no such file.
    old_version: Option<FileVersion>,
    new_version: FileVersion,
    pub(crate) old: Side,
    pub(crate) new: Side,
    /// The ids of the contents the two were made of, not to decode them again.
    contents: [Option<u64>; 2],
    pub(crate) mode: Mode,
    /// Where the swipe stands, or how much of the new version shows.
    position: f32,
    focus_handle: FocusHandle,
    load: Task<()>,
    _subscriptions: [Subscription; 3],
}

impl ImageDiffView {
    /// Shows the two versions of `path`, in the tab that already does if there
    /// is one.
    pub(crate) fn open(
        repository: Entity<Repository>,
        path: RepoPath,
        old_version: Option<FileVersion>,
        new_version: FileVersion,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let id = repository.read(cx).id;
        let existing = workspace.items_of_type::<Self>(cx).find(|item| {
            let item = item.read(cx);
            item.repository.read(cx).id == id
                && item.path == path
                && item.old_version == old_version
                && item.new_version == new_version
        });
        if let Some(existing) = existing {
            existing.update(cx, |view, cx| view.reload(cx));
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }
        let view = cx.new(|cx| Self::new(repository, path, old_version, new_version, window, cx));
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }

    fn new(
        repository: Entity<Repository>,
        path: RepoPath,
        old_version: Option<FileVersion>,
        new_version: FileVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let changes = cx.subscribe_in(&repository, window, |this, _, event, _, cx| {
            if matches!(
                event,
                RepositoryEvent::StatusesChanged | RepositoryEvent::HeadChanged
            ) {
                this.reload(cx);
            }
        });
        // Each picture holds a texture until told otherwise.
        let release = cx.on_release(|this, cx| {
            for side in [&this.old, &this.new] {
                if let Some(image) = side.image() {
                    cx.drop_image(image.clone(), None);
                }
            }
        });
        let focus_handle = cx.focus_handle();
        // A file already modified can change again without a new status, so
        // coming back to the tab reads it again.
        let focused = cx.on_focus_in(&focus_handle, window, |this, _, cx| this.reload(cx));
        let mut this = Self {
            repository,
            path,
            old_version,
            new_version,
            old: Side::Loading,
            new: Side::Loading,
            contents: [None, None],
            mode: Mode::SideBySide,
            position: 0.5,
            focus_handle,
            load: Task::ready(()),
            _subscriptions: [changes, focused, release],
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(format) = image_format(&self.path) else {
            return;
        };
        let path = self.path.clone();
        let old_version = self.old_version.clone();
        let new_version = self.new_version.clone();
        let (old, new) = self.repository.update(cx, |repository, _| {
            let old = old_version.map(|version| {
                repository.load_file_bytes(path.clone(), version, MAX_LOADED_FILE_BYTES)
            });
            let new = repository.load_file_bytes(path, new_version, MAX_LOADED_FILE_BYTES);
            (old, Some(new))
        });
        let svg_renderer = cx.svg_renderer();
        let shown = self.contents;
        self.load = cx.spawn(async move |this, cx| {
            let mut sides = Vec::with_capacity(2);
            for (receiver, shown) in [old, new].into_iter().zip(shown) {
                let loaded = match receiver {
                    None => Ok(None),
                    Some(receiver) => match receiver.await {
                        Ok(loaded) => loaded,
                        Err(_) => Err(anyhow::anyhow!(mark("the repository went away"))),
                    },
                };
                // `None` in place of a side leaves what is shown.
                sides.push(match loaded {
                    Ok(None) => (None, Some(Side::Absent)),
                    Ok(Some(FileBytes {
                        size,
                        content: None,
                    })) => (None, Some(Side::TooLarge(size))),
                    Ok(Some(FileBytes {
                        content: Some(content),
                        ..
                    })) => {
                        let svg_renderer = svg_renderer.clone();
                        cx.background_spawn(async move {
                            let content = gpui::Image::from_bytes(format, content);
                            let id = Some(content.id());
                            (id, (id != shown).then(|| decode(content, svg_renderer)))
                        })
                        .await
                    }
                    Err(error) => (None, Some(Side::Unreadable(error_text(&error).into()))),
                });
            }
            this.update(cx, |this, cx| {
                let shown = [&mut this.old, &mut this.new];
                for ((side, content), (id, loaded)) in
                    shown.into_iter().zip(&mut this.contents).zip(sides)
                {
                    *content = id;
                    let Some(loaded) = loaded else {
                        continue;
                    };
                    let replaced = std::mem::replace(side, loaded);
                    if let Some(image) = replaced.image() {
                        cx.drop_image(image.clone(), None);
                    }
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn file_name(&self) -> SharedString {
        self.path
            .file_name()
            .map(|name| name.to_string())
            .unwrap_or_default()
            .into()
    }

    fn picture(image: &Arc<RenderImage>) -> gpui::Img {
        img(ImageSource::Render(image.clone())).object_fit(ObjectFit::ScaleDown)
    }

    fn render_column(&self, title: &'static str, side: &Side, absent: &str, cx: &App) -> Div {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(title))
                    .child(Label::new(side.describe(absent)).color(Color::Muted)),
            )
            .when_some(side.image(), |this, image| {
                this.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .border_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(Self::picture(image).size_full()),
                )
            })
    }

    /// Both versions in one place, one over the other.
    fn render_overlaid(
        &self,
        old: &Arc<RenderImage>,
        new: &Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let position = self.position;
        let area = div()
            .id("image-diff-overlaid")
            .relative()
            .size_full()
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .cursor_col_resize()
            .on_drag(DragAcross, |_, _, _, cx| cx.new(|_| Empty))
            .on_drag_move::<DragAcross>(cx.listener(
                |this, event: &DragMoveEvent<DragAcross>, _, cx| {
                    this.position = fraction_along(event.event.position.x, event.bounds);
                    cx.notify();
                },
            ));
        let layer = || div().absolute().top_0().bottom_0();
        if self.mode == Mode::OnionSkin {
            return area
                .child(
                    layer()
                        .left_0()
                        .right_0()
                        .child(Self::picture(old).size_full()),
                )
                .child(
                    layer()
                        .left_0()
                        .right_0()
                        .opacity(position)
                        .child(Self::picture(new).size_full()),
                )
                .into_any_element();
        }
        // The old version left of the line, the new one right of it. Each
        // picture is as wide as the whole area, so that they stay in register.
        area.child(
            layer()
                .left_0()
                .w(relative(position))
                .overflow_hidden()
                .child(Self::picture(old).h_full().w(relative(1. / position))),
        )
        .child(
            layer()
                .left(relative(position))
                .right_0()
                .overflow_hidden()
                .child(
                    Self::picture(new)
                        .absolute()
                        .top_0()
                        .h_full()
                        .left(relative(-position / (1. - position)))
                        .w(relative(1. / (1. - position))),
                ),
        )
        .child(
            layer()
                .left(relative(position))
                .w(px(2.))
                .bg(cx.theme().colors().border_focused),
        )
        .into_any_element()
    }
}

impl EventEmitter<()> for ImageDiffView {}

impl Focusable for ImageDiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for ImageDiffView {
    type Event = ();

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Image).color(Color::Muted))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        tr!("{file_name} (diff)", file_name = self.file_name()).into()
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        Some(self.path.as_unix_str().to_string().into())
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Image Diff Opened")
    }
}

impl Render for ImageDiffView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let both = self.old.image().zip(self.new.image());
        let both = both.map(|(old, new)| (old.clone(), new.clone()));
        let absent_old = t("Added: not in the old version");
        let absent_new = t("Deleted");

        let modes = both.is_some().then(|| {
            let modes = [
                (Mode::SideBySide, t("Side by Side")),
                (Mode::Swipe, t("Swipe")),
                (Mode::OnionSkin, t("Onion Skin")),
            ];
            let selected = modes
                .iter()
                .position(|(mode, _)| *mode == self.mode)
                .unwrap_or_default();
            ToggleButtonGroup::single_row(
                "image-diff-mode",
                modes.map(|(mode, label)| {
                    ToggleButtonSimple::new(
                        label,
                        cx.listener(move |this, _, _, cx| {
                            this.mode = mode;
                            cx.notify();
                        }),
                    )
                }),
            )
            .selected_index(selected)
            .auto_width()
        });

        let body = match &both {
            Some((old, new)) if self.mode != Mode::SideBySide => v_flex()
                .size_full()
                .gap_1()
                .child(
                    h_flex()
                        .justify_between()
                        .child(Label::new(tr!(
                            "Before: {absent_old}",
                            absent_old = self.old.describe(absent_old)
                        )))
                        .child(Label::new(tr!(
                            "After: {absent_new}",
                            absent_new = self.new.describe(absent_new)
                        ))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_overlaid(old, new, cx)),
                )
                .child(
                    Label::new(t("Drag across the picture"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            _ => h_flex()
                .size_full()
                .gap_3()
                // A version that is not there takes no half of the window.
                .when(!matches!(self.old, Side::Absent), |this| {
                    this.child(self.render_column(t("Before"), &self.old, absent_old, cx))
                })
                .child(match (&self.old, &self.new) {
                    (Side::Absent, new) => self.render_column(t("Added"), new, absent_new, cx),
                    (_, Side::Absent) => {
                        v_flex().child(Label::new(t("Deleted")).color(Color::Muted))
                    }
                    (_, new) => self.render_column(t("After"), new, absent_new, cx),
                }),
        };

        v_flex()
            .track_focus(&self.focus_handle)
            .key_context("ImageDiffView")
            .size_full()
            .p_2()
            .gap_2()
            .bg(cx.theme().colors().editor_background)
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .id("image-diff-path")
                            .child(Label::new(self.file_name()))
                            .tooltip(Tooltip::text(self.path.as_unix_str().to_string())),
                    )
                    .children(modes),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use fs::FakeFs;
    use gpui::{TestAppContext, VisualTestContext};
    use std::sync::Arc;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::worktree_service::folder_of_checkouts::{directory, open, repository};

    /// A black picture in a format that is plain text.
    pub(crate) fn picture(width: usize, height: usize) -> String {
        format!(
            "P3\n{width} {height}\n255\n{}",
            "0 0 0\n".repeat(width * height)
        )
    }

    fn head() -> FileVersion {
        FileVersion::Revision("HEAD".into())
    }

    /// A checkout where `name` is `committed` in `HEAD` and `present` on disk.
    async fn changed<'a>(
        name: &str,
        committed: Option<String>,
        present: Option<Vec<u8>>,
        cx: &'a mut TestAppContext,
    ) -> (
        Arc<FakeFs>,
        Entity<MultiWorkspace>,
        &'a mut VisualTestContext,
    ) {
        let (fs, window, cx) = open(cx).await;
        if let Some(present) = present {
            fs.insert_file(directory("api").join(name), present).await;
        }
        if let Some(committed) = committed {
            fs.set_head_for_repo(&directory("api/.git"), &[(name, committed)], "deadbeef");
        }
        cx.run_until_parked();
        (fs, window, cx)
    }

    fn open_view(
        name: &str,
        window: &Entity<MultiWorkspace>,
        cx: &mut VisualTestContext,
    ) -> Entity<ImageDiffView> {
        let repository = repository("api", window, cx);
        let workspace = window.read_with(cx, |window, _| window.workspace().clone());
        let path = RepoPath::new(name).expect("a path");
        workspace.update_in(cx, |workspace, window, cx| {
            ImageDiffView::open(
                repository,
                path,
                Some(head()),
                FileVersion::Worktree,
                workspace,
                window,
                cx,
            )
        });
        cx.run_until_parked();
        workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_item_as::<ImageDiffView>(cx)
            })
            .expect("the two versions are shown")
    }

    fn described(view: &Entity<ImageDiffView>, cx: &mut VisualTestContext) -> (String, String) {
        view.read_with(cx, |view, _| {
            (view.old.describe("absent"), view.new.describe("absent"))
        })
    }

    #[test]
    fn images_are_told_by_their_names() {
        let path = |name: &str| RepoPath::new(name).expect("a path");
        assert_eq!(image_format(&path("a/Logo.PNG")), Some(ImageFormat::Png));
        assert_eq!(image_format(&path("a/photo.jpeg")), Some(ImageFormat::Jpeg));
        assert_eq!(image_format(&path("a/icon.svg")), Some(ImageFormat::Svg));
        assert_eq!(image_format(&path("a/main.rs")), None);
        assert_eq!(image_format(&path("png")), None);
        assert!(is_only_a_picture(&path("a.png")));
        assert!(
            !is_only_a_picture(&path("a.svg")),
            "an SVG reads as text too"
        );
    }

    #[test]
    fn a_drag_is_kept_inside_the_picture() {
        let area = Bounds::new(gpui::point(px(10.), px(0.)), gpui::size(px(100.), px(50.)));
        assert_eq!(fraction_along(px(60.), area), 0.5);
        assert_eq!(fraction_along(px(-5.), area), 0.01);
        assert_eq!(fraction_along(px(500.), area), 0.99);
        assert_eq!(fraction_along(px(500.), Bounds::default()), 0.5);
    }

    #[gpui::test]
    async fn a_changed_image_shows_both_versions_with_their_sizes(cx: &mut TestAppContext) {
        let present = picture(4, 1).into_bytes();
        let (_fs, window, cx) = changed("logo.ppm", Some(picture(2, 3)), Some(present), cx).await;

        let view = open_view("logo.ppm", &window, cx);
        let (old, new) = described(&view, cx);
        assert!(old.starts_with("2 \u{d7} 3 px, "), "{old}");
        assert!(new.starts_with("4 \u{d7} 1 px, "), "{new}");

        // Every way of comparing them draws.
        for mode in [Mode::Swipe, Mode::OnionSkin, Mode::SideBySide] {
            view.update(cx, |view, cx| {
                view.mode = mode;
                cx.notify();
            });
            cx.run_until_parked();
        }

        let again = open_view("logo.ppm", &window, cx);
        assert_eq!(again, view, "one tab for one comparison");
    }

    #[gpui::test]
    async fn an_added_image_has_one_version(cx: &mut TestAppContext) {
        let present = picture(4, 1).into_bytes();
        let (_fs, window, cx) = changed("logo.ppm", None, Some(present), cx).await;

        let view = open_view("logo.ppm", &window, cx);
        let (old, new) = described(&view, cx);
        assert_eq!(old, "absent");
        assert!(new.starts_with("4 \u{d7} 1 px, "), "{new}");
    }

    #[gpui::test]
    async fn a_deleted_image_has_one_version(cx: &mut TestAppContext) {
        let (_fs, window, cx) = changed("logo.ppm", Some(picture(2, 3)), None, cx).await;

        let view = open_view("logo.ppm", &window, cx);
        let (old, new) = described(&view, cx);
        assert!(old.starts_with("2 \u{d7} 3 px, "), "{old}");
        assert_eq!(new, "absent");
    }

    #[gpui::test]
    async fn an_image_over_the_limit_says_so(cx: &mut TestAppContext) {
        let present = vec![0; MAX_LOADED_FILE_BYTES as usize + 1];
        let (_fs, window, cx) = changed("logo.ppm", Some(picture(2, 3)), Some(present), cx).await;

        let view = open_view("logo.ppm", &window, cx);
        let (_, new) = described(&view, cx);
        assert!(
            new.contains("too large to show (the limit is 20.0MiB)"),
            "{new}"
        );
    }

    #[gpui::test]
    async fn a_file_that_is_no_image_is_said_to_be_none(cx: &mut TestAppContext) {
        let (_fs, window, cx) = changed(
            "logo.ppm",
            Some(picture(2, 3)),
            Some(b"not a picture".to_vec()),
            cx,
        )
        .await;

        let view = open_view("logo.ppm", &window, cx);
        let (_, new) = described(&view, cx);
        assert!(new.starts_with("Not a readable image"), "{new}");
    }

    #[gpui::test]
    async fn a_picture_of_too_many_pixels_is_not_decoded(cx: &mut TestAppContext) {
        // Nothing but its header, as a picture made to fill the memory has
        // next to nothing in it either.
        let present = b"P3\n65000 65000\n255\n".to_vec();
        let (_fs, window, cx) = changed("logo.ppm", Some(picture(2, 3)), Some(present), cx).await;
        let view = open_view("logo.ppm", &window, cx);
        let (old, new) = described(&view, cx);
        assert!(old.starts_with("2 \u{d7} 3 px, "), "{old}");
        assert!(
            new.starts_with("65000 \u{d7} 65000 px, too large to show"),
            "{new}"
        );
    }

    #[gpui::test]
    async fn an_svg_of_too_many_pixels_is_not_drawn(cx: &mut TestAppContext) {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="6000" height="6000"/>"#;
        let (_fs, window, cx) = changed("icon.svg", None, Some(svg.as_bytes().to_vec()), cx).await;
        let view = open_view("icon.svg", &window, cx);
        let (_, new) = described(&view, cx);
        assert!(new.contains("too large to show"), "{new}");
    }

    #[gpui::test]
    async fn a_version_in_git_lfs_is_said_to_be_there(cx: &mut TestAppContext) {
        let pointer = "version https://git-lfs.github.com/spec/v1\n\
                       oid sha256:4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393\n\
                       size 12345\n";
        let present = picture(4, 1).into_bytes();
        let (_fs, window, cx) =
            changed("logo.ppm", Some(pointer.to_string()), Some(present), cx).await;
        let view = open_view("logo.ppm", &window, cx);
        let (old, new) = described(&view, cx);
        assert!(old.contains("Git LFS"), "{old}");
        assert!(
            new.starts_with("4 \u{d7} 1 px, "),
            "the other is shown: {new}"
        );
    }

    #[gpui::test]
    async fn an_unchanged_version_is_not_decoded_again(cx: &mut TestAppContext) {
        let present = picture(4, 1).into_bytes();
        let (fs, window, cx) = changed("logo.ppm", Some(picture(2, 3)), Some(present), cx).await;
        let view = open_view("logo.ppm", &window, cx);
        let images = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                [&view.old, &view.new].map(|side| side.image().expect("a picture").id)
            })
        };
        let [old, new] = images(cx);

        fs.insert_file(directory("api/logo.ppm"), picture(5, 1).into_bytes())
            .await;
        view.update(cx, |view, cx| view.reload(cx));
        cx.run_until_parked();
        let [same, changed] = images(cx);
        assert_eq!(same, old);
        assert_ne!(changed, new);
        assert!(described(&view, cx).1.starts_with("5 \u{d7} 1 px, "));
    }

    #[gpui::test]
    async fn an_svg_is_measured_at_its_own_size(cx: &mut TestAppContext) {
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="4"/>"#;
        let (_fs, window, cx) = changed("icon.svg", None, Some(svg.as_bytes().to_vec()), cx).await;

        let view = open_view("icon.svg", &window, cx);
        let (_, new) = described(&view, cx);
        assert!(new.starts_with("10 \u{d7} 4 px, "), "{new}");
    }
}
