use super::*;

fn one(cli: Cli) -> (tempfile::TempDir, PathBuf, Account) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("agent_accounts");
    std::fs::create_dir_all(&root).unwrap();
    let account = Accounts::default().add(cli, "Work");
    (directory, root, account)
}

fn value(environment: &[(String, String)], name: &str) -> Option<String> {
    environment
        .iter()
        .find(|(variable, _)| variable == name)
        .map(|(_, value)| value.clone())
}

#[test]
fn an_account_is_added_chosen_and_removed() {
    let mut accounts = Accounts::default();
    let work = accounts.add(Cli::OpenCode, "  Work ");
    let unnamed = accounts.add(Cli::OpenCode, " ");
    assert_eq!(
        (work.label.as_str(), unnamed.label.as_str()),
        ("Work", "Account 2")
    );
    assert_eq!(accounts.selected(Cli::OpenCode), None);

    accounts.select(Cli::OpenCode, Some(&work.id)).unwrap();
    assert_eq!(accounts.selected(Cli::OpenCode), Some(&work));
    assert_eq!(accounts.selected(Cli::Kimi), None);
    assert!(
        accounts.select(Cli::Kimi, Some(&work.id)).is_err(),
        "an account is of one CLI"
    );

    accounts.remove(&work.id);
    assert_eq!(accounts.selected(Cli::OpenCode), None);
    assert!(accounts.select(Cli::OpenCode, Some(&work.id)).is_err());
    assert_eq!(accounts.accounts, [unnamed]);
}

/// An older Zode reads and writes `accounts.json` whole, and fails on a
/// provider it does not know. So nothing of these may be in it.
#[test]
fn the_claude_and_codex_accounts_stay_readable_by_an_older_zode() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OlderProvider {
        Claude,
        Codex,
    }
    #[derive(Default, Serialize, Deserialize)]
    #[serde(default)]
    struct OlderAccounts {
        accounts: Vec<OlderAccount>,
    }
    #[derive(Serialize, Deserialize)]
    struct OlderAccount {
        provider: OlderProvider,
        label: String,
    }

    assert_ne!(file(), crate::accounts::file());
    let directory = tempfile::tempdir().unwrap();
    let shared = directory
        .path()
        .join(crate::accounts::file().file_name().unwrap());
    let separate = directory.path().join(file().file_name().unwrap());
    crate::store::update(&shared, |accounts: &mut crate::accounts::Accounts| {
        accounts.add(crate::accounts::Provider::Claude, "Claude");
        accounts.add(crate::accounts::Provider::Codex, "Codex");
        Ok(())
    })
    .unwrap();
    let saved = crate::store::update(&separate, |accounts: &mut Accounts| {
        for cli in Cli::ALL {
            let account = accounts.add(cli, "Work");
            accounts.select(cli, Some(&account.id))?;
        }
        Ok(())
    })
    .unwrap();

    let older = crate::store::update(&shared, |_: &mut OlderAccounts| Ok(())).unwrap();
    let labels: Vec<_> = older
        .accounts
        .iter()
        .map(|account| &account.label)
        .collect();
    assert_eq!(labels, ["Claude", "Codex"]);
    assert_eq!(crate::store::load::<Accounts>(&separate).unwrap(), saved);
}

#[test]
fn an_id_that_is_no_uuid_names_no_folder() {
    let (_directory, root, mut account) = one(Cli::OpenCode);
    let kept = root.join("..").join("kept");
    std::fs::create_dir_all(&kept).unwrap();
    for id in ["", ".", "../kept", "/", "kept"] {
        account.id = id.to_string();
        assert!(home(&root, &account).is_err(), "{id:?}");
        assert!(prepare_home(&root, &account).is_err(), "{id:?}");
        assert!(delete_home(&root, &account).is_err(), "{id:?}");
    }
    assert!(kept.exists() && root.exists());
}

#[test]
fn opencode_is_pointed_at_the_account_and_at_nothing_else() {
    let (_directory, root, account) = one(Cli::OpenCode);
    let home = prepare_home(&root, &account).unwrap();
    let environment = environment(Cli::OpenCode, &home, ["PATH".to_string()]);

    for (name, folder) in [("XDG_DATA_HOME", "data"), ("XDG_STATE_HOME", "state")] {
        let folder = home.join(folder);
        assert!(folder.is_dir(), "{name}");
        assert_eq!(
            value(&environment, name),
            Some(folder.display().to_string())
        );
    }
    // Empty would name the data folder itself: OpenCode only falls back to its
    // own name when the variable is absent.
    assert_eq!(
        value(&environment, "OPENCODE_DB").as_deref(),
        Some("opencode.db")
    );
    assert_eq!(
        value(&environment, "OPENCODE_AUTH_CONTENT").as_deref(),
        Some("")
    );
    assert_eq!(value(&environment, "OPENCODE_API_KEY").as_deref(), Some(""));
    assert_eq!(value(&environment, "PATH"), None);
    assert_eq!(
        value(&environment, "XDG_CONFIG_HOME"),
        None,
        "settings are shared"
    );
    assert!(
        Cli::OpenCode
            .session_store(&home)
            .starts_with(home.join("data"))
    );
}

