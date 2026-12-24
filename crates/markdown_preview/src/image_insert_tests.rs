use std::{path::PathBuf, sync::Arc};

use gpui::{
    AppContext as _, ClipboardEntry, ClipboardItem, ExternalPaths, FileDropEvent, Image,
    ImageFormat, Modifiers, TestAppContext, UpdateGlobal as _,
};
use project::{FakeFs, Fs as _};
use settings::SettingsStore;
use util::path;
use workspace::item::Item as _;

use crate::block_editing_tests::{Harness, open_preview_of};
use crate::image_file::{MAX_IMAGE_BYTES, file_name_for, link_to, numbered_name, read_at_most};
#[cfg(unix)]
use crate::image_insert::NewImage;
#[cfg(unix)]
use crate::image_links::save_image;
use crate::markdown_preview_view::MarkdownPreviewView;

const PIXELS: &[u8] = b"\x89PNG\r\n\x1a\nnot really pixels";

fn paste_keys() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    }
}

fn undo_keys() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-z"
    } else {
        "ctrl-z"
    }
}

fn copy_image(harness: &mut Harness, format: ImageFormat, bytes: Vec<u8>) {
    let image = Image::from_bytes(format, bytes);
    harness
        .cx
        .write_to_clipboard(ClipboardItem::new_image(&image));
}

/// The files of the fake disk that were not there to begin with.
fn new_files(fs: &Arc<FakeFs>) -> Vec<PathBuf> {
    let given = ["README.md", "OTHER.md", "todo.txt"];
    fs.files()
        .into_iter()
        .filter(|path| {
            !given
                .iter()
                .any(|name| path.file_name().is_some_and(|file| file == *name))
        })
        .collect()
}

fn pasted_name(harness: &Harness) -> String {
    let files = new_files(&harness.fs);
    assert_eq!(files.len(), 1, "{files:?}");
    let file = files.into_iter().next().unwrap_or_default();
    assert_eq!(file.parent(), Some(PathBuf::from(path!("/dir")).as_path()));
    file.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string()
}

fn notice(harness: &mut Harness) -> Option<String> {
    harness
        .preview
        .read_with(&harness.cx, |preview, _| preview.image_notice.clone())
        .map(|notice| notice.to_string())
}

fn drop_files(harness: &mut Harness, paths: &[&str]) {
    let position = harness.first_line();
    let paths = paths.iter().map(PathBuf::from).collect::<Vec<_>>();
    // GPUI hit-tests nothing while the last input was a key, which a drag does not change.
    harness
        .cx
        .simulate_mouse_move(position, None, Modifiers::default());
    harness.cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths(paths.into()),
    });
    harness
        .cx
        .simulate_event(FileDropEvent::Submit { position });
    harness.cx.run_until_parked();
}

async fn add_file(harness: &Harness, path: &str, content: &[u8]) {
    let path = PathBuf::from(path);
    if let Some(parent) = path.parent() {
        harness.fs.create_dir(parent).await.expect("a folder");
    }
    harness.fs.insert_file(&path, content.to_vec()).await;
}

#[test]
fn names_cannot_leave_the_folder_of_the_document() {
    for (original, expected) in [
        ("photo.png", "photo.png"),
        ("my photo (1).JPG", "my photo (1).JPG"),
        ("..\\..\\evil.png", "evil.png"),
        ("../../evil.png", "evil.png"),
        ("C:\\Users\\someone\\evil.png", "evil.png"),
        ("C:evil.png", "C_evil.png"),
        ("a<b>c:d\"e|f?g*h.png", "a_b_c_d_e_f_g_h.png"),
        ("..png.png", "png.png"),
        ("tab\there.png", "tab_here.png"),
        ("CON.png", "_CON.png"),
        ("lpt1.backup.png", "_lpt1.backup.png"),
        ("ảnh chụp.webp", "ảnh chụp.webp"),
        (".png", "image.png"),
        ("...svg", "image.svg"),
        ("name .png", "name.png"),
    ] {
        assert_eq!(
            file_name_for(original).as_deref(),
            Some(expected),
            "{original:?}"
        );
    }
    for original in [
        "",
        "..",
        "notes.md",
        "photo.png.exe",
        "png",
        "folder/",
        "photo.png.",
    ] {
        assert_eq!(file_name_for(original), None, "{original:?}");
    }
    let long = format!("{}.png", "é".repeat(400));
    let name = file_name_for(&long).unwrap_or_default();
    assert!(name.len() <= 200 && name.ends_with(".png"), "{name}");
}

