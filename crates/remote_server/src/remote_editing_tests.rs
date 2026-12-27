/// todo(windows)
/// The tests in this file assume that server_cx is running on Windows too.
/// We neead to find a way to test Windows-Non-Windows interactions.
use crate::headless_project::HeadlessProject;
use client::{Client, UserStore};
use clock::FakeSystemClock;
use collections::{HashMap, HashSet};
use languages::rust_lang;

use extension::ExtensionHostProxy;
use fs::{FakeFs, Fs};
use git::repository::Worktree as GitWorktree;
use gpui::{AppContext as _, Entity, SharedString, TestAppContext};
use http_client::{BlockedHttpClient, FakeHttpClient};
use language::{
    Buffer, Capability, FakeLspAdapter, LanguageConfig, LanguageMatcher, LanguageRegistry,
    LineEnding, ReplicaId,
    language_settings::{AllLanguageSettings, LanguageSettings},
};
use lsp::{
    CompletionContext, CompletionResponse, CompletionTriggerKind, DEFAULT_LSP_REQUEST_TIMEOUT,
    LanguageServerName,
};
use node_runtime::NodeRuntime;
use project::{
    DiagnosticSummary, ProgressToken, Project, ProjectActivity, ProjectPath,
    agent_server_store::AgentServerCommand,
    search::{SearchQuery, SearchResult},
};
use remote::RemoteClient;
use serde_json::json;
use settings::{Settings, SettingsLocation, SettingsStore, initial_server_settings_content};
use smol::stream::StreamExt;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use unindent::Unindent as _;
use util::{path, paths::PathMatcher, rel_path::rel_path};

#[gpui::test]
async fn test_basic_remote_editing(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
            "project2": {
                "README.md": "# project 2",
            },
        }),
    )
    .await;
    fs.set_index_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib.rs", "fn one() -> usize { 0 }".into())],
    );

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    // The client sees the worktree's contents.
    cx.executor().run_until_parked();
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    worktree.update(cx, |worktree, _cx| {
        assert_eq!(
            worktree.paths().collect::<Vec<_>>(),
            vec![
                rel_path("README.md"),
                rel_path("src"),
                rel_path("src/lib.rs"),
            ]
        );
    });

    // The user opens a buffer in the remote worktree. The buffer's
    // contents are loaded from the remote filesystem.
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();
    let diff = project
        .update(cx, |project, cx| {
            project.open_unstaged_diff(buffer.clone(), cx)
        })
        .await
        .unwrap();

    diff.update(cx, |diff, cx| {
        assert_eq!(
            diff.base_text_string(cx).unwrap(),
            "fn one() -> usize { 0 }"
        );
    });

    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "fn one() -> usize { 1 }");
        let ix = buffer.text().find('1').unwrap();
        buffer.edit([(ix..ix + 1, "100")], None, cx);
    });

    // The user saves the buffer. The new contents are written to the
    // remote filesystem.
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();
    assert_eq!(
        fs.load("/code/project1/src/lib.rs".as_ref()).await.unwrap(),
        "fn one() -> usize { 100 }"
    );

    // A new file is created in the remote filesystem. The user
    // sees the new file.
    fs.save(
        path!("/code/project1/src/main.rs").as_ref(),
        &"fn main() {}".into(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.executor().run_until_parked();
    worktree.update(cx, |worktree, _cx| {
        assert_eq!(
            worktree.paths().collect::<Vec<_>>(),
            vec![
                rel_path("README.md"),
                rel_path("src"),
                rel_path("src/lib.rs"),
                rel_path("src/main.rs"),
            ]
        );
    });

    // A file that is currently open in a buffer is renamed.
    fs.rename(
        path!("/code/project1/src/lib.rs").as_ref(),
        path!("/code/project1/src/lib2.rs").as_ref(),
        Default::default(),
    )
    .await
    .unwrap();
    cx.executor().run_until_parked();
    buffer.update(cx, |buffer, _| {
        assert_eq!(&**buffer.file().unwrap().path(), rel_path("src/lib2.rs"));
    });

    fs.set_index_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib2.rs", "fn one() -> usize { 100 }".into())],
    );
    cx.executor().run_until_parked();
    diff.update(cx, |diff, cx| {
        assert_eq!(
            diff.base_text_string(cx).unwrap(),
            "fn one() -> usize { 100 }"
        );
    });
}

async fn do_search_and_assert(
    project: &Entity<Project>,
    query: &str,
    files_to_include: PathMatcher,
    match_full_paths: bool,
    expected_paths: &[&str],
    mut cx: TestAppContext,
) -> Vec<Entity<Buffer>> {
    let query = query.to_string();
    let receiver = project.update(&mut cx, |project, cx| {
        project.search(
            SearchQuery::text(
                query,
                false,
                true,
                false,
                files_to_include,
                Default::default(),
                match_full_paths,
                None,
            )
            .unwrap(),
            cx,
        )
    });

    let mut buffers = Vec::new();
    for expected_path in expected_paths {
        let response = receiver.rx.recv().await.unwrap();
        let SearchResult::Buffer { buffer, .. } = response else {
            panic!("incorrect result");
        };
        buffer.update(&mut cx, |buffer, cx| {
            assert_eq!(
                buffer.file().unwrap().full_path(cx).to_string_lossy(),
                *expected_path
            )
        });
        buffers.push(buffer);
    }

    assert!(receiver.rx.recv().await.is_err());
    buffers
}

#[gpui::test]
async fn test_remote_project_search(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;

    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    let buffers = do_search_and_assert(
        &project,
        "project",
        Default::default(),
        false,
        &[path!("project1/README.md")],
        cx.clone(),
    )
    .await;
    let buffer = buffers.into_iter().next().unwrap();

    // test that the headless server is tracking which buffers we have open correctly.
    cx.run_until_parked();
    headless.update(server_cx, |headless, cx| {
        assert!(headless.buffer_store.read(cx).has_shared_buffers())
    });
    do_search_and_assert(
        &project,
        "project",
        Default::default(),
        false,
        &[path!("project1/README.md")],
        cx.clone(),
    )
    .await;
    server_cx.run_until_parked();
    cx.update(|_| {
        drop(buffer);
    });
    cx.run_until_parked();
    server_cx.run_until_parked();
    headless.update(server_cx, |headless, cx| {
        assert!(!headless.buffer_store.read(cx).has_shared_buffers())
    });

    do_search_and_assert(
        &project,
        "project",
        Default::default(),
        false,
        &[path!("project1/README.md")],
        cx.clone(),
    )
    .await;
}

#[gpui::test]
async fn test_remote_project_search_single_cpu(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    // Simulate a single-CPU environment (e.g. a devcontainer with 1 visible CPU).
    // This causes the worker pool in project search to spawn num_cpus - 1 = 0 workers,
    // which silently drops all search channels and produces zero results.
    server_cx.executor().set_num_cpus(1);

    let (project, _) = init_test(&fs, cx, server_cx).await;

    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    do_search_and_assert(
        &project,
        "project",
        Default::default(),
        false,
        &[path!("project1/README.md")],
        cx.clone(),
    )
    .await;
}

#[gpui::test]
async fn test_remote_project_search_inclusion(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                "README.md": "# project 1",
            },
            "project2": {
                "README.md": "# project 2",
            },
        }),
    )
    .await;

    let (project, _) = init_test(&fs, cx, server_cx).await;

    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project2"), true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    // Case 1: Test search with path matcher limiting to only one worktree
    let path_matcher = PathMatcher::new(
        &["project1/*.md".to_owned()],
        util::paths::PathStyle::local(),
    )
    .unwrap();
    do_search_and_assert(
        &project,
        "project",
        path_matcher,
        true, // should be true in case of multiple worktrees
        &[path!("project1/README.md")],
        cx.clone(),
    )
    .await;

    // Case 2: Test search without path matcher, matching both worktrees
    do_search_and_assert(
        &project,
        "project",
        Default::default(),
        true, // should be true in case of multiple worktrees
        &[path!("project1/README.md"), path!("project2/README.md")],
        cx.clone(),
    )
    .await;
}

#[gpui::test]
async fn test_remote_settings(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;

    cx.update_global(|settings_store: &mut SettingsStore, cx| {
        settings_store.set_user_settings(
            r#"{"languages":{"Rust":{"language_servers":["from-local-settings"]}}}"#,
            cx,
        )
    })
    .unwrap();

    cx.run_until_parked();

    server_cx.read(|cx| {
        assert_eq!(
            AllLanguageSettings::get_global(cx)
                .language(None, Some(&"Rust".into()), cx)
                .language_servers,
            ["from-local-settings"],
            "User language settings should be synchronized with the server settings"
        )
    });

    server_cx
        .update_global(|settings_store: &mut SettingsStore, cx| {
            settings_store.set_server_settings(
                r#"{"languages":{"Rust":{"language_servers":["from-server-settings"]}}}"#,
                cx,
            )
        })
        .unwrap();

    cx.run_until_parked();

    server_cx.read(|cx| {
        assert_eq!(
            AllLanguageSettings::get_global(cx)
                .language(None, Some(&"Rust".into()), cx)
                .language_servers,
            ["from-server-settings".to_string()],
            "Server language settings should take precedence over the user settings"
        )
    });

    fs.insert_tree(
        "/code/project1/.zode",
        json!({
            "settings.json": r#"
                  {
                    "languages": {"Rust":{"language_servers":["override-rust-analyzer"]}},
                    "lsp": {
                      "override-rust-analyzer": {
                        "binary": {
                          "path": "~/.cargo/bin/rust-analyzer"
                        }
                      }
                    }
                  }"#
        }),
    )
    .await;

    let worktree_id = project
        .update(cx, |project, cx| {
            project.languages().add(rust_lang());
            project.find_or_create_worktree("/code/project1", true, cx)
        })
        .await
        .unwrap()
        .0
        .read_with(cx, |worktree, _| worktree.id());

    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    server_cx.read(|cx| {
        let worktree_id = headless
            .read(cx)
            .worktree_store
            .read(cx)
            .worktrees()
            .next()
            .unwrap()
            .read(cx)
            .id();
        assert_eq!(
            AllLanguageSettings::get(
                Some(SettingsLocation {
                    worktree_id,
                    path: rel_path("src/lib.rs")
                }),
                cx
            )
            .language(None, Some(&"Rust".into()), cx)
            .language_servers,
            ["override-rust-analyzer".to_string()]
        )
    });

    cx.read(|cx| {
        assert_eq!(
            LanguageSettings::for_buffer(buffer.read(cx), cx).language_servers,
            ["override-rust-analyzer".to_string()]
        )
    });
}

