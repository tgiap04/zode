//! Addresses as they may be kept, or told to an agent: without their secrets.

use gpui::http_client::Url;

const MASK: &str = "***";

/// Names that only ever hold secrets, compared without case. A signed Azure
/// address also carries `sv`, `se` and `sp`, which say how long it holds and for
/// what, and open nothing by themselves.
const SECRET_NAMES: &[&str] = &[
    "token",
    "access_token",
    "id_token",
    "refresh_token",
    "api_key",
    "apikey",
    "secret",
    "client_secret",
    "password",
    "passwd",
    "pwd",
    "signature",
    "sig",
    "authorization",
    "assertion",
    "SAMLResponse",
    "X-Amz-Signature",
    "X-Amz-Credential",
    "X-Amz-Security-Token",
    "X-Goog-Signature",
];

/// Names that hold ordinary values too, as `?state=open` does: masking those
/// would leave an address that no longer opens its page.
const NAMES_SECRET_WHEN_LONG: &[&str] = &[
    "code",
    "key",
    "state",
    "nonce",
    "auth",
    "session",
    "sessionid",
    "sid",
];
const LONG_VALUE_CHARACTERS: usize = 16;

/// `url` without the name and password in front of its host, and with the value
/// of each parameter named like a secret masked, in its query and in a fragment
/// made of parameters. The rest is left as written. `None` for what does not
/// parse as an address.
pub(crate) fn masked_address(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    let without_user;
    let url = if parsed.username().is_empty() && parsed.password().is_none() {
        url
    } else {
        parsed.set_username("").ok()?;
        parsed.set_password(None).ok()?;
        without_user = String::from(parsed);
        &without_user
    };
    let (before_fragment, fragment) = match url.split_once('#') {
        Some((before_fragment, fragment)) => (before_fragment, Some(fragment)),
        None => (url, None),
    };
    let mut masked = match before_fragment.split_once('?') {
        Some((path, query)) => format!("{path}?{}", mask_parameters(query)),
        None => before_fragment.to_string(),
    };
    if let Some(fragment) = fragment {
        masked.push('#');
        // All of it as parameters first: the value of one may hold a `?`, and
        // nothing of a secret is to be left after it.
        let fragment = mask_after_slash(fragment);
        // `#/reset?token=…` is a route of the page's own and then parameters.
        match fragment.split_once('?') {
            Some((route, parameters)) => {
                masked.push_str(route);
                masked.push('?');
                masked.push_str(&mask_parameters(parameters));
            }
            None => masked.push_str(&fragment),
        }
    }
    Some(masked)
}

/// `title` without the secrets it carries where it is itself an address, which
/// a page with no title of its own may be given for one. `address` is the
/// page's, masked already.
pub(crate) fn masked_title(title: &str, address: &str) -> String {
    if let Some(own) = the_pages_address(title, address) {
        return own;
    }
    // `Error: …` parses as an address too, so what has a space in it is taken
    // for one only with `://` after its scheme.
    let may_be_an_address = !title.contains(char::is_whitespace)
        || title
            .split_once("://")
            .is_some_and(|(scheme, _)| !scheme.contains(char::is_whitespace));
    may_be_an_address
        .then(|| masked_address(title))
        .flatten()
        .unwrap_or_else(|| title.to_string())
}

/// `title` masked, where it is `address` with or without its scheme.
fn the_pages_address(title: &str, address: &str) -> Option<String> {
    let (scheme, _) = address.split_once("://")?;
    let left_out = if starts_with_a_scheme(title) {
        String::new()
    } else {
        format!("{scheme}://")
    };
    let read = masked_address(&format!("{left_out}{title}"))?;
    // A title may show read what the address has percent-encoded.
    let encoded = |address: &str| Url::parse(address).ok().map(String::from);
    if encoded(&read)? == encoded(address)? {
        return read.strip_prefix(&left_out).map(str::to_string);
    }
    // A title cut short may end inside a secret, with too little of it left to
    // be told for one.
    let (before_secret, _) = address.split_once(MASK)?;
    if !encoded(&read)?.starts_with(&encoded(before_secret)?) {
        return None;
    }
    address.strip_prefix(&left_out).map(str::to_string)
}

/// Whether `text` begins with a scheme and `://`. A `://` further in, as in
/// the value of a parameter, does not make one.
fn starts_with_a_scheme(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|first: char| first.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
    })
}

