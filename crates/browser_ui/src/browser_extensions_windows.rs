//! Extensions in WebView2, which keeps them with a profile's data once they
//! are added and loads them again from their folders by itself.

use crate::browser_profiles::all_or_errors;
use anyhow::{Context as _, Result};
use browser_data::Extension;
use futures::channel::oneshot;
use i18n::{mark, tr_message};
use webview2_com::{
    BrowserExtensionRemoveCompletedHandler, CoTaskMemPWSTR,
    Microsoft::Web::WebView2::Win32::{
        GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2_13,
        ICoreWebView2BrowserExtension, ICoreWebView2Profile7,
    },
    ProfileAddBrowserExtensionCompletedHandler, ProfileGetBrowserExtensionsCompletedHandler,
    take_pwstr,
};
use windows_core::{Interface as _, PCWSTR, PWSTR};

/// Part of the runtime, which lists them with the others and refuses to remove
/// them: its clipboard and its PDF viewer.
const BUILT_IN: [&str; 2] = [
    "dgiklkfkllikcanfonkcabmbdfmgleag",
    "mhjfbmdgcfjbbpaeojofohoefgiehjai",
];

/// The version of the installed runtime, such as `142.0.3595.94`.
pub(crate) fn runtime_version() -> Result<String> {
    let mut version = PWSTR::null();
    // SAFETY: hands over a string that `take_pwstr` copies and frees.
    unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut version)? };
    let version = take_pwstr(version);
    // A preview channel's name follows the number.
    let number = version.split(' ').next().unwrap_or_default();
    anyhow::ensure!(!number.is_empty(), mark("WebView2 gave no version"));
    Ok(number.to_string())
}

/// Makes `wanted` the extensions of the page's profile, and also says whether
/// one was added. `renewed` is added again even if it is there: its files
/// changed. Removing it first would delete what it stored.
///
/// Its calls run WebView2's message loop, so it is never awaited in an update.
pub(crate) async fn sync(
    webview: &ICoreWebView2,
    wanted: &[Extension],
    renewed: Option<&str>,
) -> (bool, Result<()>) {
    let mut added = false;
    let synced = sync_into(webview, wanted, renewed, &mut added).await;
    (added, synced)
}

async fn sync_into(
    webview: &ICoreWebView2,
    wanted: &[Extension],
    renewed: Option<&str>,
    added: &mut bool,
) -> Result<()> {
    // SAFETY: a plain query of a live webview.
    let profile = unsafe { webview.cast::<ICoreWebView2_13>()?.Profile()? }
        .cast::<ICoreWebView2Profile7>()
        .context(mark(
            "This version of the WebView2 runtime has no support for extensions",
        ))?;
    let mut present = Vec::new();
    let mut errors = Vec::new();
    for (id, extension) in installed(&profile).await? {
        if BUILT_IN.contains(&id.as_str()) {
            continue;
        }
        if !wanted.iter().any(|wanted| wanted.id == id) {
            if let Err(error) = remove(&extension).await {
                errors.push(error.context(mark("The browser kept an extension")));
            }
        } else if renewed != Some(id.as_str()) {
            present.push(id);
        }
    }
    for extension in wanted {
        if !present.contains(&extension.id) {
            match add(&profile, extension).await {
                Ok(()) => *added = true,
                Err(error) => errors.push(error.context(tr_message!(
                    "The browser did not take {name}",
                    name = extension.name
                ))),
            }
        }
    }
    all_or_errors(errors)
}

async fn installed(
    profile: &ICoreWebView2Profile7,
) -> Result<Vec<(String, ICoreWebView2BrowserExtension)>> {
    let (sender, receiver) = oneshot::channel();
    let handler =
        ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |result, list| {
            sender.send(result.map(|()| list)).ok();
            Ok(())
        }));
    // SAFETY: the handler is reference counted by whoever holds it.
    unsafe { profile.GetBrowserExtensions(&handler)? };
    let Some(list) = receiver.await?? else {
        return Ok(Vec::new());
    };
    let mut count = 0;
    // SAFETY: `count` outlives the call that writes it.
    unsafe { list.Count(&mut count)? };
    (0..count)
        .map(|index| {
            let mut id = PWSTR::null();
            // SAFETY: the index is within the list, and `Id` hands over a
            // string that `take_pwstr` copies and frees.
            let extension = unsafe {
                let extension = list.GetValueAtIndex(index)?;
                extension.Id(&mut id)?;
                extension
            };
            Ok((take_pwstr(id), extension))
        })
        .collect()
}

async fn remove(extension: &ICoreWebView2BrowserExtension) -> Result<()> {
    let (sender, receiver) = oneshot::channel();
    let handler = BrowserExtensionRemoveCompletedHandler::create(Box::new(move |result| {
        sender.send(result).ok();
        Ok(())
    }));
    // SAFETY: the handler is reference counted by whoever holds it.
    unsafe { extension.Remove(&handler)? };
    Ok(receiver.await??)
}

async fn add(profile: &ICoreWebView2Profile7, extension: &Extension) -> Result<()> {
    let folder = CoTaskMemPWSTR::from(extension.folder.to_string_lossy().as_ref());
    let (sender, receiver) = oneshot::channel();
    let handler = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |result, _| {
        sender.send(result).ok();
        Ok(())
    }));
    // SAFETY: the folder's name outlives the call, which copies it, and the
    // handler is reference counted by whoever holds it.
    unsafe { profile.AddBrowserExtension(*folder.as_ref().as_pcwstr(), &handler)? };
    Ok(receiver.await??)
}