#[gpui::test]
async fn test_remote_lsp(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;

    fs.insert_tree(
        path!("/code/project1/.zode"),
        json!({
            "settings.json": r#"
          {
            "languages": {"Rust":{"language_servers":["rust-analyzer", "fake-analyzer"]}},
            "lsp": {
              "rust-analyzer": {
                "binary": {
                  "path": "~/.cargo/bin/rust-analyzer"
                }
              },
              "fake-analyzer": {
               "binary": {
                "path": "~/.cargo/bin/rust-analyzer"
               }
              }
            }
          }"#
        }),
    )
    .await;

    cx.update_entity(&project, |project, _| {
        project.languages().register_test_language(LanguageConfig {
            name: "Rust".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["rs".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        project.languages().register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "rust-analyzer",
                capabilities: lsp::ServerCapabilities {
                    completion_provider: Some(lsp::CompletionOptions::default()),
                    rename_provider: Some(lsp::OneOf::Left(true)),
                    ..lsp::ServerCapabilities::default()
                },
                ..FakeLspAdapter::default()
            },
        );
        project.languages().register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "fake-analyzer",
                capabilities: lsp::ServerCapabilities {
                    completion_provider: Some(lsp::CompletionOptions::default()),
                    rename_provider: Some(lsp::OneOf::Left(true)),
                    ..lsp::ServerCapabilities::default()
                },
                ..FakeLspAdapter::default()
            },
        )
    });

    let mut fake_lsp = server_cx.update(|cx| {
        headless.read(cx).languages.register_fake_lsp_server(
            LanguageServerName("rust-analyzer".into()),
            lsp::ServerCapabilities {
                completion_provider: Some(lsp::CompletionOptions::default()),
                rename_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            None,
        )
    });

    let mut fake_second_lsp = server_cx.update(|cx| {
        headless.read(cx).languages.register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "fake-analyzer",
                capabilities: lsp::ServerCapabilities {
                    completion_provider: Some(lsp::CompletionOptions::default()),
                    rename_provider: Some(lsp::OneOf::Left(true)),
                    ..lsp::ServerCapabilities::default()
                },
                ..FakeLspAdapter::default()
            },
        );
        headless.read(cx).languages.register_fake_lsp_server(
            LanguageServerName("fake-analyzer".into()),
            lsp::ServerCapabilities {
                completion_provider: Some(lsp::CompletionOptions::default()),
                rename_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            None,
        )
    });

    cx.run_until_parked();

    let worktree_id = project
        .update(cx, |project, cx| {
            project.languages().add(rust_lang());
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap()
        .0
        .read_with(cx, |worktree, _| worktree.id());

    // Wait for the settings to synchronize
    cx.run_until_parked();

    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_buffer_with_lsp((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let fake_lsp = fake_lsp.next().await.unwrap();
    let fake_second_lsp = fake_second_lsp.next().await.unwrap();

    cx.read(|cx| {
        assert_eq!(
            LanguageSettings::for_buffer(buffer.read(cx), cx).language_servers,
            ["rust-analyzer".to_string(), "fake-analyzer".to_string()]
        )
    });

    let buffer_id = cx.read(|cx| {
        let buffer = buffer.read(cx);
        assert_eq!(buffer.language().unwrap().name(), "Rust");
        buffer.remote_id()
    });

    server_cx.read(|cx| {
        let buffer = headless
            .read(cx)
            .buffer_store
            .read(cx)
            .get(buffer_id)
            .unwrap();

        assert_eq!(buffer.read(cx).language().unwrap().name(), "Rust");
    });

    server_cx.read(|cx| {
        let lsp_store = headless.read(cx).lsp_store.read(cx);
        assert_eq!(lsp_store.as_local().unwrap().language_servers.len(), 2);
    });

    fake_lsp.set_request_handler::<lsp::request::Completion, _, _>(|_, _| async move {
        Ok(Some(CompletionResponse::Array(vec![lsp::CompletionItem {
            label: "boop".to_string(),
            ..Default::default()
        }])))
    });

    fake_second_lsp.set_request_handler::<lsp::request::Completion, _, _>(|_, _| async move {
        Ok(Some(CompletionResponse::Array(vec![lsp::CompletionItem {
            label: "beep".to_string(),
            ..Default::default()
        }])))
    });

    let result = project
        .update(cx, |project, cx| {
            project.completions(
                &buffer,
                0,
                CompletionContext {
                    trigger_kind: CompletionTriggerKind::INVOKED,
                    trigger_character: None,
                },
                cx,
            )
        })
        .await
        .unwrap();

    assert_eq!(
        result
            .into_iter()
            .flat_map(|response| response.completions)
            .map(|c| c.label.text)
            .collect::<Vec<_>>(),
        vec!["boop".to_string(), "beep".to_string()]
    );

    fake_lsp.set_request_handler::<lsp::request::Rename, _, _>(|_, _| async move {
        Ok(Some(lsp::WorkspaceEdit {
            changes: Some(
                [(
                    lsp::Uri::from_file_path(path!("/code/project1/src/lib.rs")).unwrap(),
                    vec![lsp::TextEdit::new(
                        lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 6)),
                        "two".to_string(),
                    )],
                )]
                .into_iter()
                .collect(),
            ),
            ..Default::default()
        }))
    });

    project
        .update(cx, |project, cx| {
            project.perform_rename(buffer.clone(), 3, "two".to_string(), cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();
    buffer.update(cx, |buffer, _| {
        assert_eq!(buffer.text(), "fn two() -> usize { 1 }")
    })
}

// The left side of a split diff shows the file's base text, a buffer that only
// exists on the client; moving the cursor there asks for highlights and code
// actions with an id the server has never seen.
#[gpui::test]
async fn test_remote_lsp_skips_buffers_the_server_does_not_know(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;
    // Without a binary path the server's real rust-analyzer adapter goes
    // looking for one to download and the fake server never starts.
    fs.insert_tree(
        path!("/code/project1/.zode"),
        json!({
            "settings.json": r#"{"lsp": {"rust-analyzer": {"binary": {"path": "~/.cargo/bin/rust-analyzer"}}}}"#
        }),
    )
    .await;
    let capabilities = lsp::ServerCapabilities {
        document_highlight_provider: Some(lsp::OneOf::Left(true)),
        code_action_provider: Some(lsp::CodeActionProviderCapability::Simple(true)),
        ..lsp::ServerCapabilities::default()
    };

    cx.update_entity(&project, |project, _| {
        project.languages().register_test_language(LanguageConfig {
            name: "Rust".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["rs".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        project.languages().register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "rust-analyzer",
                capabilities: capabilities.clone(),
                ..FakeLspAdapter::default()
            },
        );
    });
    let mut fake_lsp = server_cx.update(|cx| {
        headless.read(cx).languages.register_fake_lsp_server(
            LanguageServerName("rust-analyzer".into()),
            capabilities.clone(),
            None,
        )
    });
    cx.run_until_parked();

    let worktree_id = project
        .update(cx, |project, cx| {
            project.languages().add(rust_lang());
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .expect("the worktree opens")
        .0
        .read_with(cx, |worktree, _| worktree.id());
    cx.run_until_parked();

    let (project_buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_buffer_with_lsp((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .expect("the file opens");
    cx.run_until_parked();
    let fake_lsp = fake_lsp.next().await.expect("the language server starts");
    fake_lsp.set_request_handler::<lsp::request::DocumentHighlightRequest, _, _>(
        |_, _| async move {
            Ok(Some(vec![lsp::DocumentHighlight {
                range: lsp::Range::new(lsp::Position::new(0, 3), lsp::Position::new(0, 6)),
                kind: None,
            }]))
        },
    );

    let base_text_buffer =
        cx.new(|cx| Buffer::local("fn one() -> usize { 1 }", cx).with_language(rust_lang(), cx));
    let base_text_buffer_id = base_text_buffer.read_with(cx, |buffer, _| buffer.remote_id());
    server_cx.read(|cx| {
        assert!(
            headless
                .read(cx)
                .buffer_store
                .read(cx)
                .get(base_text_buffer_id)
                .is_none(),
            "the server must not know the client-only buffer for this test to mean anything"
        );
    });

    let highlights = project
        .update(cx, |project, cx| {
            project.document_highlights(&base_text_buffer, 3, cx)
        })
        .await;
    assert!(
        highlights
            .as_ref()
            .is_ok_and(|highlights| highlights.is_empty()),
        "a buffer the server does not know has no highlights to ask for: {highlights:?}"
    );

    let code_actions = project
        .update(cx, |project, cx| {
            project.code_actions(&base_text_buffer, 0..0, None, cx)
        })
        .await;
    assert!(
        code_actions
            .as_ref()
            .is_ok_and(|actions| actions.as_ref().is_none_or(|actions| actions.is_empty())),
        "a buffer the server does not know has no code actions to ask for: {code_actions:?}"
    );

    // A client-only buffer takes its id from its entity id, which can equal an
    // id the host issued to a different buffer.
    let project_buffer_id = project_buffer.read_with(cx, |buffer, _| buffer.remote_id());
    let colliding_buffer = cx.new(|cx| {
        Buffer::remote(
            project_buffer_id,
            ReplicaId::LOCAL,
            Capability::ReadWrite,
            "fn one() -> usize { 1 }",
        )
        .with_language(rust_lang(), cx)
    });
    let highlights = project
        .update(cx, |project, cx| {
            project.document_highlights(&colliding_buffer, 3, cx)
        })
        .await;
    assert!(
        highlights
            .as_ref()
            .is_ok_and(|highlights| highlights.is_empty()),
        "a client-only buffer must not borrow the language server of the host buffer its id collides with: {highlights:?}"
    );

    let highlights = project
        .update(cx, |project, cx| {
            project.document_highlights(&project_buffer, 3, cx)
        })
        .await
        .expect("the project's own buffer still reaches the language server");
    assert_eq!(highlights.len(), 1);
}

#[gpui::test]
async fn test_remote_cancel_language_server_work(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;

    fs.insert_tree(
        path!("/code/project1/.zode"),
        json!({
            "settings.json": r#"
          {
            "languages": {"Rust":{"language_servers":["rust-analyzer"]}},
            "lsp": {
              "rust-analyzer": {
                "binary": {
                  "path": "~/.cargo/bin/rust-analyzer"
                }
              }
            }
          }"#
        }),
    )
    .await;

    cx.update_entity(&project, |project, _| {
        project.languages().register_test_language(LanguageConfig {
            name: "Rust".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["rs".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        project.languages().register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "rust-analyzer",
                ..Default::default()
            },
        )
    });

    let mut fake_lsp = server_cx.update(|cx| {
        headless.read(cx).languages.register_fake_lsp_server(
            LanguageServerName("rust-analyzer".into()),
            Default::default(),
            None,
        )
    });

    cx.run_until_parked();

    let worktree_id = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap()
        .0
        .read_with(cx, |worktree, _| worktree.id());

    cx.run_until_parked();

    let (buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_buffer_with_lsp((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    let mut fake_lsp = fake_lsp.next().await.unwrap();

    // Cancelling all language server work for a given buffer
    {
        // Two operations, one cancellable and one not.
        fake_lsp
            .start_progress_with(
                "another-token",
                lsp::WorkDoneProgressBegin {
                    cancellable: Some(false),
                    ..Default::default()
                },
                DEFAULT_LSP_REQUEST_TIMEOUT,
            )
            .await;

        let progress_token = "the-progress-token";
        fake_lsp
            .start_progress_with(
                progress_token,
                lsp::WorkDoneProgressBegin {
                    cancellable: Some(true),
                    ..Default::default()
                },
                DEFAULT_LSP_REQUEST_TIMEOUT,
            )
            .await;

        cx.executor().run_until_parked();

        project.update(cx, |project, cx| {
            project.cancel_language_server_work_for_buffers([buffer.clone()], cx)
        });

        cx.executor().run_until_parked();

        // Verify the cancellation was received on the server side
        let cancel_notification = fake_lsp
            .receive_notification::<lsp::notification::WorkDoneProgressCancel>()
            .await;
        assert_eq!(
            cancel_notification.token,
            lsp::NumberOrString::String(progress_token.into())
        );
    }

    // Cancelling work by server_id and token
    {
        let server_id = fake_lsp.server.server_id();
        let progress_token = "the-progress-token";

        fake_lsp
            .start_progress_with(
                progress_token,
                lsp::WorkDoneProgressBegin {
                    cancellable: Some(true),
                    ..Default::default()
                },
                DEFAULT_LSP_REQUEST_TIMEOUT,
            )
            .await;

        cx.executor().run_until_parked();

        project.update(cx, |project, cx| {
            project.cancel_language_server_work(
                server_id,
                Some(ProgressToken::String(SharedString::from(progress_token))),
                cx,
            )
        });

        cx.executor().run_until_parked();

        // Verify the cancellation was received on the server side
        let cancel_notification = fake_lsp
            .receive_notification::<lsp::notification::WorkDoneProgressCancel>()
            .await;
        assert_eq!(
            cancel_notification.token,
            lsp::NumberOrString::String(progress_token.to_owned())
        );
    }
}

#[gpui::test]
async fn test_remote_reload(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    let worktree_id = cx.update(|cx| worktree.read(cx).id());

    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    fs.save(
        &PathBuf::from(path!("/code/project1/src/lib.rs")),
        &("bangles".to_string().into()),
        LineEnding::Unix,
    )
    .await
    .unwrap();

    cx.run_until_parked();

    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "bangles");
        buffer.edit([(0..0, "a")], None, cx);
    });

    fs.save(
        &PathBuf::from(path!("/code/project1/src/lib.rs")),
        &("bloop".to_string().into()),
        LineEnding::Unix,
    )
    .await
    .unwrap();

    cx.run_until_parked();
    cx.update(|cx| {
        assert!(buffer.read(cx).has_conflict());
    });

    project
        .update(cx, |project, cx| {
            project.reload_buffers([buffer.clone()].into_iter().collect(), false, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(!buffer.read(cx).has_conflict());
    });
}

#[gpui::test]
async fn test_remote_resolve_path_in_buffer(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    // Even though we are not testing anything from project1, it is necessary to test if project2 is picking up correct worktree
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
            "project2": {
                ".git": {},
                "README.md": "# project 2",
                "src": {
                    "lib.rs": "fn two() -> usize { 2 }"
                }
            }
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;

    let _ = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    let (worktree2, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project2"), true, cx)
        })
        .await
        .unwrap();

    let worktree2_id = cx.update(|cx| worktree2.read(cx).id());

    cx.run_until_parked();

    let buffer2 = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree2_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    let path = project
        .update(cx, |project, cx| {
            project.resolve_path_in_buffer(path!("/code/project2/README.md"), &buffer2, cx)
        })
        .await
        .unwrap();
    assert!(path.is_file());
    assert_eq!(path.abs_path().unwrap(), path!("/code/project2/README.md"));

    let path = project
        .update(cx, |project, cx| {
            project.resolve_path_in_buffer("../README.md", &buffer2, cx)
        })
        .await
        .unwrap();
    assert!(path.is_file());
    assert_eq!(
        path.project_path().unwrap().clone(),
        (worktree2_id, rel_path("README.md")).into()
    );

    let path = project
        .update(cx, |project, cx| {
            project.resolve_path_in_buffer("../src", &buffer2, cx)
        })
        .await
        .unwrap();
    assert_eq!(
        path.project_path().unwrap().clone(),
        (worktree2_id, rel_path("src")).into()
    );
    assert!(path.is_dir());
}

#[gpui::test]
async fn test_remote_resolve_abs_path(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;

    let path = project
        .update(cx, |project, cx| {
            project.resolve_abs_path(path!("/code/project1/README.md"), cx)
        })
        .await
        .unwrap();

    assert!(path.is_file());
    assert_eq!(path.abs_path().unwrap(), path!("/code/project1/README.md"));

    let path = project
        .update(cx, |project, cx| {
            project.resolve_abs_path(path!("/code/project1/src"), cx)
        })
        .await
        .unwrap();

    assert!(path.is_dir());
    assert_eq!(path.abs_path().unwrap(), path!("/code/project1/src"));

    let path = project
        .update(cx, |project, cx| {
            project.resolve_abs_path(path!("/code/project1/DOESNOTEXIST"), cx)
        })
        .await;
    assert!(path.is_none());
}

#[gpui::test(iterations = 10)]
async fn test_canceling_buffer_opening(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/project1", true, cx)
        })
        .await
        .unwrap();
    let worktree_id = worktree.read_with(cx, |tree, _| tree.id());

    // Open a buffer on the client but cancel after a random amount of time.
    let buffer = project.update(cx, |p, cx| {
        p.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
    });
    cx.executor().simulate_random_delay().await;
    drop(buffer);

    // Try opening the same buffer again as the client, and ensure we can
    // still do it despite the cancellation above.
    let buffer = project
        .update(cx, |p, cx| {
            p.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    buffer.read_with(cx, |buf, _| {
        assert_eq!(buf.text(), "fn one() -> usize { 1 }")
    });
}

#[gpui::test]
async fn test_adding_then_removing_then_adding_worktrees(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
            "project2": {
                "README.md": "# project 2",
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (_worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    let (worktree_2, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project2"), true, cx)
        })
        .await
        .unwrap();
    let worktree_id_2 = worktree_2.read_with(cx, |tree, _| tree.id());

    project.update(cx, |project, cx| project.remove_worktree(worktree_id_2, cx));

    let (worktree_2, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project2"), true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();
    worktree_2.update(cx, |worktree, _cx| {
        assert!(worktree.is_visible());
        let entries = worktree.entries(true, 0).collect::<Vec<_>>();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].path.as_unix_str(), "README.md")
    })
}

#[gpui::test]
async fn test_open_server_settings(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let buffer = project.update(cx, |project, cx| project.open_server_settings(cx));
    cx.executor().run_until_parked();

    let buffer = buffer.await.unwrap();

    cx.update(|cx| {
        assert_eq!(
            buffer.read(cx).text(),
            initial_server_settings_content()
                .to_string()
                .replace("\r\n", "\n")
        )
    })
}

#[gpui::test(iterations = 20)]
async fn test_reconnect(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;

    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    buffer.update(cx, |buffer, cx| {
        assert_eq!(buffer.text(), "fn one() -> usize { 1 }");
        let ix = buffer.text().find('1').unwrap();
        buffer.edit([(ix..ix + 1, "100")], None, cx);
    });

    let client = cx.read(|cx| project.read(cx).remote_client().unwrap());
    client
        .update(cx, |client, cx| client.simulate_disconnect(cx))
        .detach();

    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .unwrap();

    assert_eq!(
        fs.load(path!("/code/project1/src/lib.rs").as_ref())
            .await
            .unwrap(),
        "fn one() -> usize { 100 }"
    );
}

#[gpui::test]
async fn test_remote_root_rename(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;

    let (project, _) = init_test(&fs, cx, server_cx).await;

    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/project1", true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    fs.rename(
        &PathBuf::from("/code/project1"),
        &PathBuf::from("/code/project2"),
        Default::default(),
    )
    .await
    .unwrap();

    cx.run_until_parked();
    worktree.update(cx, |worktree, _| {
        assert_eq!(worktree.root_name(), "project2")
    })
}

#[gpui::test]
async fn test_remote_rename_entry(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;

    let (project, _) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/project1", true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    let entry = project
        .update(cx, |project, cx| {
            let worktree = worktree.read(cx);
            let entry = worktree.entry_for_path(rel_path("README.md")).unwrap();
            project.rename_entry(entry.id, (worktree.id(), rel_path("README.rst")).into(), cx)
        })
        .await
        .unwrap()
        .into_included()
        .unwrap();

    cx.run_until_parked();

    worktree.update(cx, |worktree, _| {
        assert_eq!(
            worktree.entry_for_path(rel_path("README.rst")).unwrap().id,
            entry.id
        )
    });
}

#[gpui::test]
async fn test_copy_file_into_remote_project(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let remote_fs = FakeFs::new(server_cx.executor());
    remote_fs
        .insert_tree(
            path!("/code"),
            json!({
                "project1": {
                    ".git": {},
                    "README.md": "# project 1",
                    "src": {
                        "main.rs": ""
                    }
                },
            }),
        )
        .await;

    let (project, _) = init_test(&remote_fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    let local_fs = project
        .read_with(cx, |project, _| project.fs().clone())
        .as_fake();
    local_fs
        .insert_tree(
            path!("/local-code"),
            json!({
                "dir1": {
                    "file1": "file 1 content",
                    "dir2": {
                        "file2": "file 2 content",
                        "dir3": {
                            "file3": ""
                        },
                        "dir4": {}
                    },
                    "dir5": {}
                },
                "file4": "file 4 content"
            }),
        )
        .await;

    worktree
        .update(cx, |worktree, cx| {
            worktree.copy_external_entries(
                rel_path("src").into(),
                vec![
                    Path::new(path!("/local-code/dir1/file1")).into(),
                    Path::new(path!("/local-code/dir1/dir2")).into(),
                ],
                local_fs.clone(),
                cx,
            )
        })
        .await
        .unwrap();

    assert_eq!(
        remote_fs.paths(true),
        vec![
            PathBuf::from(path!("/")),
            PathBuf::from(path!("/code")),
            PathBuf::from(path!("/code/project1")),
            PathBuf::from(path!("/code/project1/.git")),
            PathBuf::from(path!("/code/project1/README.md")),
            PathBuf::from(path!("/code/project1/src")),
            PathBuf::from(path!("/code/project1/src/dir2")),
            PathBuf::from(path!("/code/project1/src/file1")),
            PathBuf::from(path!("/code/project1/src/main.rs")),
            PathBuf::from(path!("/code/project1/src/dir2/dir3")),
            PathBuf::from(path!("/code/project1/src/dir2/dir4")),
            PathBuf::from(path!("/code/project1/src/dir2/file2")),
            PathBuf::from(path!("/code/project1/src/dir2/dir3/file3")),
        ]
    );
    assert_eq!(
        remote_fs
            .load(path!("/code/project1/src/file1").as_ref())
            .await
            .unwrap(),
        "file 1 content"
    );
    assert_eq!(
        remote_fs
            .load(path!("/code/project1/src/dir2/file2").as_ref())
            .await
            .unwrap(),
        "file 2 content"
    );
    assert_eq!(
        remote_fs
            .load(path!("/code/project1/src/dir2/dir3/file3").as_ref())
            .await
            .unwrap(),
        ""
    );
}

#[gpui::test]
async fn test_remote_root_repo_common_dir(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "main_repo": {
                ".git": {},
                "file.txt": "content",
            },
            "no_git": {
                "file.txt": "content",
            },
        }),
    )
    .await;

    // Create a linked worktree that points back to main_repo's .git.
    fs.add_linked_worktree_for_repo(
        Path::new("/code/main_repo/.git"),
        false,
        GitWorktree {
            path: PathBuf::from("/code/linked_worktree"),
            ref_name: Some("refs/heads/feature-branch".into()),
            sha: "abc123".into(),
            is_main: false,
            is_bare: false,
            is_prunable: false,
        },
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;

    // Main repo: root_repo_common_dir should be the .git directory itself.
    let (worktree_main, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/main_repo", true, cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();

    let common_dir = worktree_main.read_with(cx, |worktree, _| {
        worktree.snapshot().root_repo_common_dir().cloned()
    });
    assert_eq!(
        common_dir.as_deref(),
        Some(Path::new("/code/main_repo/.git")),
    );

    // Linked worktree: root_repo_common_dir should point to the main repo's .git.
    let (worktree_linked, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/linked_worktree", true, cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();

    let common_dir = worktree_linked.read_with(cx, |worktree, _| {
        worktree.snapshot().root_repo_common_dir().cloned()
    });
    assert_eq!(
        common_dir.as_deref(),
        Some(Path::new("/code/main_repo/.git")),
    );

    // No git repo: root_repo_common_dir should be None.
    let (worktree_no_git, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/no_git", true, cx)
        })
        .await
        .unwrap();
    cx.executor().run_until_parked();

    let common_dir = worktree_no_git.read_with(cx, |worktree, _| {
        worktree.snapshot().root_repo_common_dir().cloned()
    });
    assert_eq!(common_dir, None);
}

#[gpui::test]
async fn test_remote_archive_git_operations_are_supported(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/project",
        json!({
            ".git": {},
            "file.txt": "content",
        }),
    )
    .await;
    fs.set_branch_name(Path::new("/project/.git"), Some("main"));
    fs.set_head_for_repo(
        Path::new("/project/.git"),
        &[("file.txt", "content".into())],
        "head-sha",
    );

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(Path::new("/project"), true, cx)
        })
        .await
        .expect("should open remote worktree");
    cx.run_until_parked();

    let repository = project.read_with(cx, |project, cx| {
        project
            .active_repository(cx)
            .expect("remote project should have an active repository")
    });

    let head_sha = cx
        .update(|cx| repository.update(cx, |repository, _| repository.head_sha()))
        .await
        .expect("head_sha request should complete")
        .expect("head_sha should succeed")
        .expect("HEAD should exist");

    cx.run_until_parked();

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.update_ref("refs/zed-tests/archive-checkpoint".to_string(), head_sha)
        })
    })
    .await
    .expect("update_ref request should complete")
    .expect("update_ref should succeed for remote repository");

    cx.run_until_parked();

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.delete_ref("refs/zed-tests/archive-checkpoint".to_string())
        })
    })
    .await
    .expect("delete_ref request should complete")
    .expect("delete_ref should succeed for remote repository");

    cx.run_until_parked();

    cx.update(|cx| repository.update(cx, |repository, _| repository.repair_worktrees()))
        .await
        .expect("repair_worktrees request should complete")
        .expect("repair_worktrees should succeed for remote repository");

    cx.run_until_parked();

    let (staged_commit_sha, unstaged_commit_sha) = cx
        .update(|cx| repository.update(cx, |repository, _| repository.create_archive_checkpoint()))
        .await
        .expect("create_archive_checkpoint request should complete")
        .expect("create_archive_checkpoint should succeed for remote repository");

    cx.run_until_parked();

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.restore_archive_checkpoint(staged_commit_sha, unstaged_commit_sha)
        })
    })
    .await
    .expect("restore_archive_checkpoint request should complete")
    .expect("restore_archive_checkpoint should succeed for remote repository");
}

#[gpui::test]
async fn test_remote_git_diffs(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let text_2 = "
        fn one() -> usize {
            1
        }
    "
    .unindent();
    let text_1 = "
        fn one() -> usize {
            0
        }
    "
    .unindent();

    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        "/code",
        json!({
            "project1": {
                ".git": {},
                "src": {
                    "lib.rs": text_2
                },
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    fs.set_index_for_repo(
        Path::new("/code/project1/.git"),
        &[("src/lib.rs", text_1.clone())],
    );
    fs.set_head_for_repo(
        Path::new("/code/project1/.git"),
        &[("src/lib.rs", text_1.clone())],
        "deadbeef",
    );

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree("/code/project1", true, cx)
        })
        .await
        .unwrap();
    let worktree_id = cx.update(|cx| worktree.read(cx).id());
    cx.executor().run_until_parked();

    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();
    let diff = project
        .update(cx, |project, cx| {
            project.open_uncommitted_diff(buffer.clone(), cx)
        })
        .await
        .unwrap();

    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_1);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_1
        );
    });

    // stage the current buffer's contents
    fs.set_index_for_repo(
        Path::new("/code/project1/.git"),
        &[("src/lib.rs", text_2.clone())],
    );

    cx.executor().run_until_parked();
    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_1);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_2
        );
    });

    // commit the current buffer's contents
    fs.set_head_for_repo(
        Path::new("/code/project1/.git"),
        &[("src/lib.rs", text_2.clone())],
        "deadbeef",
    );

    cx.executor().run_until_parked();
    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_2);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_2
        );
    });
}

#[gpui::test]
async fn test_remote_git_diffs_when_recv_update_repository_delay(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        editor::init(cx);
    });

    use editor::Editor;
    use gpui::VisualContext;
    let text_2 = "
        fn one() -> usize {
            1
        }
    "
    .unindent();
    let text_1 = "
        fn one() -> usize {
            0
        }
    "
    .unindent();

    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                "src": {
                    "lib.rs": text_2
                },
                "README.md": "# project 1",
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    let worktree_id = cx.update(|cx| worktree.read(cx).id());
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();
    let buffer_id = cx.update(|cx| buffer.read(cx).remote_id());

    let cx = cx.add_empty_window();
    let editor = cx.new_window_entity(|window, cx| {
        Editor::for_buffer(buffer, Some(project.clone()), window, cx)
    });

    // Remote server will send proto::UpdateRepository after the instance of Editor create.
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
            },
        }),
    )
    .await;

    fs.set_index_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib.rs", text_1.clone())],
    );
    fs.set_head_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib.rs", text_1.clone())],
        "sha",
    );

    cx.executor().run_until_parked();
    let diff = editor
        .read_with(cx, |editor, cx| {
            editor
                .buffer()
                .read_with(cx, |buffer, _| buffer.diff_for(buffer_id))
        })
        .unwrap();

    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_1);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_1
        );
    });

    // stage the current buffer's contents
    fs.set_index_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib.rs", text_2.clone())],
    );

    cx.executor().run_until_parked();
    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_1);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_2
        );
    });

    // commit the current buffer's contents
    fs.set_head_for_repo(
        Path::new(path!("/code/project1/.git")),
        &[("src/lib.rs", text_2.clone())],
        "sha",
    );

    cx.executor().run_until_parked();
    diff.read_with(cx, |diff, cx| {
        assert_eq!(diff.base_text_string(cx).unwrap(), text_2);
        assert_eq!(
            diff.secondary_diff()
                .unwrap()
                .read(cx)
                .base_text_string(cx)
                .unwrap(),
            text_2
        );
    });
}

#[gpui::test]
async fn test_remote_rescan_worktree_picks_up_new_repository(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                "README.md": "# project 1",
            },
        }),
    )
    .await;

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    let repository_paths = |cx: &mut TestAppContext| {
        project.read_with(cx, |project, cx| {
            project
                .repositories(cx)
                .values()
                .map(|repository| repository.read(cx).work_directory_abs_path.to_path_buf())
                .collect::<Vec<_>>()
        })
    };

    // A repository cloned inside the folder without the server's watcher reporting it.
    fs.pause_events();
    fs.insert_tree(
        path!("/code/project1/new_repo"),
        json!({
            ".git": {},
            "src": {
                "main.rs": "fn main() {}",
            },
        }),
    )
    .await;
    fs.clear_buffered_events();
    fs.unpause_events_and_flush();
    cx.run_until_parked();
    worktree.read_with(cx, |worktree, _| {
        assert!(worktree.entry_for_path(rel_path("new_repo")).is_none());
    });
    assert!(repository_paths(cx).is_empty());

    project
        .update(cx, |project, cx| project.rescan_worktree(worktree_id, cx))
        .await
        .unwrap();
    worktree.read_with(cx, |worktree, _| {
        assert!(
            worktree
                .entry_for_path(rel_path("new_repo/src/main.rs"))
                .is_some(),
            "the rescan must be in the client's snapshot when the request resolves"
        );
    });

    cx.run_until_parked();
    assert_eq!(
        repository_paths(cx),
        vec![PathBuf::from(path!("/code/project1/new_repo"))]
    );
}

#[gpui::test]
async fn test_remote_disconnect_drops_the_rescan_in_flight(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(path!("/code"), json!({ "project1": { "a.txt": "a" } }))
        .await;
    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());

    // Not driven: stands for a rescan whose snapshot will never arrive.
    let _stuck_rescan = project.update(cx, |project, cx| project.rescan_worktree(worktree_id, cx));
    assert!(project.read_with(cx, |project, _| {
        project.has_worktree_rescan_in_flight(worktree_id)
    }));

    let client = project.read_with(cx, |project, _| project.remote_client().unwrap());
    client.update(cx, |client, cx| client.force_server_not_running(cx));

    // Checked before anything has run, so nothing but the disconnect can have removed the entry.
    assert!(
        !project.read_with(cx, |project, _| project
            .has_worktree_rescan_in_flight(worktree_id)),
        "a later reload must not join a rescan that can no longer finish"
    );

    // The disconnect tears the transport down, so a rescan started now cannot finish either:
    // "the later reload settles" cannot be asserted, with or without the fix.
    let _later_reload = project.update(cx, |project, cx| project.rescan_worktree(worktree_id, cx));
    assert!(
        project.read_with(cx, |project, _| project
            .has_worktree_rescan_in_flight(worktree_id)),
        "the later reload starts a rescan of its own"
    );
}

