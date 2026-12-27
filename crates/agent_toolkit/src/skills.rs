//! Skills for the user's agents: what is installed, and installing, updating
//! and removing what came through Zode.
//!
//! A skill is a folder with a `SKILL.md`. Every agent here reads it from a
//! folder in the user's home. Zode keeps a record of what it put there and
//! touches nothing else: a folder it did not install, or one edited since, is
//! neither overwritten nor deleted.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read as _,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use i18n::tr_message;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Where an agent reads the user's skills from, under the home directory.
pub const SKILL_FOLDERS: &[(&str, &str, &str)] = &[
    ("claude-acp", "Claude Code", ".claude/skills"),
    ("codex-acp", "Codex", ".codex/skills"),
    ("github-copilot-cli", "GitHub Copilot", ".copilot/skills"),
    ("opencode", "OpenCode", ".config/opencode/skills"),
    ("cursor", "Cursor", ".cursor/skills"),
    ("gemini", "Gemini CLI", ".gemini/skills"),
    // Read by Codex, Amp, goose, Pi and others that follow the shared layout.
    ("shared", "Shared (~/.agents)", ".agents/skills"),
];

const MAX_FILES: usize = 2_000;
const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// Enough for any front matter. The file is a stranger's and can be any size.
const MAX_HEADER_BYTES: u64 = 64 * 1024;
/// `skills/category/name/SKILL.md` is as deep as repositories put one.
const MAX_SEARCH_DEPTH: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    /// The [`SKILL_FOLDERS`] id it was found in.
    pub agent: &'static str,
    /// Where Zode installed it from; `None` for one it did not install.
    pub source: Option<String>,
}

/// A skill found in a repository or folder, before it is installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub description: String,
    /// Relative to what was searched, with `/` between the parts.
    pub subpath: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub source: String,
    pub subpath: String,
    /// Of the files as installed, to notice edits made since.
    pub hash: String,
}

/// What Zode installed: by agent, then by folder name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Records(pub BTreeMap<String, BTreeMap<String, Record>>);

pub fn file() -> PathBuf {
    paths::data_dir().join("agent_skills.json")
}

pub fn folder(home: &Path, agent: &str) -> Result<PathBuf> {
    let (_, _, folder) = SKILL_FOLDERS
        .iter()
        .find(|(id, _, _)| *id == agent)
        .with_context(|| tr_message!("{agent} has no skills folder", agent))?;
    Ok(home.join(folder))
}

/// Every skill in the user's home, by name.
pub fn installed(home: &Path, records: &Records) -> Vec<Skill> {
    let mut skills = Vec::new();
    for (agent, _, folder) in SKILL_FOLDERS {
        let Ok(entries) = std::fs::read_dir(home.join(folder)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some((name, description)) = read_header(&path) else {
                continue;
            };
            let folder_name = entry.file_name().to_string_lossy().into_owned();
            skills.push(Skill {
                name: name.unwrap_or_else(|| folder_name.clone()),
                description,
                path,
                agent,
                source: records
                    .0
                    .get(*agent)
                    .and_then(|records| records.get(&folder_name))
                    .map(|record| record.source.clone()),
            });
        }
    }
    skills.sort_by(|a, b| a.name.cmp(&b.name).then(a.agent.cmp(b.agent)));
    skills
}

/// `name` and `description` from a `SKILL.md`'s front matter. Folded and
/// literal blocks are joined into one line; the rest of YAML is not needed.
fn read_header(skill: &Path) -> Option<(Option<String>, String)> {
    let mut contents = Vec::new();
    std::fs::File::open(skill.join("SKILL.md"))
        .ok()?
        .take(MAX_HEADER_BYTES)
        .read_to_end(&mut contents)
        .ok()?;
    let contents = String::from_utf8_lossy(&contents);
    let mut name = None;
    let mut description = String::new();
    let mut lines = contents.trim_start_matches('\u{feff}').lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Some((name, description));
    }
    let mut in_description = false;
    for line in lines.take_while(|line| line.trim_end() != "---") {
        if line.starts_with([' ', '\t']) {
            if in_description {
                if !description.is_empty() {
                    description.push(' ');
                }
                description.push_str(line.trim());
            }
            continue;
        }
        in_description = false;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let unquoted = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|value| value.strip_suffix('\''))
            })
            .unwrap_or(value);
        match key.trim() {
            "name" if !unquoted.is_empty() => name = Some(unquoted.to_string()),
            "description" => {
                in_description = true;
                if !matches!(value, "|" | ">" | "|-" | ">-" | "|+" | ">+") {
                    description = unquoted.to_string();
                }
            }
            _ => {}
        }
    }
    Some((name, description))
}