#[test]
fn a_taken_name_gets_a_number_the_way_orca_gives_it() {
    assert_eq!(numbered_name("photo.png", 0), "photo.png");
    assert_eq!(numbered_name("photo.png", 1), "photo copy.png");
    assert_eq!(numbered_name("photo.png", 2), "photo copy 2.png");
}

#[test]
fn a_link_is_the_escaped_name() {
    assert_eq!(link_to("photo.png"), "![](photo.png)");
    assert_eq!(link_to("my photo (1).png"), "![](my%20photo%20%281%29.png)");
    assert_eq!(link_to("a#b?c%.png"), "![](a%23b%3Fc%25.png)");
}

#[gpui::test]
async fn test_pasting_an_image_saves_it_beside_the_document_and_links_it(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    harness.open_at("Text.");
    harness.press("right right right right right");
    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());

    harness.press(paste_keys());

    let name = pasted_name(&harness);
    assert!(
        name.starts_with("zode-paste-") && name.ends_with(".png"),
        "{name}"
    );
    assert_eq!(
        harness
            .fs
            .load_bytes(&PathBuf::from(path!("/dir")).join(&name))
            .await
            .ok(),
        Some(PIXELS.to_vec())
    );
    assert_eq!(harness.text(), format!("Text.![]({name})\n"));

    // Typing goes on after the link. One key, as the undo groups typed keys by real time.
    harness.type_text("!");
    assert_eq!(harness.text(), format!("Text.![]({name})!\n"));
    harness.press(undo_keys());
    assert_eq!(harness.text(), format!("Text.![]({name})\n"));
    harness.press(undo_keys());
    assert_eq!(harness.text(), "Text.\n", "the link is one step");
}

#[gpui::test]
async fn test_pasting_with_no_block_open_adds_the_image_at_the_end(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    copy_image(&mut harness, ImageFormat::Gif, b"GIF89a".to_vec());

    harness.press(paste_keys());

    let name = pasted_name(&harness);
    assert!(name.ends_with(".gif"), "{name}");
    assert_eq!(harness.text(), format!("Text.\n\n![]({name})\n"));
    assert_eq!(harness.block_text(), None);
}

#[gpui::test]
async fn test_a_pasted_bitmap_is_saved_as_png(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    // A 1x1 bitmap, the shape a screenshot arrives in on Windows.
    let mut bitmap = Vec::new();
    bitmap.extend_from_slice(b"BM");
    bitmap.extend_from_slice(&58u32.to_le_bytes());
    bitmap.extend_from_slice(&[0; 4]);
    bitmap.extend_from_slice(&54u32.to_le_bytes());
    for value in [40u32, 1, 1] {
        bitmap.extend_from_slice(&value.to_le_bytes());
    }
    bitmap.extend_from_slice(&1u16.to_le_bytes());
    bitmap.extend_from_slice(&24u16.to_le_bytes());
    bitmap.extend_from_slice(&[0; 24]);
    bitmap.extend_from_slice(&[0, 0, 255, 0]);
    copy_image(&mut harness, ImageFormat::Bmp, bitmap);

    harness.press(paste_keys());

    let name = pasted_name(&harness);
    assert!(name.ends_with(".png"), "{name}");
    let saved = harness
        .fs
        .load_bytes(&PathBuf::from(path!("/dir")).join(&name))
        .await
        .unwrap_or_default();
    assert!(saved.starts_with(b"\x89PNG"), "{saved:?}");
}

#[gpui::test]
async fn test_a_clipboard_with_text_pastes_the_text(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    harness.open_at("Text.");
    let mut item = ClipboardItem::new_string("cell ".to_string());
    item.entries.push(ClipboardEntry::Image(Image::from_bytes(
        ImageFormat::Png,
        PIXELS.to_vec(),
    )));
    harness.cx.write_to_clipboard(item);

    harness.press(paste_keys());

    assert_eq!(harness.text(), "cell Text.\n");
    assert_eq!(new_files(&harness.fs), Vec::<PathBuf>::new());
}

