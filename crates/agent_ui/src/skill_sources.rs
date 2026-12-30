//! Fetching the repository a skill comes from.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use agent_toolkit::skills::{self, Candidate};
use anyhow::{Result, bail, ensure};
use futures::AsyncReadExt as _;
use gpui::BackgroundExecutor;
use i18n::{mark, tr_message};
use util::ResultExt as _;

/// What fetching a stranger's repository may take.
#[derive(Clone, Copy)]
struct Limits {
    time: Duration,
    bytes: u64,
}

const LIMITS: Limits = Limits {
    time: Duration::from_secs(120),
    // With git's own copy of it. A single skill may be 20 MB.
    bytes: 500 * 1024 * 1024,
};
/// Between two looks at how much was fetched.
const LOOK_EVERY: Duration = Duration::from_millis(500);

/// A folder, or a checkout deleted with this, and the skills found in it.
pub(crate) struct Fetched {
    pub(crate) source: String,
    pub(crate) candidates: Vec<Candidate>,
    /// What a clone is at. A folder is read as it is, which no commit names.
    commit: Option<String>,
    root: PathBuf,
    _checkout: Option<tempfile::TempDir>,
}

impl Fetched {
    /// The folder the candidates are in.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn origin(&self) -> skills::Origin<'_> {
        skills::Origin {
            root: &self.root,
            source: &self.source,
            commit: self.commit.as_deref(),
        }
    }
}

/// Clones `source` -- `owner/name` or an address, or a folder on this machine,
/// which is read where it is -- and lists its skills. `url_of` says what to
/// clone: [`skills::clone_url`] outside tests.
/// Nothing in it is run and nothing is installed.
pub(crate) async fn fetch(
    source: String,
    url_of: impl FnOnce(&str) -> Result<String>,
    executor: BackgroundExecutor,
) -> Result<Fetched> {
    let source = source.trim().to_string();
    if Path::new(&source).is_absolute() {
        let root = PathBuf::from(&source);
        ensure!(
            root.is_dir(),
            tr_message!("{source} is not a folder", source)
        );
        return found(source, root, None);
    }
    let url = url_of(&source)?;
    let directory = tempfile::tempdir()?;
    run_within(
        clone(&url, directory.path()),
        directory.path(),
        LIMITS,
        &executor,
    )
    .await?;
    let checkout = directory.path().to_path_buf();
    let mut fetched = found(source, checkout.clone(), Some(directory))?;
    fetched.commit = head_of(&checkout).await?;
    Ok(fetched)
}

