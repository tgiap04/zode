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
use i18n::{mark, tr_message};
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
    /// The commit of the Git checkout the files came from. `None` for a folder,
    /// and for what an earlier Zode installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Of the files as installed, to notice edits made since.
    pub hash: String,
}

/// Where skills are being installed from.
#[derive(Clone, Copy, Debug)]
pub struct Origin<'a> {
    /// The checkout, or the folder, the candidates were found in.
    pub root: &'a Path,
    pub source: &'a str,
    pub commit: Option<&'a str>,
}

/// One of the files installing a skill would write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Relative to the skill's folder, with `/` between the parts.
    pub path: String,
    pub bytes: u64,
}

/// What installing a skill would write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
    pub files: Vec<Entry>,
    /// Given back to [`install`], so that only this is installed.
    pub hash: String,
}

/// The files an update would add, replace and delete.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
}

/// What an update would do to one agent's copy of a skill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replacement {
    pub agent: String,
    /// The commit this copy was installed from.
    pub commit: Option<String>,
    pub changes: Changes,
    hash: String,
    was_there: bool,
}

/// An update of one skill, worked out and not yet done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePlan {
    /// The folder it is installed in.
    pub name: String,
    /// The commit it would be updated to.
    pub commit: Option<String>,
    /// Every file that would be installed.
    pub files: Vec<String>,
    pub copies: Vec<Replacement>,
    pub subpath: String,
    source: String,
    hash: String,
}

impl UpdatePlan {
    pub fn is_up_to_date(&self) -> bool {
        self.copies
            .iter()
            .all(|copy| copy.changes == Changes::default())
    }
}

/// What installing the skill at `subpath` of `root` would write. Reading it
/// runs nothing and writes nothing.
pub fn list(root: &Path, subpath: &str) -> Result<Listing> {
    let files = read_files(&subfolder(root, subpath)?)?;
    Ok(Listing {
        hash: hash_of(&files),
        files: files
            .into_iter()
            .map(|(path, file)| Entry {
                path,
                bytes: file.contents.len() as u64,
            })
            .collect(),
    })
}

/// The contents of one of the files [`list`] gives.
pub fn read_file(root: &Path, subpath: &str, path: &str) -> Result<Vec<u8>> {
    // By name among what would be installed, so no path leads anywhere else.
    let file = read_files(&subfolder(root, subpath)?)?
        .remove(path)
        .with_context(|| tr_message!("{path} is not a file of this skill", path))?;
    Ok(file.contents)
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

/// [`read_header`] for a skill that is not the user's yet: through a link it
/// would read a file from anywhere on the machine.
fn header_of_a_stranger(skill: &Path) -> Option<(Option<String>, String)> {
    if std::fs::symlink_metadata(skill.join("SKILL.md")).is_ok_and(|file| file.is_symlink()) {
        return Some((None, String::new()));
    }
    read_header(skill)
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
        let Some((name, description)) = header_of_a_stranger(entry.path()) else {
            continue;
        };
        let subpath = slashed(entry.path().strip_prefix(root).unwrap_or(entry.path()));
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

/// Copies one skill from `origin` into every folder in `agents`. Checks them
/// all before writing to any. `shown` is the [`Listing::hash`] of what the user
/// was shown: anything else is not installed.
pub fn install(
    home: &Path,
    origin: Origin,
    candidate: &Candidate,
    shown: Option<&str>,
    agents: &BTreeSet<String>,
    records: &mut Records,
) -> Result<()> {
    let Origin {
        root,
        source,
        commit,
    } = origin;
    ensure!(!agents.is_empty(), "Choose at least one agent");
    let from = subfolder(root, &candidate.subpath)?;
    let files = read_files(&from)?;
    let hash = hash_of(&files);
    ensure!(
        shown.is_none_or(|shown| shown == hash),
        mark("The files changed after they were shown; look at them again")
    );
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
                commit: commit.map(str::to_string),
                hash: hash.clone(),
            },
        );
    }
    Ok(())
}

