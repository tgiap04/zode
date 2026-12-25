//! Reading a failure's own words, for the ones no kind names. Ported from the
//! patterns in Orca's `usage-error-copy.ts` (MIT).

/// Whether `phrase` stands in `text` as whole words.
pub(crate) fn says(text: &str, phrase: &str) -> bool {
    let is_word = |character: char| character.is_alphanumeric() || character == '_';
    text.match_indices(phrase).any(|(start, found)| {
        !text[..start].chars().next_back().is_some_and(is_word)
            && !text[start + found.len()..]
                .chars()
                .next()
                .is_some_and(is_word)
    })
}

/// Whether a message is about a credential or a session, so that the detail
/// can say the agents' own sessions are not thereby signed out.
pub(crate) fn speaks_of_the_sign_in(message: &str) -> bool {
    const PHRASES: &[&str] = &[
        "invalid credential",
        "invalid credentials",
        "invalid authentication credential",
        "invalid authentication credentials",
        "auth is missing",
        "auth tokens are missing",
        "auth does not expose",
        "token data not available",
        "token data is not available",
        "token data are not available",
        "tokens not available",
        "tokens is not available",
        "tokens are not available",
        "unauthorized",
        "unauthorised",
        "unauthenticated",
        "authentication required",
        "please reauthenticate",
        "sign in",
        "logged in to another account",
        "not logged in",
        "login",
        "log in",
        "log-in",
        "log out",
        "logged out",
    ];
    const NOUNS: &[&str] = &[
        "access token",
        "refresh token",
        "token",
        "credential",
        "credentials",
        "auth session",
        "authentication session",
        "auth cookie",
    ];
    const WRONG: &[&str] = &["missing", "unavailable", "invalid", "expired", "stale"];

    let message = message.to_lowercase();
    let says = |phrase: String| says(&message, &phrase);
    PHRASES.iter().any(|phrase| says(phrase.to_string()))
        || NOUNS.iter().any(|noun| {
            WRONG.iter().chain(&["no"]).any(|state| {
                says(format!("{state} {noun}")) || says(format!("{state} oauth {noun}"))
            }) || [
                "",
                "is ",
                "are ",
                "was ",
                "were ",
                "could not be ",
                "cannot be ",
                "can't be ",
            ]
            .iter()
            .any(|verb| {
                WRONG
                    .iter()
                    .chain(&["used", "refreshed", "loaded", "found"])
                    .any(|state| says(format!("{noun} {verb}{state}")))
            }) || says(format!("{noun} not found"))
                || says(format!("{noun} not available"))
        })
        || [
            "credential file",
            "credential-file",
            "credentials file",
            "credentials-file",
        ]
        .iter()
        .any(|file| {
            ["", "is ", "was "].iter().any(|verb| {
                WRONG
                    .iter()
                    .any(|state| says(format!("{file} {verb}{state}")))
            })
        })
}
