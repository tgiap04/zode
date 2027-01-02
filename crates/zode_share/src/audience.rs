//! Who may open a link besides its owner.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// The most people and teams the service takes for one link.
pub const MAX_PEOPLE: usize = 50;
pub const MAX_TEAMS: usize = 10;

const MAX_EMAIL_CHARS: usize = 254;
const HANDLE_CHARS: std::ops::RangeInclusive<usize> = 3..=30;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Team {
    pub id: String,
    /// The username, without the `@`.
    #[serde(default)]
    pub handle: Option<String>,
    /// `None` when the team is gone.
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Readers {
    pub emails: Vec<String>,
    pub teams: Vec<Team>,
}

impl Readers {
    pub fn is_empty(&self) -> bool {
        self.emails.is_empty() && self.teams.is_empty()
    }

    pub fn has_room(&self) -> bool {
        self.emails.len() <= MAX_PEOPLE && self.teams.len() <= MAX_TEAMS
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Audience {
    Anyone,
    /// With nobody in it, only the owner.
    Only(Readers),
}

/// `null` is anyone. Anything that cannot be read is `None`, never a guess:
/// calling a link restricted that is not would be worse than saying nothing.
pub(crate) fn if_readable<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Audience>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(Some(Audience::Anyone));
    }
    Ok(match serde_json::from_value(value) {
        Ok(readers) => Some(Audience::Only(readers)),
        Err(_) => {
            log::warn!("who may open a share link could not be read");
            None
        }
    })
}

/// What a new link is uploaded with. Nothing for [`Audience::Anyone`], which
/// is what a server from before this existed makes of it too.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NewAudience {
    emails: Vec<String>,
    team_ids: Vec<String>,
}

impl NewAudience {
    pub(crate) fn of(audience: &Audience) -> Option<Self> {
        match audience {
            Audience::Anyone => None,
            Audience::Only(readers) => Some(Self {
                emails: readers.emails.clone(),
                team_ids: readers.teams.iter().map(|team| team.id.clone()).collect(),
            }),
        }
    }
}

/// What differs, not the new lists, so that an edit made elsewhere meanwhile
/// is not undone.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudienceChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    access: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    add_emails: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remove_emails: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    add_team_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    remove_team_ids: Vec<String>,
}

impl AudienceChange {
    /// `None` when nothing differs.
    pub fn between(before: &Audience, after: &Audience) -> Option<Self> {
        let nobody = Readers::default();
        let (before, after, access) = match (before, after) {
            (Audience::Anyone, Audience::Anyone) => return None,
            (Audience::Only(_), Audience::Anyone) => {
                return Some(Self {
                    access: Some("anyone"),
                    ..Self::default()
                });
            }
            (Audience::Anyone, Audience::Only(after)) => (&nobody, after, Some("restricted")),
            (Audience::Only(before), Audience::Only(after)) => (before, after, None),
        };
        let team_ids = |readers: &Readers| -> Vec<String> {
            readers.teams.iter().map(|team| team.id.clone()).collect()
        };
        let (teams_before, teams_after) = (team_ids(before), team_ids(after));
        let change = Self {
            access,
            add_emails: missing_from(&before.emails, &after.emails),
            remove_emails: missing_from(&after.emails, &before.emails),
            add_team_ids: missing_from(&teams_before, &teams_after),
            remove_team_ids: missing_from(&teams_after, &teams_before),
        };
        (change != Self::default()).then_some(change)
    }
}

/// What of `items` is not in `list`.
fn missing_from(list: &[String], items: &[String]) -> Vec<String> {
    let list: HashSet<&String> = list.iter().collect();
    items
        .iter()
        .filter(|item| !list.contains(item))
        .cloned()
        .collect()
}

/// What was typed or pasted, taken apart.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TypedReaders {
    pub emails: Vec<String>,
    /// Team usernames, without the `@`.
    pub handles: Vec<String>,
    /// What is neither, left for the person to correct.
    pub rest: String,
}

/// Takes addresses and `@username`s, set apart by spaces, commas, semicolons
/// or lines. The website reads its box the same way.
pub fn read_typed(text: &str) -> TypedReaders {
    let mut typed = TypedReaders::default();
    let mut rest = Vec::new();
    for part in text.split([',', ';', '\n']) {
        let mut part = part;
        // Mail programs copy people as `Lan Anh <lan@example.com>`: the address
        // is the part that counts. Of what stands before it only the plain
        // words are a name.
        while let Some((name, after)) = part.split_once('<')
            && let Some((address, after)) = after.split_once('>')
            && !name.contains('>')
            && address.contains('@')
            && !address.contains(char::is_whitespace)
        {
            for word in name.split_whitespace().filter(|word| word.contains('@')) {
                typed.take(word, &mut rest);
            }
            typed.take(address, &mut rest);
            part = after;
        }
        for word in part.split_whitespace() {
            typed.take(word, &mut rest);
        }
    }
    typed.rest = rest.join(" ");
    typed
}

