use std::sync::Arc;

use gpui::TestAppContext;
use issue_trackers::Secret;

use crate::connection::{
    BITBUCKET_API, HostKind, keychain_url, parse_site, read_secret, write_secret,
};
use crate::error::HostError;
use crate::test_support::{Keychain, SECRET, connection};

#[test]
fn an_address_is_https_or_this_machine() {
    let gitlab = |input| parse_site(HostKind::GitLab, input);
    assert_eq!(gitlab("").expect("the public one"), "https://gitlab.com");
    assert_eq!(
        gitlab(" gitlab.acme.test/gitlab/ ").expect("an own server"),
        "https://gitlab.acme.test/gitlab"
    );
    assert_eq!(
        gitlab("https://gitlab.acme.test/api/v4").expect("the API's address"),
        "https://gitlab.acme.test"
    );
    assert_eq!(
        gitlab("http://localhost:3000").expect("this machine"),
        "http://localhost:3000"
    );
    for refused in [
        "http://gitlab.acme.test",
        "https://me:password@gitlab.com",
        "https://gitlab.com?x=1",
        "ftp://gitlab.com",
    ] {
        assert!(gitlab(refused).is_err(), "{refused}");
    }
    assert!(parse_site(HostKind::Gitea, "").is_err());
    assert_eq!(
        parse_site(HostKind::Gitea, "git.acme.test/api/v1").expect("a server"),
        "https://git.acme.test"
    );
    assert_eq!(
        parse_site(HostKind::Bitbucket, "https://evil.test").expect("fixed"),
        BITBUCKET_API
    );
}

#[test]
fn an_azure_address_is_cut_to_the_organization() {
    let azure = |input| parse_site(HostKind::AzureDevOps, input);
    for input in [
        "dev.azure.com/acme",
        "https://dev.azure.com/acme/Web%20App/_git/site",
        "https://dev.azure.com/acme/_apis",
    ] {
        assert_eq!(azure(input).expect(input), "https://dev.azure.com/acme");
    }
    assert_eq!(
        azure("acme.visualstudio.com").expect("the old address"),
        "https://acme.visualstudio.com"
    );
    assert_eq!(
        azure("https://tfs.acme.test/tfs/Collection").expect("an own server"),
        "https://tfs.acme.test/tfs/Collection"
    );
    assert!(azure("https://dev.azure.com").is_err());
    assert!(azure("").is_err());
}

#[gpui::test]
async fn a_secret_is_read_only_for_the_origin_it_was_saved_for(cx: &mut TestAppContext) {
    let keychain = Arc::new(Keychain::default());
    let cx = cx.to_async();
    let saved = connection(HostKind::GitLab);
    let secret = Secret::new(SECRET).expect("a secret");
    write_secret(&*keychain, &saved, &secret, &cx)
        .await
        .expect("saved");
    assert!(keychain.0.lock().contains_key(&keychain_url("one")));
    assert_eq!(
        read_secret(&*keychain, &saved, &cx).await.expect("read"),
        secret
    );

    let mut edited = saved.clone();
    edited.site = "https://gitlab.evil.test".to_string();
    let error = read_secret(&*keychain, &edited, &cx)
        .await
        .expect_err("another origin");
    assert!(matches!(error, HostError::OtherOrigin { .. }), "{error:?}");
    assert!(!format!("{error} {error:?}").contains(SECRET));
}
