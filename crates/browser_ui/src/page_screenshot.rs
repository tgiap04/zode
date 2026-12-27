//! Pictures of a page: taking one from the webview, and cutting one to what an
//! agent can read.

use anyhow::{Context as _, Result};
use i18n::mark;
use image::{DynamicImage, GenericImageView as _, ImageFormat, imageops::FilterType};
use std::io::Cursor;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::page_view::ScreenshotArea;

/// A model scales a longer side down to about this, and text with it.
const MAX_SIDE: u32 = 1568;
/// How many pictures one page may become.
const MAX_SLICES: u32 = 8;
/// How far down a page is pictured, in CSS pixels: what fills the slices at
/// the widest a slice can be.
pub(crate) const MAX_PAGE_HEIGHT: f64 = (MAX_SIDE * MAX_SLICES) as f64;

/// `png` no larger either way than a model looks at. Blocking.
pub(crate) fn fitted(png: &[u8]) -> Result<Vec<u8>> {
    let picture = read(png)?;
    let (width, height) = picture.dimensions();
    if width.max(height) <= MAX_SIDE {
        return Ok(png.to_vec());
    }
    encode(&picture.resize(MAX_SIDE, MAX_SIDE, FilterType::Triangle))
}

fn read(png: &[u8]) -> Result<DynamicImage> {
    let picture = image::load_from_memory_with_format(png, ImageFormat::Png)
        .context("reading the page's picture")?;
    let (width, height) = picture.dimensions();
    anyhow::ensure!(width > 0 && height > 0, mark("The page's picture is empty"));
    Ok(picture)
}

/// `png` as pictures an agent can read: no wider than a model looks at, and a
/// long page in slices from its top, since one tall picture would be scaled
/// down until nothing on it can be read. Blocking.
pub(crate) fn for_agent(png: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut picture = read(png)?;
    let (width, height) = picture.dimensions();
    if width > MAX_SIDE {
        let scaled = (u64::from(height) * u64::from(MAX_SIDE) / u64::from(width)).max(1);
        picture = picture.resize_exact(
            MAX_SIDE,
            u32::try_from(scaled).unwrap_or(u32::MAX),
            FilterType::Triangle,
        );
    }
    let (width, height) = picture.dimensions();
    (0..height.div_ceil(MAX_SIDE).min(MAX_SLICES))
        .map(|slice| {
            let top = slice * MAX_SIDE;
            encode(&picture.crop_imm(0, top, width, MAX_SIDE.min(height - top)))
        })
        .collect()
}

fn encode(picture: &DynamicImage) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    picture
        .write_to(&mut png, ImageFormat::Png)
        .context("writing the page's picture")?;
    Ok(png.into_inner())
}

#[cfg(target_os = "macos")]
pub(crate) use macos_webview::take;
#[cfg(target_os = "windows")]
pub(crate) use windows_webview::take;

#[cfg(target_os = "windows")]
mod windows_webview {
    use super::*;
    use crate::page_view::MAX_SCREENSHOT_SIDE;
    use base64::Engine as _;
    use futures::channel::oneshot;
    use serde_json::{Value, json};
    use webview2_com::{
        CallDevToolsProtocolMethodCompletedHandler, CoTaskMemPWSTR,
        Microsoft::Web::WebView2::Win32::ICoreWebView2,
    };
    use wry::WebViewExtWindows as _;