/// What to give `git clone`, from what people paste: `owner/repo`, a GitHub
/// page, or any https or ssh address. A leading `-` would be read as an option
/// and `ext::` runs a program, so only the forms below pass.
pub fn clone_url(source: &str) -> Result<String> {
    let source = source.trim().trim_end_matches('/');
    let is_name = |part: &str| {
        !part.is_empty()
            && !part.starts_with(['-', '.'])
            && part
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    // Before anything that repeats the address in an error, which is logged.
    // The address is also kept, and shown beside each skill.
    let (scheme, rest) = source.split_once("://").unwrap_or(("", source));
    let host = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    ensure!(
        host.rsplit_once('@')
            .is_none_or(|(user, _)| matches!(scheme, "" | "ssh") && !user.contains(':')),
        "Leave the sign-in out of the address: git asks its own credential helper for it"
    );
    ensure!(
        !source.contains('?'),
        "Leave out what follows the ? in the address: it can hold a key"
    );
    ensure!(
        !source.contains(char::is_whitespace) && !source.contains(char::is_control),
        "{source:?} is not a repository"
    );
    if let Some(path) = source.strip_prefix("https://github.com/") {
        let mut parts = path.split('/');
        if let (Some(owner), Some(repo)) = (parts.next(), parts.next())
            && is_name(owner)
            && is_name(repo)
        {
            return Ok(format!(
                "https://github.com/{owner}/{}.git",
                repo.trim_end_matches(".git")
            ));
        }
        bail!("{source:?} is not a repository");
    }
    if source.strip_prefix("https://").is_some_and(|rest| {
        rest.split_once('/')
            .is_some_and(|(host, path)| !host.is_empty() && !path.is_empty())
    }) || source
        .strip_prefix("git@")
        .is_some_and(|rest| rest.contains(':'))
        || source
            .strip_prefix("ssh://")
            .is_some_and(|rest| !rest.starts_with('-') && !rest.is_empty())
    {
        return Ok(source.to_string());
    }
    match source.split('/').collect::<Vec<_>>()[..] {
        [owner, repo] if is_name(owner) && is_name(repo) => {
            Ok(format!("https://github.com/{owner}/{repo}.git"))
        }
        _ => bail!("{source:?} is not a repository: give owner/name or an https address"),
    }
}

/// Bytes in the files under `root`, which may be changing. Blocking.
pub fn size_of(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

/// The skills under `root`. A skill's own folder is not searched for more.
pub fn find(root: &Path) -> Vec<Candidate> {
    let mut found = Vec::new();
    let mut walk = walkdir::WalkDir::new(root)
        .max_depth(MAX_SEARCH_DEPTH)
        .sort_by_file_name()
        .into_iter();
    while let Some(entry) = walk.next() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_dir() {
            continue;
        }
        if entry.depth() > 0 && matches!(entry.file_name().to_str(), Some(".git" | "node_modules"))
        {
            walk.skip_current_dir();
            continue;
        }
        let Some((name, description)) = read_header(entry.path()) else {
            continue;
        };
        let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
        let subpath = relative
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let folder = entry.file_name().to_string_lossy().into_owned();
        found.push(Candidate {
            name: name.unwrap_or(folder),
            description,
            subpath,
        });
        walk.skip_current_dir();
    }
    found
}

/// The folder a skill is installed under. Its name comes from a stranger's
/// file and becomes a path, so it is reduced to one plain part.
fn folder_name(candidate: &Candidate) -> Result<String> {
    let name: String = candidate
        .name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_matches('-');
    ensure!(!name.is_empty(), "The skill has no usable name");
    // Windows opens a device rather than a folder under these.
    let device = matches!(name, "con" | "prn" | "aux" | "nul")
        || (name.len() == 4
            && (name.starts_with("com") || name.starts_with("lpt"))
            && name.ends_with(|ch: char| ch.is_ascii_digit()));
    ensure!(!device, "{name:?} cannot be a folder name");
    Ok(name.to_string())
}

/// Copies one skill from `root`, a checkout of `source`, into every folder in
/// `agents`. Checks them all before writing to any.
pub fn install(
    home: &Path,
    root: &Path,
    source: &str,
    candidate: &Candidate,
    agents: &BTreeSet<String>,
    records: &mut Records,
) -> Result<()> {
    ensure!(!agents.is_empty(), "Choose at least one agent");
    let from = subfolder(root, &candidate.subpath)?;
    let files = read_files(&from)?;
    let hash = hash_of(&files);
    let name = folder_name(candidate)?;
    let mut targets = Vec::new();
    for agent in agents {
        let target = folder(home, agent)?.join(&name);
        let record = records.0.get(agent).and_then(|records| records.get(&name));
        if let Some(record) = record
            && (record.source != source || record.subpath != candidate.subpath)
            && target.exists()
        {
            bail!(
                "{name} is already installed from {}; remove that one first",
                record.source
            );
        }
        check_replaceable(&target, record)?;
        targets.push((agent.clone(), target));
    }
    for (agent, target) in targets {
        replace(&target, &files)?;
        records.0.entry(agent).or_default().insert(
            name.clone(),
            Record {
                source: source.to_string(),
                subpath: candidate.subpath.clone(),
                hash: hash.clone(),
            },
        );
    }
    Ok(())
}

/// Puts the skill Zode installed as `name` in place anew from `root`, a new
/// checkout of where it came from. It stays in its folder when it goes by
/// another name there now: beside it, the old one would go on being used.
pub fn update(
    home: &Path,
    root: &Path,
    agent: &str,
    name: &str,
    records: &mut Records,
) -> Result<()> {
    let record = records
        .0
        .get_mut(agent)
        .and_then(|records| records.get_mut(name))
        .with_context(|| format!("{name} was not installed by Zode"))?;
    ensure!(is_plain(name), "{name:?} is not a folder name");
    let from = subfolder(root, &record.subpath)?;
    ensure!(
        from.join("SKILL.md").is_file(),
        "{name} is no longer in its repository"
    );
    let files = read_files(&from)?;
    let target = folder(home, agent)?.join(name);
    check_replaceable(&target, Some(record))?;
    replace(&target, &files)?;
    record.hash = hash_of(&files);
    Ok(())
}

/// Removes a skill Zode installed.
pub fn remove(home: &Path, agent: &str, name: &str, records: &mut Records) -> Result<()> {
    let record = records
        .0
        .get(agent)
        .and_then(|records| records.get(name))
        .with_context(|| format!("{name} was not installed by Zode"))?;
    // The name was made by `folder_name`, but is read back from a file.
    ensure!(is_plain(name), "{name:?} is not a folder name");
    let target = folder(home, agent)?.join(name);
    if std::fs::symlink_metadata(&target).is_ok() {
        check_replaceable(&target, Some(record))?;
        std::fs::remove_dir_all(&target)?;
    }
    if let Some(records) = records.0.get_mut(agent) {
        records.remove(name);
    }
    Ok(())
}

fn is_plain(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}

fn subfolder(root: &Path, subpath: &str) -> Result<PathBuf> {
    let relative = Path::new(subpath);
    ensure!(
        relative
            .components()
            .all(|part| matches!(part, Component::Normal(_))),
        "{subpath:?} leads out of the repository"
    );
    Ok(root.join(relative))
}

fn check_replaceable(target: &Path, record: Option<&Record>) -> Result<()> {
    let Ok(metadata) = std::fs::symlink_metadata(target) else {
        return Ok(());
    };
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let Some(record) = record.filter(|_| metadata.is_dir()) else {
        bail!("{name} is already there and was not installed by Zode");
    };
    let files = read_files(target)?;
    ensure!(
        hash_of(&files) == record.hash,
        "{name} was edited since it was installed; move your changes away first"
    );
    Ok(())
}

type Files = BTreeMap<String, SkillFile>;

struct SkillFile {
    contents: Vec<u8>,
    /// A script a skill has its agent run. Windows has no such mark.
    #[cfg(unix)]
    executable: bool,
}

/// Regular files only: a link could point anywhere on the machine, and the
/// agent would read through it.
fn read_files(root: &Path) -> Result<Files> {
    let mut files = Files::new();
    let mut bytes = 0;
    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != ".git")
    {
        let entry = entry?;
        let kind = entry.file_type();
        if kind.is_dir() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(root)?
            .components()
            .map(|part| part.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        ensure!(
            kind.is_file(),
            "{relative} is a link, which is not installed"
        );
        let metadata = entry.metadata()?;
        bytes += metadata.len();
        ensure!(
            files.len() < MAX_FILES && bytes <= MAX_BYTES,
            "The skill is too large to install"
        );
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode() & 0o100 != 0
        };
        files.insert(
            relative,
            SkillFile {
                contents: std::fs::read(entry.path())?,
                #[cfg(unix)]
                executable,
            },
        );
    }
    ensure!(files.contains_key("SKILL.md"), "There is no SKILL.md in it");
    Ok(files)
}

