//! Which of Kimi Code's token files and which usage address its config and
//! environment choose, the way the CLI chooses them.

use sha2::{Digest as _, Sha256};

const DEFAULT_OAUTH_HOST: &str = "https://auth.kimi.com";
const DEFAULT_BASE_URL: &str = "https://api.kimi.com/coding/v1";

pub(crate) struct Config {
    /// The stem of the file under `credentials/`.
    pub(crate) token_name: String,
    pub(crate) usage_url: String,
}

/// The managed provider's addresses in `config.toml`.
#[derive(Default)]
struct Provider {
    base_url: Option<String>,
    oauth_host: Option<String>,
}

/// `toml` is empty where there is no config. A provider written in a shape the
/// CLI would not accept counts as none.
fn provider(toml: &str) -> Option<Provider> {
    let config: toml::Table = toml.parse().ok()?;
    let entry = config
        .get("providers")?
        .as_table()?
        .get("managed:kimi-code")?
        .as_table()?;
    let text = |table: &toml::Table, key: &str| match table.get(key) {
        None => Some(None),
        Some(value) => value.as_str().map(|value| Some(value.to_string())),
    };
    let oauth_host = match entry.get("oauth") {
        None => None,
        Some(oauth) => text(oauth.as_table()?, "oauth_host")?,
    };
    Some(Provider {
        base_url: text(entry, "base_url")?,
        oauth_host,
    })
}

pub(crate) fn resolve(toml: &str, variable: impl Fn(&str) -> Option<String>) -> Config {
    let provider = provider(toml).unwrap_or_default();
    let set = |name: &str| variable(name).filter(|value| !value.trim().is_empty());
    let env_base_url = set("KIMI_CODE_BASE_URL");
    let env_oauth_host = set("KIMI_CODE_OAUTH_HOST").or_else(|| set("KIMI_OAUTH_HOST"));
    // Either variable set, the config's sign-in host no longer counts.
    let overridden = env_base_url.is_some() || env_oauth_host.is_some();
    let base_url = env_base_url.or(provider.base_url);
    let oauth_host = if overridden {
        env_oauth_host
    } else {
        provider.oauth_host
    };

    let base_url = base_url
        .as_deref()
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/');
    let oauth_host = oauth_host
        .as_deref()
        .unwrap_or(DEFAULT_OAUTH_HOST)
        .trim()
        .trim_end_matches('/');
    let token_name = if oauth_host == DEFAULT_OAUTH_HOST && base_url == DEFAULT_BASE_URL {
        "kimi-code".to_string()
    } else {
        // The CLI hashes this very text, its keys in this order.
        let scope = serde_json::json!({"oauthHost": oauth_host, "baseUrl": base_url}).to_string();
        let hash: String = Sha256::digest(scope.as_bytes())
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("kimi-code-env-{hash}")
    };
    Config {
        token_name,
        usage_url: format!("{base_url}/usages"),
    }
}
