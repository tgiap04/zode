use super::register_zode_scheme;
use anyhow::{Context as _, Result};
use db::kvp::Dismissable;
use gpui::{App, AppContext as _, AsyncApp, Context, DismissEvent, PromptLevel, Window, actions};
use i18n::{t, tr};
use release_channel::ReleaseChannel;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use util::ResultExt;
use workspace::notifications::simple_message_notification::MessageNotification;
use workspace::notifications::{DetachAndPromptErr, NotificationId, show_app_notification};
use workspace::{Toast, Workspace};

actions!(
    cli,
    [
        /// Installs the Zode CLI tool to the system PATH.
        InstallCliBinary,
    ]
);

const CLI_LINK_PATH: &str = "/usr/local/bin/zode";

#[derive(Debug, PartialEq)]
enum CliLinkState {
    Current,
    /// Nothing usable is there: no file, or a link whose target is gone
    /// (an app that was moved or deleted).
    Missing,
    /// Something that still works lives there, such as another copy of the
    /// app; replacing it is the user's call, not a launch's.
    Elsewhere,
}

async fn cli_link_state(link_path: &Path, cli_path: &Path) -> CliLinkState {
    match smol::fs::read_link(link_path).await {
        Ok(target) if target == cli_path => CliLinkState::Current,
        Ok(target) => {
            let target = link_path
                .parent()
                .map_or(target.clone(), |dir| dir.join(&target));
            if smol::fs::metadata(&target).await.is_ok() {
                CliLinkState::Elsewhere
            } else {
                CliLinkState::Missing
            }
        }
        Err(_) if smol::fs::symlink_metadata(link_path).await.is_ok() => CliLinkState::Elsewhere,
        Err(_) => CliLinkState::Missing,
    }
}

async fn link_without_admin(cli_path: &Path, link_path: &Path) -> Result<()> {
    if smol::fs::symlink_metadata(link_path).await.is_ok() {
        smol::fs::remove_file(link_path).await?;
    }
    smol::fs::unix::symlink(cli_path, link_path).await?;
    Ok(())
}

async fn install_script(cx: &AsyncApp) -> Result<PathBuf> {
    let cli_path = cx.update(|cx| cx.path_for_auxiliary_executable("cli"))?;
    let link_path = Path::new(CLI_LINK_PATH);
    let bin_dir_path = link_path.parent().context("CLI link path has no parent")?;

    if cli_link_state(link_path, &cli_path).await == CliLinkState::Current {
        return Ok(link_path.into());
    }

    // If the symlink is not there or is outdated, first try replacing it
    // without escalating.
    if link_without_admin(&cli_path, link_path)
        .await
        .log_err()
        .is_some()
    {
        return Ok(link_path.into());
    }

    // The symlink could not be created, so use osascript with admin privileges
    // to create it.
    let status = smol::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            &format!(
                "do shell script \" \
                    mkdir -p \'{}\' && \
                    ln -sf \'{}\' \'{}\' \
                \" with administrator privileges",
                bin_dir_path.to_string_lossy(),
                cli_path.to_string_lossy(),
                link_path.to_string_lossy(),
            ),
        ])
        .stdout(smol::process::Stdio::inherit())
        .stderr(smol::process::Stdio::inherit())
        .output()
        .await?
        .status;
    anyhow::ensure!(status.success(), "error running osascript");
    Ok(link_path.into())
}

pub fn install_cli_binary(window: &mut Window, cx: &mut Context<Workspace>) {
    const LINUX_PROMPT_DETAIL: &str = "If you installed Zode from our official release add ~/.local/bin to your PATH.\n\nIf you installed Zode from a different source like your package manager, then you may need to create an alias/symlink manually.";

    cx.spawn_in(window, async move |workspace, cx| {
        if cfg!(any(target_os = "linux", target_os = "freebsd")) {
            let prompt = cx.prompt(
                PromptLevel::Warning,
                t("CLI should already be installed"),
                Some(LINUX_PROMPT_DETAIL),
                &[gpui::PromptButton::ok(t("Ok"))],
            );
            cx.background_spawn(prompt).detach();
            return Ok(());
        }
        let path = install_script(cx.deref())
            .await
            .context("error creating CLI symlink")?;

        workspace.update_in(cx, |workspace, _, cx| {
            struct InstalledZedCli;

            workspace.show_toast(
                Toast::new(
                    NotificationId::unique::<InstalledZedCli>(),
                    tr!(
                        "Installed `zode` to {path}. You can launch {global} from your terminal.",
                        path = path.to_string_lossy(),
                        global = ReleaseChannel::global(cx).display_name()
                    ),
                ),
                cx,
            )
        })?;
        register_zode_scheme(cx).await.log_err();
        Ok(())
    })
    .detach_and_prompt_err(t("Error installing zode CLI"), window, cx, |_, _, _| None);
}