#[test]
fn devin_is_pointed_at_the_account_whatever_names_its_folder() {
    let (_directory, root, account) = one(Cli::Devin);
    let home = prepare_home(&root, &account).unwrap();
    let set = ["DEVIN_API_KEY", "DEVIN_HOME", "HOME"].map(str::to_string);
    let with_key = environment(Cli::Devin, &home, set);
    assert_eq!(
        value(&with_key, "XDG_DATA_HOME"),
        Some(home.join("data").display().to_string())
    );
    assert_eq!(
        value(&with_key, "DEVIN_HOME"),
        Some(
            home.join("data")
                .join("devin")
                .join("cli")
                .display()
                .to_string()
        )
    );
    assert_eq!(value(&with_key, "DEVIN_API_KEY").as_deref(), Some(""));
    assert_eq!(value(&with_key, "WINDSURF_API_KEY"), None, "it was not set");
    assert_eq!(value(&with_key, "HOME"), None);
}

#[test]
fn kimi_is_pointed_at_the_account_and_its_own_address() {
    let (_directory, root, account) = one(Cli::Kimi);
    let home = prepare_home(&root, &account).unwrap();
    let environment = environment(Cli::Kimi, &home, []);
    assert_eq!(
        value(&environment, "KIMI_CODE_HOME"),
        Some(home.display().to_string())
    );
    for name in [
        "KIMI_CODE_BASE_URL",
        "KIMI_CODE_OAUTH_HOST",
        "KIMI_OAUTH_HOST",
    ] {
        assert_eq!(value(&environment, name).as_deref(), Some(""), "{name}");
    }
    assert_eq!(value(&environment, "XDG_DATA_HOME"), None);
}

#[cfg(unix)]
#[test]
fn a_home_is_the_user_s_alone() {
    use std::os::unix::fs::PermissionsExt as _;

    let (_directory, root, account) = one(Cli::OpenCode);
    let home = home(&root, &account).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
    prepare_home(&root, &account).unwrap();
    for folder in [
        root.join(&account.id),
        home.clone(),
        home.join("data"),
        home.join("state"),
    ] {
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
    }
}

#[test]
fn removing_an_account_deletes_its_home_and_no_other() {
    let (_directory, root, account) = one(Cli::OpenCode);
    let other = Accounts::default().add(Cli::OpenCode, "Home");
    let home = prepare_home(&root, &account).unwrap();
    std::fs::write(home.join("data").join("auth.json"), "{}").unwrap();
    let other_home = prepare_home(&root, &other).unwrap();

    delete_home(&root, &account).unwrap();
    assert!(!root.join(&account.id).exists());
    assert!(other_home.exists());
    delete_home(&root, &account).expect("one never used has nothing to delete");
}

#[cfg(unix)]
#[test]
fn nothing_is_made_or_deleted_through_a_link() {
    use std::os::unix::fs::symlink;

    let (directory, root, account) = one(Cli::OpenCode);
    let outside = directory.path().join("outside");
    let kept = outside.join("home").join("data").join("auth.json");
    std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
    std::fs::write(&kept, "the user's").unwrap();

    symlink(&outside, root.join(&account.id)).unwrap();
    assert!(prepare_home(&root, &account).is_err());
    assert!(delete_home(&root, &account).is_err());
    assert!(kept.exists());

    std::fs::remove_file(root.join(&account.id)).unwrap();
    std::fs::create_dir(root.join(&account.id)).unwrap();
    symlink(outside.join("home"), root.join(&account.id).join("home")).unwrap();
    assert!(prepare_home(&root, &account).is_err());
    assert!(delete_home(&root, &account).is_err());
    assert!(kept.exists());

    let linked_root = directory.path().join("linked");
    symlink(&root, &linked_root).unwrap();
    let other = Accounts::default().add(Cli::OpenCode, "Home");
    let home = prepare_home(&root, &other).unwrap();
    assert!(prepare_home(&linked_root, &other).is_err());
    assert!(delete_home(&linked_root, &other).is_err());
    assert!(home.exists());

    // One the CLI or the user put inside goes, and not what it leads to.
    symlink(outside.join("home"), home.join("data").join("linked")).unwrap();
    delete_home(&root, &other).unwrap();
    assert!(!root.join(&other.id).exists());
    assert!(kept.exists());
}