/// Works out what updating the skill installed as `name` from `origin`, a new
/// checkout of where it came from, would do to every agent's copy of it, and
/// changes nothing.
pub fn plan_update(
    home: &Path,
    origin: Origin,
    agent: &str,
    name: &str,
    records: &Records,
) -> Result<UpdatePlan> {
    let record = records
        .0
        .get(agent)
        .and_then(|records| records.get(name))
        .with_context(|| format!("{name} was not installed by Zode"))?;
    ensure!(is_plain(name), "{name:?} is not a folder name");
    let from = subfolder(origin.root, &record.subpath)?;
    ensure!(
        from.join("SKILL.md").is_file(),
        "{name} is no longer in its repository"
    );
    let files = read_files(&from)?;

    let mut copies = Vec::new();
    for (holder, label, _) in SKILL_FOLDERS {
        let Some(copy) = records
            .0
            .get(*holder)
            .and_then(|records| records.get(name))
            .filter(|copy| copy.source == record.source && copy.subpath == record.subpath)
        else {
            continue;
        };
        let target = folder(home, holder)?.join(name);
        let is_there = std::fs::symlink_metadata(&target).is_ok();
        // One the user deleted is not put back, unless this is the one asked for.
        if !is_there && *holder != agent {
            continue;
        }
        let installed = check_replaceable(&target, Some(copy));
        let installed = if *holder == agent {
            installed?
        } else {
            installed.with_context(|| label.to_string())?
        };
        copies.push(Replacement {
            agent: holder.to_string(),
            commit: copy.commit.clone(),
            changes: changes(&installed, &files),
            hash: copy.hash.clone(),
            was_there: is_there,
        });
    }
    Ok(UpdatePlan {
        name: name.to_string(),
        commit: origin.commit.map(str::to_string),
        copies,
        subpath: record.subpath.clone(),
        source: record.source.clone(),
        hash: hash_of(&files),
        files: files.into_keys().collect(),
    })
}

/// Does what `plan` says, from the checkout it was worked out from, and nothing
/// when that or an installed copy is no longer as it was then. A skill stays in
/// its folder when it goes by another name there now: beside it, the old one
/// would go on being used. A copy removed since the plan was made is left out
/// of it, and the ids of the agents that had one are what is returned.
pub fn update(
    home: &Path,
    root: &Path,
    plan: &UpdatePlan,
    records: &mut Records,
) -> Result<Vec<String>> {
    let files = read_files(&subfolder(root, &plan.subpath)?)?;
    ensure!(
        hash_of(&files) == plan.hash,
        mark("The files changed after they were shown; look at them again")
    );
    let name = &plan.name;
    let mut targets = Vec::new();
    let mut removed = Vec::new();
    for copy in &plan.copies {
        let target = folder(home, &copy.agent)?.join(name);
        // Removed while the question was open. One that was gone already when
        // it was asked is the copy the update was asked for, to be put back.
        // Only "not found" says so: any other answer is left to fail below.
        let is_gone = std::fs::symlink_metadata(&target)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if copy.was_there && is_gone {
            removed.push(copy.agent.clone());
            continue;
        }
        let record = records
            .0
            .get(&copy.agent)
            .and_then(|records| records.get(name))
            .filter(|record| {
                record.source == plan.source
                    && record.subpath == plan.subpath
                    && record.hash == copy.hash
            })
            .with_context(|| {
                tr_message!(
                    "{name} changed after this was shown; press Update again",
                    name
                )
            })?;
        check_replaceable(&target, Some(record))?;
        targets.push((&copy.agent, target));
    }
    for (agent, target) in targets {
        replace(&target, &files)?;
        if let Some(record) = records
            .0
            .get_mut(agent)
            .and_then(|records| records.get_mut(name))
        {
            record.commit = plan.commit.clone();
            record.hash = plan.hash.clone();
        }
    }
    Ok(removed)
}