#[gpui::test]
async fn test_dropped_images_are_copied_without_overwriting_anything(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(&harness, path!("/dir/my photo.png"), b"already here").await;
    add_file(&harness, path!("/elsewhere/my photo.png"), PIXELS).await;

    drop_files(&mut harness, &[path!("/elsewhere/my photo.png")]);
    drop_files(&mut harness, &[path!("/elsewhere/my photo.png")]);

    let read = |name: &str| {
        harness
            .fs
            .read_file_sync(PathBuf::from(path!("/dir")).join(name))
            .ok()
    };
    assert_eq!(read("my photo.png"), Some(b"already here".to_vec()));
    assert_eq!(read("my photo copy.png"), Some(PIXELS.to_vec()));
    assert_eq!(read("my photo copy 2.png"), Some(PIXELS.to_vec()));
    assert_eq!(
        harness.text(),
        "Text.\n\n![](my%20photo%20copy.png)\n\n![](my%20photo%20copy%202.png)\n"
    );
}

#[gpui::test]
async fn test_an_image_above_the_limit_is_refused(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    let too_large = vec![0; MAX_IMAGE_BYTES as usize + 1];
    add_file(&harness, path!("/elsewhere/huge.png"), &too_large).await;

    drop_files(&mut harness, &[path!("/elsewhere/huge.png")]);
    assert_eq!(harness.text(), "Text.\n");
    let refusal = notice(&mut harness).unwrap_or_default();
    assert!(refusal.contains("18 MB"), "{refusal}");

    copy_image(&mut harness, ImageFormat::Png, too_large);
    harness.press(paste_keys());
    assert_eq!(harness.text(), "Text.\n");
    assert_eq!(
        new_files(&harness.fs),
        vec![PathBuf::from(path!("/elsewhere/huge.png"))]
    );
}

#[gpui::test]
async fn test_an_image_that_cannot_be_written_leaves_no_link(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    harness
        .fs
        .remove_dir(
            path!("/dir").as_ref(),
            project::RemoveOptions {
                recursive: true,
                ignore_if_not_exists: false,
            },
        )
        .await
        .expect("removes the folder");
    harness.wait_for_the_page();
    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());

    harness.press(paste_keys());

    assert_eq!(harness.text(), "Text.\n");
    assert_eq!(new_files(&harness.fs), Vec::<PathBuf>::new());
    assert!(notice(&mut harness).is_some());
}

#[gpui::test]
async fn test_a_remote_project_gets_no_images(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(&harness, path!("/elsewhere/photo.png"), PIXELS).await;
    let project = harness
        .workspace
        .read_with(&harness.cx, |workspace, _| workspace.project().clone());
    project.update(&mut harness.cx, |project, cx| {
        project.mark_as_collab_for_testing();
        cx.notify();
    });
    let asked = prompt_answering(&mut harness, Some(path!("/elsewhere/photo.png")));
    let refused = |harness: &mut Harness, how: &str| {
        let refusal = notice(harness).unwrap_or_default();
        assert!(refusal.contains("remote"), "{how}: {refusal:?}");
        assert_eq!(harness.text(), "Text.\n", "{how}");
        assert_eq!(
            new_files(&harness.fs),
            vec![PathBuf::from(path!("/elsewhere/photo.png"))],
            "{how}"
        );
        harness
            .preview
            .update(&mut harness.cx, |preview, _| preview.image_notice = None);
    };

    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());
    harness.press(paste_keys());
    refused(&mut harness, "paste");

    drop_files(&mut harness, &[path!("/elsewhere/photo.png")]);
    refused(&mut harness, "drop");

    click_image_button(&mut harness);
    refused(&mut harness, "pick");
    assert_eq!(asked.get(), 0, "no file is asked for");
}