#[gpui::test]
async fn test_remote_rescan_unknown_worktree_errors(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(path!("/code"), json!({ "project1": { "a.txt": "a" } }))
        .await;
    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });
    let response = client.request(proto::RescanWorktree {
        project_id: proto::REMOTE_SERVER_PROJECT_ID,
        worktree_id: 999_999,
    });
    let response = cx.spawn(async move |_| response.await);
    cx.run_until_parked();
    let error = response.await.unwrap_err();
    assert!(
        format!("{error:#}").contains("no worktree with id"),
        "unexpected error: {error:#}"
    );
}

#[gpui::test]
async fn test_remote_repository_snapshot_lists_branches(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    fs.insert_branches(
        Path::new(path!("/code/project1/.git")),
        &["main", "dev", "feature-1"],
    );

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());
    let listed_branches = |cx: &mut TestAppContext| {
        repository.read_with(cx, |repository, _| {
            repository
                .snapshot()
                .branch_list
                .iter()
                .map(|branch| branch.name().to_string())
                .collect::<HashSet<_>>()
        })
    };
    let expected = ["main", "dev", "feature-1"]
        .map(ToString::to_string)
        .into_iter()
        .collect::<HashSet<_>>();
    assert_eq!(listed_branches(cx), expected);

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.create_branch("created-on-the-server".to_string(), None)
        })
    })
    .await
    .unwrap()
    .unwrap();
    cx.run_until_parked();

    assert!(
        listed_branches(cx).contains("created-on-the-server"),
        "a branch created through the connection should reach the client's list"
    );
}

#[gpui::test]
async fn test_remote_git_branches(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;

    let (project, headless_project) = init_test(&fs, cx, server_cx).await;
    let branches = ["main", "dev", "feature-1"];
    let branches_set = branches
        .iter()
        .map(ToString::to_string)
        .collect::<HashSet<_>>();
    fs.insert_branches(Path::new(path!("/code/project1/.git")), &branches);

    let (_worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    // Give the worktree a bit of time to index the file system
    cx.run_until_parked();

    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    let remote_branches = repository
        .update(cx, |repository, _| repository.branches())
        .await
        .unwrap()
        .unwrap();

    let new_branch = branches[2];

    let remote_branches = remote_branches
        .into_iter()
        .map(|branch| branch.name().to_string())
        .collect::<HashSet<_>>();

    assert_eq!(&remote_branches, &branches_set);

    cx.update(|cx| {
        repository.update(cx, |repository, _cx| {
            repository.change_branch(new_branch.to_string())
        })
    })
    .await
    .unwrap()
    .unwrap();

    cx.run_until_parked();

    let server_branch = server_cx.update(|cx| {
        headless_project.update(cx, |headless_project, cx| {
            headless_project.git_store.update(cx, |git_store, cx| {
                git_store
                    .repositories()
                    .values()
                    .next()
                    .unwrap()
                    .read(cx)
                    .branch
                    .as_ref()
                    .unwrap()
                    .clone()
            })
        })
    });

    assert_eq!(server_branch.name(), branches[2]);

    // Also try creating a new branch
    cx.update(|cx| {
        repository.update(cx, |repo, _cx| {
            repo.create_branch("totally-new-branch".to_string(), None)
        })
    })
    .await
    .unwrap()
    .unwrap();

    cx.update(|cx| {
        repository.update(cx, |repo, _cx| {
            repo.change_branch("totally-new-branch".to_string())
        })
    })
    .await
    .unwrap()
    .unwrap();

    cx.run_until_parked();

    let server_branch = server_cx.update(|cx| {
        headless_project.update(cx, |headless_project, cx| {
            headless_project.git_store.update(cx, |git_store, cx| {
                git_store
                    .repositories()
                    .values()
                    .next()
                    .unwrap()
                    .read(cx)
                    .branch
                    .as_ref()
                    .unwrap()
                    .clone()
            })
        })
    });

    assert_eq!(server_branch.name(), "totally-new-branch");
}

/// A fork's pull request is fetched by refspec on the server, and the branch
/// made from it starts at the fetched commit rather than at HEAD.
#[gpui::test]
async fn test_remote_git_push_settings_are_the_hosts(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(path!("/code/project1"), json!({ ".git": {} }))
        .await;
    let settings = git::repository::PushSettings {
        remote: Some("fork".to_string()),
        urls: vec!["git@github.com:me/repo.git".to_string()],
        push_ref: Some("refs/remotes/fork/fix".to_string()),
    };
    fs.with_git_state(Path::new(path!("/code/project1/.git")), false, |state| {
        state.push_settings = settings.clone();
    })
    .unwrap();
    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());
    let read = repository
        .update(cx, |repository, _| {
            repository.push_settings("fix".to_string(), "origin".to_string())
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read, settings);
}

#[gpui::test]
async fn test_remote_git_fetches_a_refspec_and_branches_from_a_base(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    fs.set_remote_for_repo(dot_git, "upstream", "https://github.com/octo/repo.git");
    fs.insert_branches(dot_git, &["main"]);
    fs.with_git_state(dot_git, false, |state| {
        state
            .remote_refs
            .entry("upstream".to_string())
            .or_default()
            .insert("refs/pull/7/head".to_string(), "f0rk".to_string());
    })
    .unwrap();

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    let fetch_options = git::repository::FetchOptions::Refspec {
        remote: git::repository::Remote {
            name: "upstream".into(),
        },
        source: "refs/pull/7/head".into(),
        destination: "refs/remotes/upstream/pull/7/head".into(),
    };
    let askpass = cx.update(|cx| askpass::AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}));
    cx.update(|cx| {
        repository.update(cx, |repository, cx| {
            repository.fetch(fetch_options, askpass, cx)
        })
    })
    .await
    .unwrap()
    .unwrap();
    let fetched = fs
        .with_git_state(dot_git, false, |state| {
            state.refs.get("refs/remotes/upstream/pull/7/head").cloned()
        })
        .unwrap();
    assert_eq!(fetched.as_deref(), Some("f0rk"));

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.create_branch(
                "pr-7".to_string(),
                Some("refs/remotes/upstream/pull/7/head".to_string()),
            )
        })
    })
    .await
    .unwrap()
    .unwrap();
    let branch_head = fs
        .with_git_state(dot_git, false, |state| {
            state.refs.get("refs/heads/pr-7").cloned()
        })
        .unwrap();
    assert_eq!(
        branch_head.as_deref(),
        Some("f0rk"),
        "the base must reach the server"
    );
    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.create_tracking_branch(
                "pr-9".to_string(),
                "refs/remotes/upstream/pull/7/head".to_string(),
            )
        })
    })
    .await
    .unwrap()
    .unwrap();
    let tracked = fs
        .with_git_state(dot_git, false, |state| {
            ["pr-7", "pr-9"].map(|branch| state.upstreams.get(branch).map(|(name, _)| name.clone()))
        })
        .unwrap();
    assert_eq!(
        tracked,
        [None, Some("refs/remotes/upstream/pull/7/head".to_string())],
        "only the branch asked to track its base does"
    );
    let shown = cx
        .update(|cx| {
            repository.update(cx, |repository, _| {
                repository.show("refs/heads/pr-7".to_string())
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        shown.sha.as_ref(),
        "f0rk",
        "the checkout reads the new branch's commit back over the wire"
    );
}

/// What an older server does with a base it does not know about: it makes
/// the branch from HEAD. Read back, the branch's commit tells that apart
/// from the fetched one. A base that names nothing is refused, as git does.
#[gpui::test]
async fn test_remote_git_branch_made_without_its_base_starts_at_head(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    fs.insert_branches(dot_git, &["main"]);
    fs.with_git_state(dot_git, false, |state| {
        state.refs.insert("HEAD".to_string(), "h3ad".to_string());
    })
    .unwrap();

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.create_branch("pr-7".to_string(), None)
        })
    })
    .await
    .unwrap()
    .unwrap();
    let shown = cx
        .update(|cx| {
            repository.update(cx, |repository, _| {
                repository.show("refs/heads/pr-7".to_string())
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.sha.as_ref(), "h3ad");

    let unknown_base = cx
        .update(|cx| {
            repository.update(cx, |repository, _| {
                repository.create_branch(
                    "pr-8".to_string(),
                    Some("refs/remotes/upstream/pull/8/head".to_string()),
                )
            })
        })
        .await
        .unwrap();
    assert!(
        unknown_base.is_err(),
        "a base that names nothing is refused"
    );
    let made = fs
        .with_git_state(dot_git, false, |state| state.branches.contains("pr-8"))
        .unwrap();
    assert!(!made);
}

/// A remote name is chosen by the peer: one that git would read as an
/// option is refused on the server before git runs.
#[gpui::test]
async fn test_remote_git_fetch_refuses_a_remote_name_that_reads_as_an_option(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    let hostile = "--upload-pack=touch /tmp/pwned";
    fs.set_remote_for_repo(dot_git, hostile, "https://github.com/octo/repo.git");

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    let fetch_options = git::repository::FetchOptions::Remote(git::repository::Remote {
        name: hostile.into(),
    });
    let askpass = cx.update(|cx| askpass::AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}));
    let result = cx
        .update(|cx| {
            repository.update(cx, |repository, cx| {
                repository.fetch(fetch_options, askpass, cx)
            })
        })
        .await
        .unwrap();
    let error = result.expect_err("the server refuses the remote name");
    assert!(
        format!("{error:#}").contains("unsafe remote name"),
        "{error:#}"
    );
}

/// A peer may fetch a pull request into its own ref and nowhere else: not
/// over `refs/remotes/<remote>/HEAD` or a branch the host tracks.
#[gpui::test]
async fn test_remote_git_fetch_refuses_to_repoint_a_tracking_ref(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    fs.set_remote_for_repo(dot_git, "upstream", "https://github.com/octo/repo.git");
    fs.with_git_state(dot_git, false, |state| {
        state
            .remote_refs
            .entry("upstream".to_string())
            .or_default()
            .insert("refs/pull/7/head".to_string(), "f0rk".to_string());
    })
    .unwrap();

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    for destination in [
        "refs/remotes/upstream/HEAD",
        "refs/remotes/upstream/main",
        "refs/remotes/upstream/pull/8/head",
    ] {
        let fetch_options = git::repository::FetchOptions::Refspec {
            remote: git::repository::Remote {
                name: "upstream".into(),
            },
            source: "refs/pull/7/head".into(),
            destination: destination.into(),
        };
        let askpass =
            cx.update(|cx| askpass::AskPassDelegate::new(&mut cx.to_async(), |_, _, _| {}));
        let result = cx
            .update(|cx| {
                repository.update(cx, |repository, cx| {
                    repository.fetch(fetch_options, askpass, cx)
                })
            })
            .await
            .unwrap();
        assert!(result.is_err(), "{destination} must be refused");
        let written = fs
            .with_git_state(dot_git, false, |state| state.refs.get(destination).cloned())
            .unwrap();
        assert_eq!(written, None, "{destination} was written");
    }
}

/// `switch -c` checks the new branch out, and git will not delete a branch
/// that is checked out: what the pull request checkout's cleanup relies on,
/// through the same requests a remote project sends.
#[gpui::test]
async fn test_remote_git_created_branch_is_checked_out_until_switched_away(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "README.md": "# project 1",
            },
        }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    fs.insert_branches(dot_git, &["main"]);
    fs.set_branch_name(dot_git, Some("main"));

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());
    let current = |fs: &FakeFs| {
        fs.with_git_state(dot_git, false, |state| state.current_branch_name.clone())
            .unwrap()
    };

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.create_branch("pr-7".to_string(), None)
        })
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(current(&fs).as_deref(), Some("pr-7"));

    let refused = cx
        .update(|cx| {
            repository.update(cx, |repository, _| {
                repository.delete_branch(false, "pr-7".to_string())
            })
        })
        .await
        .unwrap();
    assert!(refused.is_err(), "a checked-out branch is not deleted");

    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.change_branch("main".to_string())
        })
    })
    .await
    .unwrap()
    .unwrap();
    cx.update(|cx| {
        repository.update(cx, |repository, _| {
            repository.delete_branch(false, "pr-7".to_string())
        })
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(current(&fs).as_deref(), Some("main"));
    let branches = fs
        .with_git_state(dot_git, false, |state| state.branches.clone())
        .unwrap();
    assert!(!branches.contains("pr-7"), "{branches:?}");
}

#[gpui::test]
async fn test_remote_git_cherry_pick_is_paused_and_aborted_on_the_host(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    use git::repository::{GitOperation, OperationOutcome, OperationStep, repo_path};
    use project::git_store::CommitAction;

    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({ "project1": { ".git": {}, "README.md": "# project 1" } }),
    )
    .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    fs.with_git_state(dot_git, false, |state| {
        state.simulated_operation_conflicts = vec![repo_path("README.md")];
    })
    .unwrap();

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());
    let commit = git::Oid::from_bytes(&[7; 20]).unwrap();

    let outcome = repository
        .update(cx, |repository, _| {
            repository.apply_commit(CommitAction::CherryPick, commit)
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(outcome, OperationOutcome::StoppedOnConflicts);
    cx.run_until_parked();
    assert_eq!(
        repository.read_with(cx, |repository, _| repository.operation),
        Some(GitOperation::CherryPick),
        "the client is told what the host is in the middle of"
    );

    let refused = repository
        .update(cx, |repository, _| {
            repository.step_operation(GitOperation::Merge, OperationStep::Abort)
        })
        .await
        .unwrap();
    let message = format!("{:#}", refused.unwrap_err());
    assert!(
        message.contains("no longer in the middle of a merge"),
        "{message}"
    );

    repository
        .update(cx, |repository, _| {
            repository.step_operation(GitOperation::CherryPick, OperationStep::Abort)
        })
        .await
        .unwrap()
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        repository.read_with(cx, |repository, _| repository.operation),
        None
    );
    let commands = fs
        .with_git_state(dot_git, false, |state| state.operation_commands.clone())
        .unwrap();
    assert_eq!(
        commands,
        [
            format!("cherry-pick {commit}"),
            "cherry-pick --abort".to_string()
        ]
    );
}

#[gpui::test]
async fn test_remote_git_asks_the_host_what_would_be_lost(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(path!("/code/project1"), json!({ ".git": {} }))
        .await;
    let dot_git = Path::new(path!("/code/project1/.git"));
    let worktree = PathBuf::from(path!("/code/tree"));
    fs.with_git_state(dot_git, false, |state| {
        state.current_branch_name = None;
        state.commits_left_behind = 3;
        state.worktree_removal_refusals.insert(
            worktree.clone(),
            "cannot remove a locked working tree;".into(),
        );
    })
    .unwrap();
    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    let commit = git::Oid::from_bytes(&[7; 20]).unwrap();
    let left_behind = repository
        .update(cx, |repository, _| repository.commits_left_behind(commit))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(left_behind, Some(3));
    let commands = fs
        .with_git_state(dot_git, false, |state| state.operation_commands.clone())
        .unwrap();
    assert!(commands.is_empty(), "only asked: {commands:?}");

    let check = |path: PathBuf, cx: &mut TestAppContext| {
        repository.update(cx, |repository, _| repository.check_worktree_removal(path))
    };
    let refusal = check(worktree.clone(), cx).await.unwrap().unwrap();
    assert_eq!(
        refusal.as_deref(),
        Some("cannot remove a locked working tree;")
    );
    let other = PathBuf::from(path!("/code/other"));
    assert_eq!(check(other, cx).await.unwrap().unwrap(), None);

    fs.with_git_state(dot_git, false, |state| {
        state.simulated_removal_check_error = Some("git is gone".into());
    })
    .unwrap();
    let failed = check(worktree, cx).await.unwrap();
    assert!(format!("{:#}", failed.unwrap_err()).contains("git is gone"));
}

