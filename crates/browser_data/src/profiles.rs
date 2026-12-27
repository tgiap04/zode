use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fmt,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail};
use i18n::{mark, tr_message};
use ring::digest;
use serde::{Deserialize, Serialize};

const DEFAULT_ID: &str = "default";
const DEFAULT_NAME: &str = mark("Default");
const MAX_NAME_LENGTH: usize = 40;
const SAVE_FAILED: &str = mark("Could not save the browser profiles.");
const DAMAGED: &str = mark("The list of browser profiles is damaged.");
const MISSING: &str = mark("That browser profile no longer exists.");

/// Names a folder on disk, so only `default` or sixteen hex digits exist.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ProfileId(String);

impl Default for ProfileId {
    fn default() -> Self {
        Self(DEFAULT_ID.to_string())
    }
}

impl fmt::Display for ProfileId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl TryFrom<String> for ProfileId {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or("not a browser profile id")
    }
}

impl From<ProfileId> for String {
    fn from(id: ProfileId) -> Self {
        id.0
    }
}

impl ProfileId {
    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_ID
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn parse(text: &str) -> Option<Self> {
        let generated = text.len() == 16
            && text
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
        (generated || text == DEFAULT_ID).then(|| Self(text.to_string()))
    }

    /// What names this profile's website data on macOS. The default profile
    /// uses the system's default store, so it has none.
    pub fn data_store_identifier(&self) -> Option<[u8; 16]> {
        if self.is_default() {
            return None;
        }
        let hash = digest::digest(
            &digest::SHA256,
            format!("zode-browser-profile:{self}").as_bytes(),
        );
        hash.as_ref().first_chunk::<16>().copied()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: ProfileId,
    pub name: String,
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Profiles {
    #[serde(default)]
    profiles: Vec<Profile>,
    #[serde(default)]
    default_profile: ProfileId,
    /// Keyed by the project's root path.
    #[serde(default)]
    projects: BTreeMap<String, ProfileId>,
    /// Off the list, with data still to be deleted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    removed: BTreeSet<ProfileId>,
}

impl Profiles {
    pub fn load(path: &Path) -> Result<Self> {
        let contents = match std::fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).context(mark("Could not read the list of browser profiles."));
            }
        };
        let mut loaded: Self = serde_json::from_slice(&contents).context(DAMAGED)?;
        let mut seen = HashSet::new();
        if !loaded
            .profiles
            .iter()
            .all(|profile| !profile.id.is_default() && seen.insert(&profile.id))
        {
            bail!(DAMAGED);
        }
        loaded
            .projects
            .retain(|_, id| id.is_default() || seen.contains(id));
        // What is on it is deleted without asking.
        loaded
            .removed
            .retain(|id| !id.is_default() && !seen.contains(id));
        if !seen.contains(&loaded.default_profile) {
            loaded.default_profile = ProfileId::default();
        }
        Ok(loaded)
    }

    fn save(&self, path: &Path) -> Result<()> {
        let contents = serde_json::to_vec_pretty(self)?;
        crate::write_atomically(path, &contents).context(SAVE_FAILED)
    }

    /// Changes the list as it now is on disk, where another Zode may have
    /// changed it, and answers with what it has become.
    pub fn change<R>(
        path: &Path,
        change: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<(Self, R)> {
        let _turn = crate::lock(path).context(SAVE_FAILED)?;
        let mut profiles = Self::load(path)?;
        let changed = change(&mut profiles)?;
        profiles.save(path)?;
        Ok((profiles, changed))
    }

    pub fn all(&self) -> Vec<Profile> {
        let default = Profile {
            id: ProfileId::default(),
            name: DEFAULT_NAME.to_string(),
        };
        std::iter::once(default)
            .chain(self.profiles.iter().cloned())
            .collect()
    }

    pub fn get(&self, id: &ProfileId) -> Option<Profile> {
        self.all().into_iter().find(|profile| profile.id == *id)
    }

    pub fn create(&mut self, name: &str) -> Result<ProfileId> {
        let name = self.checked_name(name, None)?;
        let id = ProfileId(crate::hex(&crate::random_bytes::<8>()?));
        self.profiles.push(Profile {
            id: id.clone(),
            name,
        });
        Ok(id)
    }

    pub fn rename(&mut self, id: &ProfileId, name: &str) -> Result<()> {
        if id.is_default() {
            bail!(mark("The Default profile cannot be renamed."));
        }
        let name = self.checked_name(name, Some(id))?;
        let profile = self
            .profiles
            .iter_mut()
            .find(|profile| profile.id == *id)
            .context(MISSING)?;
        profile.name = name;
        Ok(())
    }

    pub fn remove(&mut self, id: &ProfileId) -> Result<()> {
        if id.is_default() {
            bail!(mark("The Default profile cannot be removed."));
        }
        self.require(id)?;
        self.profiles.retain(|profile| profile.id != *id);
        self.projects.retain(|_, chosen| chosen != id);
        if self.default_profile == *id {
            self.default_profile = ProfileId::default();
        }
        self.removed.insert(id.clone());
        Ok(())
    }

    /// The removed profiles whose data may not all be deleted yet.
    pub fn removed(&self) -> impl Iterator<Item = &ProfileId> {
        self.removed.iter()
    }

    pub fn data_deleted(&mut self, id: &ProfileId) {
        self.removed.remove(id);
    }

    pub fn default_profile(&self) -> ProfileId {
        self.default_profile.clone()
    }

    pub fn set_default(&mut self, id: &ProfileId) -> Result<()> {
        self.require(id)?;
        self.default_profile = id.clone();
        Ok(())
    }

    pub fn project_choice(&self, project: &Path) -> Option<ProfileId> {
        self.projects.get(project.to_str()?).cloned()
    }

    pub fn set_for_project(&mut self, project: &Path, id: Option<&ProfileId>) -> Result<()> {
        let key = project.to_str().ok_or_else(|| {
            anyhow!(mark(
                "A profile cannot be remembered for a folder whose name is not valid text."
            ))
        })?;
        match id {
            Some(id) => {
                self.require(id)?;
                self.projects.insert(key.to_string(), id.clone());
            }
            None => {
                self.projects.remove(key);
            }
        }
        Ok(())
    }

    pub fn for_new_tab(&self, project: Option<&Path>) -> ProfileId {
        project
            .and_then(|project| self.project_choice(project))
            .unwrap_or_else(|| self.default_profile())
    }

    fn require(&self, id: &ProfileId) -> Result<()> {
        if !id.is_default() && !self.profiles.iter().any(|profile| profile.id == *id) {
            bail!(MISSING);
        }
        Ok(())
    }

    fn checked_name(&self, name: &str, renaming: Option<&ProfileId>) -> Result<String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
            bail!(tr_message!(
                "A profile name needs 1 to {max_name_length} characters.",
                max_name_length = MAX_NAME_LENGTH
            ));
        }
        let lowercase = name.to_lowercase();
        let taken = lowercase == DEFAULT_NAME.to_lowercase()
            || self.profiles.iter().any(|profile| {
                Some(&profile.id) != renaming && profile.name.to_lowercase() == lowercase
            });
        if taken {
            bail!(tr_message!(
                "There is already a profile called {name}.",
                name
            ));
        }
        Ok(name.to_string())
    }
}

