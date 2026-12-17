//! How a folder's id names it: for opening, and in the summaries a device
//! groups by.

use std::path::PathBuf;

use settings::WorktreeId;
use util::paths::PathStyle;
use workspace::RemoteConnectionIdentity;

use gpui::EntityId;

use crate::{
    project_place::{Places, root_named},
    session_history::{HostToken, RootHost, RootScope},
};

fn root(worktree_id: u64, host: Option<&HostToken>, path: &str) -> RootScope {
    RootScope {
        worktree_id: WorktreeId::from_proto(worktree_id),
        path: PathBuf::from(path),
        name: "name".to_string(),
        hidden: None,
        host: host.map(|token| RootHost {
            token: token.clone(),
            label: "box".into(),
        }),
        path_style: PathStyle::local(),
    }
}

fn token() -> HostToken {
    HostToken::of(&RemoteConnectionIdentity::Mock { id: 3 })
}

#[test]
fn an_id_names_the_one_folder_that_has_it() {
    let host = token();
    let roots = [
        root(1, None, "/a"),
        root(2, None, "/b"),
        root(1, Some(&host), "/srv/a"),
    ];
    assert_eq!(root_named(&roots, "2"), Some(1));
    assert_eq!(root_named(&roots, "1"), Some(0));
    assert_eq!(root_named(&roots, &format!("{}:1", host.as_str())), Some(2));
    assert_eq!(root_named(&roots, "3"), None);
}

/// Each remote window has a server of its own, which numbers its folders
/// from scratch, so two different folders on one host can share an id.
#[test]
fn an_id_two_different_folders_share_names_neither() {
    let host = token();
    let roots = [
        root(1, Some(&host), "/srv/a"),
        root(1, Some(&host), "/srv/b"),
    ];
    assert_eq!(root_named(&roots, &format!("{}:1", host.as_str())), None);
}

#[test]
fn an_id_the_same_folder_has_twice_names_the_first() {
    let host = token();
    let roots = [
        root(1, Some(&host), "/srv/a"),
        root(1, Some(&host), "/srv/a"),
    ];
    assert_eq!(root_named(&roots, &format!("{}:1", host.as_str())), Some(0));
}

fn wire(host: &HostToken, id: u64) -> String {
    format!("{}:{id}", host.as_str())
}

/// The phone groups and opens by `worktree_id`, so an id two different
/// folders share is not given to either.
#[test]
fn summaries_name_no_folder_by_an_id_two_different_folders_share() {
    let host = token();
    let (first, second) = (EntityId::from(1u64), EntityId::from(2u64));
    let places = Places::of_roots([
        (first, root(1, Some(&host), "/srv/a")),
        (second, root(1, Some(&host), "/srv/b")),
        (second, root(2, Some(&host), "/srv/c")),
    ]);
    for (workspace, directory) in [(first, "/srv/a/src"), (second, "/srv/b")] {
        assert_eq!(
            places.of_directory(Some(workspace), Some(&host), directory.as_ref()),
            None,
            "{directory}"
        );
        assert_eq!(places.of_item(Some(workspace), [directory]), None);
    }
    let named = places
        .of_directory(Some(second), Some(&host), "/srv/c/x".as_ref())
        .expect("an id only one folder has");
    assert_eq!(named.worktree_id, wire(&host, 2));
}

#[test]
fn the_same_folder_open_twice_under_one_id_is_still_named() {
    let host = token();
    let places = Places::of_roots([
        (EntityId::from(1u64), root(1, Some(&host), "/srv/a")),
        (EntityId::from(2u64), root(1, Some(&host), "/srv/a")),
    ]);
    let named = places
        .of_directory(None, Some(&host), "/srv/a".as_ref())
        .expect("one folder");
    assert_eq!(named.worktree_id, wire(&host, 1));
}

/// The first folder of an item's workspace stands in only for a directory
/// nobody knows, such as a shell on a remote host. A known directory outside
/// every folder, such as a shell that went to `~`, is in none.
#[test]
fn only_an_unknown_directory_falls_back_to_the_first_folder_of_the_workspace() {
    let workspace = EntityId::from(1u64);
    let places = Places::of_roots([
        (workspace, root(1, None, "/work/a")),
        (workspace, root(2, None, "/work/b")),
    ]);
    let unknown: [&str; 0] = [];
    for directories in [&unknown[..], &[""]] {
        assert_eq!(
            places
                .of_item(Some(workspace), directories)
                .map(|place| place.worktree_id),
            Some("1".to_string())
        );
    }
    assert_eq!(
        places
            .of_item(Some(workspace), ["/work/b/src"])
            .map(|place| place.worktree_id),
        Some("2".to_string())
    );
    assert_eq!(places.of_item(Some(workspace), ["/home/me"]), None);
}