#[gpui::test]
async fn test_remote_git_checkpoints(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                ".git": {},
                "file.txt": "original content",
            },
        }),
    )
    .await;

    let (project, _headless) = init_test(&fs, cx, server_cx).await;

    let (_worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();

    let repository = project.update(cx, |project, cx| project.active_repository(cx).unwrap());

    // 1. Create a checkpoint of the original state
    let checkpoint_1 = repository
        .update(cx, |repository, _| repository.checkpoint())
        .await
        .unwrap()
        .unwrap();

    // 2. Modify a file on the server-side fs
    fs.write(
        Path::new(path!("/code/project1/file.txt")),
        b"modified content",
    )
    .await
    .unwrap();

    // 3. Create a second checkpoint with the modified state
    let checkpoint_2 = repository
        .update(cx, |repository, _| repository.checkpoint())
        .await
        .unwrap()
        .unwrap();

    // 4. compare_checkpoints: same checkpoint with itself => equal
    let equal = repository
        .update(cx, |repository, _| {
            repository.compare_checkpoints(checkpoint_1.clone(), checkpoint_1.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(equal, "a checkpoint compared with itself should be equal");

    // 5. compare_checkpoints: different states => not equal
    let equal = repository
        .update(cx, |repository, _| {
            repository.compare_checkpoints(checkpoint_1.clone(), checkpoint_2.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !equal,
        "checkpoints of different states should not be equal"
    );

    // 6. diff_checkpoints: same checkpoint => empty diff
    let diff = repository
        .update(cx, |repository, _| {
            repository.diff_checkpoints(checkpoint_1.clone(), checkpoint_1.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        diff.is_empty(),
        "diff of identical checkpoints should be empty"
    );

    // 7. diff_checkpoints: different checkpoints => non-empty diff mentioning the changed file
    let diff = repository
        .update(cx, |repository, _| {
            repository.diff_checkpoints(checkpoint_1.clone(), checkpoint_2.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(
        !diff.is_empty(),
        "diff of different checkpoints should be non-empty"
    );
    assert!(
        diff.contains("file.txt"),
        "diff should mention the changed file"
    );
    assert!(
        diff.contains("original content"),
        "diff should contain removed content"
    );
    assert!(
        diff.contains("modified content"),
        "diff should contain added content"
    );

    // 8. restore_checkpoint: restore to original state
    repository
        .update(cx, |repository, _| {
            repository.restore_checkpoint(checkpoint_1.clone())
        })
        .await
        .unwrap()
        .unwrap();
    cx.run_until_parked();

    // 9. Create a checkpoint after restore
    let checkpoint_3 = repository
        .update(cx, |repository, _| repository.checkpoint())
        .await
        .unwrap()
        .unwrap();

    // 10. compare_checkpoints: restored state matches original
    let equal = repository
        .update(cx, |repository, _| {
            repository.compare_checkpoints(checkpoint_1.clone(), checkpoint_3.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(equal, "restored state should match original checkpoint");

    // 11. diff_checkpoints: restored state vs original => empty diff
    let diff = repository
        .update(cx, |repository, _| {
            repository.diff_checkpoints(checkpoint_1.clone(), checkpoint_3.clone())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(diff.is_empty(), "diff after restore should be empty");
}

/// Whether the store currently exposes an agent under this id.
///
/// Membership rather than the whole set: `external_agents()` also carries the
/// `BUILTIN_AGENTS` this fork registers, and on the headless path they appear only once
/// settings have been refreshed, so the exact set is not stable at a fixed point in the
/// test. What the test is actually about is a `agent_servers` entry from server settings
/// becoming visible, and that is what this checks.
fn has_external_agent(project: &Entity<Project>, cx: &mut TestAppContext, id: &str) -> bool {
    project.update(cx, |project, cx| {
        project
            .agent_server_store()
            .read(cx)
            .external_agents()
            .any(|name| name.to_string() == id)
    })
}

#[gpui::test]
async fn test_remote_external_agent_server(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(path!("/project"), json!({})).await;

    let (project, _headless_project) = init_test(&fs, cx, server_cx).await;
    project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/project"), true, cx)
        })
        .await
        .unwrap();
    assert!(
        !has_external_agent(&project, cx, "foo"),
        "\"foo\" should not exist before the server settings declare it"
    );
    server_cx.update_global::<SettingsStore, _>(|settings_store, cx| {
        settings_store
            .set_server_settings(
                &json!({
                    "agent_servers": {
                        "foo": {
                            "type": "custom",
                            "command": "foo-cli",
                            "args": ["--flag"],
                            "env": {
                                "VAR": "val"
                            }
                        }
                    }
                })
                .to_string(),
                cx,
            )
            .unwrap();
    });
    server_cx.run_until_parked();
    cx.run_until_parked();
    assert!(
        has_external_agent(&project, cx, "foo"),
        "\"foo\" should be visible once the server settings declare it"
    );
    let command = project
        .update(cx, |project, cx| {
            project.agent_server_store().update(cx, |store, cx| {
                store
                    .get_external_agent(&"foo".into())
                    .unwrap()
                    .get_command(
                        vec![],
                        HashMap::from_iter([("OTHER_VAR".into(), "other-val".into())]),
                        &mut cx.to_async(),
                    )
            })
        })
        .await
        .unwrap();
    assert_eq!(
        command,
        AgentServerCommand {
            path: "foo-cli".into(),
            args: vec!["--flag".into()],
            env: Some(HashMap::from_iter([
                ("NO_BROWSER".into(), "1".into()),
                ("VAR".into(), "val".into()),
                ("OTHER_VAR".into(), "other-val".into())
            ]))
        }
    );
}

// Phase 3 of the multi-project-window-switching plan: LSP hibernate/wake,
// FR7 (remote/SSH in scope). Hibernate/wake themselves just reuse the
// existing `StopLanguageServers`/`RestartLanguageServers` proto round
// trip (see `LspStore::hibernate`/`wake` in `crates/project/src/lsp_store.rs`),
// already exercised indirectly by other tests in this file. What's
// specific to this phase, and only testable with a real host+client pair
// like this one, is the problem FR7 calls out: the *host* clears its own
// diagnostics for real when asked to stop all servers, and pushes a
// zeroed `UpdateDiagnosticSummary` down to the client -- which would
// otherwise wipe out the stale-but-informative summary the client is
// deliberately keeping while hibernated.
#[gpui::test]
async fn test_hibernate_ignores_stale_zero_diagnostic_summary_from_host(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(
        path!("/code"),
        json!({
            "project1": {
                "src": {
                    "lib.rs": "fn one() -> usize { 1 }"
                }
            },
        }),
    )
    .await;

    let (project, headless) = init_test(&fs, cx, server_cx).await;

    // Without an explicit binary path, the real rust-analyzer adapter
    // fails before the fake-server substitution below ever gets a chance
    // to run ("no language server download dir defined") -- matching
    // `test_remote_cancel_language_server_work`'s setup exactly.
    fs.insert_tree(
        path!("/code/project1/.zode"),
        json!({
            "settings.json": r#"
          {
            "languages": {"Rust":{"language_servers":["rust-analyzer"]}},
            "lsp": {
              "rust-analyzer": {
                "binary": {
                  "path": "~/.cargo/bin/rust-analyzer"
                }
              }
            }
          }"#
        }),
    )
    .await;

    cx.update_entity(&project, |project, _| {
        project.languages().register_test_language(LanguageConfig {
            name: "Rust".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["rs".into()],
                ..Default::default()
            },
            ..Default::default()
        });
        project.languages().register_fake_lsp_adapter(
            "Rust",
            FakeLspAdapter {
                name: "rust-analyzer",
                ..Default::default()
            },
        )
    });

    let mut fake_lsp_rx = server_cx.update(|cx| {
        headless.read(cx).languages.register_fake_lsp_server(
            LanguageServerName("rust-analyzer".into()),
            Default::default(),
            None,
        )
    });

    cx.run_until_parked();

    let worktree_id = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(path!("/code/project1"), true, cx)
        })
        .await
        .unwrap()
        .0
        .read_with(cx, |worktree, _| worktree.id());

    cx.run_until_parked();

    let (_buffer, _handle) = project
        .update(cx, |project, cx| {
            project.open_buffer_with_lsp((worktree_id, rel_path("src/lib.rs")), cx)
        })
        .await
        .unwrap();

    cx.run_until_parked();

    let fake_lsp = fake_lsp_rx.next().await.unwrap();
    fake_lsp.notify::<lsp::notification::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
        uri: lsp::Uri::from_file_path(path!("/code/project1/src/lib.rs")).unwrap(),
        version: None,
        diagnostics: vec![lsp::Diagnostic {
            range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
            severity: Some(lsp::DiagnosticSeverity::ERROR),
            message: "remote error".to_string(),
            ..Default::default()
        }],
    });
    cx.run_until_parked();

    project.read_with(cx, |project, cx| {
        assert_eq!(
            project.diagnostic_summary(false, cx),
            DiagnosticSummary {
                error_count: 1,
                warning_count: 0,
            },
            "the summary should have propagated down from the host before hibernating"
        );
    });

    // Hibernate the client project. `LspStore::hibernate`'s remote branch
    // sends `proto::StopLanguageServers { all: true }` to the host, which
    // the host handles via its own *ordinary* `handle_stop_language_servers`
    // -> `stop_all_language_servers` path -- the same one a normal
    // restart uses, unaware of hibernation, so it genuinely clears its
    // diagnostics and pushes a zeroed `UpdateDiagnosticSummary` down to
    // the client exactly as FR7 describes.
    project.update(cx, |project, cx| {
        project.set_activity(ProjectActivity::Warm, cx);
        project.set_activity(ProjectActivity::Hibernated, cx);
    });
    cx.run_until_parked();

    project.read_with(cx, |project, cx| {
        assert_eq!(
            project.activity(),
            ProjectActivity::Hibernated,
            "nothing here should have blocked hibernation"
        );
        assert_eq!(
            project.diagnostic_summary(false, cx),
            DiagnosticSummary {
                error_count: 1,
                warning_count: 0,
            },
            "FR7: the host's real, hibernate-triggered zeroed UpdateDiagnosticSummary must be \
             dropped by the client while Hibernated, or the preserved summary (the whole point \
             of FR1) would be wiped out by an incoming message instead of local code"
        );
        // M-A: the preserved summary above is also real staleness data --
        // `has_stale_diagnostics`/`is_diagnostic_summary_stale` must
        // report it for a remote project too (via `RemoteLspStore::stale_paths`),
        // not just keep the count correct while never surfacing it in
        // the UI (project_panel dimming, the diagnostics re-indexing
        // banner).
        let stale_path: ProjectPath = (worktree_id, rel_path("src/lib.rs")).into();
        assert!(
            project.has_stale_diagnostics(cx),
            "M-A: a remote project's stale summary must be reported as stale, not just kept \
             correct in count"
        );
        assert!(
            project.is_diagnostic_summary_stale(&stale_path, cx),
            "M-A: the specific stale path must be reported as stale too"
        );
    });

    // M2: the guard above is scoped to `Hibernated`, not permanent --
    // once woken, a genuine update from the host must actually apply
    // again, replacing the stale summary rather than adding to it
    // (FR4's remote counterpart, `RemoteLspStore::stale_paths`).
    project.update(cx, |project, cx| {
        project.set_activity(ProjectActivity::Active, cx);
    });
    cx.run_until_parked();

    project.read_with(cx, |project, _| {
        assert_eq!(project.activity(), ProjectActivity::Active);
    });

    // Waking sends `proto::RestartLanguageServers` to the host, which
    // restarts the fake rust-analyzer -- a fresh instance shows up here.
    let fake_lsp = fake_lsp_rx.next().await.unwrap();
    fake_lsp.notify::<lsp::notification::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
        uri: lsp::Uri::from_file_path(path!("/code/project1/src/lib.rs")).unwrap(),
        version: None,
        diagnostics: vec![lsp::Diagnostic {
            range: lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 1)),
            severity: Some(lsp::DiagnosticSeverity::WARNING),
            message: "fresh warning after wake".to_string(),
            ..Default::default()
        }],
    });
    cx.run_until_parked();

    project.read_with(cx, |project, cx| {
        assert_eq!(
            project.diagnostic_summary(false, cx),
            DiagnosticSummary {
                error_count: 0,
                warning_count: 1,
            },
            "M2: once Active again, a genuine update from the host must actually apply and \
             replace the stale summary, not coexist with it under the old server id -- the \
             hibernated guard must not outlive Hibernated itself"
        );
        // M-A, other half: once the fresh update has replaced it, the
        // path must stop reading as stale too.
        assert!(
            !project.has_stale_diagnostics(cx),
            "M-A: staleness must clear once a fresh update replaces it"
        );
    });
}

pub async fn init_test(
    server_fs: &Arc<impl Fs + 'static>,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, Entity<HeadlessProject>) {
    init_test_routing_terminals(server_fs, false, cx, server_cx).await
}

/// Like [`init_test`], with the connection saying whether its terminals are
/// processes of the server (as over the relay) or of a local command.
async fn init_test_routing_terminals(
    server_fs: &Arc<impl Fs + 'static>,
    terminals_over_rpc: bool,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, Entity<HeadlessProject>) {
    init_test_with_connection(
        server_fs,
        |opts, cx| {
            if terminals_over_rpc {
                RemoteClient::route_mock_terminals_over_rpc(opts, cx);
            }
        },
        cx,
        server_cx,
    )
    .await
}

/// Like [`init_test`], with `configure` shaping the mock connection before the
/// client connects over it.
async fn init_test_with_connection(
    server_fs: &Arc<impl Fs + 'static>,
    configure: impl FnOnce(&remote::RemoteConnectionOptions, &mut TestAppContext),
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (Entity<Project>, Entity<HeadlessProject>) {
    let server_fs = server_fs.clone();
    cx.update(|cx| {
        release_channel::init(semver::Version::new(0, 0, 0), cx);
    });
    server_cx.update(|cx| {
        release_channel::init(semver::Version::new(0, 0, 0), cx);
    });
    init_logger();

    let (opts, ssh_server_client, _) = RemoteClient::fake_server(cx, server_cx);
    configure(&opts, cx);
    let http_client = Arc::new(BlockedHttpClient);
    let node_runtime = NodeRuntime::unavailable();
    let languages = Arc::new(LanguageRegistry::new(cx.executor()));
    let proxy = Arc::new(ExtensionHostProxy::new());
    server_cx.update(HeadlessProject::init);
    let headless = server_cx.new(|cx| {
        HeadlessProject::new(
            crate::HeadlessAppState {
                session: ssh_server_client,
                fs: server_fs.clone(),
                http_client,
                node_runtime,
                languages,
                extension_host_proxy: proxy,
                startup_time: std::time::Instant::now(),
            },
            false,
            cx,
        )
    });

    let ssh = RemoteClient::connect_mock(opts, cx).await;
    let project = build_project(ssh, cx);
    project
        .update(cx, {
            let headless = headless.clone();
            |_, cx| cx.on_release(|_, _| drop(headless))
        })
        .detach();
    (project, headless)
}

fn init_logger() {
    zlog::init_test();
}

fn build_project(ssh: Entity<RemoteClient>, cx: &mut TestAppContext) -> Entity<Project> {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
        }
    });

    let client = cx.update(|cx| {
        Client::new(
            Arc::new(FakeSystemClock::new()),
            FakeHttpClient::with_404_response(),
            cx,
        )
    });

    let node = NodeRuntime::unavailable();
    let user_store = cx.new(|cx| UserStore::new(client.clone(), cx));
    let languages = Arc::new(LanguageRegistry::test(cx.executor()));
    let fs = FakeFs::new(cx.executor());

    cx.update(|cx| {
        Project::init(&client, cx);
    });

    cx.update(|cx| Project::remote(ssh, client, node, user_store, languages, fs, false, cx))
}

#[cfg(unix)]
mod terminals {
    use super::*;
    use crate::MAX_TERMINALS_PER_CLIENT;
    use gpui::{TestAppContext, px};
    use project::Project;
    use rpc::proto;
    use std::time::{Duration, Instant};
    use task::{HideStrategy, SpawnInTerminal};
    use terminal::{Terminal, TerminalBounds};

    fn shell_task(script: &str) -> SpawnInTerminal {
        SpawnInTerminal {
            command: Some("/bin/sh".into()),
            args: vec!["-c".into(), script.into()],
            hide: HideStrategy::Never,
            ..SpawnInTerminal::default()
        }
    }

    /// Held first, so it is dropped last: it waits for every terminal process
    /// the test started to be gone, which is when the test is really over.
    struct Drained(TestAppContext, TestAppContext);

    impl Drop for Drained {
        fn drop(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                self.0.update(|_| {});
                self.1.update(|_| {});
                self.0.run_until_parked();
                self.1.run_until_parked();
                if crate::headless_terminals::LIVE_WATCHERS
                    .load(std::sync::atomic::Ordering::SeqCst)
                    == 0
                    || Instant::now() >= deadline
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    async fn setup(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) -> (Drained, Entity<Project>, Entity<HeadlessProject>) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/code"), json!({})).await;
        // The process output arrives from a real thread, which the test
        // scheduler cannot see coming.
        cx.executor().allow_parking();
        let drained = Drained(cx.clone(), server_cx.clone());
        let (project, headless) = init_test_routing_terminals(&fs, true, cx, server_cx).await;
        (drained, project, headless)
    }

    /// Lets the two sides run until `done` holds. Real time passes between
    /// turns because the child process is a real one.
    fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn screen(terminal: &Entity<Terminal>, cx: &TestAppContext) -> String {
        terminal.read_with(cx, |terminal, _| terminal.get_content())
    }

    #[gpui::test]
    async fn test_a_task_over_the_connection_streams_output_takes_input_and_exits(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task(
                        "printf 'hello\\nworld\\n'; read line; printf \"got-$line\\n\"; exit 3",
                    ),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");

        wait_until(cx, "the first output", |cx| {
            screen(&terminal, cx).contains("world")
        });
        let content = screen(&terminal, cx);
        assert!(content.contains("hello"), "{content}");

        terminal.update(cx, |terminal, _| terminal.input(b"abc\n".to_vec()));
        wait_until(cx, "the echo of the input", |cx| {
            screen(&terminal, cx).contains("got-abc")
        });

        let status = terminal
            .update(cx, |terminal, cx| terminal.wait_for_completed_task(cx))
            .await;
        assert_eq!(status.and_then(|status| status.code()), Some(3));
    }

    /// A remote project's terminals carry its footprint marker, so the server
    /// can find them: on the host they descend from nothing the server owns.
    #[gpui::test]
    async fn test_a_remote_terminal_carries_the_footprint_marker(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let marker = project.read_with(cx, |project, _| project.footprint_marker().to_string());
        assert!(!marker.is_empty());
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task(&format!(
                        "printf 'marker=%s\\n' \"${}\"",
                        process_footprint::MARKER_VARIABLE
                    )),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");
        wait_until(cx, "the marker", |cx| {
            screen(&terminal, cx).contains(&format!("marker={marker}"))
        });
    }

    /// Not a test: the process `test_a_remote_terminal_is_measured_by_the_server`
    /// runs in its terminal. This test binary rather than `sleep`, because
    /// macOS hides the environment of the binaries it ships and kills a copy
    /// of one started from a shell.
    #[test]
    #[ignore]
    fn idle_in_a_remote_terminal() {
        std::thread::sleep(Duration::from_secs(30));
    }

    /// The whole path: a process in a remote terminal is measured by the
    /// server and its cost reaches the client.
    #[gpui::test]
    async fn test_a_remote_terminal_is_measured_by_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let test_binary = std::env::current_exe().expect("the test binary has a path");
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task(&format!(
                        "printf 'started\\n'; exec '{}' --ignored --exact \
                         remote_editing_tests::terminals::idle_in_a_remote_terminal",
                        test_binary.display()
                    )),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");
        wait_until(cx, "the terminal to start", |cx| {
            screen(&terminal, cx).contains("started")
        });

        // The process may still be between fork and exec, showing its shell's
        // environment, so it is asked again -- past the server's discovery
        // cadence each time, so the server looks again -- until it is found.
        let deadline = Instant::now() + Duration::from_secs(20);
        let footprint = loop {
            let request = project
                .read_with(cx, |project, cx| project.request_remote_footprint(cx))
                .expect("a remote project asks its server");
            let footprint = request.await.expect("the server answers");
            if footprint.memory_bytes.is_some() || Instant::now() >= deadline {
                break footprint;
            }
            server_cx.executor().advance_clock(Duration::from_secs(31));
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            footprint.memory_bytes.is_some_and(|bytes| bytes > 0),
            "{footprint:?}"
        );
    }

    #[gpui::test]
    async fn test_a_shell_over_the_connection_runs_commands(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_shell(Some(std::env::temp_dir()), cx)
            })
            .await
            .expect("the server starts the shell");
        terminal.update(cx, |terminal, _| {
            terminal.input(b"echo shell-says-$((6*7))\n".to_vec())
        });
        wait_until(cx, "the shell's answer", |cx| {
            screen(&terminal, cx).contains("shell-says-42")
        });
    }

    #[gpui::test]
    async fn test_a_new_size_reaches_the_process(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task("stty size; read go; stty size; read stop"),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");
        wait_until(cx, "the first size", |cx| {
            !screen(&terminal, cx).trim().is_empty()
        });

        let window = cx.add_empty_window();
        window.update(|window, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.set_size(TerminalBounds::new(
                    px(10.),
                    px(5.),
                    gpui::bounds(gpui::Point::default(), gpui::size(px(500.), px(200.))),
                ));
                terminal.sync(window, cx);
            });
        });
        terminal.update(cx, |terminal, _| terminal.input(b"\n".to_vec()));
        wait_until(cx, "the second size", |cx| {
            screen(&terminal, cx).contains("20 100")
        });
    }

    #[gpui::test]
    async fn test_at_most_sixteen_terminals_may_be_open(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, headless) = setup(cx, server_cx).await;
        let mut open = Vec::new();
        for _ in 0..MAX_TERMINALS_PER_CLIENT {
            open.push(
                project
                    .update(cx, |project, cx| {
                        project.create_terminal_task(shell_task("sleep 60"), cx)
                    })
                    .await
                    .expect("within the limit"),
            );
        }
        let refused = project
            .update(cx, |project, cx| {
                project.create_terminal_task(shell_task("sleep 60"), cx)
            })
            .await;
        let error = refused.err().expect("the seventeenth is refused");
        assert!(
            format!("{error:#}").contains("too many terminals"),
            "{error:#}"
        );

        // Closing one makes room again.
        open.pop();
        // A dropped entity is released when effects next flush.
        cx.update(|_| {});
        wait_until(cx, "the server to free the place", |_| {
            headless.read_with(server_cx, |headless, _| headless.running_terminal_count())
                < MAX_TERMINALS_PER_CLIENT
        });
        project
            .update(cx, |project, cx| {
                project.create_terminal_task(shell_task("sleep 60"), cx)
            })
            .await
            .expect("a place was freed");
    }

    /// A process that ignores the hang-up outlives its terminal's closing by
    /// the grace period, with its watcher and event loop; opening and closing in
    /// a loop must not get past the cap meanwhile.
    #[gpui::test]
    async fn test_a_terminal_that_is_closing_still_counts_toward_the_limit(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, headless) = setup(cx, server_cx).await;
        // Each says when it is ignoring the hang-up: closing one that has not
        // got that far yet would end it at once.
        let ready_files: Vec<_> = (0..=MAX_TERMINALS_PER_CLIENT)
            .map(|index| scratch_file(&format!("stubborn-{index}")))
            .collect();
        let stubborn = |index: usize| {
            shell_task(&format!(
                "trap '' HUP; touch {}; exec sleep 60",
                ready_files[index].display()
            ))
        };
        let mut open = Vec::new();
        for index in 0..MAX_TERMINALS_PER_CLIENT {
            open.push(
                project
                    .update(cx, |project, cx| {
                        project.create_terminal_task(stubborn(index), cx)
                    })
                    .await
                    .expect("within the limit"),
            );
        }
        wait_until(cx, "every process to ignore the hang-up", |_| {
            ready_files[..MAX_TERMINALS_PER_CLIENT]
                .iter()
                .all(|file| file.exists())
        });

        open.pop();
        cx.update(|_| {});
        wait_until(cx, "the server to take the terminal away", |_| {
            headless.read_with(server_cx, |headless, _| headless.live_terminal_count())
                < MAX_TERMINALS_PER_CLIENT
        });
        let refused = project
            .update(cx, |project, cx| {
                project.create_terminal_task(stubborn(MAX_TERMINALS_PER_CLIENT), cx)
            })
            .await;
        let error = refused.err().expect("its process has not gone yet");
        assert!(
            format!("{error:#}").contains("too many terminals"),
            "{error:#}"
        );

        wait_until(cx, "the closed terminal's process to be collected", |_| {
            headless.read_with(server_cx, |headless, _| headless.running_terminal_count())
                < MAX_TERMINALS_PER_CLIENT
        });
        project
            .update(cx, |project, cx| {
                project.create_terminal_task(stubborn(MAX_TERMINALS_PER_CLIENT), cx)
            })
            .await
            .expect("a place was freed");
        for file in &ready_files {
            std::fs::remove_file(file).ok();
        }
    }

    #[gpui::test]
    async fn test_closing_a_terminal_ends_its_process(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let pid_file = std::env::temp_dir().join(format!(
            "zode-terminal-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ));
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task(&format!("echo $$ > {}; exec sleep 60", pid_file.display())),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");
        let mut pid = None;
        wait_until(cx, "the process to report its id", |_| {
            pid = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok());
            pid.is_some()
        });
        let pid = pid.expect("a process id");
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        assert!(alive());

        drop(terminal);
        cx.update(|_| {});
        wait_until(cx, "the process to end", |_| !alive());
        std::fs::remove_file(&pid_file).ok();
    }

    fn scratch_file(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "zode-terminal-test-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos())
        ))
    }

    #[gpui::test]
    async fn test_a_peer_cannot_make_the_server_build_a_terminal_of_any_size(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, _headless) = setup(cx, server_cx).await;
        let size_file = scratch_file("size");
        let client = project.read_with(cx, |project, cx| {
            project
                .remote_client()
                .expect("a remote project")
                .read(cx)
                .proto_client()
        });
        client
            .request(proto::CreateTerminal {
                project_id: rpc::proto::REMOTE_SERVER_PROJECT_ID,
                terminal_id: 1000,
                program: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    format!("stty size > {}; sleep 60", size_file.display()),
                ],
                env: Default::default(),
                cwd: None,
                columns: u32::MAX,
                rows: u32::MAX,
            })
            .await
            .expect("the server starts the terminal");
        let mut size = String::new();
        wait_until(cx, "the process to report its size", |_| {
            size = std::fs::read_to_string(&size_file).unwrap_or_default();
            size.ends_with('\n')
        });
        assert_eq!(size.trim(), "1000 1000");
        client
            .request(proto::CloseTerminal {
                project_id: rpc::proto::REMOTE_SERVER_PROJECT_ID,
                terminal_id: 1000,
            })
            .await
            .expect("closed");
        std::fs::remove_file(&size_file).ok();
    }

    #[gpui::test]
    async fn test_a_process_that_ignores_the_hang_up_is_killed_when_the_server_stops(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let (_drained, project, headless) = setup(cx, server_cx).await;
        let pid_file = scratch_file("ignores-hup");
        let terminal = project
            .update(cx, |project, cx| {
                project.create_terminal_task(
                    shell_task(&format!(
                        "trap '' HUP; echo $$ > {}; while :; do sleep 1; done",
                        pid_file.display()
                    )),
                    cx,
                )
            })
            .await
            .expect("the server starts the terminal");
        let mut pid = None;
        wait_until(cx, "the process to report its id", |_| {
            pid = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok());
            pid.is_some()
        });
        let pid = pid.expect("a process id");
        // SAFETY: signal 0 only asks whether the process exists.
        let alive = || unsafe { libc::kill(pid, 0) } == 0;
        assert!(alive());

        let reaped = headless.update(server_cx, |headless, _| headless.close_all_terminals());
        assert_eq!(reaped.len(), 1);
        wait_until(cx, "the process to be killed and collected", |_| {
            reaped
                .iter()
                .all(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
        });
        assert!(!alive(), "the process outlived the shutdown");
        drop(terminal);
        std::fs::remove_file(&pid_file).ok();
    }
}