    /// Asks the page's engine for `method` of the DevTools protocol, which
    /// answers on this thread later. `then` is dropped unused if the page
    /// closes first.
    pub(crate) fn call_devtools(
        webview: &ICoreWebView2,
        method: &str,
        parameters: &Value,
        then: impl FnOnce(Result<Value>) + 'static,
    ) {
        let name = CoTaskMemPWSTR::from(method);
        let parameters = CoTaskMemPWSTR::from(parameters.to_string().as_str());
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new({
            let method = method.to_string();
            move |result, answer: String| {
                then(match result {
                    Ok(()) => serde_json::from_str(&answer)
                        .with_context(|| format!("reading the answer to {method}")),
                    Err(error) => Err(anyhow::anyhow!("{method} failed: {error} {answer}")),
                });
                Ok(())
            }
        }));
        // SAFETY: both strings outlive the call, which copies them, and the
        // handler is reference counted by whoever holds it.
        let called = unsafe {
            webview.CallDevToolsProtocolMethod(
                *name.as_ref().as_pcwstr(),
                *parameters.as_ref().as_pcwstr(),
                &handler,
            )
        };
        if let Err(error) = called {
            log::error!("could not ask the page for {method}: {error}");
        }
    }

    pub(crate) fn take(
        webview: &wry::WebView,
        area: ScreenshotArea,
    ) -> oneshot::Receiver<Result<Vec<u8>>> {
        let (sender, receiver) = oneshot::channel();
        let webview = webview.webview();
        let page = webview.clone();
        call_devtools(
            &webview,
            "Page.getLayoutMetrics",
            &json!({}),
            move |metrics| {
                let parameters =
                    match metrics.and_then(|metrics| capture_parameters(&metrics, area)) {
                        Ok(parameters) => parameters,
                        Err(error) => {
                            sender.send(Err(error)).ok();
                            return;
                        }
                    };
                call_devtools(
                    &page,
                    "Page.captureScreenshot",
                    &parameters,
                    move |answer| {
                        sender
                            .send(answer.and_then(|answer| picture_in(&answer)))
                            .ok();
                    },
                );
            },
        );
        receiver
    }

    fn picture_in(answer: &Value) -> Result<Vec<u8>> {
        let data = answer
            .get("data")
            .and_then(Value::as_str)
            .context(mark("The page answered without a picture"))?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .context("reading the page's picture")
    }

    /// The most a picture holds, about 270 MB of them: a page says itself how
    /// large its elements are.
    const MAX_PIXELS: f64 = 64. * 1024. * 1024.;

    /// The scale at which so many pixels fit.
    fn fitting(pixels: f64) -> f64 {
        (MAX_PIXELS / pixels.max(1.)).sqrt().min(1.)
    }

    /// What to ask `Page.captureScreenshot` for. A clip is placed in the whole
    /// document, wherever it is scrolled to, and measured as the page's zoom
    /// leaves it.
    fn capture_parameters(metrics: &Value, area: ScreenshotArea) -> Result<Value> {
        let number = |object: &str, field: &str| {
            metrics
                .get(object)
                .and_then(|object| object.get(field))
                .and_then(Value::as_f64)
                .with_context(|| format!("The page did not say its {object}.{field}"))
        };
        let zoom = number("cssVisualViewport", "zoom")?;
        let (device, css) = (
            number("layoutViewport", "clientWidth")?,
            number("cssLayoutViewport", "clientWidth")?,
        );
        let pixel_ratio = if device > 0. && css > 0. {
            device / css
        } else {
            1.
        };
        Ok(match area {
            ScreenshotArea::Visible => json!({ "format": "png" }),
            ScreenshotArea::WholePage { max_height } => {
                let width = number("cssContentSize", "width")?.min(MAX_SCREENSHOT_SIDE);
                let height = number("cssContentSize", "height")?.min(max_height);
                // At one pixel a CSS pixel: at a screen's own scale a long
                // page is more than the graphics card can draw at once.
                json!({
                    "format": "png",
                    "captureBeyondViewport": true,
                    "clip": {
                        "x": 0, "y": 0, "width": width * zoom, "height": height * zoom,
                        "scale": fitting(width * height) / pixel_ratio,
                    },
                })
            }
            ScreenshotArea::Rectangle {
                x,
                y,
                width,
                height,
            } => json!({
                "format": "png",
                "clip": {
                    "x": (x + number("cssLayoutViewport", "pageX")?) * zoom,
                    "y": (y + number("cssLayoutViewport", "pageY")?) * zoom,
                    "width": width * zoom, "height": height * zoom,
                    "scale": fitting(width * height * pixel_ratio * pixel_ratio),
                },
            }),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Of a page zoomed to 125 % on a screen at 160 %.
        fn metrics() -> Value {
            json!({
                "layoutViewport": { "clientWidth": 2560 },
                "cssVisualViewport": { "zoom": 1.25 },
                "cssLayoutViewport": { "clientWidth": 1280, "pageX": 0, "pageY": 400 },
                "cssContentSize": { "width": 1280, "height": 9000 },
            })
        }

        #[test]
        fn a_part_is_asked_for_where_it_is_in_the_document() {
            let area = ScreenshotArea::Rectangle {
                x: 10.,
                y: 20.,
                width: 30.,
                height: 40.,
            };
            let parameters = capture_parameters(&metrics(), area).unwrap();
            assert_eq!(
                parameters["clip"],
                json!({ "x": 12.5, "y": 525., "width": 37.5, "height": 50., "scale": 1. })
            );
            let huge = ScreenshotArea::Rectangle {
                x: 0.,
                y: 0.,
                width: 16_384.,
                height: 16_384.,
            };
            let parameters = capture_parameters(&metrics(), huge).unwrap();
            assert_eq!(
                parameters["clip"]["scale"], 0.25,
                "half of it at 2 pixels each"
            );
        }

        #[test]
        fn a_whole_page_is_cut_in_length_and_taken_at_one_pixel_a_css_pixel() {
            let area = ScreenshotArea::WholePage { max_height: 5000. };
            let parameters = capture_parameters(&metrics(), area).unwrap();
            assert_eq!(
                parameters["clip"],
                json!({ "x": 0, "y": 0, "width": 1600., "height": 6250., "scale": 0.5 })
            );
            assert_eq!(parameters["captureBeyondViewport"], true);
            assert!(capture_parameters(&json!({}), area).is_err());
        }
    }
}

#[cfg(target_os = "macos")]
mod macos_webview {
    use super::*;
    use block2::RcBlock;
    use futures::channel::oneshot;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage};
    use objc2_foundation::{NSDictionary, NSError, NSPoint, NSRect, NSSize};
    use objc2_web_kit::WKSnapshotConfiguration;
    use std::cell::Cell;
    use wry::WebViewExtMacOS as _;

    /// WebKit pictures only what it has laid out on screen, so the whole page
    /// is its visible part here.
    pub(crate) fn take(
        webview: &wry::WebView,
        area: ScreenshotArea,
    ) -> oneshot::Receiver<Result<Vec<u8>>> {
        let (sender, receiver) = oneshot::channel();
        let Some(main_thread) = MainThreadMarker::new() else {
            sender
                .send(Err(anyhow::anyhow!("not on the main thread")))
                .ok();
            return receiver;
        };
        // SAFETY: made and used on the main thread, as the marker shows.
        let configuration = unsafe { WKSnapshotConfiguration::new(main_thread) };
        if let ScreenshotArea::Rectangle {
            x,
            y,
            width,
            height,
        } = area
        {
            // SAFETY: plain properties, read and set on the main thread.
            unsafe {
                // The area is in the page's pixels, this in the view's.
                let zoom = webview.webview().pageZoom();
                configuration.setRect(NSRect::new(
                    NSPoint::new(x * zoom, y * zoom),
                    NSSize::new(width * zoom, height * zoom),
                ));
            }
        }
        // A block may be called more than once as far as its type says.
        let sender = Cell::new(Some(sender));
        let completed = RcBlock::new(move |picture: *mut NSImage, error: *mut NSError| {
            let Some(sender) = sender.take() else {
                return;
            };
            // SAFETY: WebKit hands over either object or null, alive for the
            // length of this call.
            let (picture, error) = unsafe { (picture.as_ref(), error.as_ref()) };
            sender
                .send(match (picture, error) {
                    (Some(picture), _) => png_of(picture),
                    (None, Some(error)) => Err(anyhow::anyhow!(i18n::tr_message!(
                        "The page could not be pictured: {error}",
                        error = error.localizedDescription()
                    ))),
                    (None, None) => Err(anyhow::anyhow!(mark("The page could not be pictured"))),
                })
                .ok();
        });
        // SAFETY: called on the main thread with objects that outlive the call;
        // WebKit copies the block.
        unsafe {
            webview
                .webview()
                .takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completed);
        }
        receiver
    }

    fn png_of(picture: &NSImage) -> Result<Vec<u8>> {
        let tiff = picture
            .TIFFRepresentation()
            .context("reading the page's picture")?;
        let bitmap =
            NSBitmapImageRep::imageRepWithData(&tiff).context("reading the page's picture")?;
        // SAFETY: an empty dictionary holds no value of a wrong type.
        let png = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        };
        Ok(png.context("writing the page's picture")?.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32) -> Vec<u8> {
        encode(&DynamicImage::new_rgb8(width, height)).unwrap()
    }

    fn sizes(pictures: &[Vec<u8>]) -> Vec<(u32, u32)> {
        pictures
            .iter()
            .map(|png| image::load_from_memory(png).unwrap().dimensions())
            .collect()
    }

    #[test]
    fn a_small_picture_keeps_its_size() {
        let pictures = for_agent(&picture(800, 600)).unwrap();
        assert_eq!(sizes(&pictures), [(800, 600)]);
    }

    #[test]
    fn a_wide_picture_is_scaled_down_in_proportion() {
        let pictures = for_agent(&picture(3136, 2000)).unwrap();
        assert_eq!(sizes(&pictures), [(1568, 1000)]);
        assert_eq!(sizes(&for_agent(&picture(4000, 1)).unwrap()), [(1568, 1)]);
    }

    #[test]
    fn a_long_page_comes_in_slices_and_not_without_end() {
        let pictures = for_agent(&picture(400, 1568 * 2 + 10)).unwrap();
        assert_eq!(sizes(&pictures), [(400, 1568), (400, 1568), (400, 10)]);
        assert_eq!(for_agent(&picture(10, 1568 * 9)).unwrap().len(), 8);
    }

    #[test]
    fn one_picture_is_scaled_to_fit_both_ways() {
        let small = picture(800, 600);
        assert_eq!(fitted(&small).unwrap(), small);
        assert_eq!(
            sizes(&[fitted(&picture(300, 3136)).unwrap()]),
            [(150, 1568)]
        );
    }

    #[test]
    fn what_is_not_a_picture_is_an_error() {
        assert!(for_agent(b"<html>").is_err() && fitted(b"").is_err());
    }
}