fn hash_of(files: &Files) -> String {
    let mut hasher = Sha256::new();
    for (name, file) in files {
        for part in [name.as_bytes(), &file.contents] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
    }
    format!("{:x}", hasher.finalize())
}

/// Writes the new files beside the old ones first, so a full disk leaves the
/// skill as it was.
fn replace(target: &Path, files: &Files) -> Result<()> {
    let parent = target.parent().context("the skill has no folder")?;
    std::fs::create_dir_all(parent)?;
    let staging = tempfile::Builder::new()
        .prefix(".zode-skill-")
        .tempdir_in(parent)?;
    // A level down, where no agent takes either for a skill.
    let (new, old) = (staging.path().join("new"), staging.path().join("old"));
    std::fs::create_dir(&new)?;
    for (name, file) in files {
        let path = new.join(name);
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        std::fs::write(&path, &file.contents)?;
        #[cfg(unix)]
        if file.executable {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    let swapped = swap(target, &new, &old, |from, to| {
        crate::store::when_free(|| std::fs::rename(from, to))
    });
    if swapped.is_err() && old.exists() && !target.exists() {
        // The only copy there is.
        let kept = staging.keep();
        return swapped.with_context(|| format!("the old copy is in {}", kept.display()));
    }
    if let Err(error) = staging.close() {
        log::warn!("a skill's old files are left behind: {error}");
    }
    swapped
}

/// Puts `new` where `target` is, which goes to `old`, and back should that fail.
fn swap(
    target: &Path,
    new: &Path,
    old: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<()> {
    let replaces = target.exists();
    if replaces {
        rename(target, old)
            .with_context(|| format!("moving {} out of the way", target.display()))?;
    }
    let placed = rename(new, target);
    if placed.is_err() && replaces {
        rename(old, target).with_context(|| format!("putting {} back", target.display()))?;
    }
    placed.with_context(|| format!("putting {} in place", target.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, contents: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    const HEADER: &str = "---\nname: Review Code\ndescription: >-\n  Reads a diff\n  carefully.\nlicense: MIT\n---\nBody: not a header\n";

    struct Setup {
        _dir: tempfile::TempDir,
        home: PathBuf,
        repo: PathBuf,
        records: Records,
    }

    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let (home, repo) = (dir.path().join("home"), dir.path().join("repo"));
        write(&repo.join("skills/review/SKILL.md"), HEADER);
        write(&repo.join("skills/review/scripts/run.sh"), "v1");
        Setup {
            _dir: dir,
            home,
            repo,
            records: Records::default(),
        }
    }

    fn agents(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    impl Setup {
        fn install(&mut self, ids: &[&str]) -> Result<()> {
            let candidate = find(&self.repo).remove(0);
            install(
                &self.home,
                &self.repo,
                "me/repo",
                &candidate,
                &agents(ids),
                &mut self.records,
            )
        }

        fn script(&self) -> PathBuf {
            self.home.join(".claude/skills/review-code/scripts/run.sh")
        }
    }

    #[test]
    fn a_skill_is_found_installed_updated_and_removed() {
        let mut setup = setup();
        let found = find(&setup.repo);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Review Code");
        assert_eq!(found[0].description, "Reads a diff carefully.");
        assert_eq!(found[0].subpath, "skills/review");

        setup.install(&["claude-acp", "codex-acp"]).unwrap();
        let skills = installed(&setup.home, &setup.records);
        assert_eq!(skills.len(), 2);
        assert_eq!(skills[0].source.as_deref(), Some("me/repo"));

        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        setup.install(&["claude-acp"]).unwrap();
        assert_eq!(std::fs::read_to_string(setup.script()).unwrap(), "v2");

        remove(&setup.home, "claude-acp", "review-code", &mut setup.records).unwrap();
        assert!(!setup.script().exists());
        assert_eq!(installed(&setup.home, &setup.records).len(), 1);
        assert!(remove(&setup.home, "claude-acp", "review-code", &mut setup.records).is_err());
    }

    #[test]
    fn a_skill_the_user_wrote_or_edited_is_left_alone() {
        let mut setup = setup();
        let theirs = setup.home.join(".codex/skills/review-code/SKILL.md");
        write(&theirs, "mine");
        let error = setup.install(&["claude-acp", "codex-acp"]).unwrap_err();
        assert!(error.to_string().contains("not installed by Zode"));
        assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "mine");
        assert!(!setup.script().exists(), "nothing is written halfway");
        assert_eq!(installed(&setup.home, &setup.records)[0].source, None);

        setup.install(&["claude-acp"]).unwrap();
        write(&setup.script(), "edited");
        assert!(setup.install(&["claude-acp"]).is_err());
        assert!(remove(&setup.home, "claude-acp", "review-code", &mut setup.records).is_err());
        assert_eq!(std::fs::read_to_string(setup.script()).unwrap(), "edited");
    }

    #[test]
    fn a_name_or_path_cannot_lead_elsewhere() {
        let candidate = |name: &str| Candidate {
            name: name.into(),
            description: String::new(),
            subpath: String::new(),
        };
        assert_eq!(folder_name(&candidate("../../evil")).unwrap(), "evil");
        assert_eq!(folder_name(&candidate("C:\\x")).unwrap(), "c--x");
        assert!(folder_name(&candidate("..")).is_err());
        assert!(folder_name(&candidate("NUL")).is_err());
        assert!(subfolder(Path::new("/r"), "../x").is_err());
        assert!(subfolder(Path::new("/r"), "/etc").is_err());

        let mut records = Records::default();
        records.0.entry("claude-acp".into()).or_default().insert(
            "..".into(),
            Record {
                source: String::new(),
                subpath: String::new(),
                hash: String::new(),
            },
        );
        assert!(remove(Path::new("/h"), "claude-acp", "..", &mut records).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_a_skill_stops_the_install() {
        let mut setup = setup();
        std::os::unix::fs::symlink("/etc/passwd", setup.repo.join("skills/review/notes")).unwrap();
        assert!(setup.install(&["claude-acp"]).is_err());
    }

    #[test]
    fn only_addresses_git_treats_as_addresses_are_cloned() {
        for (source, url) in [
            (
                "anthropics/skills",
                "https://github.com/anthropics/skills.git",
            ),
            (
                "https://github.com/anthropics/skills/tree/main/x",
                "https://github.com/anthropics/skills.git",
            ),
            ("https://github.com/a/b.git", "https://github.com/a/b.git"),
            ("https://gitlab.com/a/b", "https://gitlab.com/a/b"),
            ("git@github.com:a/b.git", "git@github.com:a/b.git"),
        ] {
            assert_eq!(clone_url(source).unwrap(), url);
        }
        for source in [
            "",
            "--upload-pack=x",
            "ext::sh -c x",
            "a",
            "-a/b",
            "../x",
            "a/b c",
            "http://x.dev/a",
            "file:///etc",
            "https://github.com/",
        ] {
            assert!(clone_url(source).is_err(), "{source}");
        }
    }

    #[test]
    fn a_header_is_read_whatever_its_quoting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SKILL.md");
        write(
            &path,
            "---\r\nname: \"a: b\"\r\ndescription: 'c'\r\n---\r\n",
        );
        assert_eq!(
            read_header(dir.path()),
            Some((Some("a: b".into()), "c".into()))
        );
        write(&path, "no header");
        assert_eq!(read_header(dir.path()), Some((None, String::new())));
    }

    #[test]
    fn an_address_with_a_sign_in_is_refused_without_repeating_it() {
        for source in [
            "https://user:s3cret@github.com/a/b",
            "https://s3cret@gitlab.com/a/b",
            "http://user:s3cret@x.dev/a",
            "ssh://git:s3cret@x.dev/a/b",
            "https://x.dev/a/b?token=s3cret",
        ] {
            let error = format!("{:#}", clone_url(source).expect_err("refused"));
            assert!(!error.contains("s3cret"), "{error}");
        }
        assert!(clone_url("ssh://git@x.dev/a/b").is_ok());
    }

    #[test]
    fn a_huge_skill_file_is_not_read_whole_for_its_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("SKILL.md");
        let filler = "x".repeat(MAX_HEADER_BYTES as usize);
        write(&path, &format!("---\nname: a\nnote: {filler}\n"));
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"description: far\n---\n"))
            .unwrap();
        assert_eq!(
            read_header(dir.path()),
            Some((Some("a".into()), String::new()))
        );
    }

    /// Another program having a file of the skill open keeps Windows from
    /// moving or deleting its folder.
    #[cfg(windows)]
    #[test]
    fn an_update_that_cannot_replace_a_skill_leaves_it_whole() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let mut setup = setup();
        setup.install(&["claude-acp"]).unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(setup.home.join(".claude/skills/review-code/SKILL.md"))
            .unwrap();
        assert!(setup.install(&["claude-acp"]).is_err());
        drop(held);
        assert_eq!(std::fs::read_to_string(setup.script()).unwrap(), "v1");
        let left: Vec<_> = std::fs::read_dir(setup.home.join(".claude/skills"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["review-code"]);
        setup.install(&["claude-acp"]).unwrap();
        assert_eq!(std::fs::read_to_string(setup.script()).unwrap(), "v2");
    }

    #[test]
    fn a_skill_renamed_where_it_came_from_is_updated_in_its_folder() {
        let mut setup = setup();
        setup.install(&["claude-acp"]).unwrap();
        write(
            &setup.repo.join("skills/review/SKILL.md"),
            &HEADER.replace("Review Code", "Something Else"),
        );
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let mut update = || {
            update(
                &setup.home,
                &setup.repo,
                "claude-acp",
                "review-code",
                &mut setup.records,
            )
        };
        update().unwrap();
        // The record followed, so that the next one is not taken for an edit.
        update().unwrap();
        let skills = installed(&setup.home, &setup.records);
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "Something Else");
        assert!(skills[0].source.is_some());
        assert_eq!(std::fs::read_to_string(setup.script()).unwrap(), "v2");

        write(&setup.script(), "edited");
        let error = update_error(&mut setup);
        assert!(error.contains("was edited"), "{error}");
        std::fs::remove_dir_all(setup.repo.join("skills/review")).unwrap();
        let error = update_error(&mut setup);
        assert!(error.contains("no longer in its repository"), "{error}");
    }

    fn update_error(setup: &mut Setup) -> String {
        update(
            &setup.home,
            &setup.repo,
            "claude-acp",
            "review-code",
            &mut setup.records,
        )
        .unwrap_err()
        .to_string()
    }

    #[test]
    fn the_old_copy_comes_back_when_the_new_one_cannot_be_placed() {
        let dir = tempfile::tempdir().unwrap();
        let [target, new, old] = ["target", "new", "old"].map(|name| dir.path().join(name));
        write(&target.join("SKILL.md"), "old");
        write(&new.join("SKILL.md"), "new");
        let error = swap(&target, &new, &old, |from, to| {
            if from == new {
                return Err(std::io::ErrorKind::PermissionDenied.into());
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        assert!(error.to_string().contains("in place"), "{error}");
        let contents = || std::fs::read_to_string(target.join("SKILL.md")).unwrap();
        assert_eq!(contents(), "old");
        swap(&target, &new, &old, |from, to| std::fs::rename(from, to)).unwrap();
        assert_eq!(contents(), "new");
    }
}