/// Masks parameters a router may have put a slash before, as in
/// `#/access_token=…`. A route such as `#/inbox` holds none and stays.
fn mask_after_slash(text: &str) -> String {
    let parameters = text.trim_start_matches(['!', '/']);
    let slashes = text.strip_suffix(parameters).unwrap_or_default();
    format!("{slashes}{}", mask_parameters(parameters))
}

fn mask_parameters(parameters: &str) -> String {
    parameters
        .split('&')
        .map(|parameter| match parameter.split_once('=') {
            Some((name, value)) if !value.is_empty() && holds_a_secret(parameter) => {
                format!("{name}={MASK}")
            }
            _ => parameter.to_string(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Read as a server reads it, where names and values may come percent-encoded.
fn holds_a_secret(parameter: &str) -> bool {
    let Ok(mut reader) = Url::parse("about:blank") else {
        return true;
    };
    reader.set_query(Some(parameter));
    reader.query_pairs().next().is_some_and(|(name, value)| {
        let is_among = |names: &[&str]| {
            names
                .iter()
                .any(|secret| secret.eq_ignore_ascii_case(&name))
        };
        is_among(SECRET_NAMES)
            || is_among(NAMES_SECRET_WHEN_LONG) && value.chars().count() >= LONG_VALUE_CHARACTERS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masked(url: &str) -> String {
        masked_address(url).expect("an address")
    }

    #[test]
    fn an_ordinary_address_is_left_byte_for_byte() {
        for url in [
            "https://a.test",
            "HTTPS://A.Test/Path",
            "https://videos.test/watch?v=dQw4w9WgXcQ&t=10s",
            "https://a.test/search?q=rust+async%20await&page=2&&flag",
            "https://a.test/guide#section-2",
            "https://a.test/app#/inbox",
            "https://a.test/app#!/search?q=a",
            "https://a.test/a@b?email=me@a.test#",
            "https://a.test:8443/caf\u{e9}?x=%zz",
            "about:blank",
        ] {
            assert_eq!(masked(url), url);
        }
    }

    /// As long as the shortest value masked under a name that also holds
    /// ordinary ones, twice over.
    const LONG: &str = "0123456789abcdef0123456789abcdef";

    const ALWAYS: &[&str] = &[
        "token",
        "access_token",
        "id_token",
        "refresh_token",
        "api_key",
        "apikey",
        "secret",
        "client_secret",
        "password",
        "passwd",
        "pwd",
        "signature",
        "sig",
        "authorization",
        "assertion",
        "SAMLResponse",
        "X-Amz-Signature",
        "X-Amz-Credential",
        "X-Amz-Security-Token",
        "X-Goog-Signature",
    ];

    const WHEN_LONG: &[&str] = &[
        "code",
        "key",
        "state",
        "nonce",
        "auth",
        "session",
        "sessionid",
        "sid",
    ];

    #[test]
    fn the_value_of_a_name_that_only_holds_secrets_is_masked_however_short() {
        let other_spellings = [
            // Whatever their case.
            "Access_Token",
            "samlresponse",
            "x-amz-signature",
            "PWD",
            // As a server reads them.
            "access%5Ftoken",
            "%74oken",
            "X%2DAmz%2DSignature",
        ];
        for name in ALWAYS.iter().copied().chain(other_spellings) {
            assert_eq!(
                masked(&format!("https://a.test/p?a=1&{name}=s&b=2")),
                format!("https://a.test/p?a=1&{name}=***&b=2")
            );
        }
    }

    #[test]
    fn a_name_that_also_holds_ordinary_values_is_masked_only_with_a_long_one() {
        for url in [
            "https://a.test/?code=200",
            "https://a.test/?state=open",
            "https://a.test/?key=PROJ-1",
        ] {
            assert_eq!(masked(url), url);
        }
        for name in WHEN_LONG.iter().copied().chain(["Code", "S%49D"]) {
            assert_eq!(
                masked(&format!("https://a.test/?{name}={LONG}&b=2")),
                format!("https://a.test/?{name}=***&b=2")
            );
        }
        for name in WHEN_LONG {
            let url = format!("https://a.test/?{name}=short");
            assert_eq!(masked(&url), url);
        }
    }

    #[test]
    fn a_long_value_is_one_of_sixteen_characters_once_decoded() {
        for url in [
            "https://a.test/?code=123456789012345",
            // Fifteen characters, written with more.
            "https://a.test/?code=12345678901234%2F",
            "https://a.test/?code=%31%32%33%34%35",
        ] {
            assert_eq!(masked(url), url);
        }
        for value in ["1234567890123456", "123456789012345%2F"] {
            assert_eq!(
                masked(&format!("https://a.test/?code={value}")),
                "https://a.test/?code=***"
            );
        }
    }

    #[test]
    fn each_repeat_is_masked_whole_and_what_has_no_value_stays() {
        assert_eq!(
            masked("https://a.test/?sig=one&q=x&sig=two%3D&token=a=b=c"),
            "https://a.test/?sig=***&q=x&sig=***&token=***"
        );
        assert_eq!(
            masked("https://a.test/?token=&code&=secret&&pwd=k&"),
            "https://a.test/?token=&code&=secret&&pwd=***&"
        );
    }

    #[test]
    fn only_the_name_says_what_is_a_secret() {
        for url in [
            "https://a.test/?q=password&ref=sig&next=access_token%3Dabc",
            "https://a.test/?q=0123456789abcdef0123456789abcdef",
            "https://a.test/?tokens=1&monkey=2&sv=2022-11-02&se=2030&sp=r",
            "https://a.test/token/password?page=code",
        ] {
            assert_eq!(masked(url), url);
        }
        assert_eq!(
            masked("https://a.test/blob?sv=2022-11-02&se=2030&sp=r&sig=abc"),
            "https://a.test/blob?sv=2022-11-02&se=2030&sp=r&sig=***"
        );
    }

    #[test]
    fn a_fragment_of_parameters_is_masked_as_a_query_is() {
        assert_eq!(
            masked("https://a.test/cb#access_token=abc&token_type=Bearer&expires_in=3600"),
            "https://a.test/cb#access_token=***&token_type=Bearer&expires_in=3600"
        );
        assert_eq!(
            masked(&format!("https://a.test/cb?code={LONG}&q=1#id_token=def")),
            "https://a.test/cb?code=***&q=1#id_token=***"
        );
        // The query ends where the fragment begins.
        assert_eq!(
            masked(&format!("https://a.test/?sid={LONG}#section-2")),
            "https://a.test/?sid=***#section-2"
        );
    }

    #[test]
    fn the_parameters_of_a_route_in_the_fragment_are_masked_and_the_route_stays() {
        for (url, expected) in [
            ("#/reset?token=abc", "#/reset?token=***"),
            ("#!/cb?q=1&access_token=abc", "#!/cb?q=1&access_token=***"),
            ("#tab?sig=abc", "#tab?sig=***"),
            (
                "#/access_token=abc&token_type=Bearer",
                "#/access_token=***&token_type=Bearer",
            ),
            // The `?` is part of a value.
            ("#access_token=ab?cd", "#access_token=***"),
            ("#/access_token=ab?cd", "#/access_token=***"),
            ("#!access_token=ab?cd", "#!access_token=***"),
            ("#code=abc?0123456789abcdef", "#code=***"),
            // What is before the `?` holds no secret, so it stays.
            ("#filter=open?token=abc", "#filter=open?token=***"),
            ("#/filter=open?token=abc", "#/filter=open?token=***"),
            ("#/users/a=b?token=abc", "#/users/a=b?token=***"),
            ("#?token=abc", "#?token=***"),
            // Not a route, though a value of it holds a `?`.
            (
                "#access_token=abc&next=/a?b=1",
                "#access_token=***&next=/a?b=1",
            ),
        ] {
            assert_eq!(
                masked(&format!("https://a.test/app{url}")),
                format!("https://a.test/app{expected}")
            );
        }
        for url in [
            "https://a.test/app#/search?q=rust&page=2",
            "https://a.test/app#/users/a=b",
            "https://a.test/app#/help?",
            "https://a.test/app#/what?why",
        ] {
            assert_eq!(masked(url), url);
        }
    }

    #[test]
    fn a_name_and_password_in_front_of_the_host_are_taken_out() {
        assert_eq!(
            masked("https://me:hunter2@a.test/x?pwd=1&q=2"),
            "https://a.test/x?pwd=***&q=2"
        );
        assert_eq!(masked("https://me@a.test"), "https://a.test/");
        assert_eq!(
            masked("wss://:hunter2@a.test/live#token=t"),
            "wss://a.test/live#token=***"
        );
    }

    #[test]
    fn what_does_not_parse_is_not_answered_for() {
        for url in ["", "not an address", "https://[bad?token=abc", "/relative"] {
            assert_eq!(masked_address(url), None, "{url}");
        }
    }
}
