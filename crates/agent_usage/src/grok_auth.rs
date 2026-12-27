//! The sign-in the Grok CLI keeps in `auth.json`: which of its entries is used
//! and whether it is still good. Read only; the CLI renews it.

use i18n::mark;
use std::{io::ErrorKind, path::Path};

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::{
    Failure, FailureKind,
    usage_account_key::{account_by, subject_of},
    usage_reading::AccountKey,
    usage_secrets::Secret,
    zcode_credentials::read_capped,
};

const FILE_LIMIT: usize = 1024 * 1024;
/// xAI's own issuer, preferred over any other the file may name.
const XAI_ISSUER: &str = "https://auth.x.ai";
/// The sign-in Grok Build 2.0 makes through Cursor, which xAI's billing
/// refuses; it is read through the CLI alone.
const CURSOR_KEY: &str = "cursor::session";
/// How long a token must have left to be sent.
const SKEW: TimeDelta = TimeDelta::minutes(5);

pub(crate) struct Session {
    pub(crate) token: Secret,
    pub(crate) user_id: Option<String>,
    pub(crate) expires_at: Option<DateTime<Utc>>,
    /// What the CLI renews the token with.
    pub(crate) renewed_with: Option<Secret>,
}

impl Session {
    pub(crate) fn account(&self) -> AccountKey {
        account_by(
            "grok",
            [
                self.user_id.as_deref(),
                subject_of(&self.token).as_deref(),
                Some(self.renewed_with.as_ref().unwrap_or(&self.token)),
            ],
        )
    }

    /// A missing expiry says nothing, and the server can still refuse.
    pub(crate) fn is_fresh(&self, now: DateTime<Utc>) -> bool {
        self.expires_at
            .is_none_or(|expires_at| expires_at - now > SKEW)
    }
}

pub(crate) struct SignIn {
    pub(crate) session: Session,
    /// The only sign-in there is came through Cursor.
    pub(crate) cursor_issued: bool,
    /// A good Cursor sign-in beside a lapsed one of another issuer.
    pub(crate) fresh_cursor: Option<Session>,
}

/// The sign-in in `home`, `None` where nobody is signed in.
pub(crate) fn read(home: &Path, now: DateTime<Utc>) -> Result<Option<SignIn>, Failure> {
    let content = match read_capped(&home.join("auth.json"), FILE_LIMIT) {
        Ok(content) => content,
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(_) => {
            return Err(
                Failure::new(FailureKind::Unknown, mark("Unable to read Grok auth file"))
                    .of_unread_sign_in(),
            );
        }
    };
    parse(&content, now).map_err(|()| {
        Failure::new(FailureKind::Parse, mark("Grok auth file is invalid")).of_unread_sign_in()
    })
}

/// `Err` for a file that is no list of sign-ins.
pub(crate) fn parse(content: &[u8], now: DateTime<Utc>) -> Result<Option<SignIn>, ()> {
    let Ok(Value::Object(entries)) = serde_json::from_slice(content) else {
        return Err(());
    };
    let mut preferred_seen = false;
    let mut lapsed_preferred = None;
    let mut other = None;
    let mut cursor = None;
    for (key, entry) in &entries {
        let preferred = key == XAI_ISSUER
            || key
                .strip_prefix(XAI_ISSUER)
                .is_some_and(|rest| rest.starts_with("::"));
        preferred_seen |= preferred;
        let Some(session) = session(entry) else {
            continue;
        };
        if key == CURSOR_KEY {
            cursor = Some(session);
        } else if preferred {
            if session.is_fresh(now) {
                return Ok(Some(SignIn::of(session)));
            }
            lapsed_preferred = lapsed_preferred.or(Some(session));
        } else {
            other = other.or(Some(session));
        }
    }
    // Another issuer stands in only where xAI's has no entry at all.
    let chosen = lapsed_preferred.or(if preferred_seen { None } else { other });
    Ok(match chosen {
        Some(session) => {
            let fresh_cursor =
                cursor.filter(|cursor| !session.is_fresh(now) && cursor.is_fresh(now));
            Some(SignIn {
                fresh_cursor,
                ..SignIn::of(session)
            })
        }
        None => cursor.map(|session| SignIn {
            cursor_issued: true,
            ..SignIn::of(session)
        }),
    })
}

impl SignIn {
    fn of(session: Session) -> Self {
        Self {
            session,
            cursor_issued: false,
            fresh_cursor: None,
        }
    }
}

/// An entry with a token; signing out leaves entries without one.
fn session(entry: &Value) -> Option<Session> {
    let text = |name: &str| entry.get(name).and_then(Value::as_str);
    let token = text("key").filter(|token| !token.is_empty())?;
    Some(Session {
        token: Zeroizing::new(token.to_string()),
        user_id: text("user_id").map(str::to_string),
        expires_at: text("expires_at")
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc)),
        renewed_with: text("refresh_token").map(|token| Zeroizing::new(token.to_string())),
    })
}