/// Agent CLIs are looked up and probed on the host the project lives on, with
/// that host's environment, and the answers ride back over the connection.
#[cfg(unix)]
mod agent_cli {
    use super::*;
    use futures::FutureExt as _;
    use project::agent_bypass::BypassCheck;
    use project::agent_server_store::{
        AgentBinary, AgentId, AgentServerStore, CLAUDE_CODE_AGENT_ID, builtin_agent,
    };
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::Duration;
    use util::paths::PathStyle;

    /// A real directory on the server's `PATH`. `which` and the `--help`
    /// probe both stat and run real files, which `FakeFs` cannot provide.
    fn server_bin_dir(script: Option<&str>) -> util::test::TempTree {
        let tree = match script {
            Some(script) => util::test::TempTree::new(json!({ "claude": script })),
            None => util::test::TempTree::new(json!({})),
        };
        if script.is_some() {
            std::fs::set_permissions(
                tree.path().join("claude"),
                std::fs::Permissions::from_mode(0o755),
            )
            .expect("the fake CLI is executable");
        }
        tree
    }

    const OFFERS_THE_FLAG: &str =
        "#!/bin/sh\nprintf '  --dangerously-skip-permissions  Skip prompts\\n'\n";

    fn server_store(
        headless: &Entity<HeadlessProject>,
        server_cx: &mut TestAppContext,
    ) -> Entity<AgentServerStore> {
        headless.read_with(server_cx, |headless, _| headless.agent_server_store.clone())
    }

    fn client_store(
        project: &Entity<Project>,
        cx: &mut TestAppContext,
    ) -> Entity<AgentServerStore> {
        project.read_with(cx, |project, _| project.agent_server_store().clone())
    }

    fn point_server_path_at(
        headless: &Entity<HeadlessProject>,
        directory: &Path,
        server_cx: &mut TestAppContext,
    ) {
        server_store(headless, server_cx).update(server_cx, |store, _| {
            store.set_search_path_for_test(Some(directory.to_string_lossy().into_owned()))
        });
    }

    async fn resolve_claude(
        project: &Entity<Project>,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<AgentBinary> {
        client_store(project, cx)
            .update(cx, |store, cx| {
                store.resolve_agent_binary(&AgentId::new(CLAUDE_CODE_AGENT_ID), cx)
            })
            .await
    }

    fn start_probe(
        project: &Entity<Project>,
        binary: PathBuf,
        cx: &mut TestAppContext,
    ) -> gpui::Task<BypassCheck> {
        client_store(project, cx).update(cx, |store, cx| {
            store.verify_bypass_flag(&AgentId::new(CLAUDE_CODE_AGENT_ID), binary, cx)
        })
    }

    async fn probe_claude(
        project: &Entity<Project>,
        binary: PathBuf,
        cx: &mut TestAppContext,
    ) -> BypassCheck {
        start_probe(project, binary, cx).await
    }

    #[gpui::test]
    async fn test_remote_locate_agent_cli(cx: &mut TestAppContext, server_cx: &mut TestAppContext) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let bin = server_bin_dir(Some("#!/bin/sh\n"));
        point_server_path_at(&headless, bin.path(), server_cx);

        let binary = resolve_claude(&project, cx)
            .await
            .expect("a remote project can locate its agent CLI");

        assert_eq!(
            binary,
            AgentBinary::Found(bin.path().join("claude")),
            "the CLI is the one on the server's PATH"
        );
    }

    /// Run with the remote reporting the path style this machine does not
    /// have, so an install line taken from the host would be the wrong one.
    #[gpui::test]
    async fn test_remote_missing_agent_cli_offers_the_remotes_installer(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let remote_style = match PathStyle::local() {
            PathStyle::Posix => PathStyle::Windows,
            PathStyle::Windows => PathStyle::Posix,
        };
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test_with_connection(
            &fs,
            |opts, cx| {
                if let remote::RemoteConnectionOptions::Mock(mock) = opts {
                    cx.update(|cx| {
                        cx.default_global::<remote::MockConnectionRegistry>()
                            .set_path_style(mock, remote_style)
                    });
                }
            },
            cx,
            server_cx,
        )
        .await;
        let empty = server_bin_dir(None);
        point_server_path_at(&headless, empty.path(), server_cx);

        let binary = resolve_claude(&project, cx)
            .await
            .expect("a missing CLI is an answer, not an error");

        let AgentBinary::Missing(missing) = binary else {
            panic!("nothing on the server's PATH must read as missing, got {binary:?}");
        };
        let claude = builtin_agent(CLAUDE_CODE_AGENT_ID).expect("claude is a builtin");
        assert_eq!(
            missing.install_command,
            claude.install_command_for(remote_style)
        );
    }

    /// The CLI runs on the server, in a directory of its own rather than the
    /// project, and its answer comes back to the client.
    #[gpui::test]
    async fn test_remote_agent_print_runs_on_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        server_cx.executor().allow_parking();
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let bin = server_bin_dir(Some(
            "#!/bin/sh\nprintf 'from %s: ' \"$(basename \"$PWD\")\"; cat\n",
        ));
        point_server_path_at(&headless, bin.path(), server_cx);

        let answer = client_store(&project, cx)
            .update(cx, |store, cx| {
                store.run_agent_print(
                    &AgentId::new(CLAUDE_CODE_AGENT_ID),
                    None,
                    "Fix the login bug".into(),
                    cx,
                )
            })
            .await
            .expect("the server runs its CLI and answers");

        let (place, prompt) = answer
            .strip_prefix("from ")
            .and_then(|rest| rest.split_once(": "))
            .expect("the fake CLI's shape");
        assert_eq!(prompt, "Fix the login bug");
        assert!(
            place.starts_with(agent_sessions::EDITOR_DIRECTORY_PREFIX),
            "an empty directory of its own, which Agent History knows to leave out: {place}"
        );
    }

    /// Stopping on the client stops the CLI on the server too, child processes
    /// included, rather than leaving it to run out its time there.
    #[gpui::test]
    async fn test_stopping_a_remote_agent_print_kills_it_on_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        server_cx.executor().allow_parking();
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let pid_dir = tempfile::tempdir().expect("a temporary directory");
        let pid_file = pid_dir.path().join("pid");
        let bin = server_bin_dir(Some(&format!(
            "#!/bin/sh\nsleep 30 & echo $! > '{}'; wait\n",
            pid_file.display()
        )));
        point_server_path_at(&headless, bin.path(), server_cx);

        let run = client_store(&project, cx).update(cx, |store, cx| {
            store.run_agent_print(&AgentId::new(CLAUDE_CODE_AGENT_ID), None, "x".into(), cx)
        });
        // Stepped by hand: `run_until_parked` would wait for the CLI to end.
        let step = |cx: &mut TestAppContext, server_cx: &mut TestAppContext| {
            while cx.executor().tick() || server_cx.executor().tick() {}
        };
        for _ in 0..500 {
            if pid_file.exists() {
                break;
            }
            step(cx, server_cx);
            std::thread::sleep(Duration::from_millis(10));
        }
        let pid = std::fs::read_to_string(&pid_file).expect("the CLI started on the server");
        let pid = pid.trim().to_string();

        drop(run);
        #[allow(
            clippy::disallowed_methods,
            reason = "a test waiting on `kill -0`, which returns at once"
        )]
        fn is_alive(pid: &str) -> bool {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        }
        let mut gone = false;
        for _ in 0..500 {
            step(cx, server_cx);
            if !is_alive(&pid) {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(gone, "the CLI's child (pid {pid}) outlived the Stop");
        step(cx, server_cx);
        assert_eq!(
            server_store(&headless, server_cx)
                .read_with(server_cx, |store, _| { store.print_runs_in_progress() }),
            0,
            "the server forgets a stopped run"
        );
    }

    #[gpui::test]
    async fn test_remote_agent_print_without_the_cli_says_how_to_install_it(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let empty = server_bin_dir(None);
        point_server_path_at(&headless, empty.path(), server_cx);

        let error = client_store(&project, cx)
            .update(cx, |store, cx| {
                store.run_agent_print(&AgentId::new(CLAUDE_CODE_AGENT_ID), None, "x".into(), cx)
            })
            .await
            .expect_err("no CLI, no answer");

        let claude = builtin_agent(CLAUDE_CODE_AGENT_ID).expect("claude is a builtin");
        assert!(
            format!("{error:#}").contains(claude.install_command_for(PathStyle::local())),
            "{error:#}"
        );
    }

    #[gpui::test]
    async fn test_remote_probe_runs_on_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        // The probe's output arrives from a real process.
        cx.executor().allow_parking();
        server_cx.executor().allow_parking();
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;

        let offers = server_bin_dir(Some(OFFERS_THE_FLAG));
        point_server_path_at(&headless, offers.path(), server_cx);
        let binary = offers.path().join("claude");
        let check = probe_claude(&project, binary.clone(), cx).await;
        assert_eq!(check, BypassCheck::Present);
        // Client and server share a disk here, so only the caches tell which
        // side ran `--help`: a remote path names nothing on the client.
        assert_eq!(
            client_store(&project, cx)
                .read_with(cx, |store, _| store.cached_bypass_flag_for_test(&binary)),
            None,
            "the client must not have probed the binary itself"
        );
        assert_eq!(
            server_store(&headless, server_cx).read_with(server_cx, |store, _| store
                .cached_bypass_flag_for_test(&binary)),
            Some(true),
            "the server ran the probe and keeps the answer"
        );

        let renamed = server_bin_dir(Some(
            "#!/bin/sh\nprintf '  --some-other-flag  Something else\\n'\n",
        ));
        point_server_path_at(&headless, renamed.path(), server_cx);
        let binary = renamed.path().join("claude");
        let check = probe_claude(&project, binary.clone(), cx).await;
        assert_eq!(
            check,
            BypassCheck::Absent {
                flag: "--dangerously-skip-permissions",
                binary,
            }
        );
    }

    /// The server probes the CLI it finds itself. A request naming another
    /// program -- even another `claude` -- is refused, not run.
    #[gpui::test]
    async fn test_remote_probe_ignores_a_binary_the_server_did_not_find(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        server_cx.executor().allow_parking();
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let on_path = server_bin_dir(Some(OFFERS_THE_FLAG));
        point_server_path_at(&headless, on_path.path(), server_cx);
        let elsewhere = server_bin_dir(Some(OFFERS_THE_FLAG));

        for requested in [elsewhere.path().join("claude"), PathBuf::from("/bin/sh")] {
            let check = probe_claude(&project, requested.clone(), cx).await;
            assert!(
                matches!(check, BypassCheck::Unprobed { .. }),
                "`{}` is not the CLI the server found, got {check:?}",
                requested.display()
            );
            assert_eq!(
                server_store(&headless, server_cx).read_with(server_cx, |store, _| store
                    .cached_bypass_flag_for_test(&requested)),
                None,
                "`{}` must not have been run",
                requested.display()
            );
        }
    }

    /// A server session that knows these requests but has no handler for them
    /// answers "no handler registered". That answer is named as an out-of-date
    /// server. A server built before the requests existed cannot even decode
    /// them, and never answers: see the timeout test below.
    #[gpui::test]
    async fn test_server_without_agent_handlers_is_named_out_of_date(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        init_logger();
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        // Only the heartbeat the connection itself needs.
        let server_keepalive = server_cx.new(|_| ());
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::Ping>, _| async { Ok(rpc::proto::Ack {}) },
        );
        drop(connect_guard);
        let remote = RemoteClient::connect_mock(opts, cx).await;
        let project = build_project(remote, cx);

        let error = resolve_claude(&project, cx)
            .await
            .expect_err("a server without the handler cannot locate the CLI");
        assert_eq!(
            error.to_string(),
            "the remote server does not support agent terminals yet; reconnect to update it"
        );

        let check = probe_claude(&project, PathBuf::from("/usr/bin/claude"), cx).await;
        assert_eq!(
            check,
            BypassCheck::Unprobed {
                reason:
                    "the remote server does not support agent terminals yet; reconnect to update it"
                        .into()
            },
            "a server without the handler fails the probe closed"
        );
    }

    /// What a server built before these requests existed does with them:
    /// nothing at all. The client has to give up on its own.
    #[gpui::test]
    async fn test_client_gives_up_on_a_server_that_never_answers(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        init_logger();
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let server_keepalive = server_cx.new(|_| ());
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::Ping>, _| async { Ok(rpc::proto::Ack {}) },
        );
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::LocateAgentCli>, _| {
                futures::future::pending::<anyhow::Result<rpc::proto::LocateAgentCliResponse>>()
            },
        );
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::ProbeAgentBypassFlag>, _| {
                futures::future::pending::<
                    anyhow::Result<rpc::proto::ProbeAgentBypassFlagResponse>,
                >()
            },
        );
        drop(connect_guard);
        let remote = RemoteClient::connect_mock(opts, cx).await;
        let project = build_project(remote, cx);

        let mut locate = client_store(&project, cx).update(cx, |store, cx| {
            store.resolve_agent_binary(&AgentId::new(CLAUDE_CODE_AGENT_ID), cx)
        });
        let mut probe = start_probe(&project, PathBuf::from("/usr/bin/claude"), cx);
        cx.run_until_parked();
        assert!(
            (&mut locate).now_or_never().is_none() && (&mut probe).now_or_never().is_none(),
            "the server must not have answered, or this test proves nothing"
        );

        cx.executor().advance_clock(Duration::from_secs(31));
        cx.run_until_parked();

        let Some(located) = (&mut locate).now_or_never() else {
            panic!("the client must stop waiting for a server that never answers");
        };
        let error = located.expect_err("no answer is not a CLI");
        assert!(
            error.to_string().contains("did not answer"),
            "got {error:#}"
        );
        let Some(check) = (&mut probe).now_or_never() else {
            panic!("the probe must stop waiting too");
        };
        assert!(
            matches!(&check, BypassCheck::Unprobed { reason } if reason.contains("did not answer")),
            "got {check:?}"
        );
    }
}

/// A remote project's agent sessions are the remote host's: listed, checked
/// and deleted there, with nothing on this machine read or trashed for them.
///
/// Unix only: the server's stores are real files (the providers read with
/// `std::fs`) mirrored into the server's `FakeFs` at the same absolute paths,
/// and those are temp-dir paths of the machine running the test.
#[cfg(unix)]
mod agent_sessions_on_remote {
    use super::*;
    use agent_sessions::{AgentKind, ClaudeProvider, SessionProvider};
    use project::agent_session_host::{
        AgentSessionHost, REMOTE_LIST_TIMEOUT, REMOTE_SESSIONS_OUT_OF_DATE, RemoteSessionHost,
    };

    const SERVER_SESSION: &str = "00000000-0000-4000-8000-0000000000c1";

    /// A Claude store with one transcript that ran in `/project`, laid out
    /// the way the CLI writes it.
    fn server_claude_store() -> util::test::TempTree {
        util::test::TempTree::new(json!({
            "-project": {
                format!("{SERVER_SESSION}.jsonl"): concat!(
                    r#"{"type":"user","message":{"role":"user","content":"hello from the server"},"cwd":"/project"}"#,
                    "\n",
                    r#"{"type":"ai-title","aiTitle":"Server session"}"#,
                    "\n"
                ),
            }
        }))
    }

    fn give_the_server(
        headless: &Entity<HeadlessProject>,
        store: &Path,
        server_cx: &mut TestAppContext,
    ) {
        let service = headless.read_with(server_cx, |headless, _| headless.agent_sessions.clone());
        service.update(server_cx, |service, _| {
            service.set_providers_for_test(vec![
                Arc::new(ClaudeProvider::new(store.to_path_buf())) as Arc<dyn SessionProvider>
            ])
        });
    }

    fn remote_host(project: &Entity<Project>, cx: &mut TestAppContext) -> RemoteSessionHost {
        match project.read_with(cx, |project, cx| project.agent_session_host(cx)) {
            Some(AgentSessionHost::Remote(remote)) => remote,
            Some(AgentSessionHost::Local(_)) => {
                panic!("a remote project's sessions must be remote")
            }
            None => panic!("a remote project has a session host"),
        }
    }

    #[gpui::test]
    async fn test_remote_history_lists_the_servers_sessions(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let store = server_claude_store();
        give_the_server(&headless, store.path(), server_cx);

        let host = remote_host(&project, cx);
        let listing = cx.update(|cx| host.list(cx)).await;
        cx.run_until_parked();

        let listed: Vec<(String, String)> = listing
            .as_ref()
            .map(|listing| {
                listing
                    .sessions
                    .iter()
                    .map(|session| {
                        (
                            session.id.to_string(),
                            session.cwd.to_string_lossy().into_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            listed,
            vec![(SERVER_SESSION.to_string(), "/project".to_string())],
            "the server's own store, and only it, is listed: {listing:?}"
        );
    }

    #[gpui::test]
    async fn test_remote_history_delete_trashes_on_the_server_only(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let store = server_claude_store();
        let transcript = store
            .path()
            .join("-project")
            .join(format!("{SERVER_SESSION}.jsonl"));
        fs.insert_tree(
            store.path().join("-project"),
            json!({ format!("{SERVER_SESSION}.jsonl"): "" }),
        )
        .await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        give_the_server(&headless, store.path(), server_cx);
        let client_fs = project.read_with(cx, |project, _| project.fs().as_fake());
        // The same path on this machine, so a delete that ran here would have
        // something to take.
        client_fs
            .insert_tree(
                store.path().join("-project"),
                json!({ format!("{SERVER_SESSION}.jsonl"): "" }),
            )
            .await;

        let host = remote_host(&project, cx);
        let outcome = cx
            .update(|cx| host.delete(AgentKind::Claude, SERVER_SESSION, cx))
            .await;
        cx.run_until_parked();

        assert_eq!(
            outcome.ok(),
            Some(agent_sessions::wire::WireDeleteOutcome::Gone)
        );
        let server_trashed: Vec<String> = fs
            .trash_entries()
            .into_iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect();
        assert!(
            server_trashed.contains(&format!("{SERVER_SESSION}.jsonl")),
            "the transcript went to the server's trash, got {server_trashed:?}"
        );
        assert!(!fs.is_file(&transcript).await);
        assert_eq!(
            client_fs.trash_entries().len(),
            0,
            "nothing on this machine may be trashed for a remote project"
        );
        assert!(client_fs.is_file(&transcript).await);
    }

    #[gpui::test]
    async fn test_remote_history_checks_directories_on_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({ "src": {} }))
            .await;
        let (project, _headless) = init_test(&fs, cx, server_cx).await;

        let host = remote_host(&project, cx);
        let exists = cx
            .update(|cx| {
                host.directories_exist(
                    vec![
                        PathBuf::from("/project/src"),
                        PathBuf::from("/nowhere"),
                        PathBuf::from("relative"),
                    ],
                    cx,
                )
            })
            .await;

        assert_eq!(exists.ok(), Some(vec![true, false, false]));
    }

    /// A tab of a remote project asks the server for its session, so one the
    /// server holds is resumed under its own id in the directory it ran in --
    /// whatever this machine's own stores hold, which here is nothing.
    #[gpui::test]
    async fn test_remote_tab_resumes_the_session_the_server_holds(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let store = server_claude_store();
        give_the_server(&headless, store.path(), server_cx);
        let client_home = util::test::TempTree::new(json!({}));
        let client_store = ClaudeProvider::new(client_home.path().to_path_buf());
        assert_eq!(
            client_store.find(SERVER_SESSION).ok().flatten(),
            None,
            "this machine holds no copy of the session"
        );

        let host = AgentSessionHost::Remote(remote_host(&project, cx));
        let found = cx
            .update(|cx| host.find_pinned(AgentKind::Claude, SERVER_SESSION, None, cx))
            .await;
        cx.run_until_parked();

        let session = match found {
            Ok(Some(session)) => session,
            other => panic!("the server's session must be found, got {other:?}"),
        };
        let command = client_store
            .resume_command(&session, agent_sessions::Fork::Continue)
            .expect("Claude resumes what its store holds");
        assert_eq!(
            command.args,
            vec!["--resume".to_string(), SERVER_SESSION.to_string()]
        );
        assert_eq!(command.cwd.to_string_lossy(), "/project");
    }

    /// A fork reads its source from the server, which is the only place the
    /// source is.
    #[gpui::test]
    async fn test_remote_fork_branches_off_a_session_only_the_server_holds(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let store = server_claude_store();
        give_the_server(&headless, store.path(), server_cx);
        let host = AgentSessionHost::Remote(remote_host(&project, cx));
        let listed = cx
            .update(|cx| host.list(cx))
            .await
            .map(|listing| listing.sessions)
            .unwrap_or_default();
        let source = listed
            .into_iter()
            .next()
            .expect("the server lists its session");

        let found = cx
            .update(|cx| {
                host.find_pinned(AgentKind::Claude, SERVER_SESSION, Some(source.clone()), cx)
            })
            .await;
        cx.run_until_parked();

        let session = match found {
            Ok(Some(session)) => session,
            other => panic!("a fork's source on the server must be found, got {other:?}"),
        };
        let command = ClaudeProvider::new(PathBuf::from("/unused"))
            .resume_command(&session, agent_sessions::Fork::New)
            .expect("Claude forks");
        assert_eq!(
            command.args,
            vec![
                "--resume".to_string(),
                SERVER_SESSION.to_string(),
                "--fork-session".to_string()
            ]
        );
    }

    /// A tab pinned to one copy of a session that the server now finds
    /// somewhere else keeps its copy only while that copy's transcript is on
    /// the server. The same file on this machine says nothing about it.
    #[gpui::test]
    async fn test_remote_pinned_copy_is_checked_on_the_server_not_here(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({})).await;
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let store = server_claude_store();
        give_the_server(&headless, store.path(), server_cx);
        let pinned_log = PathBuf::from("/elsewhere/-project-copy/pinned.jsonl");
        let pinned = agent_sessions::SessionSummary {
            id: SERVER_SESSION.into(),
            agent: AgentKind::Claude,
            title: "Pinned copy".to_string(),
            preview: String::new(),
            preview_speaker: None,
            cwd: PathBuf::from("/project/copy"),
            branch: None,
            model: None,
            updated_at: std::time::SystemTime::UNIX_EPOCH,
            log_path: Some(pinned_log.clone()),
            log_bytes: 0,
        };
        let client_fs = project.read_with(cx, |project, _| project.fs().as_fake());
        client_fs
            .insert_tree("/elsewhere/-project-copy", json!({ "pinned.jsonl": "" }))
            .await;
        let host = AgentSessionHost::Remote(remote_host(&project, cx));

        let while_gone = cx
            .update(|cx| {
                host.find_pinned(AgentKind::Claude, SERVER_SESSION, Some(pinned.clone()), cx)
            })
            .await;
        cx.run_until_parked();
        assert_eq!(
            while_gone.ok(),
            Some(None),
            "a pinned copy whose transcript is gone from the server is gone"
        );

        fs.insert_tree("/elsewhere/-project-copy", json!({ "pinned.jsonl": "" }))
            .await;
        let while_there = cx
            .update(|cx| {
                host.find_pinned(AgentKind::Claude, SERVER_SESSION, Some(pinned.clone()), cx)
            })
            .await;
        cx.run_until_parked();
        assert_eq!(while_there.ok(), Some(Some(pinned)));
    }

    #[gpui::test]
    async fn test_remote_paths_are_checked_on_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree(path!("/project"), json!({ "s.jsonl": "", "src": {} }))
            .await;
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let host = remote_host(&project, cx);
        let paths = vec![
            PathBuf::from("/project/s.jsonl"),
            PathBuf::from("/project/src"),
            PathBuf::from("/nowhere.jsonl"),
            PathBuf::from("relative.jsonl"),
        ];

        let files = cx
            .update(|cx| {
                host.paths_exist(paths.clone(), agent_sessions::wire::WirePathKind::File, cx)
            })
            .await;
        let directories = cx
            .update(|cx| host.paths_exist(paths, agent_sessions::wire::WirePathKind::Directory, cx))
            .await;

        assert_eq!(files.ok(), Some(vec![true, false, false, false]));
        assert_eq!(directories.ok(), Some(vec![false, true, false, false]));
    }

