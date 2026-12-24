//! What an image saved beside a document is called, how it is linked, and how it is written.

use std::io::{Cursor, Read};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use gpui::{Image, ImageFormat};
use project::{CreateOptions, Fs, RemoveOptions};
use util::ResultExt as _;

/// What Orca accepts for a picture from the clipboard.
pub(crate) const MAX_IMAGE_BYTES: u64 = 18 * 1024 * 1024;

const EXTENSIONS: [&str; 11] = [
    "png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "tif", "tiff", "ico", "avif",
];
/// Short of the 255 bytes most file systems allow, to leave room for a number.
const MAX_NAME_BYTES: usize = 200;

/// The name to save a picked or dropped file under, or `None` when it is not an image. The name
/// comes from outside, so nothing in it may lead out of the folder it is written to.
pub(crate) fn file_name_for(original: &str) -> Option<String> {
    let name = original.rsplit(['/', '\\']).next()?;
    let (stem, extension) = name.rsplit_once('.')?;
    if !EXTENSIONS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(extension))
    {
        return None;
    }
    let stem = stem
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    let stem = stem.trim_matches(['.', ' ']);
    let room = MAX_NAME_BYTES.saturating_sub(extension.len() + 1);
    let stem = stem
        .get(..stem.floor_char_boundary(room))
        .unwrap_or(stem)
        .trim_end_matches(['.', ' ']);
    let stem = if stem.is_empty() { "image" } else { stem };
    let prefix = if is_reserved_on_windows(stem) {
        "_"
    } else {
        ""
    };
    Some(format!("{prefix}{stem}.{extension}"))
}

/// Windows reads these as devices, whatever follows the first dot.
fn is_reserved_on_windows(stem: &str) -> bool {
    let device = stem.split('.').next().unwrap_or(stem).trim_end();
    let device = device.to_ascii_uppercase();
    matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|port| {
            device
                .strip_prefix(port)
                .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
        })
}

/// The `copy`th name to try: `name.ext`, then `name copy.ext`, then `name copy 2.ext`, as Orca
/// names them.
pub(crate) fn numbered_name(name: &str, copy: usize) -> String {
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    };
    match copy {
        0 => name.to_string(),
        1 => format!("{stem} copy{extension}"),
        _ => format!("{stem} copy {copy}{extension}"),
    }
}

/// The link to the file `name` in the document's own folder.
pub(crate) fn link_to(name: &str) -> String {
    format!("![]({})", urlencoding::encode(name))
}

/// The bytes and extension to save for a picture off the clipboard. Screenshots arrive as bitmaps
/// or TIFFs, which are large and which not every Markdown reader draws.
pub(crate) fn clipboard_file(image: Image) -> Result<(Vec<u8>, &'static str)> {
    let source_format = match image.format {
        ImageFormat::Png => return Ok((image.bytes, "png")),
        ImageFormat::Jpeg => return Ok((image.bytes, "jpg")),
        ImageFormat::Gif => return Ok((image.bytes, "gif")),
        ImageFormat::Webp => return Ok((image.bytes, "webp")),
        ImageFormat::Svg => return Ok((image.bytes, "svg")),
        ImageFormat::Ico => return Ok((image.bytes, "ico")),
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        ImageFormat::Tiff => image::ImageFormat::Tiff,
        ImageFormat::Pnm => image::ImageFormat::Pnm,
    };
    let mut png = Cursor::new(Vec::new());
    image::load_from_memory_with_format(&image.bytes, source_format)
        .and_then(|picture| picture.write_to(&mut png, image::ImageFormat::Png))
        .context("the picture on the clipboard cannot be read")?;
    Ok((png.into_inner(), "png"))
}

/// Reads `source`, stopping one byte past `limit`: enough to tell that it holds too much.
pub(crate) fn read_at_most(source: impl Read, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Writes `bytes` to a file of `directory` that was not there, and returns the name it got.
pub(crate) async fn save_new_file(
    fs: &dyn Fs,
    directory: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<String> {
    for copy in 0..1000 {
        let candidate = numbered_name(name, copy);
        let path = directory.join(&candidate);
        if fs.metadata(&path).await?.is_some() {
            continue;
        }
        // Fails rather than replaces a file that appeared in the meantime.
        fs.create_file(&path, CreateOptions::default()).await?;
        if let Err(error) = fs.write(&path, bytes).await {
            fs.remove_file(&path, RemoveOptions::default())
                .await
                .log_err();
            return Err(error);
        }
        return Ok(candidate);
    }
    bail!("there is no free name for {name}")
}
