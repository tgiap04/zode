//! Clearing a profile's site data. The debugging protocol clears only what it
//! can name, and nothing lists the sites a profile keeps something for; an
//! extension's `chrome.browsingData` clears them all.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, ensure};
use futures::executor::block_on;
use serde_json::{Value, json};

use crate::Browser;
use crate::connection::{lock, within};

const CLEARING_LIMIT: Duration = Duration::from_secs(60);
const MANIFEST: &str = r#"{"manifest_version":3,"name":"Zode data clearing","version":"1",
"permissions":["browsingData"],"background":{"service_worker":"worker.js"}}"#;
/// Undefined until the worker has been given the API.
const CLEAR: &str = "globalThis.chrome?.browsingData?.remove({since: 0}, {cache: true, cacheStorage: true, \
                     cookies: true, fileSystems: true, formData: true, history: true, \
                     indexedDB: true, localStorage: true, serviceWorkers: true, webSQL: true})\
                     .then(() => true)";

fn remove_folder(folder: &Path) {
    if let Err(error) = std::fs::remove_dir_all(folder) {
        log::warn!("couldn't remove {}: {error}", folder.display());
    }
}

/// Two at once would take each other's extension out.
static CLEARING: Mutex<()> = Mutex::new(());

impl Browser {
    /// Blocks the calling thread until the data is cleared.
    pub(crate) fn clear_data(&self) -> Result<()> {
        let _one_at_a_time = lock(&CLEARING);
        block_on(self.clear_all_data())
    }

    async fn clear_all_data(&self) -> Result<()> {
        // What signs the user in goes even where the browser takes no extension.
        let cookies = self.call(None, "Storage.clearCookies", json!({}));
        self.in_time("clear its cookies", cookies).await?;
        let folder = self.data_directory().join("zode-clear-data");
        std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(folder.join("manifest.json"), MANIFEST))
            .and_then(|()| std::fs::write(folder.join("worker.js"), ""))
            .with_context(|| format!("couldn't write {}", folder.display()))?;
        // Nothing about this extension is worth ending every tab for.
        let id = self
            .in_time("load an extension", self.load_unpacked(&folder, true))
            .await;
        if id.is_err() {
            remove_folder(&folder);
        }
        let id = id?;
        let cleared = within(CLEARING_LIMIT, self.clear_with(&id))
            .await
            .unwrap_or_else(|| Err(anyhow!("clearing the browser's data took too long")));
        let removed = self
            .in_time("remove an extension", self.uninstall(&id))
            .await;
        remove_folder(&folder);
        cleared.and(removed)
    }

    async fn clear_with(&self, extension: &str) -> Result<()> {
        let address = format!("chrome-extension://{extension}/");
        let worker = loop {
            let targets = self
                .call(
                    None,
                    "Target.getTargets",
                    json!({"filter": [{"type": "service_worker"}]}),
                )
                .await?;
            let worker = targets["targetInfos"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|target| {
                    target["url"]
                        .as_str()
                        .is_some_and(|url| url.starts_with(&address))
                });
            if let Some(worker) = worker {
                break worker["targetId"].clone();
            }
            // Nothing says when it has started; this is a thread of its own.
            std::thread::sleep(Duration::from_millis(20));
        };
        let session = self
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": worker, "flatten": true}),
            )
            .await?;
        let clear = json!({"expression": CLEAR, "awaitPromise": true, "returnByValue": true});
        loop {
            let answer = self
                .call(
                    session["sessionId"].as_str(),
                    "Runtime.evaluate",
                    clear.clone(),
                )
                .await?;
            if answer["result"]["type"] != "undefined" {
                ensure!(
                    answer["result"]["value"] == Value::Bool(true),
                    "the browser did not clear its data: {}",
                    answer["exceptionDetails"]["exception"]["description"]
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}
