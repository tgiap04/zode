mod crx;
mod package;

use std::{
    collections::BTreeSet,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use i18n::mark;
use serde_json::{Map, Value};
use url::Url;

const MANIFEST: &str = "manifest.json";
/// What a manifest says is shown to the user, so there is an end to it. Far
/// more than any real extension has.
const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
/// Four numbers of ten digits, and the dots between them: leading zeros would
/// make one as long as the file.
const MAX_VERSION: usize = 43;
const MAX_NAME: usize = 100;
const MAX_DESCRIPTION: usize = 500;
const MAX_ENTRIES: usize = 5_000;
const MAX_ENTRY: usize = 300;
const INSTALLED: &str = ".installed";
const DEVTOOLS_PAGE: &str = "devtools_page";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extension {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub permissions: Vec<String>,
    /// The sites it may read and change.
    pub sites: Vec<String>,
    /// What it may ask for once it runs, sites included.
    pub optional: Vec<String>,
    /// Both pages are relative to the extension's own root.
    pub popup: Option<String>,
    pub options: Option<String>,
    pub folder: PathBuf,
}

/// The extension id in a Chrome Web Store link, or the id itself.
pub fn store_id(text: &str) -> Option<String> {
    let text = text.trim();
    if crx::is_id(text) {
        return Some(text.to_string());
    }
    let url = Url::parse(text).ok()?;
    let prefix = match (url.scheme(), url.host_str()?) {
        ("https", "chromewebstore.google.com") => "/detail/",
        ("https", "chrome.google.com") => "/webstore/detail/",
        _ => return None,
    };
    let id = url.path().strip_prefix(prefix)?.trim_end_matches('/');
    let id = id.rsplit('/').next()?;
    crx::is_id(id).then(|| id.to_string())
}

pub fn download_url(id: &str, chromium_version: &str) -> String {
    let query = format!("id={id}&installsource=ondemand&uc=");
    Url::parse_with_params(
        "https://clients2.google.com/service/update2/crx",
        [
            ("response", "redirect"),
            ("acceptformat", "crx3"),
            ("prodversion", chromium_version),
            ("x", query.as_str()),
        ],
    )
    .map(String::from)
    .unwrap_or_default()
}

/// Verifies a downloaded package and unpacks it into `into/<id>`.
pub fn install_crx(bytes: &[u8], id: &str, into: &Path) -> Result<Extension> {
    if !crx::is_id(id) {
        bail!(mark("That is not an extension id."));
    }
    let verified = crx::verify(bytes, id)?;
    let staging = package::staging(into)?;
    package::unpack(verified.archive, staging.path(), package::LIMITS)?;
    finish(staging, &into.join(id), verified.public_key)
}

/// Copies an unpacked extension into `into/<id>`.
pub fn install_folder(source: &Path, into: &Path) -> Result<Extension> {
    let source = std::fs::canonicalize(source).context(mark("That folder could not be opened."))?;
    let manifest = read_manifest(&source)?;
    let key = match declared_key(&manifest)? {
        Some(key) => key,
        // Chromium derives the id from `key`, so writing one derived from where
        // the folder came from keeps the id the same across installs. A browser
        // does not check that it is a real public key for an unpacked folder.
        None => format!("zode-unpacked:{}", source.display()).into_bytes(),
    };
    if resolved(into)?.starts_with(&source) {
        bail!(mark(
            "Choose an extension folder outside the place Zode keeps extensions."
        ));
    }
    let staging = package::staging(into)?;
    package::copy(&source, staging.path(), package::LIMITS)?;
    finish(staging, &into.join(crx::id_of(&key)), &key)
}

pub fn read(folder: &Path) -> Result<Extension> {
    let manifest = read_manifest(folder)?;
    let id = match declared_key(&manifest)? {
        Some(key) => crx::id_of(&key),
        None => folder
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| crx::is_id(name))
            .map_or_else(
                || crx::id_of(folder.display().to_string().as_bytes()),
                str::to_string,
            ),
    };
    describe(folder, &manifest, id)
}

/// Held while an extension in `folder` is replaced, and to read which are there.
pub fn lock_installed(folder: &Path) -> std::io::Result<std::fs::File> {
    crate::lock(&folder.join(INSTALLED))
}

/// Where `path` would be once created, with links in its existing part followed.
fn resolved(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    for ancestor in path.ancestors() {
        if let Ok(existing) = std::fs::canonicalize(ancestor) {
            return Ok(existing.join(path.strip_prefix(ancestor)?));
        }
    }
    Ok(path)
}