    /// A server that predates a request knows its envelope but not its op, and
    /// says so. That is the same out-of-date server as one with no handler.
    #[gpui::test]
    async fn test_remote_names_an_out_of_date_server_for_an_op_it_cannot_read(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        init_logger();
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let server_keepalive = server_cx.new(|_| ());
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::Ping>, _| async { Ok(rpc::proto::Ack {}) },
        );
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::AgentSessionRequest>, _| async {
                Err::<rpc::proto::AgentSessionResponse, _>(
                    anyhow::anyhow!("unknown variant `paths_exist`")
                        .context("a session request this server cannot read"),
                )
            },
        );
        drop(connect_guard);
        let remote = RemoteClient::connect_mock(opts, cx).await;
        let project = build_project(remote, cx);

        let host = remote_host(&project, cx);
        let exists = cx
            .update(|cx| {
                host.paths_exist(
                    vec![PathBuf::from("/project/s.jsonl")],
                    agent_sessions::wire::WirePathKind::File,
                    cx,
                )
            })
            .await;

        assert_eq!(
            exists.map_err(|error| error.to_string()).err().as_deref(),
            Some(REMOTE_SESSIONS_OUT_OF_DATE)
        );
    }

    /// A server that knows the request but has no handler for it answers at
    /// once, and the history names the fix rather than showing an error.
    #[gpui::test]
    async fn test_remote_history_names_an_out_of_date_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        init_logger();
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let server_keepalive = server_cx.new(|_| ());
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::Ping>, _| async { Ok(rpc::proto::Ack {}) },
        );
        drop(connect_guard);
        let remote = RemoteClient::connect_mock(opts, cx).await;
        let project = build_project(remote, cx);

        let host = remote_host(&project, cx);
        let listing = cx.update(|cx| host.list(cx)).await;

        assert_eq!(
            listing.map_err(|error| error.to_string()).err().as_deref(),
            Some(REMOTE_SESSIONS_OUT_OF_DATE)
        );
    }

    /// A server too old to know the request drops it without a word. The
    /// deadline ends the wait, and what the history then shows -- the store
    /// keeps a failed listing's error as the empty list's text -- says what to
    /// try without claiming the server is old.
    #[gpui::test]
    async fn test_remote_history_names_a_server_that_never_answers(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        server_cx.update(|cx| release_channel::init(semver::Version::new(0, 0, 0), cx));
        init_logger();
        let (opts, server_session, connect_guard) = RemoteClient::fake_server(cx, server_cx);
        let server_keepalive = server_cx.new(|_| ());
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::Ping>, _| async { Ok(rpc::proto::Ack {}) },
        );
        server_session.add_request_handler(
            server_keepalive.downgrade(),
            |_, _: rpc::TypedEnvelope<rpc::proto::AgentSessionRequest>, _| {
                futures::future::pending::<anyhow::Result<rpc::proto::AgentSessionResponse>>()
            },
        );
        drop(connect_guard);
        let remote = RemoteClient::connect_mock(opts, cx).await;
        let project = build_project(remote, cx);

        let host = remote_host(&project, cx);
        let listing = cx.update(|cx| host.list(cx));
        cx.run_until_parked();
        cx.executor().advance_clock(REMOTE_LIST_TIMEOUT);
        cx.run_until_parked();

        assert_eq!(
            listing
                .await
                .map_err(|error| error.to_string())
                .err()
                .as_deref(),
            Some(
                "the remote server did not answer within 60s; if it is older than this app, \
                 reconnect, then refresh"
            )
        );
    }
}

/// A real directory standing in for a checkout on the remote host. The
/// server's private-file handlers read and write with `std::fs`, so the
/// worktree is opened over a fake filesystem at the same path while the files
/// themselves are real.
struct PrivateFileSandbox(PathBuf);

impl PrivateFileSandbox {
    fn new(name: &str) -> Self {
        let directory =
            std::env::temp_dir().join(format!("zode-remote-private-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&directory).ok();
        std::fs::create_dir_all(directory.join("project")).expect("a sandbox");
        std::fs::create_dir_all(directory.join("outside")).expect("a sandbox");
        Self(directory)
    }

    fn project(&self) -> PathBuf {
        self.0.join("project")
    }
}

impl Drop for PrivateFileSandbox {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

async fn private_file_project(
    sandbox: &PrivateFileSandbox,
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) -> (
    Entity<Project>,
    Entity<HeadlessProject>,
    project::WorktreeId,
) {
    let fs = FakeFs::new(server_cx.executor());
    fs.insert_tree(sandbox.project(), json!({})).await;
    let (project, headless) = init_test(&fs, cx, server_cx).await;
    let (worktree, _) = project
        .update(cx, |project, cx| {
            project.find_or_create_worktree(sandbox.project(), true, cx)
        })
        .await
        .unwrap();
    let worktree_id = worktree.read_with(cx, |worktree, _| worktree.id());
    cx.run_until_parked();
    server_cx.run_until_parked();
    (project, headless, worktree_id)
}

fn remote_private_file(
    project: &Entity<Project>,
    worktree_id: project::WorktreeId,
    path: &str,
    cx: &mut TestAppContext,
) -> project::worktree_store::RemotePrivateFile {
    project.read_with(cx, |project, cx| {
        project
            .worktree_store()
            .read(cx)
            .remote_private_file(
                worktree_id,
                util::rel_path::RelPath::from_proto(path).unwrap(),
                cx,
            )
            .expect("a remote project reaches its host's private files")
    })
}

fn assert_private_file_refused<T>(result: anyhow::Result<T>, expected: &str) {
    let Err(error) = result else {
        panic!("the request must be refused");
    };
    assert!(
        format!("{error:#}").contains(expected),
        "expected {expected:?}, got {error:#}"
    );
}

#[gpui::test]
async fn test_remote_private_file_round_trip(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let sandbox = PrivateFileSandbox::new("round-trip");
    let target = sandbox.project().join(".env");
    std::fs::write(&target, b"OLD=1\n").unwrap();
    let (project, _headless, worktree_id) = private_file_project(&sandbox, cx, server_cx).await;
    let file = remote_private_file(&project, worktree_id, ".env", cx);

    let loaded = cx.spawn({
        let file = file.clone();
        async move |_| file.load().await
    });
    cx.run_until_parked();
    assert_eq!(loaded.await.unwrap(), Some(b"OLD=1\n".to_vec()));

    let written = cx.spawn({
        let file = file.clone();
        async move |_| file.write(b"NEW=1\n".to_vec()).await
    });
    cx.run_until_parked();
    written.await.unwrap();

    assert_eq!(std::fs::read(&target).unwrap(), b"NEW=1\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the remote .env must be owner-only");
    }
}

#[gpui::test]
async fn test_remote_private_file_refuses_a_file_the_server_does_not_call_private(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let sandbox = PrivateFileSandbox::new("not-private");
    let source = sandbox.project().join("src/main.rs");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, b"fn main() {}").unwrap();
    let (project, _headless, worktree_id) = private_file_project(&sandbox, cx, server_cx).await;
    let file = remote_private_file(&project, worktree_id, "src/main.rs", cx);

    let loaded = cx.spawn({
        let file = file.clone();
        async move |_| file.load().await
    });
    cx.run_until_parked();
    assert_private_file_refused(loaded.await, "not a private file");

    // Sent raw, past the client's own read-before-write rule, so the server
    // is the one that has to refuse.
    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });
    let written = client.request(proto::WritePrivateFile {
        project_id: proto::REMOTE_SERVER_PROJECT_ID,
        worktree_id: worktree_id.to_proto(),
        path: "src/main.rs".into(),
        content: b"overwritten".to_vec(),
        replaces_sha256: None,
    });
    cx.run_until_parked();
    assert_private_file_refused(written.await, "not a private file");
    assert_eq!(std::fs::read(&source).unwrap(), b"fn main() {}");
}

#[gpui::test]
async fn test_remote_private_file_follows_the_server_settings(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let sandbox = PrivateFileSandbox::new("server-settings");
    std::fs::write(sandbox.project().join("secrets.txt"), b"TOKEN=1").unwrap();
    let (project, _headless, worktree_id) = private_file_project(&sandbox, cx, server_cx).await;
    server_cx.update_global::<SettingsStore, _>(|settings_store, cx| {
        settings_store
            .set_server_settings(
                &json!({ "private_files": ["**/secrets.txt"] }).to_string(),
                cx,
            )
            .unwrap();
    });
    server_cx.run_until_parked();
    cx.run_until_parked();

    let file = remote_private_file(&project, worktree_id, "secrets.txt", cx);
    let loaded = cx.spawn(async move |_| file.load().await);
    cx.run_until_parked();
    assert_eq!(loaded.await.unwrap(), Some(b"TOKEN=1".to_vec()));
}

#[gpui::test]
async fn test_remote_private_file_refuses_paths_that_leave_the_project(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let sandbox = PrivateFileSandbox::new("escape");
    let outside = sandbox.0.join("outside/.env");
    std::fs::write(&outside, b"OUTSIDE=1").unwrap();
    let (project, _headless, worktree_id) = private_file_project(&sandbox, cx, server_cx).await;
    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });

    for path in ["../outside/.env", "/etc/passwd", "a/../../outside/.env", ""] {
        let loaded = client.request(proto::LoadPrivateFile {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            worktree_id: worktree_id.to_proto(),
            path: path.into(),
        });
        cx.run_until_parked();
        assert_private_file_refused(loaded.await, "does not name a file inside this project");

        let written = client.request(proto::WritePrivateFile {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            worktree_id: worktree_id.to_proto(),
            path: path.into(),
            content: b"ESCAPED=1".to_vec(),
            replaces_sha256: None,
        });
        cx.run_until_parked();
        assert_private_file_refused(written.await, "does not name a file inside this project");
    }
    assert_eq!(std::fs::read(&outside).unwrap(), b"OUTSIDE=1");

    #[cfg(unix)]
    {
        let shadow = sandbox.0.join("outside/shadow");
        std::fs::write(&shadow, b"root:x").unwrap();
        std::os::unix::fs::symlink(&shadow, sandbox.project().join(".env")).unwrap();
        let file = remote_private_file(&project, worktree_id, ".env", cx);
        let loaded = cx.spawn(async move |_| file.load().await);
        cx.run_until_parked();
        assert_private_file_refused(loaded.await, "is a symbolic link");
        assert_eq!(std::fs::read(&shadow).unwrap(), b"root:x");
    }
}

#[gpui::test]
async fn test_remote_private_file_on_a_server_that_predates_it(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    let (project, _server) = Project::test_remote(fs, cx, server_cx).await;
    let file = remote_private_file(&project, project::WorktreeId::from_usize(1), ".env", cx);

    let loaded = cx.spawn({
        let file = file.clone();
        async move |_| file.load().await
    });
    cx.run_until_parked();
    let Err(error) = loaded.await else {
        panic!("an old server cannot answer");
    };
    assert_eq!(
        format!("{error:#}"),
        project::worktree_store::PRIVATE_FILE_SERVER_OUT_OF_DATE
    );

    // The read failed, so nothing was backed up; a write must not be sent.
    let written = cx.spawn(async move |_| file.write(b"A=1".to_vec()).await);
    cx.run_until_parked();
    assert_private_file_refused(written.await, "must be read");
}

#[gpui::test]
async fn test_remote_private_file_absent_when_read_is_not_overwritten_once_it_appears(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let sandbox = PrivateFileSandbox::new("stale-absent");
    let target = sandbox.project().join(".env");
    let (project, _headless, worktree_id) = private_file_project(&sandbox, cx, server_cx).await;
    let file = remote_private_file(&project, worktree_id, ".env", cx);

    let loaded = cx.spawn({
        let file = file.clone();
        async move |_| file.load().await
    });
    cx.run_until_parked();
    assert_eq!(loaded.await.unwrap(), None);

    // Created on the host after the read: nothing backed it up on this side.
    std::fs::write(&target, b"CREATED=meanwhile").unwrap();
    let written = cx.spawn(async move |_| file.write(b"PULLED=1".to_vec()).await);
    cx.run_until_parked();
    assert_private_file_refused(written.await, "changed on the remote since it was read");
    assert_eq!(std::fs::read(&target).unwrap(), b"CREATED=meanwhile");
}

const DRIVER_RELEASE_VERSION: &str = "0.9.0";

/// A release serving the `postgres` driver, signed with the test key.
fn driver_release_serving(
    manifest: Vec<u8>,
    signed_manifest: Vec<u8>,
    archive: Vec<u8>,
) -> Arc<dyn http_client::HttpClient> {
    use database::install::test_support::archive_asset_for;
    use database::signature::SIGNED_MANIFEST_ASSET;
    FakeHttpClient::create(move |request| {
        let manifest = manifest.clone();
        let signed_manifest = signed_manifest.clone();
        let archive = archive.clone();
        async move {
            let path = request.uri().path().to_string();
            let body = if path.ends_with("zode-db-drivers-manifest.json") {
                manifest
            } else if path.ends_with(SIGNED_MANIFEST_ASSET) {
                signed_manifest
            } else if path.ends_with(&archive_asset_for("postgres")) {
                archive
            } else {
                return Ok(http_client::Response::builder()
                    .status(404)
                    .body(Default::default())?);
            };
            Ok(http_client::Response::builder()
                .status(200)
                .body(body.into())?)
        }
    })
}

/// Gives the server a driver store of its own and an installer reading
/// `http`, trusting the test signing key when `trusting_test_key` is set.
fn give_server_driver_store(
    headless: &Entity<HeadlessProject>,
    root: &Path,
    http: Arc<dyn http_client::HttpClient>,
    trusting_test_key: bool,
    server_cx: &mut TestAppContext,
) {
    use database::install::{DriverEndpoint, DriverInstaller};
    let mut installer = DriverInstaller::with_root(
        http,
        DriverEndpoint::new("https://api.test.invalid/api"),
        root.to_path_buf(),
    )
    .accepting_versions_from("0.0.0");
    if trusting_test_key {
        installer = installer.trusting(database::signature::testing::public_key());
    }
    headless.update(server_cx, |headless, _| {
        headless.database_drivers = Arc::new(
            crate::headless_project::HostDatabaseDrivers::with_installer(
                root.to_path_buf(),
                Arc::new(installer),
            ),
        );
    });
}

async fn ensure_driver_on_server(
    project: &Entity<Project>,
    driver_id: &str,
    install: bool,
    cx: &mut TestAppContext,
) -> proto::ensure_database_driver_response::State {
    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });
    let response = client.request(proto::EnsureDatabaseDriver {
        project_id: proto::REMOTE_SERVER_PROJECT_ID,
        driver_id: driver_id.to_string(),
        install,
        api_url: "https://api.test.invalid/api".to_string(),
    });
    let response = cx.spawn(async move |_| response.await);
    cx.run_until_parked();
    response
        .await
        .expect("the server answers")
        .state
        .expect("the server says what it found")
}

#[gpui::test]
async fn test_remote_database_driver_resolves_in_the_server_store(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    use proto::ensure_database_driver_response::State;
    // The server reads its store on a blocking thread.
    cx.executor().allow_parking();
    let fs = FakeFs::new(server_cx.executor());
    let (project, headless) = init_test(&fs, cx, server_cx).await;
    let server_store = tempfile::tempdir().unwrap();
    let planted = database::install::test_support::plant_driver(
        server_store.path(),
        "postgres",
        DRIVER_RELEASE_VERSION,
        true,
    );
    give_server_driver_store(
        &headless,
        server_store.path(),
        FakeHttpClient::with_404_response(),
        true,
        server_cx,
    );

    match ensure_driver_on_server(&project, "postgres", false, cx).await {
        State::Installed(installed) => {
            assert_eq!(PathBuf::from(&installed.executable), planted);
            assert_eq!(installed.origin, proto::DatabaseDriverOrigin::Store as i32);
        }
        other => panic!("expected the driver in the server's store, got {other:?}"),
    }
    assert!(matches!(
        ensure_driver_on_server(&project, "mysql", false, cx).await,
        State::NotInstalled(_)
    ));
    match ensure_driver_on_server(&project, "../postgres", false, cx).await {
        State::Failed(failed) => assert!(failed.reason.contains("not a database driver")),
        other => panic!("an id outside the published set must be refused, got {other:?}"),
    }
}

#[gpui::test]
async fn test_remote_database_driver_install_verifies_on_the_server(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    use database::install::test_support::{
        directory_entries, driver_archive, manifest_for, sha256_of, signed_manifest_for,
    };
    use proto::ensure_database_driver_response::State;
    cx.executor().allow_parking();
    let fs = FakeFs::new(server_cx.executor());
    let (project, headless) = init_test(&fs, cx, server_cx).await;
    let archive = driver_archive("postgres").await;

    let release = |published: String| {
        driver_release_serving(
            manifest_for(
                "postgres",
                &archive,
                published.clone(),
                DRIVER_RELEASE_VERSION,
            ),
            signed_manifest_for("postgres", &archive, published, DRIVER_RELEASE_VERSION),
            archive.clone(),
        )
    };

    let tampered_store = tempfile::tempdir().unwrap();
    give_server_driver_store(
        &headless,
        tampered_store.path(),
        release("a".repeat(64)),
        true,
        server_cx,
    );
    match ensure_driver_on_server(&project, "postgres", true, cx).await {
        State::Failed(failed) => assert!(
            failed.reason.contains("does not match the checksum"),
            "{}",
            failed.reason
        ),
        other => panic!("a tampered archive must be refused, got {other:?}"),
    }
    assert!(
        directory_entries(tampered_store.path(), "postgres")
            .iter()
            .all(|entry| entry.starts_with('.')),
        "nothing from a tampered archive may be installed: {:?}",
        directory_entries(tampered_store.path(), "postgres")
    );

    let unsigned_store = tempfile::tempdir().unwrap();
    give_server_driver_store(
        &headless,
        unsigned_store.path(),
        release(sha256_of(&archive)),
        false,
        server_cx,
    );
    match ensure_driver_on_server(&project, "postgres", true, cx).await {
        State::Failed(failed) => assert!(
            failed
                .reason
                .contains("does not match Zode's driver signing key"),
            "{}",
            failed.reason
        ),
        other => panic!(
            "a manifest not signed with the key built into the server must be refused, got {other:?}"
        ),
    }
    assert!(directory_entries(unsigned_store.path(), "postgres").is_empty());

    let store = tempfile::tempdir().unwrap();
    give_server_driver_store(
        &headless,
        store.path(),
        release(sha256_of(&archive)),
        true,
        server_cx,
    );
    match ensure_driver_on_server(&project, "postgres", true, cx).await {
        State::Installed(installed) => {
            assert!(
                PathBuf::from(&installed.executable).starts_with(store.path()),
                "installed into the server's store: {}",
                installed.executable
            );
            assert_eq!(installed.origin, proto::DatabaseDriverOrigin::Store as i32);
        }
        other => panic!("a verified driver must be installed, got {other:?}"),
    }
}

