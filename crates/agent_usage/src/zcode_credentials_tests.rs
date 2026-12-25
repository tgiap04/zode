use std::{fs, path::Path};

use aes_gcm::{Aes256Gcm, KeyInit as _, Nonce, aead::Aead as _};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::*;

pub(crate) const KEY: &str = "made-up.glm-coding-plan-key";
const SECRET: &str = "a made-up credential secret of more than thirty-two bytes";
const ZAI: &str = "account:zai-individual-coding-plan";
const BIGMODEL: &str = "account:bigmodel-individual-coding-plan";

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// `nonce.tag.ciphertext`, as ZCode writes it.
fn sealed(secret: &str, text: &str) -> [Vec<u8>; 3] {
    let cipher = Aes256Gcm::new_from_slice(&digest(secret.as_bytes())).unwrap();
    let nonce = [7u8; 12];
    let mut ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), text.as_bytes())
        .unwrap();
    let tag = ciphertext.split_off(ciphertext.len() - 16);
    [nonce.to_vec(), tag, ciphertext]
}

fn joined(parts: &[Vec<u8>; 3]) -> String {
    parts
        .each_ref()
        .map(|part| URL_SAFE_NO_PAD.encode(part))
        .join(".")
}

fn fingerprint(secret: &str) -> String {
    digest(&digest(secret.as_bytes()))
        .iter()
        .take(12)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn env_value(secret: &str, text: &str) -> String {
    format!(
        "enc:v2:env:{}:{}",
        fingerprint(secret),
        joined(&sealed(secret, text))
    )
}

pub(crate) fn write(path: &Path, content: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// A home with the config `zcode` writes for its terminal program.
pub(crate) fn cli_home(key: &str, base_url: &str) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    write(
        &home.path().join(".zcode/cli/config.json"),
        json!({
            "model": {"main": "zai-coding/glm-made-up"},
            "provider": {
                "zai-coding": {"options": {"apiKey": key, "baseURL": base_url}},
                "other": {"options": {"apiKey": "another-key", "baseURL": "https://api.z.ai/x"}},
            },
        })
        .to_string(),
    );
    home
}

fn selection(provider: &str) -> Value {
    json!({
        "schemaVersion": 1,
        "config": {
            "providerConfigRules": {"providerRules": [{"providerId": provider, "config": {}}]},
            "modelConfigRules": {"providerModelRules": [], "manualProviderModelRules": []},
            "defaultModelSelection": {"providerId": provider, "modelId": "glm-made-up"},
        },
    })
}

/// A home as ZCode's app leaves it, the two values written by `seal`.
fn app_home(provider: &str, seal: impl Fn(&str) -> String) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let v2 = home.path().join(".zcode/v2");
    write(
        &v2.join("provider_config.json"),
        selection(provider).to_string(),
    );
    let identity = format!("account-provider:{provider}:identity");
    let api_key =
        format!("account-provider:coding-plan:{provider}:account:me%40example.test%2F1:api-key");
    let mut store = serde_json::Map::new();
    store.insert(identity, seal("me@example.test/1").into());
    store.insert(api_key, seal(KEY).into());
    write(&v2.join("credentials.json"), Value::from(store).to_string());
    write(&v2.join("credential-secret"), SECRET);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(
            v2.join("credential-secret"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    home
}

fn machine(home: &tempfile::TempDir, variables: &[(&str, &str)]) -> Machine {
    Machine::test(home.path(), variables)
}

fn plan(found: Found) -> (String, &'static str) {
    match found {
        Found::Plan(plan) => (plan.key.to_string(), plan.origin),
        other => panic!("no plan: {other:?}"),
    }
}

#[test]
fn the_app_s_sealed_key_is_opened_with_the_secret_beside_it() {
    for (provider, origin) in [
        (ZAI, "https://api.z.ai"),
        (BIGMODEL, "https://open.bigmodel.cn"),
    ] {
        let home = app_home(provider, |text| env_value(SECRET, text));

        let found = from_files(&machine(&home, &[]));

        assert_eq!(plan(found), (KEY.to_string(), origin));
    }
}

#[test]
fn the_secret_may_come_from_the_environment_or_a_named_file_but_not_both() {
    let other = "another made-up secret, also long enough to be taken";
    let home = app_home(ZAI, |text| env_value(other, text));
    write(&home.path().join("elsewhere"), other);
    let by_variable = [("ZCODE_CREDENTIAL_SECRET", other)];
    let by_file = [("ZCODE_CREDENTIAL_SECRET_FILE", "~/elsewhere")];

    assert_eq!(plan(from_files(&machine(&home, &by_variable))).0, KEY);
    assert_eq!(plan(from_files(&machine(&home, &by_file))).0, KEY);
    let both = [by_variable[0], by_file[0]];
    assert!(matches!(
        from_files(&machine(&home, &both)),
        Found::Unreadable
    ));
}

/// The tag is what says the value is the one that was sealed.
#[test]
fn a_value_that_was_tampered_with_or_cut_short_is_not_opened() {
    let prefix = format!("enc:v2:env:{}", fingerprint(SECRET));
    let tampered = |part: usize| {
        let mut parts = sealed(SECRET, KEY);
        parts[part][0] ^= 1;
        format!("{prefix}:{}", joined(&parts))
    };
    let resized = |part: usize, length: usize| {
        let mut parts = sealed(SECRET, KEY);
        parts[part].truncate(length);
        format!("{prefix}:{}", joined(&parts))
    };
    let bad = [
        tampered(0),
        tampered(1),
        tampered(2),
        resized(0, 11),
        resized(1, 15),
        resized(1, 0),
        resized(2, 3),
        format!("{prefix}:{}", URL_SAFE_NO_PAD.encode([0u8; 12])),
        format!("{prefix}:!!.!!.!!"),
        format!("{prefix}:"),
        "enc:v2:env:not-a-fingerprint:a.b.c".to_string(),
        "enc:v2:else:0123456789abcdef01234567:a.b.c".to_string(),
        "enc:v9:a.b.c".to_string(),
        env_value("a secret the file does not hold, long enough", KEY),
    ];
    for value in bad {
        let home = app_home(ZAI, |_| value.clone());

        let found = from_files(&machine(&home, &[]));

        assert!(matches!(found, Found::Unreadable), "{value}: {found:?}");
    }
}

#[test]
fn a_secret_file_of_the_wrong_size_is_not_used() {
    for secret in ["too short".to_string(), "x".repeat(4097)] {
        let home = app_home(ZAI, |text| env_value(&secret, text));
        fs::write(home.path().join(".zcode/v2/credential-secret"), &secret).unwrap();

        let found = from_files(&machine(&home, &[]));

        assert!(matches!(found, Found::Unreadable), "{found:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_secret_file_others_can_read_is_not_used() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = app_home(ZAI, |text| env_value(SECRET, text));
    fs::set_permissions(
        home.path().join(".zcode/v2/credential-secret"),
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();

    assert!(matches!(
        from_files(&machine(&home, &[])),
        Found::Unreadable
    ));
}

#[test]
fn a_key_sealed_with_the_os_keychain_is_left_to_zcode() {
    let value = format!(
        "enc:v2:os:0123456789abcdef01234567:{}",
        joined(&sealed(SECRET, KEY))
    );
    let home = app_home(ZAI, |_| value.clone());

    assert!(matches!(
        from_files(&machine(&home, &[])),
        Found::OsKeychain
    ));
}

#[test]
fn the_older_sealing_and_an_unsealed_value_are_read() {
    let platform = if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let home = tempfile::tempdir().unwrap();
    let fallback = format!(
        "zcode-credential-fallback:{platform}:{}:someone",
        home.path().display()
    );
    let written = app_home(ZAI, |text| {
        format!("enc:v1:{}", joined(&sealed(&fallback, text)))
    });
    fs::create_dir_all(home.path().join(".zcode/v2")).unwrap();
    for name in ["provider_config.json", "credentials.json"] {
        fs::copy(
            written.path().join(".zcode/v2").join(name),
            home.path().join(".zcode/v2").join(name),
        )
        .unwrap();
    }
    let plain = app_home(ZAI, |text| text.to_string());

    // The environment may name somebody else, or nobody.
    let misleading = [("USERNAME", "SOMEONE"), ("USER", "root")];
    let asked_of_the_system = machine(&home, &misleading).with_user("someone");
    assert_eq!(plan(from_files(&asked_of_the_system)).0, KEY);
    let unnamed = machine(&home, &[("USERNAME", "someone"), ("USER", "someone")]);
    assert!(matches!(from_files(&unnamed), Found::Unreadable));
    assert_eq!(plan(from_files(&machine(&plain, &[]))).0, KEY);
}

#[test]
fn the_app_s_files_are_looked_for_where_its_variables_say() {
    let home = app_home(ZAI, |text| env_value(SECRET, text));
    let moved = tempfile::tempdir().unwrap();
    let base = home.path().to_string_lossy().into_owned();
    let config = moved.path().join("picked.json");
    write(&config, selection(BIGMODEL).to_string());
    let config = config.to_string_lossy().into_owned();

    let by_base = [("ZCODE_DATA_BASE_DIR", base.as_str())];
    let elsewhere = tempfile::tempdir().unwrap();
    assert_eq!(plan(from_files(&machine(&elsewhere, &by_base))).0, KEY);

    // The chosen account is one the store holds no key for.
    let by_config = [("ZCODE_PERSONAL_PROVIDER_CONFIG_FILE", config.as_str())];
    assert!(matches!(
        from_files(&machine(&home, &by_config)),
        Found::Nothing
    ));
}

/// Another account's key must never stand for the chosen one, so what the
/// app's files do not settle is not looked for in the terminal program's.
#[test]
fn a_config_the_app_cannot_be_followed_in_gives_no_key() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut config = selection(ZAI);
        change(&mut config);
        config
    };
    let unavailable = [
        with(&|config| config["config"]["defaultModelSelection"]["providerId"] = "api:own".into()),
        with(&|config| {
            config["config"]
                .as_object_mut()
                .unwrap()
                .remove("defaultModelSelection");
        }),
        with(&|config| {
            config["config"]["providerConfigRules"]["providerRules"][0]["config"] =
                json!({"baseURL": "https://elsewhere.example"});
        }),
        with(&|config| {
            config["config"]["modelConfigRules"]["manualProviderModelRules"] =
                json!([{"providerId": ZAI, "modelId": "m", "config": {}}]);
        }),
    ];
    let unreadable = [
        with(&|config| config["schemaVersion"] = 2.into()),
        with(&|config| config["config"]["surprise"] = true.into()),
        with(&|config| {
            config["config"]["providerConfigRules"]["providerRules"] =
                json!([{"providerId": ZAI, "config": {}}, {"providerId": ZAI, "config": {}}]);
        }),
        with(&|config| config["config"]["defaultModelSelection"]["modelId"] = "  ".into()),
        // ZCode's schema lets these be left out and never be null.
        with(&|config| config["config"]["providerOrder"] = Value::Null),
        with(&|config| config["config"]["defaultModelSelection"] = Value::Null),
        with(&|config| config["config"]["defaultModelSelection"]["options"] = Value::Null),
        with(&|config| {
            config["config"]["defaultModelSelection"]["options"] = json!({"reasoningLevel": null});
        }),
        with(&|config| {
            config["config"]["providerConfigRules"]["providerRules"][0]["enabled"] = Value::Null;
        }),
    ];
    let read = |config: &Value| {
        let home = cli_home(KEY, "https://api.z.ai");
        write(
            &home.path().join(".zcode/v2/provider_config.json"),
            config.to_string(),
        );
        from_files(&machine(&home, &[]))
    };
    for config in &unavailable {
        let found = read(config);
        assert!(matches!(found, Found::Nothing), "{config}: {found:?}");
    }
    for config in &unreadable {
        let found = read(config);
        assert!(matches!(found, Found::Unreadable), "{config}: {found:?}");
    }
}

#[test]
fn the_terminal_program_s_key_is_sent_only_to_a_plan_host_over_https() {
    for (url, origin) in [
        ("https://api.z.ai/api/coding/paas/v4", "https://api.z.ai"),
        ("https://open.bigmodel.cn/api", "https://open.bigmodel.cn"),
        ("https://dev.bigmodel.cn:443/api", "https://dev.bigmodel.cn"),
    ] {
        let home = cli_home(KEY, url);
        assert_eq!(
            plan(from_files(&machine(&home, &[]))),
            (KEY.to_string(), origin)
        );
    }
    for url in [
        "http://api.z.ai/api",
        "https://api.z.ai:8443/api",
        "https://api.z.ai.elsewhere.example/api",
        "https://api.z.ai@elsewhere.example/api",
        "https://elsewhere.example/api.z.ai",
        "not a url",
    ] {
        let home = cli_home(KEY, url);
        let found = from_files(&machine(&home, &[]));
        assert!(matches!(found, Found::Nothing), "{url}: {found:?}");
    }
}

#[test]
fn a_key_of_two_lines_and_a_home_without_zcode_give_nothing() {
    let two_lines = cli_home("one\ntwo", "https://api.z.ai");
    let empty = tempfile::tempdir().unwrap();

    assert!(matches!(
        from_files(&machine(&two_lines, &[])),
        Found::Nothing
    ));
    assert!(matches!(from_files(&machine(&empty, &[])), Found::Nothing));
}

#[test]
fn what_zcode_lets_be_null_or_left_in_is_read() {
    let home = app_home(ZAI, |text| env_value(SECRET, text));
    let mut config = selection(ZAI);
    config["config"]["providerOrder"] = json!([ZAI]);
    let rule = &mut config["config"]["providerConfigRules"]["providerRules"][0];
    rule["templateId"] = Value::Null;
    rule["providerName"] = Value::Null;
    rule["enabled"] = true.into();
    config["config"]["defaultModelSelection"]["options"] = json!({});
    write(
        &home.path().join(".zcode/v2/provider_config.json"),
        config.to_string(),
    );

    assert_eq!(plan(from_files(&machine(&home, &[]))).0, KEY);
}

/// Only the chosen provider's entry is read, as Orca reads it.
#[test]
fn an_odd_entry_of_another_provider_hides_nothing() {
    let chosen = json!({"options": {"apiKey": KEY, "baseURL": "https://api.z.ai/x"}});
    for odd in [
        json!({"options": {"apiKey": 5, "baseURL": 6}}),
        json!({"options": "x"}),
        json!({"options": null}),
        json!(7),
        json!(null),
        json!([]),
    ] {
        let home = tempfile::tempdir().unwrap();
        write(
            &home.path().join(".zcode/cli/config.json"),
            json!({
                "model": "zai-coding/glm-made-up",
                "provider": {"zai-coding": chosen, "other": odd},
            })
            .to_string(),
        );

        let found = from_files(&machine(&home, &[]));

        assert!(matches!(found, Found::Plan(_)), "{odd}: {found:?}");
    }
}

/// A relative one would be looked for in whatever project Zode was started in.
#[test]
fn a_variable_that_is_not_an_absolute_path_is_not_followed() {
    let home = app_home(ZAI, |text| env_value(SECRET, text));
    let project = tempfile::tempdir_in(".").unwrap();
    let relative = project.path().file_name().unwrap().to_str().unwrap();
    // Each would give another answer than the user's own key.
    write(&project.path().join("secret"), "s".repeat(40));
    write(
        &project.path().join("config.json"),
        selection(BIGMODEL).to_string(),
    );
    write(
        &project.path().join(".zcode/v2/provider_config.json"),
        selection(BIGMODEL).to_string(),
    );

    let followed: Vec<_> = [
        ("ZCODE_DATA_BASE_DIR", relative.to_string()),
        (
            "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE",
            format!("{relative}/config.json"),
        ),
        ("ZCODE_CREDENTIAL_SECRET_FILE", format!("{relative}/secret")),
    ]
    .into_iter()
    .filter(|(name, value)| {
        let found = from_files(&machine(&home, &[(name, value.as_str())]));
        !matches!(found, Found::Plan(plan) if plan.key.as_str() == KEY)
    })
    .map(|(name, _)| name)
    .collect();
    assert_eq!(followed, Vec::<&str>::new());
}