fn finish(staging: tempfile::TempDir, destination: &Path, key: &[u8]) -> Result<Extension> {
    let mut manifest = read_manifest(staging.path())?;
    manifest.insert(
        "key".to_string(),
        base64::engine::general_purpose::STANDARD.encode(key).into(),
    );
    // Refuses a broken manifest before it replaces a working install.
    describe(staging.path(), &manifest, crx::id_of(key))?;
    std::fs::write(
        staging.path().join(MANIFEST),
        serde_json::to_vec_pretty(&manifest)?,
    )
    .context(mark("Could not write the extension's manifest."))?;
    package::swap_in(staging, destination)?;
    read(destination)
}

/// Chromium accepts comments in a manifest, so this does too.
fn read_json(path: &Path) -> Option<Value> {
    let contents = crate::retry_while_busy(|| {
        let mut contents = Vec::new();
        std::fs::File::open(path)?
            .take(MAX_JSON_BYTES as u64 + 1)
            .read_to_end(&mut contents)?;
        Ok(contents)
    })
    .ok()
    .filter(|contents| contents.len() <= MAX_JSON_BYTES)?;
    let contents = contents.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&contents);
    serde_json_lenient::from_slice(contents).ok()
}

fn read_manifest(folder: &Path) -> Result<Map<String, Value>> {
    let path = folder.join(MANIFEST);
    if !path.is_file() {
        bail!(mark("That extension has no manifest.json."));
    }
    match read_json(&path) {
        Some(Value::Object(manifest)) => Ok(manifest),
        _ => Err(anyhow!(mark(
            "The extension's manifest.json cannot be read."
        ))),
    }
}

fn declared_key(manifest: &Map<String, Value>) -> Result<Option<Vec<u8>>> {
    manifest
        .get("key")
        .map(|key| {
            key.as_str()
                .and_then(|key| base64::engine::general_purpose::STANDARD.decode(key).ok())
                .context(mark("The extension's manifest.json has a damaged key."))
        })
        .transpose()
}

fn describe(folder: &Path, manifest: &Map<String, Value>, id: String) -> Result<Extension> {
    if !matches!(
        manifest.get("manifest_version").and_then(Value::as_i64),
        Some(2 | 3)
    ) {
        bail!(mark(
            "The extension uses a manifest version this browser cannot load."
        ));
    }
    let text = |key: &str| manifest.get(key).and_then(Value::as_str);
    let version = text("version")
        .filter(|version| {
            version.len() <= MAX_VERSION
                && version.split('.').count() <= 4
                && version.split('.').all(|part| part.parse::<u32>().is_ok())
        })
        .context(mark("The extension's manifest.json has no valid version."))?;
    let name = text("name")
        .filter(|name| !name.trim().is_empty())
        .context(mark("The extension's manifest.json has no name."))?;
    let strings = |value: Option<&Value>| -> Vec<String> {
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.as_str().map(str::to_string))
            .collect()
    };
    let (mut sites, mut permissions): (BTreeSet<String>, Vec<String>) = {
        let (hosts, permissions): (Vec<String>, Vec<String>) = strings(manifest.get("permissions"))
            .into_iter()
            .partition(|entry| entry == "<all_urls>" || entry.contains("://"));
        (hosts.into_iter().collect(), permissions)
    };
    sites.extend(strings(manifest.get("host_permissions")));
    let scripts = manifest.get("content_scripts").and_then(Value::as_array);
    for script in scripts.into_iter().flatten() {
        sites.extend(strings(script.get("matches")));
    }
    // Named elsewhere in a manifest, but as much of a permission as the rest.
    if manifest.contains_key(DEVTOOLS_PAGE) {
        permissions.push(DEVTOOLS_PAGE.to_string());
    }
    let mut optional = strings(manifest.get("optional_permissions"));
    optional.extend(strings(manifest.get("optional_host_permissions")));
    // Cutting these short would have the user agree to less than is asked for.
    let mut asked = sites.iter().chain(&permissions).chain(&optional);
    if sites.len() + permissions.len() + optional.len() > MAX_ENTRIES
        || asked.any(|entry| entry.len() > MAX_ENTRY)
    {
        bail!(mark(
            "The extension's manifest.json asks for more than can be shown."
        ));
    }
    let cut = |text: String, most: usize| {
        if text.chars().count() <= most {
            return text;
        }
        let mut cut: String = text.chars().take(most - 1).collect();
        cut.push('…');
        cut
    };
    let page = |pointers: &[(&str, &str)]| {
        pointers
            .iter()
            .find_map(|(section, key)| {
                let value = if section.is_empty() {
                    manifest.get(*key)
                } else {
                    manifest.get(*section)?.get(key)
                };
                value?.as_str()
            })
            .and_then(package_page)
    };
    Ok(Extension {
        id,
        name: cut(localized(folder, manifest, name), MAX_NAME),
        version: version.to_string(),
        description: cut(
            localized(folder, manifest, text("description").unwrap_or_default()),
            MAX_DESCRIPTION,
        ),
        permissions,
        sites: sites.into_iter().collect(),
        optional,
        popup: page(&[
            ("action", "default_popup"),
            ("browser_action", "default_popup"),
            ("page_action", "default_popup"),
        ]),
        options: page(&[("options_ui", "page"), ("", "options_page")]),
        folder: folder.to_path_buf(),
    })
}