struct CliInstallOffer;

impl Dismissable for CliInstallOffer {
    const KEY: &'static str = "dismissed-cli-install-offer";
}

/// Puts `zode` on the PATH the way an installer would, at launch, because a
/// dragged-in macOS app has no install step to do it. Without admin rights it
/// only links when the folder is writable; otherwise it asks, never prompting
/// for a password unprompted.
pub fn offer_cli_install(cx: &mut App) {
    if !cfg!(target_os = "macos") || CliInstallOffer::dismissed(cx) {
        return;
    }
    // Fails outside an app bundle, which is every `cargo run` build: those
    // must not point the user's `zode` at a build directory.
    let Ok(cli_path) = cx.path_for_auxiliary_executable("cli") else {
        return;
    };
    cx.spawn(async move |cx| {
        let link_path = Path::new(CLI_LINK_PATH);
        match cli_link_state(link_path, &cli_path).await {
            CliLinkState::Current => return,
            CliLinkState::Elsewhere => {
                log::info!("{CLI_LINK_PATH} belongs to another install; leaving it alone");
                return;
            }
            CliLinkState::Missing => {}
        }
        if link_without_admin(&cli_path, link_path).await.is_ok() {
            log::info!("installed the zode command at {CLI_LINK_PATH}");
            return;
        }
        cx.update(show_cli_install_offer);
    })
    .detach();
}

fn show_cli_install_offer(cx: &mut App) {
    show_app_notification(NotificationId::unique::<CliInstallOffer>(), cx, |cx| {
        cx.new(|cx| {
            MessageNotification::new(
                t("Install the `zode` command to open files and folders from any terminal."),
                cx,
            )
            .primary_message(t("Install"))
            .primary_on_click(|window, cx| {
                window.dispatch_action(Box::new(InstallCliBinary), cx);
                cx.emit(DismissEvent);
            })
            .secondary_message(t("Don't Ask Again"))
            .secondary_on_click(|_, cx| {
                CliInstallOffer::set_dismissed(true, cx);
                cx.emit(DismissEvent);
            })
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp dir")
    }

    #[test]
    fn the_link_state_tells_ours_from_missing_from_someone_elses() {
        smol::block_on(async {
            let dir = scratch_dir();
            let ours = dir.path().join("ours-cli");
            let other = dir.path().join("other-cli");
            std::fs::write(&ours, "").unwrap();
            std::fs::write(&other, "").unwrap();
            let link = dir.path().join("zode");

            assert_eq!(cli_link_state(&link, &ours).await, CliLinkState::Missing);

            std::os::unix::fs::symlink(&ours, &link).unwrap();
            assert_eq!(cli_link_state(&link, &ours).await, CliLinkState::Current);

            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(&other, &link).unwrap();
            assert_eq!(cli_link_state(&link, &ours).await, CliLinkState::Elsewhere);

            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(dir.path().join("deleted-app-cli"), &link).unwrap();
            assert_eq!(
                cli_link_state(&link, &ours).await,
                CliLinkState::Missing,
                "a link into a deleted app is ours to replace"
            );

            std::fs::remove_file(&link).unwrap();
            std::fs::write(&link, "#!/bin/sh").unwrap();
            assert_eq!(
                cli_link_state(&link, &ours).await,
                CliLinkState::Elsewhere,
                "a real file someone put there is not ours to replace"
            );
        });
    }

    #[test]
    fn linking_replaces_a_dead_link_and_fails_where_it_may_not_write() {
        smol::block_on(async {
            let dir = scratch_dir();
            let ours = dir.path().join("ours-cli");
            std::fs::write(&ours, "").unwrap();
            let link = dir.path().join("zode");
            std::os::unix::fs::symlink(dir.path().join("deleted-app-cli"), &link).unwrap();

            link_without_admin(&ours, &link).await.unwrap();
            assert_eq!(cli_link_state(&link, &ours).await, CliLinkState::Current);

            let locked = dir.path().join("locked");
            std::fs::create_dir(&locked).unwrap();
            let mut permissions = std::fs::metadata(&locked).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o555);
            std::fs::set_permissions(&locked, permissions).unwrap();
            let result = link_without_admin(&ours, &locked.join("zode")).await;
            let mut permissions = std::fs::metadata(&locked).unwrap().permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&locked, permissions).unwrap();
            assert!(
                result.is_err(),
                "a folder that needs admin must not be written"
            );
        });
    }
}