fn changes(installed: &Files, new: &Files) -> Changes {
    let mut changes = Changes::default();
    for (name, file) in new {
        match installed.get(name) {
            None => changes.added.push(name.clone()),
            Some(old) if old != file => changes.changed.push(name.clone()),
            Some(_) => {}
        }
    }
    changes.removed = installed
        .keys()
        .filter(|name| !new.contains_key(*name))
        .cloned()
        .collect();
    changes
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
    let mut folder = root.to_path_buf();
    for part in relative.components() {
        folder.push(part);
        // A folder on this machine can hold one, and it can lead anywhere.
        ensure!(
            !std::fs::symlink_metadata(&folder).is_ok_and(|entry| entry.is_symlink()),
            tr_message!("{subpath} is a link, which is not installed", subpath)
        );
    }
    Ok(folder)
}

/// The files at `target`, when it may be written over or deleted: nothing
/// there, or only what Zode installed, as it installed it.
fn check_replaceable(target: &Path, record: Option<&Record>) -> Result<Files> {
    let Ok(metadata) = std::fs::symlink_metadata(target) else {
        return Ok(Files::new());
    };
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let Some(record) = record.filter(|_| metadata.is_dir()) else {
        bail!("{name} is already there and was not installed by Zode");
    };
    let files = read_files(target)?;
    if let Some(entry) = unhashed(target, &files)? {
        bail!(tr_message!(
            "{name} holds {entry}, which Zode did not install; move it away first",
            name,
            entry
        ));
    }
    ensure!(
        hash_of(&files) == record.hash,
        "{name} was edited since it was installed; move your changes away first"
    );
    Ok(files)
}