#[gpui::test]
async fn test_an_untitled_document_gets_no_images(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    let project = harness
        .workspace
        .read_with(&harness.cx, |workspace, _| workspace.project().clone());
    let language = project
        .read_with(&harness.cx, |project, _| {
            project.languages().language_for_name("Markdown")
        })
        .await
        .expect("registered by the harness");
    let buffer = project.update(&mut harness.cx, |project, cx| {
        project.create_local_buffer("Draft\n", Some(language), false, cx)
    });
    harness
        .workspace
        .update_in(&mut harness.cx, |workspace, window, cx| {
            let editor = cx.new(|cx| {
                editor::Editor::for_buffer(buffer, Some(workspace.project().clone()), window, cx)
            });
            harness.source = editor.clone();
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        });
    harness.cx.run_until_parked();
    harness.cx.dispatch_action(crate::OpenPreview);
    harness.cx.run_until_parked();
    harness.preview = harness
        .workspace
        .read_with(&harness.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<MarkdownPreviewView>())
        })
        .expect("a preview of the draft");
    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());

    harness.press(paste_keys());

    let refusal = notice(&mut harness).unwrap_or_default();
    assert!(refusal.contains("Save"), "{refusal:?}");
    assert_eq!(harness.text(), "Draft\n");
    assert_eq!(new_files(&harness.fs), Vec::<PathBuf>::new());
}

/// Makes the file picker answer with `path`, and counts how often it was asked.
fn prompt_answering(
    harness: &mut Harness,
    path: Option<&'static str>,
) -> std::rc::Rc<std::cell::Cell<usize>> {
    let asked = std::rc::Rc::new(std::cell::Cell::new(0));
    harness.cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.workspace.use_system_path_prompts = Some(false);
            });
        });
    });
    harness.workspace.update(&mut harness.cx, |workspace, _| {
        let asked = asked.clone();
        workspace.set_prompt_for_open_path(Box::new(move |_, _, _, _| {
            asked.set(asked.get() + 1);
            let (sender, receiver) = futures::channel::oneshot::channel();
            if sender
                .send(path.map(|path| vec![PathBuf::from(path)]))
                .is_err()
            {
                log::error!("nobody waits for the chosen path");
            }
            receiver
        }));
    });
    asked
}

fn click_image_button(harness: &mut Harness) {
    let button = harness
        .cx
        .debug_bounds("markdown-preview-toolbar-image")
        .expect("the toolbar offers images");
    harness
        .cx
        .simulate_click(button.center(), Modifiers::default());
    harness.cx.run_until_parked();
}

#[gpui::test]
async fn test_the_toolbar_picks_an_image(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(&harness, path!("/elsewhere/photo.png"), PIXELS).await;

    let asked = prompt_answering(&mut harness, None);
    click_image_button(&mut harness);
    assert_eq!(asked.get(), 1);
    assert_eq!(harness.text(), "Text.\n", "nothing chosen, nothing done");
    assert_eq!(new_files(&harness.fs).len(), 1);

    prompt_answering(&mut harness, Some(path!("/elsewhere/photo.png")));
    click_image_button(&mut harness);
    assert_eq!(harness.text(), "Text.\n\n![](photo.png)\n");
    assert_eq!(
        harness.fs.read_file_sync(path!("/dir/photo.png")).ok(),
        Some(PIXELS.to_vec())
    );
}

#[gpui::test]
async fn test_the_slash_menu_picks_an_image_in_place_of_what_was_typed(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(&harness, path!("/elsewhere/photo.png"), PIXELS).await;
    harness.open_at("Text.");
    harness.press("right right right right right enter");

    prompt_answering(&mut harness, None);
    harness.type_text("/image");
    harness.press("enter");
    assert_eq!(
        harness.text(),
        "Text.\n\n/image\n",
        "cancelled: left as typed"
    );

    harness.press("backspace backspace backspace backspace backspace backspace");
    prompt_answering(&mut harness, Some(path!("/elsewhere/photo.png")));
    harness.type_text("/image");
    harness.press("enter");
    assert_eq!(harness.text(), "Text.\n\n![](photo.png)\n");
    harness.press(undo_keys());
    assert_eq!(harness.text(), "Text.\n\n/image\n", "one step");
}