/// Where a profile keeps its website data. The default profile stays where the
/// browser always kept it, so nobody is signed out.
pub fn data_directory(app_data: &Path, id: &ProfileId) -> PathBuf {
    if id.is_default() {
        app_data.join("browser")
    } else {
        app_data.join("browser-profiles").join(id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other_id() -> ProfileId {
        serde_json::from_str("\"0123456789abcdef\"").expect("a valid id")
    }

    #[test]
    fn two_zodes_with_one_list_keep_each_others_profiles() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("profiles.json");
        let (_, work) = Profiles::change(&path, |profiles| profiles.create("Work"))?;
        let (profiles, _) = Profiles::change(&path, |profiles| profiles.create("Home"))?;
        assert_eq!(profiles.all().len(), 3);

        let (profiles, ()) = Profiles::change(&path, |profiles| profiles.remove(&work))?;
        assert!(profiles.get(&work).is_none());
        let kept = Profiles::load(&path)?;
        assert_eq!(kept.removed().collect::<Vec<_>>(), [&work]);
        let (profiles, ()) = Profiles::change(&path, |profiles| {
            profiles.data_deleted(&work);
            Ok(())
        })?;
        assert_eq!(profiles.removed().count(), 0);

        assert!(Profiles::change(&path, |profiles| profiles.create("Home")).is_err());
        std::fs::write(&path, "{")?;
        assert!(Profiles::change(&path, |profiles| profiles.create("New")).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "{", "left as it was");
        Ok(())
    }

    #[test]
    fn id_accepts_only_default_or_sixteen_lower_hex_digits() {
        assert_eq!(ProfileId::parse("default"), Some(ProfileId::default()));
        assert_eq!(
            ProfileId::parse("0123456789abcdef").map(|id| id.to_string()),
            Some("0123456789abcdef".to_string())
        );
        for bad in [
            "",
            "Default",
            "0123456789ABCDEF",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789abcdeg",
            "../3456789abcdef",
            " 0123456789abcde",
        ] {
            assert_eq!(ProfileId::parse(bad), None, "{bad:?}");
            assert!(
                serde_json::from_value::<ProfileId>(serde_json::json!(bad)).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(
            serde_json::to_string(&ProfileId::default()).ok().as_deref(),
            Some("\"default\"")
        );
        assert!(ProfileId::default().is_default());
        assert!(!other_id().is_default());
    }

    #[test]
    fn data_store_identifier_is_stable_and_absent_for_default() {
        assert_eq!(ProfileId::default().data_store_identifier(), None);
        let first = other_id().data_store_identifier();
        assert!(first.is_some());
        assert_eq!(first, other_id().data_store_identifier());
        let second = ProfileId::parse("fedcba9876543210").and_then(|id| id.data_store_identifier());
        assert!(second.is_some());
        assert_ne!(first, second);
    }

    #[test]
    fn names_are_trimmed_bounded_and_unique_ignoring_case() -> Result<()> {
        let mut profiles = Profiles::default();
        let work = profiles.create("  Work  ")?;
        assert_eq!(
            profiles.get(&work).map(|profile| profile.name),
            Some("Work".into())
        );
        assert!(profiles.create("WORK").is_err());
        assert!(profiles.create("default").is_err());
        assert!(profiles.create("   ").is_err());
        assert!(profiles.create(&"é".repeat(40)).is_ok());
        assert!(profiles.create(&"é".repeat(41)).is_err());
        assert!(profiles.create("a").is_ok());
        assert_eq!(profiles.all().len(), 4);
        Ok(())
    }

    #[test]
    fn default_is_listed_first_and_cannot_be_removed_or_renamed() -> Result<()> {
        let mut profiles = Profiles::default();
        assert_eq!(
            profiles.all(),
            vec![Profile {
                id: ProfileId::default(),
                name: "Default".into()
            }]
        );
        profiles.create("Zed")?;
        profiles.create("Alpha")?;
        let names: Vec<String> = profiles
            .all()
            .into_iter()
            .map(|profile| profile.name)
            .collect();
        assert_eq!(names, ["Default", "Zed", "Alpha"]);
        assert!(profiles.remove(&ProfileId::default()).is_err());
        assert!(profiles.rename(&ProfileId::default(), "Mine").is_err());
        Ok(())
    }

    #[test]
    fn rename_follows_the_same_rules_as_create() -> Result<()> {
        let mut profiles = Profiles::default();
        let work = profiles.create("Work")?;
        profiles.create("Home")?;
        assert!(profiles.rename(&work, "home").is_err());
        assert!(profiles.rename(&work, "").is_err());
        profiles.rename(&work, " WORK ")?;
        assert_eq!(
            profiles.get(&work).map(|profile| profile.name),
            Some("WORK".into())
        );
        assert!(profiles.rename(&other_id(), "Other").is_err());
        Ok(())
    }

    #[test]
    fn choices_decide_the_profile_of_a_new_tab() -> Result<()> {
        let mut profiles = Profiles::default();
        let work = profiles.create("Work")?;
        let home = profiles.create("Home")?;
        let project = Path::new("/projects/shop");
        assert_eq!(profiles.for_new_tab(Some(project)), ProfileId::default());
        profiles.set_default(&work)?;
        assert_eq!(profiles.for_new_tab(None), work);
        assert_eq!(profiles.for_new_tab(Some(project)), work);
        profiles.set_for_project(project, Some(&home))?;
        assert_eq!(profiles.project_choice(project), Some(home.clone()));
        assert_eq!(profiles.for_new_tab(Some(project)), home);
        profiles.set_for_project(project, Some(&ProfileId::default()))?;
        assert_eq!(profiles.for_new_tab(Some(project)), ProfileId::default());
        profiles.set_for_project(project, None)?;
        assert_eq!(profiles.project_choice(project), None);
        assert!(profiles.set_default(&other_id()).is_err());
        assert!(
            profiles
                .set_for_project(project, Some(&other_id()))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn removing_a_profile_resets_every_choice_that_named_it() -> Result<()> {
        let mut profiles = Profiles::default();
        let work = profiles.create("Work")?;
        let home = profiles.create("Home")?;
        let shop = Path::new("/projects/shop");
        let blog = Path::new("/projects/blog");
        profiles.set_default(&work)?;
        profiles.set_for_project(shop, Some(&work))?;
        profiles.set_for_project(blog, Some(&home))?;
        profiles.remove(&work)?;
        assert_eq!(profiles.default_profile(), ProfileId::default());
        assert_eq!(profiles.project_choice(shop), None);
        assert_eq!(profiles.project_choice(blog), Some(home));
        assert_eq!(profiles.get(&work), None);
        assert!(profiles.remove(&work).is_err());
        Ok(())
    }

    #[test]
    fn saved_profiles_load_again_and_leave_no_temporary_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("nested").join("profiles.json");
        assert_eq!(Profiles::load(&path)?.all().len(), 1);
        let mut profiles = Profiles::default();
        let work = profiles.create("Work")?;
        profiles.set_default(&work)?;
        profiles.set_for_project(Path::new("/projects/shop"), Some(&work))?;
        profiles.save(&path)?;
        profiles.save(&path)?;
        let loaded = Profiles::load(&path)?;
        assert_eq!(loaded.all(), profiles.all());
        assert_eq!(loaded.default_profile(), work);
        assert_eq!(
            loaded.project_choice(Path::new("/projects/shop")),
            Some(work)
        );
        assert_eq!(
            std::fs::read_dir(directory.path().join("nested"))?.count(),
            1
        );
        Ok(())
    }

    #[test]
    fn a_damaged_file_is_an_error_and_not_an_empty_list() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("profiles.json");
        for damaged in [
            "not json",
            r#"{"profiles":[{"id":"../../etc","name":"x"}]}"#,
            r#"{"profiles":[{"id":"default","name":"x"}]}"#,
            r#"{"profiles":[{"id":"0123456789abcdef","name":"a"},{"id":"0123456789abcdef","name":"b"}]}"#,
        ] {
            std::fs::write(&path, damaged)?;
            assert!(Profiles::load(&path).is_err(), "{damaged}");
        }
        // A folder where the file should be cannot be read.
        assert!(Profiles::load(directory.path()).is_err());
        Ok(())
    }

    #[test]
    fn nothing_that_is_listed_is_ever_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("profiles.json");
        let (kept, gone) = ("0123456789abcdef", "fedcba9876543210");
        let list = format!(
            r#"{{"profiles":[{{"id":"{kept}","name":"Work"}}],"removed":["default","{kept}","{gone}"]}}"#
        );
        std::fs::write(&path, list).unwrap();
        let loaded = Profiles::load(&path).unwrap();
        let removed: Vec<_> = loaded.removed().map(ProfileId::as_str).collect();
        assert_eq!(removed, [gone]);
    }

    #[test]
    fn default_keeps_its_folder_and_others_get_their_own() {
        let app_data = Path::new("data");
        assert_eq!(
            data_directory(app_data, &ProfileId::default()),
            app_data.join("browser")
        );
        assert_eq!(
            data_directory(app_data, &other_id()),
            app_data.join("browser-profiles").join("0123456789abcdef")
        );
    }
}
