//! The link handed out: the server's address with the key after `#`, where a
//! browser keeps it to itself.

use i18n::tr_message;
use zode_account::plan::on_web_origin;

use crate::ShareError;

/// Appends `key` to the `url` the server answered with.
///
/// The address is the server's to build, but only an address on `web_url` is
/// used: the key is about to be joined to it and opened in a browser.
pub(crate) fn with_key(url: &str, web_url: &str, key: &str) -> Result<String, ShareError> {
    let usable = on_web_origin(url, web_url)
        && !url.contains(|character: char| {
            character == '#' || character.is_whitespace() || character.is_control()
        });
    if !usable {
        return Err(ShareError::Rejected(tr_message!(
            "the share service answered with a link that is not on {web_url}, so it was not used",
            web_url
        )));
    }
    Ok(format!("{url}#{key}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &str = "https://zodekit.com";

    #[test]
    fn the_key_goes_after_the_hash_and_the_path_is_kept() {
        for url in [
            "https://zodekit.com/share/query/abc",
            "https://zodekit.com/vi/s/abc?from=app",
        ] {
            assert_eq!(
                with_key(url, WEB, "k-_1").expect("on the origin"),
                format!("{url}#k-_1"),
            );
        }
    }

    #[test]
    fn an_address_that_is_not_the_web_apps_is_refused() {
        for url in [
            "https://zodekit.com.example/share/query/abc",
            "http://zodekit.com/share/query/abc",
            "https://evil.example/share/query/abc",
            "https://zodekit.com@evil.example/abc",
            "javascript:alert(1)",
            "",
        ] {
            assert!(with_key(url, WEB, "key").is_err(), "{url:?} was accepted");
        }
    }

    #[test]
    fn an_address_that_already_has_a_hash_is_refused() {
        for url in [
            "https://zodekit.com/share/query/abc#",
            "https://zodekit.com/share/query/abc#other",
        ] {
            assert!(with_key(url, WEB, "key").is_err(), "{url:?} was accepted");
        }
    }

    #[test]
    fn the_refusal_does_not_carry_the_key() {
        let error =
            with_key("https://evil.example/a", WEB, "SECRETKEY").expect_err("not on the origin");
        assert!(!format!("{error:?} {error}").contains("SECRETKEY"));
    }
}