async fn head_of(checkout: &Path) -> Result<Option<String>> {
    let output = util::command::new_command("git")
        .arg("-C")
        .arg(checkout)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .await?;
    ensure!(
        output.status.success(),
        tr_message!(
            "git: {said}",
            said = String::from_utf8_lossy(&output.stderr).trim()
        )
    );
    Ok(Some(
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

fn found(source: String, root: PathBuf, checkout: Option<tempfile::TempDir>) -> Result<Fetched> {
    let candidates = skills::find(&root);
    ensure!(
        !candidates.is_empty(),
        tr_message!("There are no skills in {source}", source)
    );
    Ok(Fetched {
        source,
        candidates,
        commit: None,
        root,
        _checkout: checkout,
    })
}

fn clone(url: &str, directory: &Path) -> std::process::Command {
    let mut git = util::command::new_std_command("git");
    git
        // A link in the repository is written as a file, so that following
        // one out of it is not possible.
        .args([
            "-c",
            "core.symlinks=false",
            "-c",
            "protocol.ext.allow=never",
        ])
        // As written: a script with Windows line ends does not run in bash.
        .args(["-c", "core.autocrlf=false"])
        .args(["clone", "--depth", "1", "--quiet", "--", url])
        .arg(directory)
        .env("GIT_TERMINAL_PROMPT", "0");
    git
}

/// Runs `git`, which writes to `directory`, and ends it with all it started
/// when it goes over `limits`.
async fn run_within(
    git: std::process::Command,
    directory: &Path,
    limits: Limits,
    executor: &BackgroundExecutor,
) -> Result<()> {
    let mut git = util::process::Child::spawn(git, Stdio::null(), Stdio::null(), Stdio::piped())?;
    let errors = git.stderr.take();
    let status = git.status();
    // A task of its own: in one task with the looks below, each look would poll the pipe again,
    // and on Unix in a debug build a pipe polled again wakes its task again, without end.
    let finish = executor.spawn(async move {
        let mut said = Vec::new();
        if let Some(errors) = errors {
            errors.take(64 * 1024).read_to_end(&mut said).await?;
        }
        anyhow::Ok((status.await?, said))
    });
    let overrun = async {
        let started = executor.now();
        loop {
            executor.timer(LOOK_EVERY).await;
            if skills::size_of(directory) > limits.bytes {
                return tr_message!(
                    "over {megabytes} MB",
                    megabytes = limits.bytes / (1024 * 1024)
                );
            }
            if executor.now().duration_since(started) > limits.time {
                return tr_message!("over {seconds} seconds", seconds = limits.time.as_secs());
            }
        }
    };
    let ended = match futures::future::select(finish, Box::pin(overrun)).await {
        futures::future::Either::Left((finished, _)) => Ok(finished?),
        futures::future::Either::Right((why, _)) => Err(why),
    };
    match ended {
        Ok((status, said)) => {
            ensure!(
                status.success(),
                tr_message!("git: {said}", said = String::from_utf8_lossy(&said).trim())
            );
            // It can have ended between two looks.
            ensure!(
                skills::size_of(directory) <= limits.bytes,
                mark("The repository is too large to look for skills in")
            );
            Ok(())
        }
        Err(why) => {
            crate::automations::end_tree(&mut git).await.log_err();
            bail!(tr_message!(
                "Fetching the repository was stopped: it took {why}",
                why
            ))
        }
    }
}

/// Makes `directory` a Git repository if it is not one, commits all that is in
/// it and gives the commit.
#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "a test may block")]
pub(crate) fn commit_all(directory: &Path) -> String {
    let git = |args: &[&str]| {
        let output = util::command::new_std_command("git")
            .arg("-C")
            .arg(directory)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
            .args(["-c", "core.hooksPath=.git/no-hooks"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    if !directory.join(".git").exists() {
        git(&["init", "--quiet"]);
    }
    git(&["add", "--all"]);
    git(&["commit", "--quiet", "--allow-empty", "--message", "skill"]);
    git(&["rev-parse", "HEAD"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn a_folder_is_read_where_it_is(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let skill = dir.path().join("skills").join("tidy");
        std::fs::create_dir_all(&skill).unwrap();
        let source = dir.path().to_string_lossy().into_owned();
        let read = |source| fetch(source, skills::clone_url, cx.executor());
        assert!(read(source.clone()).await.is_err());
        std::fs::write(skill.join("SKILL.md"), "---\nname: tidy\n---\n").unwrap();
        let fetched = read(format!(" {source} ")).await.unwrap();
        assert_eq!(fetched.root(), dir.path());
        assert_eq!(fetched.origin().commit, None);
        assert_eq!(fetched.candidates[0].subpath, "skills/tidy");
        drop(fetched);
        assert!(skill.exists(), "it is the user's own");
        let missing = dir.path().join("gone").to_string_lossy().into_owned();
        assert!(read(missing).await.is_err());
    }

    #[gpui::test]
    async fn a_clone_says_which_commit_it_is_at(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("SKILL.md"), "---\nname: tidy\n---\n").unwrap();
        let commit = commit_all(dir.path());
        let url = dir.path().to_string_lossy().into_owned();
        let fetched = fetch("me/repo".into(), |_| Ok(url), cx.executor())
            .await
            .unwrap();
        assert_ne!(fetched.root(), dir.path(), "a checkout of its own");
        assert_eq!(fetched.origin().source, "me/repo");
        assert_eq!(fetched.origin().commit, Some(commit.as_str()));
    }

    /// A stand-in for git: a shell whose child writes `megabytes` and then
    /// sits there.
    fn hanging_git(directory: &Path, megabytes: usize) -> std::process::Command {
        let bytes = megabytes * 1024 * 1024;
        let mut git;
        if cfg!(windows) {
            git = util::command::new_std_command("cmd.exe");
            git.args(["/C", "powershell.exe", "-NoProfile", "-Command"]);
            git.arg(format!(
                "[IO.File]::WriteAllBytes('pack',[byte[]]::new({bytes})); \
                 $PID | Out-File -Encoding ascii pid; Start-Sleep 60"
            ));
        } else {
            git = util::command::new_std_command("/bin/sh");
            git.arg("-c").arg(format!(
                "sh -c 'head -c {bytes} /dev/zero > pack; echo $$ > pid; sleep 60; true'; true"
            ));
        }
        git.current_dir(directory);
        git
    }

    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn is_running(pid: u32) -> bool {
        let output = if cfg!(windows) {
            util::command::new_std_command("tasklist.exe")
                .args(["/NH", "/FI", &format!("PID eq {pid}")])
                .output()
        } else {
            util::command::new_std_command("ps")
                .args(["-o", "pid=,stat=", "-p", &pid.to_string()])
                .output()
        }
        .unwrap();
        let listed = String::from_utf8_lossy(&output.stdout).into_owned();
        // One that ended and nobody has asked about yet is a `Z`.
        listed.contains(&pid.to_string()) && !listed.contains('Z')
    }

    #[gpui::test]
    async fn a_fetch_over_its_limits_ends_with_all_it_started(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let megabyte = 1024 * 1024;
        let minute = Duration::from_secs(60);
        for (limits, why) in [
            (
                Limits {
                    time: minute * 10,
                    bytes: megabyte,
                },
                "1 MB",
            ),
            (
                Limits {
                    time: minute,
                    bytes: 100 * megabyte,
                },
                "60 seconds",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_path_buf();
            let executor = cx.executor();
            let fetching = cx.executor().spawn({
                let git = hanging_git(&path, 2);
                let path = path.clone();
                async move { run_within(git, &path, limits, &executor).await }
            });
            let mut pid = None;
            for _ in 0..600 {
                pid = std::fs::read_to_string(path.join("pid"))
                    .ok()
                    .and_then(|pid| pid.trim().parse::<u32>().ok());
                if pid.is_some() {
                    break;
                }
                cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(50));
            }
            let pid = pid.expect("it started");
            cx.executor().advance_clock(minute + LOOK_EVERY * 2);
            let error = fetching.await.unwrap_err().to_string();
            assert!(error.contains(why), "{error}");
            assert!(!is_running(pid), "its child goes on");
        }
    }

    /// A stand-in for git that says `said` and ends with `code`.
    fn ending_git(said: &str, code: i32) -> std::process::Command {
        let mut git;
        if cfg!(windows) {
            git = util::command::new_std_command("powershell.exe");
            git.args(["-NoProfile", "-Command"]);
            git.arg(format!("[Console]::Error.WriteLine('{said}'); exit {code}"));
        } else {
            git = util::command::new_std_command("/bin/sh");
            git.arg("-c").arg(format!("echo '{said}' >&2; exit {code}"));
        }
        git
    }

    #[gpui::test]
    async fn a_fetch_within_its_limits_ends_as_git_did(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().unwrap();
        let executor = cx.executor();
        let limits = Limits {
            time: Duration::from_secs(600),
            bytes: 1024 * 1024,
        };
        run_within(ending_git("done", 0), dir.path(), limits, &executor)
            .await
            .unwrap();
        let failing = ending_git("no such repository", 3);
        let error = run_within(failing, dir.path(), limits, &executor)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "git: no such repository");
    }
}