/// What the server answers when asked to install `postgres` from `api_url`.
async fn install_from(
    drivers: &crate::headless_project::HostDatabaseDrivers,
    api_url: &str,
) -> proto::ensure_database_driver_response::State {
    drivers.ensure("postgres".to_string(), true, api_url).await
}

fn failure_reason(state: proto::ensure_database_driver_response::State) -> String {
    match state {
        proto::ensure_database_driver_response::State::Failed(failed) => failed.reason,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// One installer for the life of the server: a second, for another API,
/// would run a second download of the same driver beside the first.
#[test]
fn test_remote_database_driver_installs_from_the_first_api_only() {
    let store = tempfile::tempdir().unwrap();
    let drivers = crate::headless_project::HostDatabaseDrivers::new(
        store.path().to_path_buf(),
        FakeHttpClient::with_404_response(),
    );
    smol::block_on(async {
        install_from(&drivers, "https://api.one.invalid/api").await;
        let reason = failure_reason(install_from(&drivers, "https://api.two.invalid/api").await);
        assert!(
            reason.contains("already downloads drivers from https://api.one.invalid/api"),
            "{reason}"
        );
    });
}

/// `localhost` on the server is the server's own machine, never the client's,
/// so a plain-http API the client names is refused there.
#[test]
fn test_remote_database_driver_refuses_plain_http_by_default() {
    let store = tempfile::tempdir().unwrap();
    let drivers = crate::headless_project::HostDatabaseDrivers::new(
        store.path().to_path_buf(),
        FakeHttpClient::with_404_response(),
    );
    let reason = failure_reason(smol::block_on(install_from(
        &drivers,
        "http://localhost:8000/api",
    )));
    assert!(reason.contains("is not https"), "{reason}");
    assert!(
        database::install::test_support::directory_entries(store.path(), "postgres").is_empty(),
        "nothing was fetched into the store"
    );
}

#[test]
fn test_remote_database_driver_takes_plain_http_the_server_was_started_with() {
    let store = tempfile::tempdir().unwrap();
    let drivers = crate::headless_project::HostDatabaseDrivers::new(
        store.path().to_path_buf(),
        FakeHttpClient::with_404_response(),
    )
    .with_own_api_url("http://localhost:8000/api");
    let reason = failure_reason(smol::block_on(install_from(
        &drivers,
        "http://localhost:8000/api",
    )));
    assert!(
        reason.contains("http://localhost:8000/api/drivers/latest"),
        "the server's own API is asked, and answers 404 here: {reason}"
    );
    let reason = failure_reason(smol::block_on(install_from(
        &drivers,
        "http://localhost:9000/api",
    )));
    assert!(reason.contains("is not https"), "{reason}");
}

/// A driver path that is not UTF-8 is said to be one, not mangled into the
/// name of a file that does not exist.
#[cfg(unix)]
#[test]
fn test_remote_database_driver_at_a_path_that_is_not_utf8_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;
    let executable = PathBuf::from(std::ffi::OsStr::from_bytes(
        b"/opt/drivers/zode-db-\xffpostgres",
    ));
    let reason = failure_reason(crate::headless_project::installed_answer(
        executable,
        database::install::store::DriverLocation::Override,
    ));
    assert!(reason.contains("not UTF-8"), "{reason}");
}

#[gpui::test]
async fn test_probing_the_connection_answers_with_the_bytes_asked_for(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });

    let answered = client.request(proto::ProbeConnection {
        project_id: proto::REMOTE_SERVER_PROJECT_ID,
        payload: vec![7; 4096],
        reply_bytes: 1000,
        write_to_disk: true,
    });
    cx.run_until_parked();
    assert_eq!(answered.await.unwrap().payload.len(), 1000);

    // The server is the one that bounds what a probe may cost it.
    let oversized = client.request(proto::ProbeConnection {
        project_id: proto::REMOTE_SERVER_PROJECT_ID,
        payload: Vec::new(),
        reply_bytes: u64::MAX,
        write_to_disk: false,
    });
    cx.run_until_parked();
    assert!(oversized.await.is_err());
}

#[gpui::test]
async fn test_an_execution_mirror_lives_where_the_server_puts_it(
    cx: &mut TestAppContext,
    server_cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(server_cx.executor());
    let (project, _headless) = init_test(&fs, cx, server_cx).await;
    let client = project.read_with(cx, |project, cx| {
        project.remote_client().unwrap().read(cx).proto_client()
    });
    let resolve = |mirror_id: &str| {
        client.request(proto::ResolveExecutionMirror {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            mirror_id: mirror_id.to_string(),
        })
    };

    let id = "0123456789abcdef0123456789abcdef";
    let first = resolve(id);
    cx.run_until_parked();
    let path = PathBuf::from(first.await.unwrap().path);
    assert!(path.ends_with(Path::new("execution-mirrors").join(id)));
    assert!(fs.is_dir(&path).await, "the server creates the directory");

    let again = resolve(id);
    cx.run_until_parked();
    assert_eq!(PathBuf::from(again.await.unwrap().path), path);

    for hostile in [
        "",
        "../escape",
        "abc/def",
        "ABCDEF0123456789",
        "0123456789abcde",
        &"a".repeat(65),
    ] {
        let refused = resolve(hostile);
        cx.run_until_parked();
        assert!(refused.await.is_err(), "{hostile:?} must be refused");
    }
}

mod execution_mirror_sync {
    use super::*;
    use sha2::{Digest as _, Sha256};

    const MIRROR_ID: &str = "0123456789abcdef0123456789abcdef";

    fn file(path: &str, content: &[u8]) -> proto::MirrorFile {
        proto::MirrorFile {
            path: path.to_string(),
            content: content.to_vec(),
            sha256: Sha256::digest(content).to_vec(),
            mode: None,
        }
    }

    struct Mirror {
        client: rpc::AnyProtoClient,
        root: PathBuf,
        fs: Arc<FakeFs>,
        _project: Entity<Project>,
        _headless: Entity<HeadlessProject>,
    }

    impl Mirror {
        fn write(
            &self,
            files: Vec<proto::MirrorFile>,
        ) -> impl Future<Output = anyhow::Result<proto::Ack>> + use<> {
            self.client.request(proto::WriteMirrorFiles {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
                files,
            })
        }

        fn delete(
            &self,
            paths: &[&str],
        ) -> impl Future<Output = anyhow::Result<proto::Ack>> + use<> {
            self.client.request(proto::DeleteMirrorPaths {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
                paths: paths.iter().map(|path| path.to_string()).collect(),
            })
        }

        async fn manifest(&self, cx: &mut TestAppContext) -> Vec<(String, Vec<u8>)> {
            let response = self.client.request(proto::GetMirrorManifest {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
            });
            cx.run_until_parked();
            let mut entries = response
                .await
                .unwrap()
                .entries
                .into_iter()
                .map(|entry| (entry.path, entry.sha256))
                .collect::<Vec<_>>();
            entries.sort();
            entries
        }

        async fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.fs.load_bytes(&self.root.join(path)).await.ok()
        }
    }

    async fn mirror(cx: &mut TestAppContext, server_cx: &mut TestAppContext) -> Mirror {
        let fs = FakeFs::new(server_cx.executor());
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let resolved = client.request(proto::ResolveExecutionMirror {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            mirror_id: MIRROR_ID.to_string(),
        });
        cx.run_until_parked();
        let root = PathBuf::from(resolved.await.unwrap().path);
        Mirror {
            client,
            root,
            fs,
            _project: project,
            _headless: headless,
        }
    }

    #[gpui::test]
    async fn written_files_land_in_the_copy_and_its_manifest(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        let written = mirror.write(vec![
            file("src/main.rs", b"fn main() {}\r\n"),
            file("README", b"hi"),
        ]);
        cx.run_until_parked();
        written.await.unwrap();

        assert_eq!(
            mirror.read("src/main.rs").await.unwrap(),
            b"fn main() {}\r\n"
        );
        assert_eq!(mirror.read("README").await.unwrap(), b"hi");
        assert_eq!(
            mirror.manifest(cx).await,
            vec![
                ("README".to_string(), Sha256::digest(b"hi").to_vec()),
                (
                    "src/main.rs".to_string(),
                    Sha256::digest(b"fn main() {}\r\n").to_vec()
                ),
            ]
        );

        let rewritten = mirror.write(vec![file("README", b"hello")]);
        cx.run_until_parked();
        rewritten.await.unwrap();
        assert_eq!(mirror.read("README").await.unwrap(), b"hello");
    }

    #[gpui::test]
    async fn a_file_whose_content_does_not_match_its_hash_is_refused(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        let mut corrupt = file("a.txt", b"real");
        corrupt.content = b"tampered".to_vec();
        let written = mirror.write(vec![corrupt]);
        cx.run_until_parked();
        assert!(written.await.is_err());
        assert_eq!(mirror.read("a.txt").await, None);
        assert!(mirror.manifest(cx).await.is_empty());
    }

    #[gpui::test]
    async fn paths_that_could_leave_the_copy_are_refused(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        for hostile in [
            "",
            "../escape",
            "a/../../b",
            "/etc/passwd",
            "a\\b",
            "C:/x",
            "a//b",
            "./a",
            "a/.",
            "nul\0",
        ] {
            let written = mirror.write(vec![file(hostile, b"x")]);
            cx.run_until_parked();
            assert!(written.await.is_err(), "{hostile:?} must be refused");
        }
        assert!(mirror.manifest(cx).await.is_empty());
        assert!(
            !mirror
                .fs
                .is_file(&mirror.root.parent().unwrap().join("escape"))
                .await
        );
    }

    #[gpui::test]
    async fn only_files_this_machine_wrote_are_deleted(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        let written = mirror.write(vec![file("src/lib.rs", b"lib")]);
        cx.run_until_parked();
        written.await.unwrap();
        // What a build made on this machine.
        mirror
            .fs
            .write(&mirror.root.join("target/out.bin"), b"built")
            .await
            .unwrap();

        let deleted = mirror.delete(&["src/lib.rs", "target/out.bin", "never/written.rs"]);
        cx.run_until_parked();
        deleted.await.unwrap();

        assert_eq!(mirror.read("src/lib.rs").await, None);
        assert_eq!(mirror.read("target/out.bin").await.unwrap(), b"built");
        assert!(mirror.manifest(cx).await.is_empty());
    }

    #[gpui::test]
    async fn writes_in_flight_together_all_reach_the_manifest(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        let writes = (0..8)
            .map(|index| {
                mirror.write(vec![file(
                    &format!("f{index}.txt"),
                    index.to_string().as_bytes(),
                )])
            })
            .collect::<Vec<_>>();
        cx.run_until_parked();
        for write in writes {
            write.await.unwrap();
        }
        assert_eq!(mirror.manifest(cx).await.len(), 8);
    }
    #[gpui::test]
    async fn one_file_that_cannot_be_kept_does_not_stop_the_others(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        let mut corrupt = file("bad.txt", b"real");
        corrupt.content = b"tampered".to_vec();
        let written = mirror.write(vec![
            file("a.txt", b"a"),
            corrupt,
            file("aux.rs", b"x"),
            file("b.txt", b"b"),
        ]);
        cx.run_until_parked();
        let error = format!("{:#}", written.await.unwrap_err());
        assert!(error.contains("bad.txt"), "{error}");
        assert!(error.contains("aux.rs"), "{error}");

        assert_eq!(mirror.read("a.txt").await.unwrap(), b"a");
        assert_eq!(mirror.read("b.txt").await.unwrap(), b"b");
        let manifest = mirror.manifest(cx).await;
        assert_eq!(
            manifest
                .iter()
                .map(|(path, _)| path.as_str())
                .collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
    }

    #[gpui::test]
    async fn names_windows_cannot_hold_are_refused_wherever_the_copy_lives(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let mirror = mirror(cx, server_cx).await;
        for refused in [
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "dir/a*.rs",
            "a\u{1}b",
            "a\u{7f}b",
            "a\nb",
        ] {
            let written = mirror.write(vec![file(refused, b"x")]);
            cx.run_until_parked();
            assert!(written.await.is_err(), "{refused:?} must be refused");
        }
        assert!(mirror.manifest(cx).await.is_empty());
    }
}

mod execution_mirror_real_directory {
    use super::*;
    use sha2::{Digest as _, Sha256};

    const MIRROR_ID: &str = "0123456789abcdef0123456789abcdef";

    fn file(path: &str, content: &[u8]) -> proto::MirrorFile {
        proto::MirrorFile {
            path: path.to_string(),
            content: content.to_vec(),
            sha256: Sha256::digest(content).to_vec(),
            mode: None,
        }
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn the_executable_bits_of_a_file_are_kept(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        use std::os::unix::fs::PermissionsExt as _;

        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let mirrors = tempfile::tempdir().unwrap();
        headless.update(server_cx, |headless, _| {
            headless.set_execution_mirrors_root(mirrors.path().to_path_buf())
        });
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let resolved = client
            .request(proto::ResolveExecutionMirror {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
            })
            .await
            .unwrap();
        let root = PathBuf::from(resolved.path);
        let write = |files: Vec<proto::MirrorFile>| {
            client.request(proto::WriteMirrorFiles {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
                files,
            })
        };
        let with_mode = |path: &str, mode: Option<u32>| proto::MirrorFile {
            mode,
            ..file(path, b"#!/bin/sh\n")
        };
        let mode_of = |path: &str| {
            std::fs::metadata(root.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };

        write(vec![
            with_mode("run.sh", Some(0o755)),
            with_mode("private.sh", Some(0o700)),
            with_mode("plain.txt", Some(0o644)),
            with_mode("unspecified.txt", None),
            with_mode("setuid.sh", Some(0o4755)),
        ])
        .await
        .unwrap();
        assert_eq!(mode_of("run.sh"), 0o755);
        assert_eq!(mode_of("private.sh"), 0o700);
        assert_eq!(mode_of("plain.txt"), 0o644);
        assert_eq!(
            mode_of("unspecified.txt") & 0o111,
            0,
            "a file with no mode is not made executable"
        );
        assert_eq!(
            mode_of("setuid.sh"),
            0o755,
            "setuid and sticky bits are never applied"
        );

        // The same content sent again with another mode: the copy follows.
        write(vec![with_mode("plain.txt", Some(0o755))])
            .await
            .unwrap();
        assert_eq!(mode_of("plain.txt"), 0o755);
    }

    #[gpui::test]
    async fn a_directory_that_becomes_a_file_leaves_no_empty_folders_behind(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let mirrors = tempfile::tempdir().unwrap();
        headless.update(server_cx, |headless, _| {
            headless.set_execution_mirrors_root(mirrors.path().to_path_buf())
        });
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let resolved = client
            .request(proto::ResolveExecutionMirror {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
            })
            .await
            .unwrap();
        let root = PathBuf::from(resolved.path);

        let write = |files: Vec<proto::MirrorFile>| {
            client.request(proto::WriteMirrorFiles {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
                files,
            })
        };
        let delete = |paths: &[&str]| {
            client.request(proto::DeleteMirrorPaths {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                mirror_id: MIRROR_ID.to_string(),
                paths: paths.iter().map(|path| path.to_string()).collect(),
            })
        };

        write(vec![
            file("a/b.txt", b"b"),
            file("x/y/z.txt", b"z"),
            file("keep/file.txt", b"k"),
        ])
        .await
        .unwrap();
        // What a build made on this machine, which a deleted file's folder must not lose.
        std::fs::write(root.join("keep/built.o"), b"object").unwrap();

        delete(&["a/b.txt", "x/y/z.txt", "keep/file.txt"])
            .await
            .unwrap();
        assert!(!root.join("a").exists(), "the emptied folder is removed");
        assert!(
            !root.join("x").exists(),
            "emptied folders are removed up the way"
        );
        assert!(
            root.join("keep/built.o").exists(),
            "a folder with other files stays"
        );
        assert!(root.is_dir(), "the copy's own folder is never removed");

        write(vec![file("a", b"now a file")]).await.unwrap();
        assert_eq!(std::fs::read(root.join("a")).unwrap(), b"now a file");
    }
}

mod execution_mirror_links {
    use super::*;

    #[gpui::test]
    async fn a_link_inside_the_copy_is_never_written_or_deleted_through(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let fs = FakeFs::new(server_cx.executor());
        fs.insert_tree("/outside", json!({ "kept.txt": "mine" }))
            .await;
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let mirror_id = "0123456789abcdef0123456789abcdef";
        let resolved = client.request(proto::ResolveExecutionMirror {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            mirror_id: mirror_id.to_string(),
        });
        cx.run_until_parked();
        let root = PathBuf::from(resolved.await.unwrap().path);
        // A build in the copy left a link to somewhere else.
        fs.create_symlink(&root.join("out"), PathBuf::from("/outside"))
            .await
            .unwrap();

        let content = b"overwritten".to_vec();
        let written = client.request(proto::WriteMirrorFiles {
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            mirror_id: mirror_id.to_string(),
            files: vec![proto::MirrorFile {
                path: "out/kept.txt".to_string(),
                sha256: sha2::Digest::finalize(<sha2::Sha256 as sha2::Digest>::new_with_prefix(
                    &content,
                ))
                .to_vec(),
                content,
                mode: None,
            }],
        });
        cx.run_until_parked();
        assert!(written.await.is_err());
        assert_eq!(
            fs.load(Path::new("/outside/kept.txt")).await.unwrap(),
            "mine"
        );
    }
}

#[cfg(unix)]
mod host_processes {
    use super::*;
    use gpui::AsyncApp;
    use rpc::{AnyProtoClient, TypedEnvelope};
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
        time::{Duration, Instant},
    };

    #[derive(Clone, Debug, PartialEq)]
    enum Event {
        Output {
            id: u64,
            stderr: bool,
            data: Vec<u8>,
        },
        Exited {
            id: u64,
            code: Option<i32>,
        },
    }

    /// The client's end of the processes' messages, in the order they arrive.
    #[derive(Default)]
    struct Collector {
        events: Vec<Event>,
    }

    impl Collector {
        async fn output(
            this: Entity<Self>,
            envelope: TypedEnvelope<proto::HostProcessOutput>,
            mut cx: AsyncApp,
        ) -> anyhow::Result<()> {
            let message = envelope.payload;
            this.update(&mut cx, |this, _| {
                this.events.push(Event::Output {
                    id: message.process_id,
                    stderr: message.stderr,
                    data: message.data,
                })
            });
            Ok(())
        }

        async fn exited(
            this: Entity<Self>,
            envelope: TypedEnvelope<proto::HostProcessExited>,
            mut cx: AsyncApp,
        ) -> anyhow::Result<()> {
            let message = envelope.payload;
            this.update(&mut cx, |this, _| {
                this.events.push(Event::Exited {
                    id: message.process_id,
                    code: message.code,
                })
            });
            Ok(())
        }
    }

    struct Host {
        client: AnyProtoClient,
        collector: Entity<Collector>,
        _project: Entity<Project>,
        headless: Entity<HeadlessProject>,
    }

    /// Process output comes from real threads, which the test scheduler cannot
    /// see coming, so real time passes between turns.
    fn wait_until(
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pid_in(file: &Path) -> Option<i32> {
        std::fs::read_to_string(file).ok()?.trim().parse().ok()
    }

    fn is_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Keeps a failing test from leaving a process behind.
    struct KillOnDrop(i32);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            // SAFETY: a plain signal to a process this test started.
            unsafe { libc::kill(self.0, libc::SIGKILL) };
        }
    }

    impl Host {
        async fn new(cx: &mut TestAppContext, server_cx: &mut TestAppContext) -> Self {
            let fs = FakeFs::new(server_cx.executor());
            fs.insert_tree(path!("/code"), json!({ "note.txt": "read me", "dir": {} }))
                .await;
            fs.insert_file(path!("/code/big.bin"), vec![0; 16 * 1024 * 1024 + 1])
                .await;
            cx.executor().allow_parking();
            let (project, headless) = init_test(&fs, cx, server_cx).await;
            let client = project.read_with(cx, |project, cx| {
                project.remote_client().unwrap().read(cx).proto_client()
            });
            let collector = cx.new(|_| Collector::default());
            client.add_entity_message_handler(Collector::output);
            client.add_entity_message_handler(Collector::exited);
            client.subscribe_to_entity(proto::REMOTE_SERVER_PROJECT_ID, &collector);
            Self {
                client,
                collector,
                _project: project,
                headless,
            }
        }

        fn spawn(
            &self,
            id: u64,
            command: &str,
            args: &[&str],
        ) -> impl Future<Output = anyhow::Result<proto::Ack>> + use<> {
            self.client.request(proto::SpawnHostProcess {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                process_id: id,
                command: command.to_string(),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                env: Default::default(),
                cwd: String::new(),
            })
        }

        fn connect(
            &self,
            id: u64,
            port: u32,
        ) -> impl Future<Output = anyhow::Result<proto::Ack>> + use<> {
            self.client.request(proto::ConnectHostPort {
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
                process_id: id,
                port,
            })
        }

        fn kill(&self, id: u64) {
            self.client
                .send(proto::KillHostProcess {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id: id,
                })
                .unwrap();
        }