impl TypedReaders {
    fn take<'a>(&mut self, word: &'a str, rest: &mut Vec<&'a str>) {
        let lower = word.to_lowercase();
        let (list, item) = match lower.strip_prefix('@') {
            Some(handle) if is_handle(handle) => (&mut self.handles, handle.to_string()),
            None if is_email(&lower) => (&mut self.emails, lower),
            _ => {
                rest.push(word);
                return;
            }
        };
        if !list.contains(&item) {
            list.push(item);
        }
    }
}

/// Loose on purpose: the service decides. This only tells an address from a
/// slip of the keyboard.
fn is_email(text: &str) -> bool {
    let odd = |character: char| "<>\"(),;:@".contains(character) || character.is_whitespace();
    text.chars().count() <= MAX_EMAIL_CHARS
        && text.split_once('@').is_some_and(|(name, domain)| {
            !name.is_empty()
                && !name.contains(odd)
                && !domain.contains(odd)
                && !domain.contains('\'')
                && domain.contains('.')
                && domain.split('.').all(|label| !label.is_empty())
        })
}

fn is_handle(text: &str) -> bool {
    HANDLE_CHARS.contains(&text.len())
        && text.split('-').all(|group| {
            !group.is_empty()
                && group
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(emails: &[&str], handles: &[&str], rest: &str) -> TypedReaders {
        let owned = |list: &[&str]| list.iter().map(|item| item.to_string()).collect();
        TypedReaders {
            emails: owned(emails),
            handles: owned(handles),
            rest: rest.into(),
        }
    }

    fn only(emails: &[&str], teams: &[&str]) -> Audience {
        Audience::Only(Readers {
            emails: emails.iter().map(|email| email.to_string()).collect(),
            teams: teams
                .iter()
                .map(|id| Team {
                    id: id.to_string(),
                    handle: None,
                    name: None,
                })
                .collect(),
        })
    }

    #[test]
    fn what_is_typed_is_read_as_the_website_reads_it() {
        for (text, expected) in [
            ("Lan@Example.com", typed(&["lan@example.com"], &[], "")),
            (" @Core-Sun ", typed(&[], &["core-sun"], "")),
            (
                "a@x.vn, b@x.vn;c@x.vn\nA@x.vn\t@core",
                typed(&["a@x.vn", "b@x.vn", "c@x.vn"], &["core"], ""),
            ),
            (
                "Lan Anh <lan@x.vn>, \"B, C\" <b@x.vn>",
                typed(&["lan@x.vn", "b@x.vn"], &[], "\"B"),
            ),
            (
                "bob@x.vn Lan Anh <lan@x.vn>",
                typed(&["bob@x.vn", "lan@x.vn"], &[], ""),
            ),
            ("@core Lan <lan@x.vn>", typed(&["lan@x.vn"], &["core"], "")),
            (
                "bob@ Lan <lan@x.vn> An <an@x.vn>",
                typed(&["lan@x.vn", "an@x.vn"], &[], "bob@"),
            ),
            (" ,; \n", typed(&[], &[], "")),
        ] {
            assert_eq!(read_typed(text), expected, "{text:?}");
        }
    }

    #[test]
    fn what_is_wrong_is_kept_and_the_rest_is_taken() {
        let too_long = format!("{}@x.vn", "a".repeat(250));
        for wrong in [
            "core",
            "lan@",
            "lan@x",
            "@co_re",
            "@ab",
            &too_long,
            "'lan@x.vn'",
            "lan@x.vn)",
            "a@b@x.vn",
            "@",
            "a@x..vn",
            "<a",
        ] {
            assert_eq!(
                read_typed(&format!("ok@x.vn {wrong} @core")),
                typed(&["ok@x.vn"], &["core"], wrong),
                "{wrong:?}"
            );
        }
    }

    #[test]
    fn a_change_is_what_differs_alone() {
        let sent = |before: &Audience, after: &Audience| {
            AudienceChange::between(before, after)
                .map(|change| serde_json::to_value(change).expect("JSON"))
        };
        let some = only(&["a@x.vn", "b@x.vn"], &["t1"]);
        assert_eq!(sent(&some, &some), None);
        assert_eq!(sent(&Audience::Anyone, &Audience::Anyone), None);
        assert_eq!(
            sent(&some, &only(&["b@x.vn", "c@x.vn"], &["t2"])),
            Some(serde_json::json!({
                "addEmails": ["c@x.vn"],
                "removeEmails": ["a@x.vn"],
                "addTeamIds": ["t2"],
                "removeTeamIds": ["t1"],
            }))
        );
        assert_eq!(
            sent(&Audience::Anyone, &only(&["a@x.vn"], &[])),
            Some(serde_json::json!({ "access": "restricted", "addEmails": ["a@x.vn"] }))
        );
        // The lists go with it, so nothing else is said.
        assert_eq!(
            sent(&some, &Audience::Anyone),
            Some(serde_json::json!({ "access": "anyone" }))
        );
    }
}