/// A page the package names is opened in the browser, so anything that could
/// point outside the package is dropped. A leading slash means the package's
/// root, as it does in Chromium.
fn package_page(page: &str) -> Option<String> {
    let relative = page.strip_prefix('/').unwrap_or(page);
    if relative != relative.trim()
        || relative.contains('\\')
        || relative.chars().any(char::is_control)
    {
        return None;
    }
    let path = relative.split(['?', '#']).next()?;
    // A colon would make it a URL of its own; an empty segment, another host.
    let stays_inside = !path.contains(':')
        && path.split('/').all(|segment| {
            let lowercase = segment.to_ascii_lowercase();
            !matches!(segment, "" | "." | "..")
                && !["%2e", "%2f", "%5c"]
                    .iter()
                    .any(|escape| lowercase.contains(escape))
        });
    stays_inside.then(|| relative.to_string())
}

/// Resolves `__MSG_name__` from the package's `_locales`.
fn localized(folder: &Path, manifest: &Map<String, Value>, text: &str) -> String {
    let Some(wanted) = text
        .strip_prefix("__MSG_")
        .and_then(|rest| rest.strip_suffix("__"))
    else {
        return text.to_string();
    };
    let default_locale = manifest.get("default_locale").and_then(Value::as_str);
    default_locale
        .into_iter()
        .chain(["en", "en_US"])
        // The locale becomes part of a path.
        .filter(|locale| {
            locale
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "_-".contains(character))
        })
        .find_map(|locale| {
            let messages = read_json(&folder.join("_locales").join(locale).join("messages.json"))?;
            let (_, entry) = messages
                .as_object()?
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(wanted))?;
            Some(entry.get("message")?.as_str()?.to_string())
        })
        .unwrap_or_else(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crx::tests::{Signer, build_crx, zip_of};
    use std::fs;

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    #[test]
    fn a_store_id_is_taken_from_an_id_or_a_store_link() {
        for link in [
            ID.to_string(),
            format!("  {ID}  "),
            format!("https://chromewebstore.google.com/detail/some-name/{ID}"),
            format!("https://chromewebstore.google.com/detail/{ID}?hl=en#reviews"),
            format!("https://chrome.google.com/webstore/detail/some-name/{ID}/"),
        ] {
            assert_eq!(store_id(&link).as_deref(), Some(ID), "{link}");
        }
        for text in [
            "",
            "abcdefghijklmnopabcdefghijklmnoq",
            "abcdefghijklmnop",
            "../bcdefghijklmnopabcdefghijklmnop",
            &format!("https://evil.com/detail/name/{ID}"),
            &format!("https://chrome.google.com/other/{ID}"),
            &format!("ftp://chromewebstore.google.com/detail/{ID}"),
        ] {
            assert_eq!(store_id(text), None, "{text}");
        }
    }

    #[test]
    fn the_download_link_names_the_extension_and_the_browser_version() -> Result<()> {
        let link = url::Url::parse(&download_url(ID, "130.0.6723.70"))?;
        assert_eq!(link.host_str(), Some("clients2.google.com"));
        assert_eq!(link.path(), "/service/update2/crx");
        let query: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
        assert_eq!(query.get("response").map(String::as_str), Some("redirect"));
        assert_eq!(query.get("acceptformat").map(String::as_str), Some("crx3"));
        assert_eq!(
            query.get("prodversion").map(String::as_str),
            Some("130.0.6723.70")
        );
        assert_eq!(
            query.get("x"),
            Some(&format!("id={ID}&installsource=ondemand&uc="))
        );
        Ok(())
    }

    fn manifest(version: &str) -> String {
        serde_json::json!({
            "manifest_version": 3,
            "name": "Test extension",
            "version": version,
        })
        .to_string()
    }

    fn package(signer: &Signer, files: &[(&str, &[u8])]) -> Result<Vec<u8>> {
        build_crx(&zip_of(files)?, &signer.id(), &[signer])
    }

    /// All that is in `folder` but its lock.
    fn entry_names(folder: &Path) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(folder)? {
            names.push(entry?.file_name().to_string_lossy().into_owned());
        }
        names.retain(|name| name != ".installed.lock");
        names.sort();
        Ok(names)
    }

    #[test]
    fn a_package_is_unpacked_under_its_id_with_its_key_written_down() -> Result<()> {
        let base = tempfile::tempdir()?;
        let into = base.path().join("extensions");
        let signer = Signer::ecdsa()?;
        let text = manifest("1.2.3");
        let bytes = package(
            &signer,
            &[
                ("manifest.json", text.as_bytes()),
                ("scripts/run.js", b"run()"),
            ],
        )?;
        let extension = install_crx(&bytes, &signer.id(), &into)?;
        assert_eq!(extension.id, signer.id());
        assert_eq!(extension.folder, into.join(signer.id()));
        assert_eq!(extension.version, "1.2.3");
        assert_eq!(fs::read(extension.folder.join("scripts/run.js"))?, b"run()");
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(extension.folder.join("manifest.json"))?)?;
        let key = written
            .get("key")
            .and_then(|key| key.as_str())
            .unwrap_or_default();
        use base64::Engine as _;
        assert_eq!(
            base64::engine::general_purpose::STANDARD.decode(key)?,
            signer.public_key
        );
        assert_eq!(read(&extension.folder)?, extension);
        assert_eq!(entry_names(&into)?, [signer.id()]);
        Ok(())
    }

    #[test]
    fn a_package_with_the_stores_proof_beside_its_own_still_installs() -> Result<()> {
        let into = tempfile::tempdir()?;
        let own = Signer::ecdsa()?;
        let store = Signer::rsa()?;
        let text = manifest("1");
        let archive = zip_of(&[("manifest.json", text.as_bytes())])?;
        let bytes = build_crx(&archive, &own.id(), &[&store, &own])?;
        let extension = install_crx(&bytes, &own.id(), into.path())?;
        assert_eq!(extension.id, own.id());
        assert_eq!(entry_names(into.path())?, [own.id()]);
        Ok(())
    }

    #[test]
    fn an_installed_folder_is_replaced_only_by_a_complete_one() -> Result<()> {
        let base = tempfile::tempdir()?;
        let into = base.path().to_path_buf();
        let signer = Signer::ecdsa()?;
        let first = manifest("1.0");
        let second = manifest("2.0");
        let one = package(
            &signer,
            &[("manifest.json", first.as_bytes()), ("old.js", b"old")],
        )?;
        let two = package(&signer, &[("manifest.json", second.as_bytes())])?;
        install_crx(&one, &signer.id(), &into)?;
        let extension = install_crx(&two, &signer.id(), &into)?;
        assert_eq!(extension.version, "2.0");
        assert!(!extension.folder.join("old.js").exists());
        assert_eq!(entry_names(&into)?, [signer.id()]);

        for (broken, expected) in [
            (
                vec![("other.js", &b"x"[..])],
                "That extension has no manifest.json.",
            ),
            (
                vec![("manifest.json", &b"{ not json"[..])],
                "manifest.json cannot be read",
            ),
            (
                vec![(
                    "manifest.json",
                    &br#"{"name":"x","manifest_version":3}"#[..],
                )],
                "has no valid version",
            ),
            (
                vec![(
                    "manifest.json",
                    &br#"{"name":"x","manifest_version":1,"version":"3"}"#[..],
                )],
                "a manifest version this browser cannot load",
            ),
            (
                vec![
                    ("manifest.json", second.as_bytes()),
                    ("../escape", &b"x"[..]),
                ],
                "unsafe file name",
            ),
        ] {
            let bytes = package(&signer, &broken)?;
            let error = install_crx(&bytes, &signer.id(), &into)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(error.contains(expected), "{broken:?}: {error:?}");
            assert_eq!(read(&extension.folder)?.version, "2.0");
            assert_eq!(entry_names(&into)?, [signer.id()]);
        }
        Ok(())
    }

    #[test]
    fn a_package_for_another_id_is_refused() -> Result<()> {
        let base = tempfile::tempdir()?;
        let signer = Signer::ecdsa()?;
        let text = manifest("1");
        let bytes = package(&signer, &[("manifest.json", text.as_bytes())])?;
        let into = base.path().join("extensions");
        for (id, expected) in [
            (ID, "belongs to a different extension"),
            ("../evil", "That is not an extension id."),
        ] {
            let error = install_crx(&bytes, id, &into)
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(error.contains(expected), "{id}: {error:?}");
        }
        assert!(entry_names(base.path())?.is_empty());
        Ok(())
    }

    fn folder_with(files: &[(&str, &str)]) -> Result<tempfile::TempDir> {
        let folder = tempfile::tempdir()?;
        for (name, contents) in files {
            let path = folder.path().join(name);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(path, contents)?;
        }
        Ok(folder)
    }

    #[test]
    fn names_permissions_sites_and_pages_come_from_the_manifest() -> Result<()> {
        let folder = folder_with(&[
            (
                "manifest.json",
                "\u{feff}{
                    // Chromium allows comments here.
                    \"manifest_version\": 2,
                    \"name\": \"__MSG_appName__\",
                    \"description\": \"__MSG_App_Description__\",
                    \"version\": \"4.5\",
                    \"default_locale\": \"de\",
                    \"permissions\": [\"storage\", \"<all_urls>\", \"https://a.com/*\", 3],
                    \"host_permissions\": [\"https://a.com/*\", \"*://b.com/*\"],
                    \"content_scripts\": [{\"matches\": [\"https://c.com/*\"]}],
                    \"browser_action\": {\"default_popup\": \"/ui/popup.html?tab=1\"},
                    \"options_page\": \"options.html\"
                }",
            ),
            (
                "_locales/de/messages.json",
                r#"{"APPNAME":{"message":"Meine Erweiterung"},"app_description":{"message":"Hilft"}}"#,
            ),
        ])?;
        let extension = read(folder.path())?;
        assert_eq!(extension.name, "Meine Erweiterung");
        assert_eq!(extension.description, "Hilft");
        assert_eq!(extension.permissions, ["storage"]);
        assert_eq!(
            extension.sites,
            [
                "*://b.com/*",
                "<all_urls>",
                "https://a.com/*",
                "https://c.com/*"
            ]
        );
        assert_eq!(extension.popup.as_deref(), Some("ui/popup.html?tab=1"));
        assert_eq!(extension.options.as_deref(), Some("options.html"));
        Ok(())
    }

    /// What a manifest says is drawn for the user to agree to, and again in
    /// every list of what is installed.
    #[test]
    fn a_manifest_says_no_more_than_can_be_shown() -> Result<()> {
        let manifest = |name: &str, sites: &[String]| {
            let sites: Vec<_> = sites.iter().map(|site| format!("{site:?}")).collect();
            format!(
                r#"{{"manifest_version": 3, "version": "1", "name": "{name}",
                    "description": "{name}", "host_permissions": [{}]}}"#,
                sites.join(",")
            )
        };
        let read_with = |name: &str, sites: &[String]| {
            let folder = folder_with(&[("manifest.json", &manifest(name, sites))])?;
            read(folder.path())
        };
        let sites = |count: usize| -> Vec<String> {
            (0..count)
                .map(|index| format!("https://{index}.test/*"))
                .collect()
        };

        let long = read_with(&"n".repeat(MAX_DESCRIPTION * 2), &[])?;
        assert_eq!(long.name.chars().count(), MAX_NAME);
        assert_eq!(long.description.chars().count(), MAX_DESCRIPTION);
        assert!(long.name.ends_with('…') && long.description.ends_with('…'));
        let short = read_with(&"n".repeat(MAX_NAME), &sites(MAX_ENTRIES))?;
        assert_eq!(short.name, "n".repeat(MAX_NAME));
        assert_eq!(short.sites.len(), MAX_ENTRIES);

        for too_much in [
            sites(MAX_ENTRIES + 1),
            vec![format!("https://a.test/{}", "p".repeat(MAX_ENTRY))],
        ] {
            let error = read_with("Many", &too_much).unwrap_err().to_string();
            assert!(error.contains("more than can be shown"), "{error}");
        }

        // As many leading zeros as there is room for are a number all the same.
        let zeros = format!(
            r#"{{"manifest_version": 3, "name": "Zeros", "version": "{}1.0"}}"#,
            "0".repeat(1000)
        );
        let folder = folder_with(&[("manifest.json", &zeros)])?;
        let error = read(folder.path()).unwrap_err().to_string();
        assert!(error.contains("no valid version"), "{error}");
        let longest = r#"{"manifest_version": 3, "name": "Long", "version": "4294967295.4294967295.4294967295.4294967295"}"#;
        let folder = folder_with(&[("manifest.json", longest)])?;
        assert_eq!(read(folder.path())?.version.len(), 43);

        let padded = format!("{}{}", manifest("Padded", &[]), " ".repeat(MAX_JSON_BYTES));
        let folder = folder_with(&[("manifest.json", &padded)])?;
        let error = read(folder.path()).unwrap_err().to_string();
        assert!(error.contains("cannot be read"), "{error}");
        Ok(())
    }

    #[test]
    fn a_page_outside_the_package_is_left_out() -> Result<()> {
        for page in [
            "https://evil.com/popup.html",
            "javascript:alert(1)",
            "//evil.com/x.html",
            "../popup.html",
            "ui/../../popup.html",
            "ui/%2E%2e/popup.html",
            "ui\\popup.html",
            "C:/popup.html",
            "data:text/html,x",
            "",
            "/",
            "?x=1",
        ] {
            let text = serde_json::json!({
                "manifest_version": 3,
                "name": "x",
                "version": "1",
                "default_locale": "../..",
                "action": {"default_popup": page},
                "options_ui": {"page": page},
            })
            .to_string();
            let folder = folder_with(&[("manifest.json", &text)])?;
            let extension = read(folder.path())?;
            assert_eq!((extension.popup, extension.options), (None, None), "{page}");
        }
        Ok(())
    }

    #[test]
    fn a_folder_without_a_key_gets_one_that_keeps_its_id() -> Result<()> {
        let source = folder_with(&[("manifest.json", &manifest("1")), ("a/b.js", "b")])?;
        let into = tempfile::tempdir()?;
        let first = install_folder(source.path(), into.path())?;
        let again = install_folder(source.path(), into.path())?;
        assert_eq!(first, again);
        assert_eq!(first.folder, into.path().join(&first.id));
        assert_eq!(store_id(&first.id), Some(first.id.clone()));
        assert_eq!(read(&first.folder)?, first);
        assert_eq!(fs::read(first.folder.join("a/b.js"))?, b"b");
        assert_eq!(entry_names(into.path())?, std::slice::from_ref(&first.id));

        let elsewhere = folder_with(&[("manifest.json", &manifest("1"))])?;
        assert_ne!(install_folder(elsewhere.path(), into.path())?.id, first.id);

        // Installing what is already installed leaves it whole.
        let reinstalled = install_folder(&first.folder, into.path())?;
        assert_eq!(reinstalled, first);
        assert!(first.folder.join("a/b.js").exists());
        Ok(())
    }

    #[test]
    fn a_folder_with_a_key_keeps_the_id_the_key_names() -> Result<()> {
        use base64::Engine as _;
        let signer = Signer::ecdsa()?;
        let text = serde_json::json!({
            "manifest_version": 3,
            "name": "x",
            "version": "1",
            "key": base64::engine::general_purpose::STANDARD.encode(&signer.public_key),
        })
        .to_string();
        let source = folder_with(&[("manifest.json", &text)])?;
        let into = tempfile::tempdir()?;
        assert_eq!(install_folder(source.path(), into.path())?.id, signer.id());
        Ok(())
    }

    #[test]
    fn a_folder_that_cannot_be_installed_leaves_nothing_behind() -> Result<()> {
        let into = tempfile::tempdir()?;
        let empty = folder_with(&[("readme.txt", "no manifest")])?;
        let error = install_folder(empty.path(), into.path())
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("That extension has no manifest.json.")
        );

        let source = folder_with(&[("manifest.json", &manifest("1"))])?;
        let inside = source.path().join("installed");
        let error = install_folder(source.path(), &inside)
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some("Choose an extension folder outside the place Zode keeps extensions.")
        );
        assert!(!inside.exists());
        assert_eq!(entry_names(source.path())?, ["manifest.json"]);
        assert!(entry_names(into.path())?.is_empty());
        Ok(())
    }
}