/// What the hash does not see and deleting `target` would take along: Git
/// history, and folders that no installed file is in.
fn unhashed(target: &Path, files: &Files) -> Result<Option<String>> {
    let folders: BTreeSet<&str> = files
        .keys()
        .flat_map(|file| file.match_indices('/').map(|(end, _)| &file[..end]))
        .collect();
    for entry in walkdir::WalkDir::new(target)
        .min_depth(1)
        .sort_by_file_name()
    {
        let entry = entry?;
        let relative = slashed(entry.path().strip_prefix(target)?);
        if entry.file_name() == ".git"
            || entry.file_type().is_dir() && !folders.contains(relative.as_str())
        {
            return Ok(Some(relative));
        }
    }
    Ok(None)
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

type Files = BTreeMap<String, SkillFile>;

#[derive(PartialEq)]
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
        let relative = slashed(entry.path().strip_prefix(root)?);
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
            self.install_shown(ids, None, None)
        }

        fn install_shown(
            &mut self,
            ids: &[&str],
            commit: Option<&str>,
            shown: Option<&str>,
        ) -> Result<()> {
            let candidate = find(&self.repo).remove(0);
            let origin = Origin {
                root: &self.repo,
                source: "me/repo",
                commit,
            };
            install(
                &self.home,
                origin,
                &candidate,
                shown,
                &agents(ids),
                &mut self.records,
            )
        }

        fn plan(&self, commit: &str) -> Result<UpdatePlan> {
            let origin = Origin {
                root: &self.repo,
                source: "me/repo",
                commit: Some(commit),
            };
            plan_update(
                &self.home,
                origin,
                "claude-acp",
                "review-code",
                &self.records,
            )
        }

        fn apply(&mut self, plan: &UpdatePlan) -> Result<()> {
            update(&self.home, &self.repo, plan, &mut self.records).map(drop)
        }

        fn update(&mut self) -> Result<()> {
            let plan = self.plan("next")?;
            self.apply(&plan)
        }

        fn file(&self, agent: &str, path: &str) -> String {
            let folder = folder(&self.home, agent).unwrap().join("review-code");
            std::fs::read_to_string(folder.join(path)).unwrap_or_default()
        }

        fn commit(&self, agent: &str) -> Option<&str> {
            self.records.0[agent]["review-code"].commit.as_deref()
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
                commit: None,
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
        setup.update().unwrap();
        // The record followed, so that the next one is not taken for an edit.
        setup.update().unwrap();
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
        setup.update().unwrap_err().to_string()
    }

    /// A link to a folder, which on Windows needs no privilege as a junction.
    #[allow(clippy::disallowed_methods, reason = "a test may block")]
    fn link(to: &Path, at: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(to, at).unwrap();
        #[cfg(windows)]
        assert!(
            util::command::new_std_command("cmd.exe")
                .args(["/C", "mklink", "/J"])
                // `mklink` takes a `/` for the start of an option.
                .args([at, to].map(|path| path.components().collect::<PathBuf>()))
                .output()
                .unwrap()
                .status
                .success()
        );
    }

    fn names(files: &[&str]) -> Vec<String> {
        files.iter().map(|file| file.to_string()).collect()
    }

    #[test]
    fn a_skill_can_be_read_before_it_is_installed_and_nothing_beside_it() {
        let setup = setup();
        let outside = setup.repo.join("skills/secret.txt");
        write(&outside, "secret");
        let listing = list(&setup.repo, "skills/review").unwrap();
        let listed: Vec<_> = listing
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.bytes))
            .collect();
        assert_eq!(
            listed,
            [("SKILL.md", HEADER.len() as u64), ("scripts/run.sh", 2)]
        );
        let read = |path: &str| read_file(&setup.repo, "skills/review", path);
        assert_eq!(read("scripts/run.sh").unwrap(), b"v1");
        let absolute = outside.to_string_lossy();
        for path in [
            "../secret.txt",
            absolute.as_ref(),
            "scripts/../../secret.txt",
        ] {
            assert!(read(path).is_err(), "{path}");
        }
        assert!(list(&setup.repo, "..").is_err());
        assert!(!setup.home.exists(), "looking installs nothing");
    }

    #[test]
    fn a_link_leads_neither_a_listing_nor_a_read_out_of_a_skill() {
        let setup = setup();
        let outside = setup._dir.path().join("outside");
        write(&outside.join("SKILL.md"), "---\nname: other\n---\n");
        write(&outside.join("key"), "secret");
        // The folder of a skill, or one on the way to it.
        link(&outside, &setup.repo.join("skills/linked"));
        link(&setup.repo.join("skills"), &setup.repo.join("way"));
        for subpath in ["skills/linked", "way/review"] {
            let error = list(&setup.repo, subpath).expect_err(subpath);
            assert!(error.to_string().contains("is a link"), "{error}");
            assert!(read_file(&setup.repo, subpath, "SKILL.md").is_err());
        }
        // One inside a skill.
        link(&outside, &setup.repo.join("skills/review/notes"));
        let error = list(&setup.repo, "skills/review").expect_err("a link inside");
        assert!(error.to_string().contains("is a link"), "{error}");
        assert!(read_file(&setup.repo, "skills/review", "notes/key").is_err());
    }

    #[test]
    fn only_what_was_shown_is_installed() {
        let mut setup = setup();
        let shown = list(&setup.repo, "skills/review").unwrap().hash;
        write(
            &setup.repo.join("skills/review/scripts/run.sh"),
            "not shown",
        );
        let error = setup.install_shown(&["claude-acp"], None, Some(&shown));
        assert!(error.is_err());
        assert!(!setup.script().exists());
        assert!(setup.records.0.is_empty());

        let shown = list(&setup.repo, "skills/review").unwrap().hash;
        setup
            .install_shown(&["claude-acp"], None, Some(&shown))
            .unwrap();
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "not shown");
    }

    #[test]
    fn a_record_holds_the_commit_and_an_older_one_loads_as_it_was() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp"], Some("abc123"), None)
            .unwrap();
        assert_eq!(setup.commit("claude-acp"), Some("abc123"));

        let path = setup.home.join("agent_skills.json");
        let old = r#"{"claude-acp":{"review-code":{"source":"me/repo","subpath":"skills/review","hash":"0f"}}}"#;
        write(&path, old);
        let records: Records = crate::store::load(&path).unwrap();
        assert_eq!(records.0["claude-acp"]["review-code"].commit, None);
        crate::store::save(&path, &records).unwrap();
        let saved: serde_json::Value = crate::store::load(&path).unwrap();
        assert_eq!(
            saved,
            serde_json::from_str::<serde_json::Value>(old).unwrap()
        );
    }

    #[test]
    fn an_update_is_worked_out_before_anything_is_replaced() {
        let mut setup = setup();
        write(&setup.repo.join("skills/review/old.md"), "old");
        setup
            .install_shown(&["claude-acp"], Some("first"), None)
            .unwrap();
        let records = setup.records.clone();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        write(&setup.repo.join("skills/review/new.md"), "new");
        std::fs::remove_file(setup.repo.join("skills/review/old.md")).unwrap();

        let plan = setup.plan("second").unwrap();
        assert!(!plan.is_up_to_date());
        assert_eq!(plan.commit.as_deref(), Some("second"));
        assert_eq!(plan.files, names(&["SKILL.md", "new.md", "scripts/run.sh"]));
        assert_eq!(plan.copies.len(), 1);
        assert_eq!(plan.copies[0].commit.as_deref(), Some("first"));
        assert_eq!(
            plan.copies[0].changes,
            Changes {
                added: names(&["new.md"]),
                changed: names(&["scripts/run.sh"]),
                removed: names(&["old.md"]),
            }
        );
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v1");
        assert_eq!(setup.file("claude-acp", "old.md"), "old");
        assert_eq!(setup.records, records);
    }

    #[test]
    fn a_skill_that_did_not_change_is_up_to_date() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp"], Some("first"), None)
            .unwrap();
        // Another part of the repository moved on.
        write(&setup.repo.join("README.md"), "more");
        let plan = setup.plan("second").unwrap();
        assert_eq!(plan.copies.len(), 1);
        assert!(plan.is_up_to_date());
    }

    #[test]
    fn an_update_that_cannot_be_worked_out_replaces_nothing() {
        let mut setup = setup();
        setup.install(&["claude-acp", "codex-acp"]).unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let edited = setup.home.join(".codex/skills/review-code/scripts/run.sh");
        write(&edited, "mine");
        let error = format!("{:#}", setup.plan("second").expect_err("edited"));
        assert!(
            error.contains("Codex") && error.contains("was edited"),
            "{error}"
        );
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v1");

        std::fs::remove_dir_all(setup.repo.join("skills/review")).unwrap();
        assert!(setup.plan("second").is_err());
    }

    #[test]
    fn a_confirmed_update_reaches_every_agent_that_has_the_skill() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp", "codex-acp", "cursor"], Some("first"), None)
            .unwrap();
        std::fs::remove_dir_all(setup.home.join(".cursor/skills/review-code")).unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");

        let plan = setup.plan("second").unwrap();
        setup.apply(&plan).unwrap();
        for agent in ["claude-acp", "codex-acp"] {
            assert_eq!(setup.file(agent, "scripts/run.sh"), "v2", "{agent}");
            assert_eq!(setup.commit(agent), Some("second"), "{agent}");
        }
        assert!(
            !setup.home.join(".cursor/skills/review-code").exists(),
            "a copy the user deleted is not put back"
        );
        assert!(setup.plan("second").unwrap().is_up_to_date());
    }

    #[test]
    fn a_copy_removed_while_the_question_was_open_is_not_put_back() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp", "codex-acp", "cursor"], Some("first"), None)
            .unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let plan = setup.plan("second").unwrap();
        // One by hand, which keeps its record, and one through Zode, which
        // does not.
        std::fs::remove_dir_all(setup.home.join(".codex/skills/review-code")).unwrap();
        remove(&setup.home, "cursor", "review-code", &mut setup.records).unwrap();

        let skipped = update(&setup.home, &setup.repo, &plan, &mut setup.records).unwrap();
        assert_eq!(skipped, ["codex-acp", "cursor"]);
        assert!(!setup.home.join(".codex/skills/review-code").exists());
        assert!(!setup.home.join(".cursor/skills/review-code").exists());
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v2");
        assert_eq!(setup.commit("claude-acp"), Some("second"));
        assert_eq!(setup.commit("codex-acp"), Some("first"));
        assert!(!setup.records.0["cursor"].contains_key("review-code"));
    }

    #[test]
    fn a_copy_that_cannot_be_looked_at_is_not_taken_for_removed() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp"], Some("first"), None)
            .unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let plan = setup.plan("second").unwrap();

        // No system has a folder of this name, and none answers "not found".
        let unreadable = setup.home.join("no\0where");
        let updated = update(&unreadable, &setup.repo, &plan, &mut setup.records);
        assert!(updated.is_err(), "{updated:?}");
        assert_eq!(setup.commit("claude-acp"), Some("first"));
    }

    #[test]
    fn the_copy_asked_for_is_put_back_only_if_it_was_gone_when_asked() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp"], Some("first"), None)
            .unwrap();
        let target = setup.home.join(".claude/skills/review-code");
        std::fs::remove_dir_all(&target).unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");

        let plan = setup.plan("second").unwrap();
        let skipped = update(&setup.home, &setup.repo, &plan, &mut setup.records).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v2");

        write(&setup.repo.join("skills/review/scripts/run.sh"), "v3");
        let plan = setup.plan("third").unwrap();
        std::fs::remove_dir_all(&target).unwrap();
        let skipped = update(&setup.home, &setup.repo, &plan, &mut setup.records).unwrap();
        assert_eq!(skipped, ["claude-acp"]);
        assert!(!target.exists());
        assert_eq!(setup.commit("claude-acp"), Some("second"));
    }

    #[test]
    fn an_update_does_only_what_was_shown() {
        let mut setup = setup();
        setup
            .install_shown(&["claude-acp"], Some("first"), None)
            .unwrap();
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v2");
        let plan = setup.plan("second").unwrap();
        // A folder can change between the question and the answer.
        write(&setup.repo.join("skills/review/scripts/run.sh"), "v3");
        assert!(setup.apply(&plan).is_err());
        assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v1");
        assert_eq!(setup.commit("claude-acp"), Some("first"));

        // So can the installed skill: another window updated it.
        let plan = setup.plan("third").unwrap();
        setup.install(&["claude-acp"]).unwrap();
        assert!(setup.apply(&plan).is_err());
    }

    #[test]
    fn a_folder_holding_what_was_not_installed_is_left_alone() {
        let mut setup = setup();
        setup.install(&["claude-acp"]).unwrap();
        let target = setup.home.join(".claude/skills/review-code");
        for added in [".git/config", "scripts/.git", "notes/"] {
            let path = target.join(added);
            if added.ends_with('/') {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                write(&path, "theirs");
            }
            let name = added.trim_end_matches('/').trim_end_matches("/config");
            let removed = remove(&setup.home, "claude-acp", "review-code", &mut setup.records);
            let error = removed.expect_err(added).to_string();
            assert!(
                error.contains(name) && error.contains("did not install"),
                "{error}"
            );
            assert!(setup.plan("second").is_err(), "{added}");
            assert!(setup.install(&["claude-acp"]).is_err(), "{added}");
            assert!(path.exists(), "{added}");
            assert_eq!(setup.file("claude-acp", "scripts/run.sh"), "v1");

            let top = target.join(name);
            if top.is_dir() {
                std::fs::remove_dir_all(top).unwrap();
            } else {
                std::fs::remove_file(top).unwrap();
            }
        }
        // As it was installed again.
        setup.update().unwrap();
        remove(&setup.home, "claude-acp", "review-code", &mut setup.records).unwrap();
        assert!(!target.exists());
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