#[gpui::test]
async fn test_only_images_dropped_on_an_editable_preview_are_taken(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(&harness, path!("/elsewhere/notes.txt"), b"notes").await;
    add_file(&harness, path!("/elsewhere/photo.png"), PIXELS).await;

    let pane = harness
        .workspace
        .read_with(&harness.cx, |workspace, _| workspace.active_pane().clone());
    let takes = |harness: &mut Harness, paths: &[&str]| {
        let paths = paths.iter().map(PathBuf::from).collect::<Vec<_>>();
        let dropped = ExternalPaths(paths.into());
        let preview = harness.preview.clone();
        pane.update_in(&mut harness.cx, |pane, window, cx| {
            preview.update(cx, |preview, cx| {
                preview.handle_drop(pane, &dropped, window, cx)
            })
        })
    };
    assert!(!takes(&mut harness, &[path!("/elsewhere/notes.txt")]));
    assert!(!takes(
        &mut harness,
        &[path!("/elsewhere/photo.png"), path!("/elsewhere/notes.txt")]
    ));
    assert!(!takes(&mut harness, &[]));
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), "Text.\n");

    let buffer = harness.source.read_with(&harness.cx, |editor, cx| {
        editor.buffer().read(cx).as_singleton()
    });
    buffer
        .expect("one file")
        .update(&mut harness.cx, |buffer, cx| {
            buffer.set_capability(language::Capability::ReadOnly, cx)
        });
    assert!(!takes(&mut harness, &[path!("/elsewhere/photo.png")]));
    harness.cx.run_until_parked();
    assert_eq!(harness.text(), "Text.\n");
}

#[gpui::test]
async fn test_an_image_pasted_into_code_is_linked_after_the_block(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("```\nlet a = 1;\n```\n\nAfter.\n", cx).await;
    harness.open_at("let a");
    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());

    harness.press(paste_keys());

    let name = pasted_name(&harness);
    assert_eq!(
        harness.text(),
        format!("```\nlet a = 1;\n```\n\n![]({name})\n\nAfter.\n")
    );
}

#[gpui::test]
async fn test_a_folder_named_as_an_image_is_refused(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Text.\n", cx).await;
    add_file(
        &harness,
        path!("/elsewhere/folder.png/inside.txt"),
        b"inside",
    )
    .await;

    drop_files(&mut harness, &[path!("/elsewhere/folder.png")]);

    assert_eq!(harness.text(), "Text.\n");
    let refusal = notice(&mut harness).unwrap_or_default();
    assert!(refusal.contains("not a regular file"), "{refusal:?}");
    assert_eq!(new_files(&harness.fs).len(), 1, "only what was put there");
}

#[test]
fn an_image_read_stops_one_byte_past_the_limit() {
    // Longer than the limit whatever a length on disk says, and not endless, so that a read that
    // does not stop fails here instead of running out of memory.
    let read = read_at_most(std::io::Read::take(std::io::repeat(7), 10_000), 100);
    assert_eq!(read.map(|bytes| bytes.len()).ok(), Some(101));
}

#[cfg(unix)]
#[gpui::test]
async fn test_a_link_to_a_device_is_refused_unread(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().expect("a folder");
    let link = folder.path().join("zero.png");
    std::os::unix::fs::symlink("/dev/zero", &link).expect("a link");
    let fs = project::RealFs::new(None, cx.executor());
    cx.executor().allow_parking();

    let saved = save_image(NewImage::File(link), &fs, folder.path(), 0).await;

    let refusal = saved
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(refusal.contains("not a regular file"), "{refusal:?}");
}

#[gpui::test]
async fn test_an_image_pasted_just_before_inline_code_goes_there(cx: &mut TestAppContext) {
    let mut harness = open_preview_of("Chạy `ls` đi.\n", cx).await;
    harness.open_at("`ls");
    copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());

    harness.press(paste_keys());

    let name = pasted_name(&harness);
    assert_eq!(harness.text(), format!("Chạy ![]({name})`ls` đi.\n"));
}

#[gpui::test]
async fn test_an_image_is_never_linked_inside_an_unclosed_fence_or_html(cx: &mut TestAppContext) {
    for document in ["Chữ.\n\n```\nmã\n", "Chữ.\n\n<!-- ghi chú\nmã\n"] {
        let mut harness = open_preview_of(document, cx).await;
        copy_image(&mut harness, ImageFormat::Png, PIXELS.to_vec());
        for open in [false, true] {
            if open {
                harness.open_at("mã");
                assert!(harness.block_text().is_some(), "{document:?}");
            }
            harness
                .preview
                .update(&mut harness.cx, |preview, _| preview.image_notice = None);

            harness.press(paste_keys());

            assert_eq!(harness.text(), document, "block open: {open}");
            let refusal = notice(&mut harness).unwrap_or_default();
            assert!(refusal.contains("code or HTML"), "{refusal:?}");
            assert_eq!(new_files(&harness.fs), Vec::<PathBuf>::new());
        }
    }
}