        fn input(&self, id: u64, data: Vec<u8>, close: bool) {
            self.client
                .send(proto::HostProcessInput {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id: id,
                    data,
                    close,
                })
                .unwrap();
        }

        fn events(&self, cx: &TestAppContext) -> Vec<Event> {
            self.collector
                .read_with(cx, |collector, _| collector.events.clone())
        }

        fn output(&self, id: u64, stderr: bool, cx: &TestAppContext) -> Vec<u8> {
            self.events(cx)
                .into_iter()
                .filter_map(|event| match event {
                    Event::Output {
                        id: event_id,
                        stderr: event_stderr,
                        data,
                    } if event_id == id && event_stderr == stderr => Some(data),
                    _ => None,
                })
                .flatten()
                .collect()
        }

        fn exit(&self, id: u64, cx: &TestAppContext) -> Option<Option<i32>> {
            self.events(cx).into_iter().find_map(|event| match event {
                Event::Exited { id: event_id, code } if event_id == id => Some(code),
                _ => None,
            })
        }

        async fn read_file(&self, path: &str) -> anyhow::Result<Vec<u8>> {
            Ok(self
                .client
                .request(proto::ReadHostFile {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    path: path.to_string(),
                })
                .await?
                .content)
        }
    }

    #[gpui::test]
    async fn a_process_streams_its_output_and_reports_its_exit_code(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        host.spawn(1, "sh", &["-c", "echo hi; echo oops >&2; exit 3"])
            .await
            .unwrap();
        wait_until(cx, "the exit", |cx| host.exit(1, cx).is_some());

        assert_eq!(host.output(1, false, cx), b"hi\n");
        assert_eq!(host.output(1, true, cx), b"oops\n");
        assert_eq!(host.exit(1, cx), Some(Some(3)));
        assert!(
            matches!(host.events(cx).last(), Some(Event::Exited { .. })),
            "the exit is the last thing said about a process"
        );
    }

    #[gpui::test]
    async fn a_process_takes_input_until_it_is_closed(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        host.spawn(1, "sh", &["-c", "read line; echo got-$line"])
            .await
            .unwrap();
        host.input(1, b"abc\n".to_vec(), true);
        wait_until(cx, "the exit", |cx| host.exit(1, cx).is_some());
        assert_eq!(host.output(1, false, cx), b"got-abc\n");
        assert_eq!(host.exit(1, cx), Some(Some(0)));
    }

    #[gpui::test]
    async fn a_process_that_cannot_start_is_an_error_and_leaves_no_entry(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        assert!(host.spawn(1, "/nonexistent/program", &[]).await.is_err());
        host.spawn(1, "sh", &["-c", "exit 0"]).await.unwrap();
        wait_until(cx, "the exit", |cx| host.exit(1, cx).is_some());
    }

    #[gpui::test]
    async fn a_killed_process_is_reported_without_an_exit_code(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        host.spawn(1, "sleep", &["60"]).await.unwrap();
        assert!(
            host.spawn(1, "sleep", &["60"]).await.is_err(),
            "an id that is running cannot be used again"
        );
        host.kill(1);
        wait_until(cx, "the exit", |cx| host.exit(1, cx).is_some());
        assert_eq!(host.exit(1, cx), Some(None));
    }

    #[gpui::test]
    async fn killing_a_process_kills_what_it_started(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("grandchild.pid");
        host.spawn(
            1,
            "sh",
            &[
                "-c",
                &format!("sleep 60 & echo $! > {}; wait", pid_file.display()),
            ],
        )
        .await
        .unwrap();
        wait_until(cx, "the grandchild to start", |_| {
            pid_in(&pid_file).is_some()
        });
        let grandchild = pid_in(&pid_file).unwrap();
        let _cleanup = KillOnDrop(grandchild);

        host.kill(1);
        wait_until(cx, "the exit", |cx| host.exit(1, cx).is_some());
        wait_until(cx, "the grandchild to be gone", |_| !is_alive(grandchild));
    }

    /// A table of its own, so that its end can be the test's to cause.
    async fn start_in_a_table(
        host: &Host,
        server_cx: &TestAppContext,
        script: &str,
        pid_file: &Path,
    ) -> (Arc<crate::host_processes::HostProcesses>, i32) {
        let table = Arc::new(crate::host_processes::HostProcesses::default());
        let session = host
            .headless
            .read_with(server_cx, |headless, _| headless.session.clone());
        table
            .spawn(
                proto::SpawnHostProcess {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                    process_id: 1,
                    command: "sh".to_string(),
                    args: vec!["-c".to_string(), script.to_string()],
                    env: Default::default(),
                    cwd: String::new(),
                },
                session,
                &server_cx.executor(),
            )
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let pid = loop {
            if let Some(pid) = pid_in(pid_file) {
                break pid;
            }
            assert!(Instant::now() < deadline, "the process never started");
            std::thread::sleep(Duration::from_millis(10));
        };
        (table, pid)
    }

    #[gpui::test]
    async fn dropping_the_table_kills_its_processes(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("child.pid");
        let (table, child) = start_in_a_table(
            &host,
            server_cx,
            &format!("echo $$ > {}; exec sleep 60", pid_file.display()),
            &pid_file,
        )
        .await;
        let _cleanup = KillOnDrop(child);

        drop(table);
        wait_until(cx, "the process to be gone", |_| !is_alive(child));
    }

    #[gpui::test]
    async fn ending_every_process_reaches_what_they_started(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let directory = tempfile::tempdir().unwrap();
        let shell_file = directory.path().join("shell.pid");
        let grandchild_file = directory.path().join("grandchild.pid");
        let (table, shell) = start_in_a_table(
            &host,
            server_cx,
            &format!(
                "sleep 60 & echo $! > {}; echo $$ > {}; wait",
                grandchild_file.display(),
                shell_file.display()
            ),
            &shell_file,
        )
        .await;
        let grandchild = pid_in(&grandchild_file).unwrap();
        let _cleanup = (KillOnDrop(shell), KillOnDrop(grandchild));

        table.kill_all();
        wait_until(cx, "the shell to be gone", |_| !is_alive(shell));
        wait_until(cx, "what it started to be gone", |_| !is_alive(grandchild));
    }

    #[gpui::test]
    async fn a_closed_connection_ends_what_it_started(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let directory = tempfile::tempdir().unwrap();
        let pid_file = directory.path().join("child.pid");
        host.spawn(
            1,
            "sh",
            &[
                "-c",
                &format!("echo $$ > {}; exec sleep 60", pid_file.display()),
            ],
        )
        .await
        .unwrap();
        wait_until(cx, "the process to start", |_| pid_in(&pid_file).is_some());
        let child = pid_in(&pid_file).unwrap();
        let _cleanup = KillOnDrop(child);

        let paths = ["in", "out", "err"].map(|name| directory.path().join(name));
        let listeners =
            crate::ServerListeners::new(paths[0].clone(), paths[1].clone(), paths[2].clone())
                .unwrap();
        let (_log, log_receiver) = smol::channel::unbounded();
        let (_session, closed) =
            server_cx.update(|cx| crate::start_server(listeners, log_receiver, cx, false));
        server_cx.update(|cx| {
            crate::kill_host_processes_when_connection_closes(host.headless.downgrade(), closed, cx)
        });
        let connection = paths.map(|path| std::os::unix::net::UnixStream::connect(path).unwrap());
        cx.run_until_parked();
        server_cx.run_until_parked();
        assert!(is_alive(child), "the connection is still open");

        drop(connection);
        wait_until(cx, "the process to be gone", |_| {
            server_cx.run_until_parked();
            !is_alive(child)
        });
    }

    #[gpui::test]
    async fn a_connection_to_a_port_here_carries_bytes_both_ways(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        host.connect(1, port.into()).await.unwrap();
        let (mut peer, _) = listener.accept().unwrap();

        peer.write_all(b"ping").unwrap();
        wait_until(cx, "the bytes from the port", |cx| {
            host.output(1, false, cx) == b"ping"
        });
        host.input(1, b"pong".to_vec(), false);
        peer.set_nonblocking(true).unwrap();
        let mut received = Vec::new();
        wait_until(cx, "the bytes to the port", |_| {
            let mut buffer = [0; 16];
            if let Ok(read) = peer.read(&mut buffer) {
                received.extend_from_slice(&buffer[..read]);
            }
            received == b"pong"
        });

        drop(peer);
        wait_until(cx, "the end of the connection", |cx| {
            host.exit(1, cx).is_some()
        });
        assert_eq!(host.exit(1, cx), Some(None));
    }

    #[gpui::test]
    async fn a_server_listening_only_on_the_ipv6_loopback_is_reached_too(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        // A machine without an IPv6 loopback has no such server to reach.
        let Ok(listener) = TcpListener::bind("[::1]:0") else {
            return;
        };
        let port = listener.local_addr().unwrap().port();

        host.connect(1, port.into())
            .await
            .expect("dev servers bound to ::1 are what `localhost` means on many machines");
        listener.accept().unwrap();
    }

    #[gpui::test]
    async fn only_a_port_on_this_machines_loopback_can_be_reached(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let unused = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        for refused in [u32::from(unused), 65_536, u32::MAX] {
            assert!(
                host.connect(9, refused).await.is_err(),
                "port {refused} has nothing to connect to"
            );
        }
        // A refused connection leaves nothing registered under its id.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        host.connect(9, listener.local_addr().unwrap().port().into())
            .await
            .unwrap();
    }

    #[gpui::test]
    async fn a_session_runs_only_so_many_processes_at_once(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = u32::from(listener.local_addr().unwrap().port());
        for id in 0..64 {
            host.connect(id, port).await.unwrap();
        }
        assert!(
            host.connect(64, port).await.is_err(),
            "the 65th connection is refused"
        );
        host.kill(0);
        wait_until(cx, "a slot to free up", |cx| host.exit(0, cx).is_some());
        host.connect(64, port).await.unwrap();
    }

    #[gpui::test]
    async fn a_process_that_never_reads_its_input_is_stopped_not_buffered_forever(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        host.spawn(1, "sleep", &["60"]).await.unwrap();
        for _ in 0..40 {
            host.input(1, vec![0; 1024 * 1024], false);
        }
        wait_until(cx, "the process to be stopped", |cx| {
            host.exit(1, cx).is_some()
        });
        assert_eq!(host.exit(1, cx), Some(None));
    }

    #[gpui::test]
    async fn output_after_the_exit_was_reported_is_not_sent(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        // The shell exits at once, but what it left behind keeps its output open.
        host.spawn(1, "sh", &["-c", "(sleep 2; echo late) & exit 0"])
            .await
            .unwrap();
        wait_until(cx, "the exit", |cx| {
            cx.executor().advance_clock(Duration::from_secs(6));
            host.exit(1, cx).is_some()
        });

        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
        }
        let events = host.events(cx);
        assert!(
            matches!(events.last(), Some(Event::Exited { .. })),
            "nothing follows the exit: {events:?}"
        );
    }

    #[gpui::test]
    async fn only_a_file_small_enough_on_this_machine_is_read(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        assert_eq!(host.read_file("/code/note.txt").await.unwrap(), b"read me");
        for refused in [
            "note.txt",
            "relative/note.txt",
            "",
            "/code",
            "/code/dir",
            "/code/missing.txt",
            "/code/big.bin",
        ] {
            assert!(
                host.read_file(refused).await.is_err(),
                "{refused:?} must be refused"
            );
        }
    }

    struct Listener(std::process::Child);

    impl Drop for Listener {
        fn drop(&mut self) {
            if let Err(error) = self.0.kill().and_then(|()| self.0.wait().map(drop)) {
                eprintln!("could not end the listener: {error}");
            }
        }
    }

    /// Reads the real ports of this machine: the test stands in for the server,
    /// so what it listens on itself is left out and what its child listens on
    /// is marked as started by it.
    #[gpui::test]
    async fn the_listening_ports_here_are_listed_without_the_servers_own(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        let host = Host::new(cx, server_cx).await;
        let own = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        let own_port = u32::from(own.local_addr().expect("an address").port());
        let free = {
            let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
            probe.local_addr().expect("an address").port()
        };
        #[allow(clippy::disallowed_methods)]
        let child = std::process::Command::new("nc")
            .args(["-l", "127.0.0.1", &free.to_string()])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("nc, to listen with");
        let _child = Listener(child);

        let deadline = Instant::now() + Duration::from_secs(20);
        let listed = loop {
            let listed = host
                .client
                .request(proto::ListHostPorts {
                    project_id: proto::REMOTE_SERVER_PROJECT_ID,
                })
                .await
                .expect("the ports are listed");
            assert_eq!(listed.unavailable, "");
            if listed.ports.iter().any(|port| port.port == u32::from(free)) {
                break listed;
            }
            assert!(Instant::now() < deadline, "{:?}", listed.ports);
            std::thread::sleep(Duration::from_millis(100));
        };

        let found = listed
            .ports
            .iter()
            .find(|port| port.port == u32::from(free))
            .expect("just seen");
        assert_eq!(found.process_name, "nc");
        assert!(!found.folder.is_empty());
        assert!(found.started_by_zode, "a child of this server");
        assert!(!listed.ports.iter().any(|port| port.port == own_port));
    }
}

/// `/bin/sh` stands in for the kernel: no Python and no Jupyter.
#[cfg(unix)]
mod kernels {
    use super::*;
    use crate::headless_project::KERNEL_EARLY_EXIT_WINDOW;
    use futures::FutureExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    fn shell_kernel(script: impl Into<String>) -> proto::SpawnKernel {
        proto::SpawnKernel {
            kernel_name: uuid::Uuid::new_v4().to_string(),
            working_directory: String::new(),
            project_id: proto::REMOTE_SERVER_PROJECT_ID,
            command: "/bin/sh".to_string(),
            args: vec!["-c".to_string(), script.into()],
        }
    }

    /// Asks the host for a kernel that stays. The host watches a new kernel for a
    /// moment before it answers, and the clock is moved past that moment here.
    async fn start_kernel(
        client: &client::AnyProtoClient,
        request: proto::SpawnKernel,
        cx: &mut TestAppContext,
    ) -> proto::SpawnKernelResponse {
        let mut starting = Box::pin(client.request(request));
        let mut started = None;
        wait_until(|| {
            cx.executor().advance_clock(KERNEL_EARLY_EXIT_WINDOW);
            cx.run_until_parked();
            started = (&mut starting).now_or_never();
            started.is_some()
        })
        .await;
        started.expect("the host answers").unwrap()
    }

    /// The connection files in the host's temporary directory that belong to the
    /// kernel of this name. Other tests keep theirs there too.
    fn connection_files_of(kernel_name: &str) -> Vec<PathBuf> {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| Some(entry.ok()?.path()))
            .filter(|file| {
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with("kernel-")
                    && name.ends_with(".json")
                    && std::fs::read_to_string(file)
                        .is_ok_and(|content| content.contains(kernel_name))
            })
            .collect()
    }

    /// Removes what a failed test would otherwise leave behind, and says whether
    /// there was anything.
    fn remove_connection_files_of(kernel_name: &str) -> bool {
        let files = connection_files_of(kernel_name);
        for file in &files {
            std::fs::remove_file(file).ok();
        }
        !files.is_empty()
    }

    #[gpui::test]
    async fn test_a_kernel_that_ends_as_soon_as_it_is_started_is_reported(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        // What a Python without `ipykernel` does.
        let request = shell_kernel("exit 3");
        let kernel_name = request.kernel_name.clone();

        let started = client.request(request).await;

        let is_left_behind = remove_connection_files_of(&kernel_name);
        let error = match started {
            Ok(_) => panic!("a kernel that ended is reported as started"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("as soon as it was started"), "{error}");
        assert!(error.contains("exit status: 3"), "{error}");
        assert!(error.contains("ipykernel"), "{error}");
        assert!(!is_left_behind, "its connection file is still there");
        headless.read_with(server_cx, |headless, _| {
            assert!(headless.kernels.is_empty(), "the kernel is still known")
        });
    }

    #[gpui::test]
    async fn test_a_kernel_that_cannot_be_started_leaves_no_connection_file(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing");

        let mut no_program = shell_kernel("exec sleep 30");
        no_program.command = missing.to_string_lossy().into_owned();
        let mut no_working_directory = shell_kernel("exec sleep 30");
        no_working_directory.working_directory = missing.to_string_lossy().into_owned();

        for (name, request, names_the_directory) in [
            ("no program", no_program, false),
            ("no working directory", no_working_directory, true),
        ] {
            let kernel_name = request.kernel_name.clone();

            let started = client.request(request).await;

            let is_left_behind = remove_connection_files_of(&kernel_name);
            let error = match started {
                Ok(_) => panic!("{name}: a kernel is reported as started"),
                Err(error) => format!("{error:#}"),
            };
            assert_eq!(
                error.contains("working directory"),
                names_the_directory,
                "{name}: {error}"
            );
            assert!(
                !is_left_behind,
                "{name}: its connection file is still there"
            );
        }
    }

    #[gpui::test]
    async fn test_a_server_that_is_quitting_starts_no_kernel(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("started");
        // Ends by itself, should it be started after all.
        let request = shell_kernel(format!("echo > '{}'; exec sleep 2", file.display()));
        let kernel_name = request.kernel_name.clone();

        server_cx.update(|cx| cx.shutdown());
        let mut starting = Box::pin(client.request(request));
        let mut started = None;
        wait_until(|| {
            cx.executor().advance_clock(KERNEL_EARLY_EXIT_WINDOW);
            cx.run_until_parked();
            started = (&mut starting).now_or_never();
            started.is_some()
        })
        .await;

        let is_left_behind = remove_connection_files_of(&kernel_name);
        let error = match started.expect("the host answers") {
            Ok(_) => panic!("a kernel is started by a server that quits"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("shutting down"), "{error}");
        assert!(!file.exists(), "the kernel was started");
        assert!(!is_left_behind, "its connection file is still there");
        headless.read_with(server_cx, |headless, _| {
            assert!(headless.kernels.is_empty())
        });
    }

    #[gpui::test]
    async fn test_a_connection_file_is_private_and_goes_with_its_kernel(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });

        let started = start_kernel(&client, shell_kernel("exec sleep 30"), cx).await;
        let connection_file =
            std::env::temp_dir().join(format!("kernel-{}.json", started.kernel_id));
        let mode = std::fs::metadata(&connection_file)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;

        client
            .request(proto::KillKernel {
                kernel_id: started.kernel_id,
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
            })
            .await
            .unwrap();
        let is_left_behind = connection_file.exists();
        std::fs::remove_file(&connection_file).ok();

        assert_eq!(
            format!("{mode:o}"),
            "600",
            "only the owner may read the signing key"
        );
        assert!(!is_left_behind, "the file is still there");
    }

    /// Waits for something a real process does, in real time: for up to a minute,
    /// which a machine that is busy with other tests may need, and which a test that
    /// passes never waits out.
    #[allow(clippy::disallowed_methods)]
    async fn wait_until(mut done: impl FnMut() -> bool) -> bool {
        for _ in 0..6000 {
            if done() {
                return true;
            }
            smol::Timer::after(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    fn is_running(process_id: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process exists.
        unsafe { libc::kill(process_id, 0) == 0 }
    }

    /// Starts `/bin/sh` in place of a kernel, with a process of its own. Returns the
    /// kernel's id and both process ids.
    async fn start_kernel_with_a_child(
        client: &client::AnyProtoClient,
        directory: &Path,
        cx: &mut TestAppContext,
    ) -> (String, [i32; 2]) {
        let file = directory.join("process-ids");
        let script = format!(
            "sleep 30 & echo $$ $! > '{0}.new'; mv '{0}.new' '{0}'; wait",
            file.display()
        );
        let started = start_kernel(client, shell_kernel(script), cx).await;
        assert!(wait_until(|| file.exists()).await, "the kernel starts");
        let process_ids = std::fs::read_to_string(&file)
            .unwrap()
            .split_whitespace()
            .map(|process_id| process_id.parse().unwrap())
            .collect::<Vec<i32>>()
            .try_into()
            .unwrap();
        (started.kernel_id, process_ids)
    }

    #[gpui::test]
    async fn test_a_stopped_kernel_takes_its_children_along(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let directory = tempfile::tempdir().unwrap();
        let (kernel_id, process_ids) =
            start_kernel_with_a_child(&client, directory.path(), cx).await;

        client
            .request(proto::KillKernel {
                kernel_id,
                project_id: proto::REMOTE_SERVER_PROJECT_ID,
            })
            .await
            .unwrap();

        let [kernel, child] = process_ids;
        assert!(wait_until(|| !is_running(kernel)).await, "the kernel ends");
        assert!(wait_until(|| !is_running(child)).await, "its child ends");
    }

    #[gpui::test]
    async fn test_no_kernel_outlives_the_server(
        cx: &mut TestAppContext,
        server_cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let fs = Arc::new(fs::RealFs::new(None, server_cx.executor()));
        let (project, _headless) = init_test(&fs, cx, server_cx).await;
        let client = project.read_with(cx, |project, cx| {
            project.remote_client().unwrap().read(cx).proto_client()
        });
        let directory = tempfile::tempdir().unwrap();
        let (kernel_id, [kernel, _]) =
            start_kernel_with_a_child(&client, directory.path(), cx).await;
        let connection_file = std::env::temp_dir().join(format!("kernel-{kernel_id}.json"));
        assert!(connection_file.exists());

        client
            .request(proto::ShutdownRemoteServer {})
            .await
            .unwrap();
        server_cx.run_until_parked();

        assert!(wait_until(|| !is_running(kernel)).await, "the kernel ends");
        let is_left_behind = connection_file.exists();
        std::fs::remove_file(&connection_file).ok();
        assert!(!is_left_behind, "its connection file is still there");
    }
}
