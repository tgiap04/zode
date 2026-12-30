use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fs::RemoveOptions;
use futures::FutureExt as _;
use futures::channel::mpsc;
use gpui::{Entity, Focusable as _, Task, TestAppContext, UpdateGlobal as _, VisualTestContext};
use jupyter_protocol::{
    ClearOutput, DisplayData, ErrorOutput, ExecuteInput, ExecutionCount, JupyterKernelspec,
    KernelInfoReply, MediaType, Status, Stdio, StreamContent, Transient, UpdateDisplayData,
};
use nbformat::v4::Cell as NotebookCell;
use picker::PickerDelegate as _;
use project::{FakeFs, Fs as _, Project, ProjectItem as _};
use runtimelib::{ExecutionState, JupyterMessage, JupyterMessageContent};
use serde_json::json;
use settings::{KeymapFile, SettingsStore};
use util::{path, rel_path::rel_path};
use workspace::invalid_item_view::InvalidItemView;
use workspace::item::{Item as _, ItemEvent};
use workspace::{MultiWorkspace, SaveIntent, Workspace};

use super::*;
use crate::kernels::{
    LocalKernelSpecification, RemoteKernelSpecification, test_support::FakeKernel,
};
use crate::notebook::MarkdownCell;
use crate::outputs::Output;

#[path = "notebook_tests/svg_outputs.rs"]
mod svg_outputs;

const FIXTURE: &str = r##"{
 "cells": [
  {
   "attachments": {
    "dot.png": {
     "image/png": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
    }
   },
   "cell_type": "markdown",
   "id": "intro",
   "metadata": {},
   "source": [
    "# Title\n",
    "![dot](attachment:dot.png)"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": 3,
   "id": "compute",
   "metadata": {
    "tags": [
     "keep"
    ]
   },
   "outputs": [
    {
     "name": "stderr",
     "output_type": "stream",
     "text": [
      "warning\n",
      "\n",
      "done\n"
     ]
    },
    {
     "data": {
      "text/html": [
       "<b>4</b>"
      ],
      "text/plain": [
       "4"
      ]
     },
     "execution_count": 3,
     "metadata": {},
     "output_type": "execute_result"
    },
    {
     "data": {
      "application/json": {
       "points": [
        1,
        2
       ]
      },
      "application/vnd.jupyter.widget-view+json": {
       "model_id": "f00",
       "version_major": 2
      },
      "application/vnd.plotly.v1+json": {
       "data": [],
       "layout": {}
      },
      "application/x-custom+json": {
       "kind": "unknown to Zode"
      },
      "image/png": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==",
      "image/svg+xml": [
       "<svg>\n",
       "</svg>"
      ],
      "text/latex": [
       "$x^2$"
      ],
      "text/plain": [
       "<Figure>"
      ]
     },
     "metadata": {
      "needs_background": "light"
     },
     "output_type": "display_data"
    },
    {
     "ename": "ValueError",
     "evalue": "bad",
     "output_type": "error",
     "traceback": [
      "\u001b[0;31mValueError\u001b[0m: bad"
     ]
    }
   ],
   "source": [
    "print(1)\n",
    "2 + 2"
   ]
  },
  {
   "cell_type": "raw",
   "id": "notes",
   "metadata": {},
   "source": [
    "raw text"
   ]
  }
 ],
 "metadata": {
  "custom_tool": {
   "version": 1
  },
  "kernelspec": {
   "display_name": "Python 3",
   "language": "python",
   "name": "python3"
  },
  "language_info": {
   "name": "python",
   "version": "3.12.0"
  }
 },
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

struct TestNotebook<'a> {
    editor: Entity<NotebookEditor>,
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    fs: Arc<FakeFs>,
    cx: &'a mut VisualTestContext,
}

struct TestProject<'a> {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    fs: Arc<FakeFs>,
    worktree_id: project::WorktreeId,
    cx: &'a mut VisualTestContext,
}

/// A workspace on a project holding `book.ipynb`, with nothing open.
async fn project_with_notebook<'a>(content: &str, cx: &'a mut TestAppContext) -> TestProject<'a> {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        super::init(cx);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/project"), json!({ "book.ipynb": content }))
        .await;
    cx.update(|cx| ReplStore::init(fs.clone(), cx));
    let project = Project::test(fs.clone(), [path!("/project").as_ref()], cx).await;
    let worktree_id = project.update(cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).id())
            .expect("the project has a worktree")
    });

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());

    TestProject {
        workspace,
        project,
        fs,
        worktree_id,
        cx,
    }
}

impl<'a> TestProject<'a> {
    async fn open_file(&mut self) -> anyhow::Result<Box<dyn workspace::ItemHandle>> {
        let worktree_id = self.worktree_id;
        let item = self
            .workspace
            .update_in(self.cx, |workspace, window, cx| {
                workspace.open_path(
                    (worktree_id, rel_path("book.ipynb")),
                    None,
                    true,
                    window,
                    cx,
                )
            })
            .await;
        self.cx.run_until_parked();
        item
    }

    async fn open_notebook(mut self) -> TestNotebook<'a> {
        let item = self.open_file().await.expect("the notebook opens");
        let editor = item
            .downcast::<NotebookEditor>()
            .expect("an .ipynb file opens in the notebook editor");

        TestNotebook {
            editor,
            workspace: self.workspace,
            project: self.project,
            fs: self.fs,
            cx: self.cx,
        }
    }
}

async fn open_notebook<'a>(content: &str, cx: &'a mut TestAppContext) -> TestNotebook<'a> {
    project_with_notebook(content, cx)
        .await
        .open_notebook()
        .await
}

fn code_cell(id: &str, source: &str) -> serde_json::Value {
    json!({
        "cell_type": "code",
        "execution_count": 1,
        "id": id,
        "metadata": {},
        "outputs": [{ "name": "stdout", "output_type": "stream", "text": ["out\n"] }],
        "source": [source],
    })
}

fn three_cells() -> String {
    json!({
        "cells": [
            code_cell("a", "first"),
            code_cell("b", "second"),
            code_cell("c", "third"),
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string()
}

/// Cell kind and source, in notebook order.
fn summary(cells: &[NotebookCell]) -> Vec<(&'static str, String)> {
    cells
        .iter()
        .map(|cell| {
            let kind = match cell {
                NotebookCell::Code { .. } => "code",
                NotebookCell::Markdown { .. } => "markdown",
                NotebookCell::Raw { .. } => "raw",
            };
            (kind, cell.source().concat())
        })
        .collect()
}

impl TestNotebook<'_> {
    fn cells(&mut self) -> Vec<NotebookCell> {
        self.editor
            .read_with(self.cx, |editor, cx| editor.to_notebook(cx).cells)
    }

    fn summary(&mut self) -> Vec<(&'static str, String)> {
        summary(&self.cells())
    }

    fn ids(&mut self) -> Vec<String> {
        self.cells()
            .iter()
            .map(|cell| cell.id().to_string())
            .collect()
    }

    fn selected(&mut self) -> usize {
        self.editor
            .read_with(self.cx, |editor, _| editor.selected_cell_index)
    }

    fn select(&mut self, index: usize) {
        self.editor.update_in(self.cx, |editor, window, cx| {
            editor.set_selected_index(index, false, window, cx);
            editor.enter_command_mode(window, cx);
        });
        self.cx.run_until_parked();
    }

    fn dispatch(&mut self, action: impl gpui::Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    fn is_dirty(&mut self) -> bool {
        self.editor
            .read_with(self.cx, |editor, cx| editor.is_dirty(cx))
    }

    fn type_into_selected_cell(&mut self, text: &str) {
        self.editor.update_in(self.cx, |editor, window, cx| {
            let cell_editor = editor
                .get_selected_cell()
                .and_then(|cell| cell.editor(cx).cloned())
                .expect("the selected cell has an editor");
            cell_editor.update(cx, |cell_editor, cx| {
                cell_editor.insert(text, window, cx);
            });
        });
        self.cx.run_until_parked();
    }

    fn save(&mut self) -> Task<anyhow::Result<()>> {
        let project = self.project.clone();
        self.editor.update_in(self.cx, |editor, window, cx| {
            editor.save(SaveOptions::default(), project, window, cx)
        })
    }

    async fn saved_file(&mut self) -> String {
        self.cx.run_until_parked();
        self.fs
            .load(path!("/project/book.ipynb").as_ref())
            .await
            .expect("the notebook file exists")
    }

    async fn reload(&mut self) {
        let project = self.project.clone();
        self.editor
            .update_in(self.cx, |editor, window, cx| {
                editor.reload(project, window, cx)
            })
            .await
            .expect("the notebook reloads");
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn test_opens_without_starting_a_kernel(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(matches!(editor.kernel, Kernel::Shutdown));
        assert!(editor.kernel_specification.is_none());
    });
}

#[gpui::test]
async fn test_opening_leaves_the_notebook_clean(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    assert!(!notebook.is_dirty());
}

#[gpui::test]
async fn test_saving_an_untouched_notebook_changes_nothing(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(FIXTURE, cx).await;

    notebook.save().await.expect("the notebook saves");

    assert_eq!(notebook.saved_file().await, FIXTURE);
}

#[gpui::test]
async fn test_delete_cell(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(1);
    notebook.dispatch(DeleteCell);
    assert_eq!(notebook.ids(), ["a", "c"]);
    assert_eq!(notebook.selected(), 1, "the next cell takes its place");

    notebook.dispatch(DeleteCell);
    assert_eq!(notebook.ids(), ["a"]);
    assert_eq!(notebook.selected(), 0, "at the end the previous one");

    notebook.dispatch(DeleteCell);
    assert_eq!(notebook.summary(), [("code", String::new())]);
    assert_ne!(notebook.ids(), ["a"]);
    assert_eq!(notebook.selected(), 0);

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert_eq!(editor.cell_list.item_count(), 1);
    });
}

#[gpui::test]
async fn test_delete_first_cell(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(0);
    notebook.dispatch(DeleteCell);

    assert_eq!(notebook.ids(), ["b", "c"]);
    assert_eq!(notebook.selected(), 0);
}

#[gpui::test]
async fn test_convert_cell_keeps_source_and_id(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(1);
    notebook.dispatch(ConvertToMarkdown);

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    assert_eq!(notebook.summary()[1], ("markdown", "second".to_string()));
    let saved = serde_json::to_value(&notebook.cells()[1]).expect("a cell serializes");
    assert!(saved.get("outputs").is_none());
    assert!(saved.get("execution_count").is_none());
    assert_eq!(notebook.selected(), 1);

    notebook.dispatch(ConvertToCode);

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    assert_eq!(notebook.summary()[1], ("code", "second".to_string()));
    match &notebook.cells()[1] {
        NotebookCell::Code {
            outputs,
            execution_count,
            ..
        } => {
            assert!(outputs.is_empty());
            assert_eq!(*execution_count, None);
        }
        other => panic!("expected a code cell, got {other:?}"),
    }
}

#[gpui::test]
async fn test_converting_to_the_same_kind_changes_nothing(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(0);
    notebook.dispatch(ConvertToCode);

    assert!(!notebook.is_dirty());
    match &notebook.cells()[0] {
        NotebookCell::Code { outputs, .. } => assert_eq!(outputs.len(), 1),
        other => panic!("expected a code cell, got {other:?}"),
    }
}

#[gpui::test]
async fn test_insert_above_and_below(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(0);
    notebook.dispatch(AddCodeBlockAbove);
    assert_eq!(notebook.selected(), 0);
    assert_eq!(notebook.ids()[1..], ["a", "b", "c"]);

    notebook.select(2);
    notebook.dispatch(AddMarkdownBlockAbove);
    assert_eq!(notebook.selected(), 2);
    assert_eq!(notebook.summary()[2], ("markdown", String::new()));
    assert_eq!(notebook.ids()[3..], ["b", "c"]);

    notebook.select(4);
    notebook.dispatch(AddCodeBlock);
    assert_eq!(notebook.selected(), 5);
    assert_eq!(notebook.ids()[4], "c");
    assert_eq!(notebook.summary()[5], ("code", String::new()));
}

#[gpui::test]
async fn test_every_structural_change_marks_the_notebook_dirty(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let actions: [Box<dyn gpui::Action>; 8] = [
        Box::new(AddCodeBlock),
        Box::new(AddMarkdownBlockAbove),
        Box::new(DeleteCell),
        Box::new(MoveCellDown),
        Box::new(MoveCellUp),
        Box::new(ConvertToMarkdown),
        Box::new(ConvertToCode),
        Box::new(ClearOutputs),
    ];

    for action in actions {
        notebook.save().await.expect("the notebook saves");
        notebook.cx.run_until_parked();
        assert!(!notebook.is_dirty(), "saving clears the dirty state");

        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.enter_command_mode(window, cx)
            });
        notebook.cx.run_until_parked();
        notebook.cx.update(|window, cx| {
            window.dispatch_action(action.boxed_clone(), cx);
        });
        notebook.cx.run_until_parked();

        assert!(notebook.is_dirty(), "{} marks it dirty", action.name());
        notebook.editor.read_with(notebook.cx, |editor, cx| {
            assert!(
                editor.notebook_item.read(cx).is_dirty(),
                "{} marks the project item dirty",
                action.name()
            );
        });
    }
}

#[gpui::test]
async fn test_edits_are_reported_to_the_workspace(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let _subscription = notebook.cx.update(|_, cx| {
        let events = events.clone();
        cx.subscribe(&notebook.editor, move |_, event: &ItemEvent, _| {
            if let Ok(mut events) = events.lock() {
                events.push(*event);
            }
        })
    });

    notebook.select(0);
    notebook.type_into_selected_cell("more ");

    let events = events.lock().expect("no test thread panicked").clone();
    assert!(events.contains(&ItemEvent::Edit), "{events:?}");
    assert!(events.contains(&ItemEvent::UpdateTab), "{events:?}");
}

#[gpui::test]
async fn test_edited_preview_tab_is_kept(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;
    let pane = notebook
        .workspace
        .read_with(notebook.cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(notebook.cx, |pane, window, cx| {
        pane.replace_preview_item_id(notebook.editor.entity_id(), window, cx);
    });
    let is_preview = |cx: &mut VisualTestContext| {
        pane.read_with(cx, |pane, _| {
            pane.is_active_preview_item(notebook.editor.entity_id())
        })
    };
    assert!(is_preview(notebook.cx));

    notebook.cx.dispatch_action(DeleteCell);
    notebook.cx.run_until_parked();

    assert!(!is_preview(notebook.cx));
}

#[gpui::test]
async fn test_save_then_reload_keeps_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(0);
    notebook.type_into_selected_cell("line\n");
    notebook.select(1);
    notebook.dispatch(AddMarkdownBlock);
    notebook.type_into_selected_cell("# Heading\n\nbody");
    notebook.select(0);
    notebook.dispatch(MoveCellDown);
    let ids = notebook.ids();
    let cells = notebook.summary();

    notebook.save().await.expect("the notebook saves");
    notebook.reload().await;

    assert_eq!(notebook.ids(), ids);
    assert_eq!(notebook.summary(), cells);
    assert!(!notebook.is_dirty());

    notebook.save().await.expect("the notebook saves again");
    notebook.reload().await;
    assert_eq!(notebook.summary(), cells, "sources do not grow");
}

#[gpui::test]
async fn test_reload_discards_changes_and_reconnects_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(2);
    notebook.dispatch(AddCodeBlock);
    notebook.reload().await;

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    assert!(!notebook.is_dirty());
    assert!(notebook.selected() < 3);
    notebook.select(0);
    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            let cell_editor = editor
                .cell_order
                .get(2)
                .and_then(|id| editor.cell_map.get(id))
                .and_then(|cell| cell.editor(cx).cloned())
                .expect("the third cell has an editor");
            window.focus(&cell_editor.focus_handle(cx), cx);
        });
    notebook.cx.run_until_parked();
    assert_eq!(notebook.selected(), 2);
}

#[gpui::test]
async fn test_failed_save_stays_dirty(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.put_a_directory_in_the_files_place().await;

    let result = notebook.save().await;
    notebook.cx.run_until_parked();

    assert!(result.is_err());
    assert!(notebook.is_dirty());
}

#[gpui::test]
async fn test_split_copy_keeps_unsaved_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);

    let copy = notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.clone_on_split(None, window, cx)
        })
        .await
        .expect("the notebook splits");

    copy.read_with(notebook.cx, |copy, cx| {
        assert_eq!(
            summary(&copy.to_notebook(cx).cells),
            [
                ("code", "second".to_string()),
                ("code", "third".to_string())
            ]
        );
        assert!(copy.is_dirty(cx));
    });
    let original_item = notebook
        .editor
        .read_with(notebook.cx, |editor, _| editor.notebook_item.entity_id());
    let copied_item = copy.read_with(notebook.cx, |copy, _| copy.notebook_item.entity_id());
    assert_ne!(
        original_item, copied_item,
        "a shared item would let one tab close without asking to save the other's changes"
    );
}

#[gpui::test]
async fn test_runs_wait_for_a_starting_kernel(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.editor.update(notebook.cx, |editor, _| {
        editor.kernel = Kernel::StartingKernel(Task::ready(()).shared());
    });

    notebook.dispatch(RunAll);
    let (request_tx, mut request_rx) = mpsc::channel(16);
    assert!(
        !notebook.is_dirty(),
        "nothing is replaced until the run is sent"
    );
    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_ready(
            Box::new(FakeKernel {
                stops: Arc::default(),
                request_tx,
                working_directory: PathBuf::new(),
                execution_state: ExecutionState::Idle,
            }),
            cx,
        );
    });
    notebook.cx.run_until_parked();
    assert!(notebook.is_dirty(), "a run replaces the saved outputs");

    let mut sent = Vec::new();
    while let Ok(message) = request_rx.try_recv() {
        match message.content {
            JupyterMessageContent::ExecuteRequest(request) => sent.push(request.code),
            other => panic!("unexpected request {other:?}"),
        }
    }
    assert_eq!(sent, ["first", "second", "third"]);
}

fn start_fake_kernel(notebook: &mut TestNotebook<'_>) -> mpsc::Receiver<JupyterMessage> {
    let (request_tx, request_rx) = mpsc::channel(16);
    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_ready(
            Box::new(FakeKernel {
                stops: Arc::default(),
                request_tx,
                working_directory: PathBuf::new(),
                execution_state: ExecutionState::Idle,
            }),
            cx,
        );
    });
    request_rx
}

#[gpui::test]
async fn test_kernel_replies_are_saved(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    notebook.select(0);
    notebook.dispatch(Run);
    let request = requests.try_recv().expect("the run reaches the kernel");
    notebook.save().await.expect("the notebook saves");
    notebook.cx.run_until_parked();
    assert!(!notebook.is_dirty());

    let replies: [JupyterMessage; 4] = [
        ExecuteInput {
            code: "first".to_string(),
            execution_count: ExecutionCount::new(7),
        }
        .into(),
        StreamContent {
            name: Stdio::Stderr,
            text: "careful\n\n".to_string(),
        }
        .into(),
        DisplayData {
            data: serde_json::from_value(json!({
                "text/plain": "a figure",
                "image/svg+xml": "<svg/>",
            }))
            .expect("media parses"),
            ..Default::default()
        }
        .into(),
        ErrorOutput {
            ename: "KeyError".to_string(),
            evalue: "x".to_string(),
            traceback: vec!["\u{1b}[31mKeyError\u{1b}[0m".to_string()],
        }
        .into(),
    ];
    for mut reply in replies {
        reply.parent_header = Some(request.header.clone());
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.route(&reply, window, cx)
            });
    }
    notebook.cx.run_until_parked();

    assert!(
        notebook.is_dirty(),
        "output that arrived after a save is new"
    );
    let saved = serde_json::to_value(&notebook.cells()[0]).expect("a cell serializes");
    assert_eq!(saved["execution_count"], json!(7));
    assert_eq!(
        saved["outputs"],
        json!([
            { "output_type": "stream", "name": "stderr", "text": ["careful\n", "\n"] },
            {
                "output_type": "display_data",
                "metadata": {},
                "data": { "text/plain": ["a figure"], "image/svg+xml": ["<svg/>"] },
            },
            {
                "output_type": "error",
                "ename": "KeyError",
                "evalue": "x",
                "traceback": ["\u{1b}[31mKeyError\u{1b}[0m"],
            },
        ])
    );
}

#[gpui::test]
async fn test_failed_kernel_launch_ends_the_waiting_runs(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.editor.update(notebook.cx, |editor, _| {
        editor.kernel = Kernel::StartingKernel(Task::ready(()).shared());
    });
    notebook.dispatch(RunAll);

    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_errored("no ipykernel".to_string().into(), cx);
    });

    notebook.editor.read_with(notebook.cx, |editor, cx| {
        assert!(editor.pending_requests.is_empty());
        for cell in editor.cell_map.values() {
            let Cell::Code(cell) = cell else {
                panic!("expected only code cells");
            };
            assert!(!cell.read(cx).is_executing());
        }
    });
}

#[gpui::test]
async fn test_save_as_moves_the_notebook(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let original = notebook.saved_file().await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    let project_path = notebook
        .editor
        .read_with(notebook.cx, |editor, cx| ProjectPath {
            worktree_id: editor.notebook_item.read(cx).project_path.worktree_id,
            path: rel_path("copy.ipynb").into(),
        });
    let project = notebook.project.clone();

    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.save_as(project, project_path, window, cx)
        })
        .await
        .expect("the notebook saves elsewhere");
    notebook.cx.run_until_parked();
    assert!(!notebook.is_dirty());
    notebook.dispatch(DeleteCell);
    notebook.save().await.expect("the notebook saves again");

    assert_eq!(notebook.saved_file().await, original);
    let copy = notebook
        .fs
        .load(path!("/project/copy.ipynb").as_ref())
        .await
        .expect("the copy exists");
    let copy = parse_notebook_text(&copy)
        .expect("the copy parses")
        .notebook;
    assert_eq!(summary(&copy.cells), [("code", "third".to_string())]);
}

#[gpui::test]
async fn test_command_mode_keys(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    for (keymap, copy) in [
        ("keymaps/default-macos.json", "cmd-c"),
        ("keymaps/default-linux.json", "ctrl-c"),
        ("keymaps/default-windows.json", "ctrl-c"),
    ] {
        load_keymaps(&mut notebook, &[keymap]);
        notebook.reload().await;
        notebook.select(1);

        notebook.cx.simulate_keystrokes("m");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.summary()[1].0, "markdown", "{keymap}");

        notebook.cx.simulate_keystrokes("y");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.summary()[1].0, "code", "{keymap}");

        notebook.cx.simulate_keystrokes("d d");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.ids(), ["a", "c"], "{keymap}");

        notebook.cx.simulate_keystrokes("a");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.ids()[0], "a", "{keymap}");
        assert_eq!(notebook.summary()[1], ("code", String::new()), "{keymap}");

        // Inside a cell's editor the same letters are text.
        notebook.cx.simulate_input("abdmy");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.summary()[1], ("code", "abdmy".to_string()));
        assert_eq!(notebook.ids().len(), 3, "{keymap}");

        notebook.cx.simulate_keystrokes("escape b");
        notebook.cx.run_until_parked();
        assert_eq!(notebook.selected(), 2, "{keymap}");
        assert_eq!(notebook.summary()[2], ("code", String::new()), "{keymap}");

        notebook.select(0);
        notebook
            .cx
            .write_to_clipboard(gpui::ClipboardItem::new_string(String::new()));
        notebook.cx.simulate_keystrokes("enter");
        notebook.cx.run_until_parked();
        notebook.cx.dispatch_action(editor::actions::SelectAll);
        notebook.cx.simulate_keystrokes(copy);
        notebook.cx.run_until_parked();
        assert_eq!(
            notebook
                .cx
                .read_from_clipboard()
                .and_then(|item| item.text()),
            Some("first".to_string()),
            "{copy} copies in a cell with {keymap}"
        );
    }
}

impl TestNotebook<'_> {
    async fn write_to_disk(&mut self, content: String) {
        self.fs
            .atomic_write(PathBuf::from(path!("/project/book.ipynb")), content)
            .await
            .expect("the file is written");
        self.cx.run_until_parked();
    }

    fn has_conflict(&mut self) -> bool {
        self.editor
            .read_with(self.cx, |editor, cx| editor.has_conflict(cx))
    }

    /// Saves the way the user does, through the pane and its prompts.
    fn save_through_pane(&mut self, intent: SaveIntent) -> Task<anyhow::Result<()>> {
        let task = self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.save_active_item(intent, window, cx)
        });
        self.cx.run_until_parked();
        task
    }

    fn tab_title(&mut self) -> String {
        self.editor.read_with(self.cx, |editor, cx| {
            editor.tab_content_text(0, cx).to_string()
        })
    }
}

fn one_cell(source: &str) -> String {
    json!({
        "cells": [code_cell("z", source)],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string()
}

#[gpui::test]
async fn test_a_change_on_disk_reloads_a_clean_notebook(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.write_to_disk(one_cell("from disk")).await;

    assert_eq!(notebook.summary(), [("code", "from disk".to_string())]);
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
}

#[gpui::test]
async fn test_a_change_on_disk_is_not_overwritten_without_asking(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.write_to_disk(one_cell("from disk")).await;

    assert!(notebook.has_conflict());
    assert_eq!(notebook.ids(), ["b", "c"], "unsaved cells are kept");

    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(notebook.cx.has_pending_prompt());
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    assert_eq!(notebook.saved_file().await, one_cell("from disk"));

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Overwrite");
    save.await.expect("the notebook saves");
    assert_ne!(notebook.saved_file().await, one_cell("from disk"));
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
}

#[gpui::test]
async fn test_saving_leaves_no_conflict_behind(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.save().await.expect("the notebook saves");
    notebook.dispatch(DeleteCell);

    assert!(notebook.is_dirty());
    assert!(!notebook.has_conflict());
    assert_eq!(notebook.ids(), ["c"], "its own save does not reload it");
}

#[gpui::test]
async fn test_a_deleted_file_is_reported(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;

    notebook
        .fs
        .remove_file(path!("/project/book.ipynb").as_ref(), Default::default())
        .await
        .expect("the file is removed");
    notebook.cx.run_until_parked();

    notebook.editor.read_with(notebook.cx, |editor, cx| {
        assert!(editor.has_deleted_file(cx));
    });
}

#[gpui::test]
async fn test_a_renamed_notebook_saves_to_its_new_path(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let project = notebook.project.clone();
    let (entry_id, worktree_id) = notebook.editor.read_with(notebook.cx, |editor, cx| {
        let item = editor.notebook_item.read(cx);
        (
            item.entry_id(cx).expect("the notebook has an entry"),
            editor.worktree_id,
        )
    });

    project
        .update(notebook.cx, |project, cx| {
            let new_path = ProjectPath {
                worktree_id,
                path: rel_path("renamed.ipynb").into(),
            };
            project.rename_entry(entry_id, new_path, cx)
        })
        .await
        .expect("the file is renamed");
    notebook.cx.run_until_parked();

    assert_eq!(notebook.tab_title(), "renamed.ipynb");
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.save().await.expect("the notebook saves");
    notebook.cx.run_until_parked();
    let renamed = notebook
        .fs
        .load(path!("/project/renamed.ipynb").as_ref())
        .await
        .expect("the renamed file exists");
    let renamed = parse_notebook_text(&renamed).expect("it parses").notebook;
    assert_eq!(renamed.cells.len(), 2);
    assert!(
        notebook
            .fs
            .load(path!("/project/book.ipynb").as_ref())
            .await
            .is_err(),
        "the old path stays gone"
    );
}

#[gpui::test]
async fn test_a_second_view_follows_a_save(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut split = || {
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.clone_on_split(None, window, cx)
            })
    };
    let clean_copy = split().await.expect("the notebook splits");
    let edited_copy = split().await.expect("the notebook splits");
    notebook.cx.run_until_parked();
    edited_copy.update_in(notebook.cx, |editor, window, cx| {
        editor.delete_cell(window, cx)
    });

    notebook.select(2);
    notebook.dispatch(DeleteCell);
    notebook.save().await.expect("the notebook saves");
    notebook.cx.run_until_parked();

    clean_copy.read_with(notebook.cx, |copy, cx| {
        assert_eq!(copy.to_notebook(cx).cells.len(), 2);
        assert!(!copy.is_dirty(cx));
        assert!(!copy.has_conflict(cx));
    });
    edited_copy.read_with(notebook.cx, |copy, cx| {
        assert!(copy.is_dirty(cx));
        assert!(copy.has_conflict(cx));
    });
}

#[gpui::test]
async fn test_an_unreadable_change_on_disk_is_not_overwritten(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let merge_conflict = "<<<<<<< ours\n{}\n>>>>>>> theirs\n".to_string();

    notebook.write_to_disk(merge_conflict.clone()).await;

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.load_error.is_some(), "the user is told why");
    });
    // With nothing of its own to save there is nothing to ask about, and
    // nothing is written.
    assert!(!notebook.has_conflict());
    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(!notebook.cx.has_pending_prompt());
    assert!(save.await.is_err());
    assert_eq!(notebook.saved_file().await, merge_conflict);

    notebook.select(0);
    notebook.dispatch(DeleteCell);
    assert!(notebook.has_conflict());
    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(notebook.cx.has_pending_prompt());
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    assert_eq!(notebook.saved_file().await, merge_conflict);
}

#[gpui::test]
async fn test_outputs_that_cannot_be_read_are_saved_unchanged(cx: &mut TestAppContext) {
    let outputs = json!([
        { "name": "stdout", "output_type": "stream", "text": ["before\n"] },
        {
            "data": { "text/plain": ["4"] },
            "execution_count": null,
            "metadata": {},
            "output_type": "execute_result",
        },
        {
            "data": { "application/vnd.dataresource+json": { "schema": 3 } },
            "metadata": {},
            "output_type": "display_data",
        },
        { "output_type": "from_a_newer_jupyter", "payload": [1, 2] },
        { "name": "stderr", "output_type": "stream", "text": ["after\n"] },
    ]);

    for minor in [5, 2] {
        let content = json!({
            "cells": [
                {
                    "cell_type": "code",
                    "execution_count": 1,
                    "id": "results",
                    "metadata": {},
                    "outputs": outputs,
                    "source": ["2 + 2"],
                },
                code_cell("other", "edit me"),
            ],
            "metadata": {},
            "nbformat": 4,
            "nbformat_minor": minor,
        })
        .to_string();
        let mut notebook = open_notebook(&content, cx).await;
        notebook.select(1);
        notebook.type_into_selected_cell("now ");

        notebook.save().await.expect("the notebook saves");

        let saved: serde_json::Value =
            serde_json::from_str(&notebook.saved_file().await).expect("the file is JSON");
        assert_eq!(saved["cells"][0]["outputs"], outputs, "nbformat 4.{minor}");
    }
}

fn reindented(content: &str, indent: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(content).expect("the notebook is JSON");
    let mut output = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    serde::Serialize::serialize(
        &value,
        &mut serde_json::Serializer::with_formatter(&mut output, formatter),
    )
    .expect("the notebook serializes");
    String::from_utf8(output).expect("JSON is UTF-8")
}

#[gpui::test]
async fn test_saving_keeps_the_files_layout(cx: &mut TestAppContext) {
    for content in [
        reindented(FIXTURE, "  "),
        reindented(FIXTURE, "\t"),
        format!("{}\n", reindented(FIXTURE, "    ")),
        serde_json::from_str::<serde_json::Value>(FIXTURE)
            .expect("the fixture is JSON")
            .to_string(),
    ] {
        let mut notebook = open_notebook(&content, cx).await;

        notebook.save().await.expect("the notebook saves");

        assert_eq!(notebook.saved_file().await, content);

        notebook.select(1);
        notebook.type_into_selected_cell("now_");
        notebook.save().await.expect("the notebook saves");

        assert_eq!(
            notebook.saved_file().await,
            content.replace("print(1)", "now_print(1)")
        );
    }
}

#[gpui::test]
async fn test_saving_keeps_the_line_endings_of_unedited_cells(cx: &mut TestAppContext) {
    let sources = json!(["one\r\n", "two\r", "three"]);
    let content = json!({
        "cells": [
            {
                "cell_type": "code",
                "execution_count": null,
                "id": "code",
                "metadata": {},
                "outputs": [],
                "source": sources,
            },
            { "cell_type": "markdown", "id": "markdown", "metadata": {}, "source": sources },
            { "cell_type": "raw", "id": "raw", "metadata": {}, "source": sources },
            code_cell("edited", "change me"),
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string();
    let mut notebook = open_notebook(&content, cx).await;
    assert!(!notebook.is_dirty());
    notebook.select(3);
    notebook.type_into_selected_cell("now ");

    notebook.save().await.expect("the notebook saves");

    let saved: serde_json::Value =
        serde_json::from_str(&notebook.saved_file().await).expect("the file is JSON");
    for index in 0..3 {
        assert_eq!(saved["cells"][index]["source"], sources, "cell {index}");
    }
    assert_eq!(saved["cells"][3]["source"], json!(["now change me"]));
}

#[gpui::test]
async fn test_a_notebook_that_cannot_be_read_says_why(cx: &mut TestAppContext) {
    let mut test_project = project_with_notebook("{ not a notebook", cx).await;

    let item = test_project.open_file().await;

    let item = item.expect("a view explains the failure");
    let view = item
        .downcast::<InvalidItemView>()
        .expect("the file cannot be shown as a notebook");
    view.read_with(test_project.cx, |view, _| {
        assert!(!view.error.is_empty());
    });
}

#[gpui::test]
async fn test_save_as_from_the_pane(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let original = notebook.saved_file().await;
    notebook
        .fs
        .insert_tree(path!("/elsewhere"), json!({}))
        .await;
    let first_worktree = notebook
        .editor
        .read_with(notebook.cx, |editor, _| editor.worktree_id);
    notebook.select(0);
    notebook.dispatch(DeleteCell);

    let save = notebook.save_through_pane(SaveIntent::SaveAs);
    assert!(notebook.cx.did_prompt_for_new_path());
    notebook
        .cx
        .simulate_new_path_selection(|_| Some(PathBuf::from(path!("/elsewhere/copy.ipynb"))));
    save.await.expect("the notebook saves elsewhere");
    notebook.cx.run_until_parked();

    assert!(!notebook.is_dirty());
    assert_eq!(notebook.tab_title(), "copy.ipynb");
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert_ne!(editor.worktree_id, first_worktree);
    });
    assert_eq!(notebook.saved_file().await, original);
    let copy = notebook
        .fs
        .load(path!("/elsewhere/copy.ipynb").as_ref())
        .await
        .expect("the copy exists");
    let copy = parse_notebook_text(&copy)
        .expect("the copy parses")
        .notebook;
    assert_eq!(copy.cells.len(), 2);
}

/// Puts a copy of the notebook in a pane to the right, leaving the focus on the
/// original.
async fn split_right(notebook: &mut TestNotebook<'_>) -> Entity<NotebookEditor> {
    let copy = notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.clone_on_split(None, window, cx)
        })
        .await
        .expect("the notebook splits");
    notebook
        .workspace
        .update_in(notebook.cx, |workspace, window, cx| {
            let pane = workspace.split_pane(
                workspace.active_pane().clone(),
                workspace::SplitDirection::Right,
                window,
                cx,
            );
            workspace.add_item(pane, Box::new(copy.clone()), None, false, false, window, cx);
        });
    notebook.cx.run_until_parked();
    notebook.select(1);
    copy
}

fn click(notebook: &mut TestNotebook<'_>, button: &'static str) -> bool {
    // The window's own frames reuse cached views, which record no element bounds.
    let (size, root) = notebook.cx.update(|window, _| {
        (
            window.viewport_size(),
            window.root::<MultiWorkspace>().flatten(),
        )
    });
    let root = root.expect("the window shows a workspace");
    notebook.cx.draw(gpui::point(px(0.), px(0.)), size, |_, _| {
        root.into_any_element()
    });
    let bounds = notebook
        .cx
        .debug_bounds(button)
        .unwrap_or_else(|| panic!("{button} is on screen"));
    let width = notebook.cx.update(|window, _| window.viewport_size().width);
    notebook
        .cx
        .simulate_click(bounds.center(), gpui::Modifiers::default());
    notebook.cx.run_until_parked();
    bounds.center().x > width / 2.
}

#[gpui::test]
async fn test_buttons_act_on_their_own_notebook(cx: &mut TestAppContext) {
    for button in [
        "ICON-Trash",
        "ICON-FileMarkdown",
        "ICON-Code",
        "ICON-Plus",
        "ICON-ArrowDown",
        "ICON-ListX",
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        let copy = split_right(&mut notebook).await;
        let before = notebook.cells();
        let original_before = serde_json::to_value(&before).expect("cells serialize");

        let clicked_right = click(&mut notebook, button);

        let original = serde_json::to_value(notebook.cells()).expect("cells serialize");
        let copy = serde_json::to_value(
            copy.read_with(notebook.cx, |copy, cx| copy.to_notebook(cx).cells),
        )
        .expect("cells serialize");
        let (clicked, other) = if clicked_right {
            (copy, original)
        } else {
            (original, copy)
        };
        assert_ne!(clicked, original_before, "{button} changes its notebook");
        assert_eq!(other, original_before, "{button} leaves the other alone");
    }
}

#[gpui::test]
async fn test_a_notebook_opened_on_its_own_is_a_notebook(cx: &mut TestAppContext) {
    let test_project = project_with_notebook(&three_cells(), cx).await;
    let alone = Project::test(
        test_project.fs.clone(),
        [path!("/project/book.ipynb").as_ref()],
        test_project.cx,
    )
    .await;
    let worktree_id = alone.update(test_project.cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).id())
            .expect("the project has a worktree")
    });

    let open = test_project.cx.update(|_, cx| {
        let path = ProjectPath {
            worktree_id,
            path: util::rel_path::RelPath::empty().into(),
        };
        <NotebookItem as project::ProjectItem>::try_open(&alone, &path, cx)
    });

    let item = open
        .expect("the file is recognised by its real name")
        .await
        .expect("the notebook opens");
    let editor = test_project
        .cx
        .update(|window, cx| cx.new(|cx| NotebookEditor::new(alone.clone(), item, window, cx)));
    editor.read_with(test_project.cx, |editor, cx| {
        assert_eq!(
            editor.working_directory(cx),
            PathBuf::from(path!("/project"))
        );
    });
}

fn kernelspec(language: &str) -> JupyterKernelspec {
    JupyterKernelspec {
        argv: vec![
            "/usr/bin/false".to_string(),
            "{connection_file}".to_string(),
        ],
        display_name: language.to_string(),
        language: language.to_string(),
        interrupt_mode: None,
        metadata: None,
        env: None,
    }
}

fn installed_kernel(name: &str, language: &str) -> KernelSpecification {
    KernelSpecification::Jupyter(LocalKernelSpecification {
        name: name.to_string(),
        path: PathBuf::from(name),
        kernelspec: kernelspec(language),
    })
}

/// A kernel on a server that is not there: starting it fails without starting
/// anything.
fn unreachable_kernel(name: &str) -> KernelSpecification {
    KernelSpecification::JupyterServer(RemoteKernelSpecification {
        name: name.to_string(),
        url: "http://unreachable.invalid".to_string(),
        token: String::new(),
        kernelspec: kernelspec("python"),
    })
}

fn notebook_recording(kernel_name: &str, language: &str) -> String {
    json!({
        "cells": [code_cell("a", "first")],
        "metadata": {
            "kernelspec": { "display_name": kernel_name, "language": language, "name": kernel_name },
        },
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string()
}

impl TestNotebook<'_> {
    fn install_kernels(&mut self, kernels: Vec<KernelSpecification>) {
        self.cx.update(|_, cx| {
            ReplStore::global(cx).update(cx, |store, cx| {
                store.set_kernel_specifications_for_test(kernels);
                cx.notify();
            });
        });
    }

    fn recorded_kernel(&mut self) -> Option<String> {
        self.editor.read_with(self.cx, |editor, cx| {
            let metadata = &editor.notebook_item.read(cx).notebook.metadata;
            metadata
                .kernelspec
                .as_ref()
                .map(|kernelspec| kernelspec.name.clone())
        })
    }

    fn matching_kernel(&mut self) -> Option<String> {
        self.editor.read_with(self.cx, |editor, cx| {
            editor
                .matching_kernel(cx)
                .map(|kernel| kernel.name().to_string())
        })
    }

    fn is_running_a_cell(&mut self) -> bool {
        self.editor.read_with(self.cx, |editor, cx| {
            editor.cell_map.values().any(|cell| match cell {
                Cell::Code(cell) => cell.read(cx).is_executing(),
                _ => false,
            })
        })
    }

    fn outputs(&mut self) -> usize {
        match &self.cells()[0] {
            NotebookCell::Code { outputs, .. } => outputs.len(),
            other => panic!("expected a code cell, got {other:?}"),
        }
    }
}

#[gpui::test]
async fn test_the_notebooks_own_kernel_is_preferred(cx: &mut TestAppContext) {
    for (recorded, language, expected) in [
        ("julia-1.10", "julia", Some("julia-1.10")),
        ("gone", "julia", Some("julia-1.10")),
        ("gone", "Python", Some("python3")),
        ("gone", "r", None),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&notebook_recording(recorded, language), &mut cx).await;
        notebook.install_kernels(vec![
            installed_kernel("python3", "python"),
            installed_kernel("julia-1.10", "julia"),
        ]);

        assert_eq!(
            notebook.matching_kernel().as_deref(),
            expected,
            "{recorded} written in {language}"
        );
    }
}

#[gpui::test]
async fn test_running_without_a_matching_kernel_asks_for_one(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_recording("gone", "r"), cx).await;
    notebook.install_kernels(vec![installed_kernel("python3", "python")]);
    notebook.select(0);

    notebook.dispatch(Run);

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.kernel_picker_handle.is_deployed());
        assert!(matches!(editor.kernel, Kernel::Shutdown));
    });
    assert!(!notebook.is_running_a_cell());
    assert_eq!(notebook.outputs(), 1, "nothing ran, so nothing is lost");
    assert!(!notebook.is_dirty());
}

#[gpui::test]
async fn test_a_kernel_that_does_not_start_changes_nothing(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_recording("python3", "python"), cx).await;
    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.kernel_specification = Some(unreachable_kernel("other"));
            editor.execute_cell(editor.cell_order[0].clone(), window, cx);
        });
    notebook.cx.run_until_parked();

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(matches!(editor.kernel, Kernel::ErroredLaunch(_)));
    });
    assert_eq!(notebook.recorded_kernel().as_deref(), Some("python3"));
    assert_eq!(notebook.outputs(), 1, "the cell keeps what it showed");
    assert!(!notebook.is_running_a_cell());
    assert!(!notebook.is_dirty());
}

#[gpui::test]
async fn test_the_chosen_kernel_is_recorded_once_it_runs(cx: &mut TestAppContext) {
    for (chosen, expected) in [(true, "julia-1.10"), (false, "python3")] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&notebook_recording("python3", "python"), &mut cx).await;
        notebook.editor.update(notebook.cx, |editor, _| {
            editor.kernel_specification = Some(installed_kernel("julia-1.10", "julia"));
            editor.kernel_chosen = chosen;
        });
        assert_eq!(notebook.recorded_kernel().as_deref(), Some("python3"));

        let _requests = start_fake_kernel(&mut notebook);

        assert_eq!(
            notebook.recorded_kernel().as_deref(),
            Some(expected),
            "chosen by the user: {chosen}"
        );
        assert_eq!(notebook.is_dirty(), chosen);
    }
}

#[gpui::test]
async fn test_a_failed_kernel_is_explained(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;

    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_errored("no module named ipykernel".to_string().into(), cx);
    });
    notebook.cx.run_until_parked();

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(
            editor
                .kernel_tooltip()
                .contains("no module named ipykernel")
        );
    });
    notebook.workspace.read_with(notebook.cx, |workspace, _| {
        assert_eq!(workspace.notification_ids().len(), 1);
    });
}

#[gpui::test]
async fn test_opening_does_not_look_for_kernels(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;

    notebook.editor.read_with(notebook.cx, |editor, cx| {
        let store = ReplStore::global(cx);
        let store = store.read(cx);
        assert!(!store.has_looked_for_kernels());
        assert!(!store.has_python_kernelspecs(editor.worktree_id));
    });
}

#[gpui::test]
async fn test_the_kernel_runs_beside_the_notebook(cx: &mut TestAppContext) {
    let mut test_project = project_with_notebook(&three_cells(), cx).await;
    test_project
        .fs
        .insert_tree(
            path!("/project/nested"),
            json!({ "inner.ipynb": three_cells() }),
        )
        .await;
    test_project.cx.run_until_parked();
    let worktree_id = test_project.worktree_id;
    let item = test_project
        .workspace
        .update_in(test_project.cx, |workspace, window, cx| {
            workspace.open_path(
                (worktree_id, rel_path("nested/inner.ipynb")),
                None,
                true,
                window,
                cx,
            )
        })
        .await
        .expect("the nested notebook opens");
    let editor = item.downcast::<NotebookEditor>().expect("it is a notebook");

    editor.read_with(test_project.cx, |editor, cx| {
        assert_eq!(
            editor.working_directory(cx),
            PathBuf::from(path!("/project/nested"))
        );
    });
}

#[gpui::test]
async fn test_running_a_cell_again_drops_the_first_run(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    notebook.select(0);
    notebook.dispatch(Run);
    let first = requests.try_recv().expect("the first run is sent");
    notebook.dispatch(Run);
    let second = requests.try_recv().expect("the second run is sent");

    let route =
        |notebook: &mut TestNotebook<'_>, request: &JupyterMessage, mut reply: JupyterMessage| {
            reply.parent_header = Some(request.header.clone());
            notebook
                .editor
                .update_in(notebook.cx, |editor, window, cx| {
                    editor.route(&reply, window, cx)
                });
        };
    let text = |text: &str| -> JupyterMessage {
        StreamContent {
            name: Stdio::Stdout,
            text: text.to_string(),
        }
        .into()
    };
    route(&mut notebook, &first, text("stale"));
    route(&mut notebook, &second, text("one "));
    route(&mut notebook, &second, text("two"));
    let idle = Status {
        execution_state: ExecutionState::Idle,
    };
    route(&mut notebook, &second, idle.into());

    let saved = serde_json::to_value(&notebook.cells()[0]).expect("a cell serializes");
    assert_eq!(
        saved["outputs"],
        json!([{ "output_type": "stream", "name": "stdout", "text": ["one two"] }])
    );
    assert!(!notebook.is_running_a_cell());
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.execution_requests.is_empty());
    });
}

#[gpui::test]
async fn test_a_replaced_kernel_is_not_heard(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let old = notebook
        .editor
        .update(notebook.cx, |editor, cx| editor.new_kernel_relay(cx));
    let new = notebook
        .editor
        .update(notebook.cx, |editor, cx| editor.new_kernel_relay(cx));
    let _requests = start_fake_kernel(&mut notebook);

    old.update(notebook.cx, |relay, cx| {
        relay.kernel_errored("the old one died".to_string().into(), cx);
    });
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(matches!(editor.kernel, Kernel::RunningKernel(_)));
    });

    new.update(notebook.cx, |relay, cx| {
        relay.kernel_errored("this one died".to_string().into(), cx);
    });
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(matches!(editor.kernel, Kernel::ErroredLaunch(_)));
    });
}

#[gpui::test]
async fn test_the_first_error_of_a_kernel_is_the_one_shown(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let relay = notebook
        .editor
        .update(notebook.cx, |editor, cx| editor.new_kernel_relay(cx));
    let _requests = start_fake_kernel(&mut notebook);

    for error in [
        "kernel process exited (signal: 9)",
        "handling failed for routing task: Broken pipe",
    ] {
        relay.update(notebook.cx, |relay, cx| {
            relay.kernel_errored(error.to_string().into(), cx);
        });
    }

    notebook.editor.read_with(notebook.cx, |editor, _| {
        let tooltip = editor.kernel_tooltip();
        assert!(tooltip.contains("kernel process exited"), "{tooltip}");
    });
}

#[gpui::test]
async fn test_a_kernel_that_dies_before_it_is_taken_over_is_not_used(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let relay = notebook
        .editor
        .update(notebook.cx, |editor, cx| editor.new_kernel_relay(cx));
    relay.update(notebook.cx, |relay, cx| {
        relay.kernel_errored("kernel process exited".to_string().into(), cx);
    });

    let (request_tx, _request_rx) = mpsc::channel(16);
    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_launched(
            relay.entity_id(),
            Box::new(FakeKernel {
                stops: Arc::default(),
                request_tx,
                working_directory: PathBuf::new(),
                execution_state: ExecutionState::Idle,
            }),
            cx,
        );
        assert!(
            matches!(editor.kernel, Kernel::ErroredLaunch(_)),
            "{:?}",
            editor.kernel
        );
    });
}

#[gpui::test]
async fn test_closing_a_notebook_stops_its_kernel(cx: &mut TestAppContext) {
    for quit in [false, true] {
        let mut cx = cx.new_app();
        let notebook = open_notebook(&three_cells(), &mut cx).await;
        let stops = Arc::new(AtomicUsize::new(0));
        let (request_tx, _request_rx) = mpsc::channel(16);
        let TestNotebook {
            editor,
            workspace,
            cx: window,
            ..
        } = notebook;
        editor.update(window, |editor, cx| {
            editor.kernel_ready(
                Box::new(FakeKernel {
                    stops: stops.clone(),
                    request_tx,
                    working_directory: PathBuf::new(),
                    execution_state: ExecutionState::Idle,
                }),
                cx,
            );
        });

        if quit {
            drop(editor);
            cx.quit();
        } else {
            let weak = editor.downgrade();
            let item_id = editor.entity_id();
            drop(editor);
            let pane = workspace.read_with(window, |workspace, _| workspace.active_pane().clone());
            pane.update_in(window, |pane, window, cx| {
                pane.remove_item(item_id, false, false, window, cx);
            });
            window.run_until_parked();
            window.update(|window, _| window.refresh());
            window.run_until_parked();
            assert!(weak.upgrade().is_none(), "the closed notebook is released");
        }

        assert!(stops.load(Ordering::SeqCst) > 0, "quitting: {quit}");
    }
}

#[gpui::test]
async fn test_closing_the_window_stops_the_kernel(cx: &mut TestAppContext) {
    let notebook = open_notebook(&three_cells(), cx).await;
    let stops = Arc::new(AtomicUsize::new(0));
    let (request_tx, _request_rx) = mpsc::channel(16);
    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_ready(
            Box::new(FakeKernel {
                stops: stops.clone(),
                request_tx,
                working_directory: PathBuf::new(),
                execution_state: ExecutionState::Idle,
            }),
            cx,
        );
    });
    let TestNotebook {
        editor,
        workspace,
        cx: window,
        ..
    } = notebook;
    let weak_editor = editor.downgrade();
    drop((editor, workspace));

    window.update(|window, _| window.remove_window());
    window.run_until_parked();

    assert!(weak_editor.upgrade().is_none(), "the notebook is released");
    assert_eq!(stops.load(Ordering::SeqCst), 1, "its kernel is stopped");
}

#[gpui::test]
async fn test_a_kernel_that_dies_behind_an_open_connection_ends_its_runs(cx: &mut TestAppContext) {
    for execution_state in [
        ExecutionState::Dead,
        ExecutionState::Restarting,
        ExecutionState::AutoRestarting,
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        let _requests = start_fake_kernel(&mut notebook);
        notebook.select(0);
        notebook.dispatch(Run);
        assert!(notebook.is_running_a_cell());

        // Whoever watches the kernel says this, not the kernel in answer to a run.
        let status: JupyterMessage = Status {
            execution_state: execution_state.clone(),
        }
        .into();
        assert!(status.parent_header.is_none());
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.route(&status, window, cx)
            });

        assert!(!notebook.is_running_a_cell(), "{execution_state:?}");
        notebook.editor.read_with(notebook.cx, |editor, _| {
            let tooltip = editor.kernel_tooltip();
            assert!(tooltip.contains("variables are lost"), "{tooltip}");
        });
    }
}

#[gpui::test]
async fn test_moving_cells_changes_their_order(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;

    notebook.select(0);
    notebook.dispatch(MoveCellUp);
    notebook.select(2);
    notebook.dispatch(MoveCellDown);
    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    assert!(!notebook.is_dirty(), "a move past either end does nothing");

    notebook.select(0);
    notebook.dispatch(MoveCellDown);
    assert_eq!(notebook.ids(), ["b", "a", "c"]);
    assert_eq!(notebook.selected(), 1);
    assert!(notebook.is_dirty());

    notebook.dispatch(MoveCellUp);
    assert_eq!(notebook.ids(), ["a", "b", "c"]);
}

#[gpui::test]
async fn test_removed_cells_are_not_run(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.editor.update(notebook.cx, |editor, _| {
        editor.kernel = Kernel::StartingKernel(Task::ready(()).shared());
    });
    notebook.dispatch(RunAll);
    let waiting = notebook
        .editor
        .read_with(notebook.cx, |editor, _| editor.pending_requests.clone());

    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.select(0);
    notebook.dispatch(ConvertToMarkdown);
    let mut requests = start_fake_kernel(&mut notebook);

    let mut sent = Vec::new();
    while let Ok(message) = requests.try_recv() {
        match message.content {
            JupyterMessageContent::ExecuteRequest(request) => sent.push(request.code),
            other => panic!("unexpected request {other:?}"),
        }
    }
    assert_eq!(sent, ["third"]);

    let before = serde_json::to_value(notebook.cells()).expect("cells serialize");
    for request in &waiting[..2] {
        let mut reply: JupyterMessage = StreamContent {
            name: Stdio::Stdout,
            text: "late".to_string(),
        }
        .into();
        reply.parent_header = Some(request.header.clone());
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.route(&reply, window, cx)
            });
    }
    let after = serde_json::to_value(notebook.cells()).expect("cells serialize");
    assert_eq!(after, before);
}

#[gpui::test]
async fn test_typing_in_the_kernel_picker_leaves_the_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.install_kernels(Vec::new());
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.select(1);

    let opened = Rc::new(RefCell::new(None));
    notebook.cx.update(|_, cx| {
        let opened = opened.clone();
        cx.observe_new(move |_: &mut Picker<KernelPickerDelegate>, _, cx| {
            *opened.borrow_mut() = Some(cx.entity());
        })
        .detach();
    });
    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.kernel_picker_handle.show(window, cx);
        });
    notebook.cx.run_until_parked();
    // The menu takes the focus two frames later, and tests draw no frames.
    let picker = opened.borrow().clone().expect("the picker opens");
    notebook.cx.update(|window, cx| {
        window.focus(&picker.focus_handle(cx), cx);
    });
    notebook.cx.run_until_parked();
    notebook.cx.simulate_keystrokes("d d");
    notebook.cx.run_until_parked();

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.kernel_picker_handle.is_deployed());
    });
    assert_eq!(notebook.ids(), ["a", "b", "c"]);

    let listed = |cx: &mut VisualTestContext| {
        picker.read_with(cx, |picker, _| picker.delegate.match_count())
    };
    notebook.cx.simulate_keystrokes("backspace backspace");
    assert_eq!(listed(notebook.cx), 0);
    notebook.install_kernels(vec![installed_kernel("python3", "python")]);
    notebook.cx.run_until_parked();
    assert!(listed(notebook.cx) > 0, "kernels found later are listed");
}

#[gpui::test]
async fn test_interrupt_from_command_mode(cx: &mut TestAppContext) {
    for (keymap, interrupt) in [
        ("keymaps/default-macos.json", "cmd-c"),
        ("keymaps/default-linux.json", "ctrl-c"),
        ("keymaps/default-windows.json", "ctrl-c"),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        load_keymaps(&mut notebook, &[keymap]);
        let mut requests = start_fake_kernel(&mut notebook);
        notebook.select(0);

        notebook.cx.simulate_keystrokes(interrupt);
        notebook.cx.run_until_parked();

        let request = requests.try_recv().expect("the kernel is interrupted");
        assert!(
            matches!(request.content, JupyterMessageContent::InterruptRequest(_)),
            "{keymap}"
        );
    }
}

#[gpui::test]
async fn test_command_keys_work_on_a_cell_without_an_editor(cx: &mut TestAppContext) {
    let content = json!({
        "cells": [
            code_cell("a", "first"),
            { "cell_type": "raw", "id": "r", "metadata": {}, "source": ["as it is"] },
        ],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string();
    let mut notebook = open_notebook(&content, cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.select(1);

    notebook.cx.simulate_keystrokes("enter");
    notebook.cx.run_until_parked();
    notebook.cx.simulate_keystrokes("d d");
    notebook.cx.run_until_parked();

    assert_eq!(notebook.ids(), ["a"]);
}

#[gpui::test]
async fn test_vim_keys_insert_below_and_above(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    load_keymaps(
        &mut notebook,
        &["keymaps/default-macos.json", "keymaps/vim.json"],
    );
    notebook.select(1);

    notebook.cx.simulate_keystrokes("o");
    notebook.cx.run_until_parked();
    assert_eq!(notebook.ids().len(), 4);
    assert_eq!(notebook.summary()[2], ("code", String::new()));

    notebook.select(0);
    notebook.cx.simulate_keystrokes("shift-o");
    notebook.cx.run_until_parked();
    assert_eq!(notebook.ids().len(), 5);
    assert_eq!(notebook.summary()[0], ("code", String::new()));
    assert_eq!(notebook.ids()[1], "a");
}

#[gpui::test]
async fn test_converting_and_back_keeps_attached_images(cx: &mut TestAppContext) {
    let attachments = json!({ "figure.png": { "image/png": "aGVsbG8=" } });
    let content = json!({
        "cells": [{
            "cell_type": "markdown",
            "id": "m",
            "metadata": {},
            "attachments": attachments,
            "source": ["![figure](attachment:figure.png)"],
        }],
        "metadata": {},
        "nbformat": 4,
        "nbformat_minor": 5,
    })
    .to_string();
    let mut notebook = open_notebook(&content, cx).await;
    notebook.select(0);

    notebook.dispatch(ConvertToCode);
    let code = serde_json::to_value(&notebook.cells()[0]).expect("a cell serializes");
    assert_eq!(code.get("attachments"), None);

    notebook.dispatch(ConvertToMarkdown);
    let markdown = serde_json::to_value(&notebook.cells()[0]).expect("a cell serializes");
    assert_eq!(markdown["attachments"], attachments);
}

fn notebook_of(cells: Vec<serde_json::Value>) -> String {
    json!({ "cells": cells, "metadata": {}, "nbformat": 4, "nbformat_minor": 5 }).to_string()
}

impl TestNotebook<'_> {
    /// The file's text, which other views of it share with the notebook.
    fn buffer(&mut self) -> Entity<Buffer> {
        self.editor.read_with(self.cx, |editor, cx| {
            editor.notebook_item.read(cx).buffer.clone()
        })
    }

    /// Edits the file's text the way another view of the file would.
    fn edit_raw_text(&mut self, from: &str, to: &str) -> String {
        let buffer = self.buffer();
        buffer.update(self.cx, |buffer, cx| {
            let start = buffer.text().find(from).expect("the file has this text");
            buffer.edit([(start..start + from.len(), to)], None, cx);
        });
        self.cx.run_until_parked();
        buffer.read_with(self.cx, |buffer, _| buffer.text())
    }
}

#[gpui::test(iterations = 10)]
async fn test_two_views_saving_at_once_do_not_overwrite_each_other(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    let copy = split_right(&mut notebook).await;
    notebook.select(0);
    notebook.type_into_selected_cell("newer ");
    let edited = notebook_of(vec![
        code_cell("b", "newer second"),
        code_cell("c", "third"),
    ]);

    let project = notebook.project.clone();
    let views = [notebook.editor.clone(), copy.clone()];
    let saves = notebook.cx.update(|window, cx| {
        views.map(|view| Pane::autosave_item(&view, project.clone(), window, cx))
    });
    notebook.cx.run_until_parked();
    // The second one may be refused; what it must not do is win.
    futures::future::join_all(saves).await;

    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| assert_eq!(buffer.text(), edited));
    assert_eq!(notebook.saved_file().await, edited);
    assert_eq!(notebook.summary()[0], ("code", "newer second".to_string()));
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
    copy.read_with(notebook.cx, |copy, cx| {
        assert!(copy.is_dirty(cx));
        assert!(copy.has_conflict(cx));
    });
}

#[gpui::test]
async fn test_unsaved_text_from_another_view_is_not_overwritten(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);

    let raw_text = notebook.edit_raw_text("third", "replaced elsewhere");

    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(notebook.cx.has_pending_prompt(), "saving asks first");
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    let project = notebook.project.clone();
    let editor = notebook.editor.clone();
    notebook
        .cx
        .update(|window, cx| Pane::autosave_item(&editor, project, window, cx))
        .await
        .expect("an autosave leaves a conflict alone");

    assert_eq!(notebook.saved_file().await, three_cells());
    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| {
        assert_eq!(buffer.text(), raw_text);
    });

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Overwrite Them");
    save.await.expect("the notebook saves");
    assert_eq!(
        notebook.saved_file().await,
        notebook_of(vec![code_cell("b", "second"), code_cell("c", "third")])
    );
    assert!(!notebook.has_conflict());
}

fn code_cell_with_outputs(id: &str, source: &str, outputs: serde_json::Value) -> serde_json::Value {
    let mut cell = code_cell(id, source);
    cell["outputs"] = outputs;
    cell
}

fn printed(text: &str) -> JupyterMessage {
    StreamContent {
        name: Stdio::Stdout,
        text: text.to_string(),
    }
    .into()
}

/// The text of each output of the first cell, as a save writes it.
fn kept_texts(notebook: &mut TestNotebook<'_>) -> Vec<String> {
    let cell = serde_json::to_value(&notebook.cells()[0]).expect("a cell serializes");
    cell["outputs"]
        .as_array()
        .expect("a code cell has outputs")
        .iter()
        .map(|output| match &output["text"] {
            serde_json::Value::Array(lines) => {
                lines.iter().filter_map(|line| line.as_str()).collect()
            }
            text => text.as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

#[gpui::test]
async fn test_a_stream_that_does_not_end_keeps_its_end(cx: &mut TestAppContext) {
    const DROPPED: &str = "The beginning of this output was dropped, as it is too long to keep.";
    const LIMIT: usize = 8 * 1024 * 1024;

    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    let chunk = "a line of the log\n".repeat(64 * 1024);

    notebook.reply(&request, printed("the first line\n"));
    for _ in 0..7 {
        notebook.reply(&request, printed(&chunk));
    }
    let shown = notebook.shown_outputs(0);
    assert!(!shown[0].starts_with(DROPPED), "nothing was dropped yet");
    assert!(kept_texts(&mut notebook)[0].starts_with("the first line\n"));

    for _ in 0..2 {
        notebook.reply(&request, printed(&chunk));
    }
    notebook.reply(&request, printed("the result\n"));

    let kept = kept_texts(&mut notebook);
    assert_eq!(kept.len(), 1, "what arrives in a row is one output");
    assert!(kept[0].len() <= LIMIT, "{}", kept[0].len());
    assert!(!kept[0].contains("the first line"));
    assert!(kept[0].starts_with("a line of the log\n"));
    assert!(kept[0].ends_with("a line of the log\nthe result\n"));
    let shown = notebook.shown_outputs(0);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].starts_with(DROPPED), "{:?}", &shown[0][..80]);
    assert!(shown[0].ends_with("the result"));
    assert_eq!(shown[0].matches(DROPPED).count(), 1);
}

#[gpui::test]
async fn test_one_very_long_reply_keeps_its_end(cx: &mut TestAppContext) {
    const DROPPED: &str = "The beginning of this output was dropped, as it is too long to keep.";
    const LIMIT: usize = 8 * 1024 * 1024;

    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    let text = "a line of the log\n".repeat(LIMIT / 16) + "the result\n";

    notebook.reply(&request, printed(&text));
    notebook.reply(&request, printed("and more\n"));

    let kept = kept_texts(&mut notebook);
    assert_eq!(kept.len(), 1, "what arrives in a row is one output");
    assert!(kept[0].len() <= LIMIT, "{}", kept[0].len());
    assert!(kept[0].ends_with("the result\nand more\n"));
    let shown = notebook.shown_outputs(0);
    assert!(shown[0].starts_with(DROPPED), "{:?}", &shown[0][..80]);
    assert!(shown[0].ends_with("and more"));
}

fn displayed(text: &str, display_id: Option<&str>) -> JupyterMessage {
    let mut display = DisplayData::from(vec![MediaType::Plain(text.to_string())]);
    display.transient = display_id.map(|display_id| Transient {
        display_id: Some(display_id.to_string()),
    });
    display.into()
}

fn saved_display(text: &str) -> serde_json::Value {
    json!({ "data": { "text/plain": [text] }, "metadata": {}, "output_type": "display_data" })
}

impl TestNotebook<'_> {
    /// Runs a cell and returns the request that reached the kernel.
    fn run(
        &mut self,
        index: usize,
        requests: &mut mpsc::Receiver<JupyterMessage>,
    ) -> JupyterMessage {
        self.select(index);
        self.dispatch(Run);
        requests.try_recv().expect("the run reaches the kernel")
    }

    fn reply(&mut self, request: &JupyterMessage, reply: impl Into<JupyterMessage>) {
        let mut reply = reply.into();
        reply.parent_header = Some(request.header.clone());
        self.editor.update_in(self.cx, |editor, window, cx| {
            editor.route(&reply, window, cx)
        });
        self.cx.run_until_parked();
    }

    /// The outputs on screen, as text.
    fn shown_outputs(&mut self, index: usize) -> Vec<String> {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[index]] {
                Cell::Code(cell) => cell.read(cx).shown_outputs(cx),
                _ => panic!("cell {index} is not a code cell"),
            }
        })
    }
}

#[gpui::test]
async fn test_clearing_the_output_at_once(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);

    notebook.reply(&request, printed("step 1"));
    notebook.reply(&request, displayed("figure 1", None));
    notebook.reply(&request, ClearOutput { wait: false });
    assert_eq!(notebook.shown_outputs(0), [""; 0]);

    notebook.reply(&request, displayed("figure 2", None));

    assert_eq!(notebook.shown_outputs(0), ["figure 2"]);
    notebook.save().await.expect("the notebook saves");
    assert_eq!(
        notebook.saved_file().await,
        notebook_of(vec![
            code_cell_with_outputs("a", "first", json!([saved_display("figure 2")])),
            code_cell("b", "second"),
            code_cell("c", "third"),
        ])
    );
}

#[gpui::test]
async fn test_clearing_the_output_when_the_next_one_arrives(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);

    notebook.reply(&request, printed("step 1"));
    notebook.reply(&request, ClearOutput { wait: true });
    assert_eq!(notebook.shown_outputs(0), ["step 1"], "it stays until then");

    notebook.reply(&request, printed("step 2"));
    notebook.reply(&request, printed(", done"));
    assert_eq!(notebook.shown_outputs(0), ["step 2, done"]);

    notebook.reply(&request, ClearOutput { wait: true });
    notebook.reply(&request, displayed("figure", None));

    assert_eq!(notebook.shown_outputs(0), ["figure"]);
    notebook.save().await.expect("the notebook saves");
    assert_eq!(
        notebook.saved_file().await,
        notebook_of(vec![
            code_cell_with_outputs("a", "first", json!([saved_display("figure")])),
            code_cell("b", "second"),
            code_cell("c", "third"),
        ])
    );
}

#[gpui::test]
async fn test_updating_a_display_from_another_cell(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let first = notebook.run(0, &mut requests);
    notebook.reply(&first, displayed("0%", Some("progress")));
    notebook.reply(&first, displayed("other", Some("unrelated")));
    notebook.reply(
        &first,
        Status {
            execution_state: ExecutionState::Idle,
        },
    );
    let second = notebook.run(1, &mut requests);
    notebook.reply(&second, displayed("0%", Some("progress")));
    notebook.save().await.expect("the notebook saves");
    notebook.cx.run_until_parked();

    let update = UpdateDisplayData::new(MediaType::Plain("100%".to_string()).into(), "progress");
    notebook.reply(&second, update);

    assert_eq!(notebook.shown_outputs(0), ["100%", "other"]);
    assert_eq!(notebook.shown_outputs(1), ["100%"]);
    assert!(notebook.is_dirty(), "the saved file shows the old value");
    notebook.save().await.expect("the notebook saves");
    let saved = notebook_of(vec![
        code_cell_with_outputs(
            "a",
            "first",
            json!([saved_display("100%"), saved_display("other")]),
        ),
        code_cell_with_outputs("b", "second", json!([saved_display("100%")])),
        code_cell("c", "third"),
    ]);
    assert_eq!(notebook.saved_file().await, saved);

    // A new kernel may use the same id for something else.
    notebook.editor.update(notebook.cx, |editor, cx| {
        editor.kernel_errored("it died".to_string().into(), cx);
    });
    let mut requests = start_fake_kernel(&mut notebook);
    let third = notebook.run(2, &mut requests);
    let update = UpdateDisplayData::new(MediaType::Plain("5%".to_string()).into(), "progress");
    notebook.reply(&third, update);
    assert_eq!(notebook.shown_outputs(0), ["100%", "other"]);
}

#[gpui::test]
async fn test_saving_rewrites_only_what_changed(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(FIXTURE, cx).await;
    let buffer = notebook.buffer();
    let version = buffer.read_with(notebook.cx, |buffer, _| buffer.version());
    notebook.select(1);
    notebook.type_into_selected_cell("now_");

    notebook.save().await.expect("the notebook saves");

    let edited = FIXTURE.replace("print(1)", "now_print(1)");
    assert_eq!(notebook.saved_file().await, edited);
    buffer.read_with(notebook.cx, |buffer, _| {
        let written: usize = buffer
            .edits_since::<usize>(&version)
            .map(|edit| edit.new_len())
            .sum();
        assert!(written <= "now_print".len(), "{written} bytes were written");
    });
}

#[gpui::test]
async fn test_saving_keeps_windows_line_endings(cx: &mut TestAppContext) {
    let content = FIXTURE.replace('\n', "\r\n");
    let mut notebook = open_notebook(&content, cx).await;
    notebook.select(1);
    notebook.type_into_selected_cell("now_");

    notebook.save().await.expect("the notebook saves");

    assert_eq!(
        notebook.saved_file().await,
        content.replace("print(1)", "now_print(1)")
    );
}

#[gpui::test]
async fn test_text_changed_during_a_save_is_kept(cx: &mut TestAppContext) {
    let mut outcomes = Vec::new();
    for steps in 0..12 {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(FIXTURE, &mut cx).await;
        notebook.select(1);
        notebook.type_into_selected_cell("now_");

        let save = notebook.save();
        for _ in 0..steps {
            notebook.cx.executor().tick();
        }
        let raw_text = notebook.edit_raw_text("2 + 2", "40 + 2");
        let saved = save.await;
        notebook.cx.run_until_parked();

        let buffer = notebook.buffer();
        buffer.read_with(notebook.cx, |buffer, _| {
            assert_eq!(buffer.text(), raw_text, "after {steps} steps");
        });
        // Once saved, the notebook has nothing of its own left to lose.
        assert_eq!(
            notebook.has_conflict(),
            saved.is_err(),
            "after {steps} steps"
        );
        let edited = FIXTURE.replace("print(1)", "now_print(1)");
        let expected = if saved.is_ok() { &edited } else { FIXTURE };
        assert_eq!(notebook.saved_file().await, expected, "after {steps} steps");
        assert_eq!(notebook.is_dirty(), saved.is_err(), "after {steps} steps");
        outcomes.push(saved.is_ok());
    }
    assert_eq!(outcomes.first(), Some(&false), "refused before the write");
    assert_eq!(
        outcomes.last(),
        Some(&true),
        "and written before the change"
    );
}

#[gpui::test(iterations = 10)]
async fn test_saves_that_overlap_end_with_the_newest_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(FIXTURE, cx).await;
    notebook.select(1);
    let mut saves = Vec::new();
    for _ in 0..3 {
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                let cell_editor = editor
                    .get_selected_cell()
                    .and_then(|cell| cell.editor(cx).cloned())
                    .expect("the selected cell has an editor");
                cell_editor.update(cx, |cell_editor, cx| cell_editor.insert("x", window, cx));
            });
        saves.push(notebook.save());
        notebook.cx.executor().tick();
    }

    for save in futures::future::join_all(saves).await {
        save.expect("the notebook saves");
    }
    notebook.cx.run_until_parked();

    let edited = FIXTURE.replace("print(1)", "xxxprint(1)");
    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| assert_eq!(buffer.text(), edited));
    assert!(!notebook.has_conflict());
}

fn version_3_notebook(cells: serde_json::Value) -> String {
    json!({
        "metadata": { "name": "" },
        "nbformat": 3,
        "nbformat_minor": 0,
        "worksheets": [{ "cells": cells, "metadata": {} }],
    })
    .to_string()
}

#[test]
fn test_heading_levels_of_version_3_are_bounded() {
    for (level, expected) in [
        ("-1", "# Title"),
        ("0", "# Title"),
        ("3", "### Title"),
        ("7", "###### Title"),
        ("4294967295", "###### Title"),
        ("18446744073709551615", "###### Title"),
        ("-9223372036854775808", "# Title"),
    ] {
        let level: serde_json::Value = serde_json::from_str(level).expect("a number");
        let content = version_3_notebook(json!([
            { "cell_type": "heading", "level": level, "metadata": {}, "source": ["Title"] },
        ]));

        let notebook = parse_notebook_text(&content)
            .expect("the notebook opens")
            .notebook;

        assert_eq!(
            summary(&notebook.cells),
            [("markdown", expected.to_string())],
            "level {level}"
        );
    }

    for level in [json!(1e300), json!("1"), json!(null)] {
        let content = version_3_notebook(json!([
            { "cell_type": "heading", "level": level, "metadata": {}, "source": ["Title"] },
        ]));
        assert!(parse_notebook_text(&content).is_err(), "level {level}");
    }
}

#[gpui::test]
async fn test_automatic_scrolling_of_outputs_is_kept(cx: &mut TestAppContext) {
    for minor in [5, 2] {
        let mut scrolled = code_cell("scrolled", "first");
        scrolled["metadata"] = json!({ "scrolled": "auto", "tags": ["keep"] });
        let content = notebook_of(vec![scrolled, code_cell("other", "second")]).replace(
            "\"nbformat_minor\":5",
            &format!("\"nbformat_minor\":{minor}"),
        );
        let mut notebook = open_notebook(&content, cx).await;
        assert_eq!(notebook.ids(), ["scrolled", "other"]);
        notebook.select(1);
        notebook.type_into_selected_cell("now ");

        notebook.save().await.expect("the notebook saves");

        let edited = content.replace("second", "now second").replace(
            &format!("\"nbformat_minor\":{minor}"),
            "\"nbformat_minor\":5",
        );
        assert_eq!(notebook.saved_file().await, edited, "nbformat 4.{minor}");
    }
}

#[gpui::test]
async fn test_a_read_only_notebook_cannot_be_changed(cx: &mut TestAppContext) {
    let mut test_project = project_with_notebook(&three_cells(), cx).await;
    test_project.cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.project.worktree.read_only_files = Some(vec!["**/*.ipynb".to_string()]);
            });
        });
    });
    let mut notebook = test_project.open_notebook().await;
    let cells = notebook.summary();

    notebook.select(1);
    notebook.type_into_selected_cell("typed ");
    assert_eq!(notebook.summary(), cells, "typing");
    let changes: [Box<dyn gpui::Action>; 9] = [
        Box::new(AddCodeBlock),
        Box::new(AddCodeBlockAbove),
        Box::new(AddMarkdownBlock),
        Box::new(AddMarkdownBlockAbove),
        Box::new(DeleteCell),
        Box::new(MoveCellDown),
        Box::new(MoveCellUp),
        Box::new(ConvertToMarkdown),
        Box::new(ClearOutputs),
    ];
    for change in changes {
        notebook.select(1);
        notebook.cx.update(|window, cx| {
            window.dispatch_action(change.boxed_clone(), cx);
        });
        notebook.cx.run_until_parked();
        assert_eq!(notebook.summary(), cells, "{}", change.name());
        assert!(!notebook.is_dirty(), "{}", change.name());
    }
    assert_eq!(notebook.outputs(), 1);

    notebook.editor.read_with(notebook.cx, |editor, cx| {
        assert_eq!(editor.capability(cx), Capability::Read);
        assert!(!editor.can_save(cx));
    });
    assert!(notebook.save().await.is_err());
    assert_eq!(notebook.saved_file().await, three_cells());

    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            editor.toggle_read_only(window, cx)
        });
    notebook.cx.run_until_parked();
    notebook.select(1);
    notebook.type_into_selected_cell("typed ");
    notebook.save().await.expect("the notebook saves");
    assert_eq!(
        notebook.saved_file().await,
        three_cells().replace("second", "typed second")
    );
}

/// Results that lose something when read and written again: keys nobody
/// expects, numbers with more digits than a computer keeps, and images attached
/// to a raw cell.
const PRECISE_FIXTURE: &str = r##"{
 "cells": [
  {
   "cell_type": "code",
   "execution_count": 1,
   "id": "table",
   "metadata": {},
   "outputs": [
    {
     "data": {
      "application/vnd.dataresource+json": {
       "data": [
        {
         "index": 0,
         "when": "2026-01-01T00:00:00.000Z"
        }
       ],
       "schema": {
        "fields": [
         {
          "name": "index",
          "type": "integer"
         },
         {
          "name": "when",
          "type": "datetime",
          "tz": "UTC"
         }
        ],
        "pandas_version": "1.4.0",
        "primaryKey": [
         "index"
        ]
       }
      },
      "application/vnd.plotly.v1+json": {
       "z": [
        0.30000000000000004,
        2.2250738585072011e-308,
        8.41000000000000001e+21,
        123456789012345678901234567890,
        1.50
       ],
       "data": []
      }
     },
     "metadata": {},
     "output_type": "display_data"
    }
   ],
   "source": [
    "table"
   ]
  },
  {
   "attachments": {
    "dot.png": {
     "image/png": "aGVsbG8="
    }
   },
   "cell_type": "raw",
   "id": "raw",
   "metadata": {},
   "source": [
    "as it is"
   ]
  },
  {
   "cell_type": "code",
   "execution_count": null,
   "id": "other",
   "metadata": {},
   "outputs": [],
   "source": [
    "other"
   ]
  }
 ],
 "metadata": {},
 "nbformat": 4,
 "nbformat_minor": 5
}
"##;

#[gpui::test]
async fn test_unchanged_results_are_saved_as_they_were(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(PRECISE_FIXTURE, cx).await;
    notebook.save().await.expect("the notebook saves");
    assert_eq!(notebook.saved_file().await, PRECISE_FIXTURE);

    notebook.select(2);
    notebook.type_into_selected_cell("an");
    notebook.save().await.expect("the notebook saves");
    let edited = PRECISE_FIXTURE.replace("\"other\"\n", "\"another\"\n");
    assert_eq!(notebook.saved_file().await, edited);

    notebook.editor = split_right(&mut notebook).await;
    notebook.select(2);
    notebook.type_into_selected_cell("yet ");
    notebook.save().await.expect("the copy saves");
    let edited = edited.replace("another", "yet another");
    assert_eq!(notebook.saved_file().await, edited, "from a split copy");
}

#[gpui::test]
async fn test_new_results_replace_the_original_ones(cx: &mut TestAppContext) {
    let first = PRECISE_FIXTURE
        .find("   \"outputs\": [")
        .expect("the first cell has outputs");
    let end = PRECISE_FIXTURE[first..]
        .find("\n   ],\n")
        .map(|length| first + length + "\n   ],\n".len())
        .expect("the outputs end");
    let with_outputs = |outputs: &str| {
        format!(
            "{}{outputs}{}",
            &PRECISE_FIXTURE[..first],
            &PRECISE_FIXTURE[end..]
        )
    };

    {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(PRECISE_FIXTURE, &mut cx).await;
        notebook.select(0);
        notebook.dispatch(ClearOutputs);
        notebook.save().await.expect("the notebook saves");
        assert_eq!(
            notebook.saved_file().await,
            with_outputs("   \"outputs\": [],\n")
        );
    }

    let mut notebook = open_notebook(PRECISE_FIXTURE, cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    notebook.reply(&request, printed("new"));
    notebook.save().await.expect("the notebook saves");
    let new_outputs = [
        "   \"outputs\": [",
        "    {",
        "     \"name\": \"stdout\",",
        "     \"output_type\": \"stream\",",
        "     \"text\": [",
        "      \"new\"",
        "     ]",
        "    }",
        "   ],",
        "",
    ]
    .join("\n");
    assert_eq!(notebook.saved_file().await, with_outputs(&new_outputs));
}

#[gpui::test]
async fn test_converting_a_raw_cell_keeps_its_attached_images(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(PRECISE_FIXTURE, cx).await;
    notebook.select(1);

    notebook.dispatch(ConvertToCode);
    notebook.dispatch(ConvertToMarkdown);
    notebook.save().await.expect("the notebook saves");

    assert_eq!(
        notebook.saved_file().await,
        PRECISE_FIXTURE.replace("\"raw\",\n   \"id\"", "\"markdown\",\n   \"id\"")
    );
}

#[gpui::test]
async fn test_new_text_is_read_without_holding_up_the_window(cx: &mut TestAppContext) {
    for typed_meanwhile in [false, true] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.select(0);
        let before = notebook.summary();
        notebook.edit_raw_text("first", "changed");

        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.follow_buffer(window, cx)
            });
        assert_eq!(notebook.summary(), before, "it is still being read");
        if typed_meanwhile {
            notebook.type_into_selected_cell("typed ");
        }
        notebook.cx.run_until_parked();

        let shown = if typed_meanwhile {
            "typed first"
        } else {
            "changed"
        };
        assert_eq!(notebook.summary()[0], ("code", shown.to_string()));
        assert_eq!(notebook.is_dirty(), typed_meanwhile);
        assert_eq!(notebook.has_conflict(), typed_meanwhile);
    }
}

#[gpui::test]
async fn test_saving_what_nobody_changed_leaves_the_file_alone(cx: &mut TestAppContext) {
    let mut string_source = code_cell("a", "");
    string_source["source"] = json!("one\ntwo");
    let version_3 = version_3_notebook(json!([
        { "cell_type": "heading", "level": 2, "metadata": {}, "source": ["Title"] },
        {
            "cell_type": "code",
            "collapsed": false,
            "input": "1 + 1",
            "language": "python",
            "metadata": {},
            "outputs": [{ "output_type": "pyout", "prompt_number": 1, "text": ["2"] }],
            "prompt_number": 1,
        },
    ]));
    for (name, content, cells) in [
        ("an empty file", String::new(), 0),
        ("no cells", notebook_of(vec![]), 0),
        ("a string source", notebook_of(vec![string_source]), 1),
        ("version 3", version_3, 2),
        (
            "version 3 without worksheets",
            json!({ "metadata": {}, "nbformat": 3, "nbformat_minor": 0 }).to_string(),
            0,
        ),
        (
            "version 4.2 without ids",
            three_cells()
                .replace("\"nbformat_minor\":5", "\"nbformat_minor\":2")
                .replace("\"id\":\"a\",", ""),
            3,
        ),
        ("a byte order mark", format!("\u{feff}{FIXTURE}"), 3),
        (
            "unsorted keys",
            FIXTURE.replacen("\"cells\"", "\"zebra\": 1, \"cells\"", 1),
            3,
        ),
        (
            "spaces on one line",
            three_cells().replace("\":", "\": "),
            3,
        ),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&content, &mut cx).await;
        assert_eq!(notebook.cells().len(), cells, "{name}");
        assert!(!notebook.is_dirty(), "{name}");
        assert!(!notebook.has_conflict(), "{name}");

        notebook.save().await.expect("the notebook saves");

        assert_eq!(notebook.saved_file().await, content, "{name}");
        assert!(!notebook.is_dirty(), "{name}");
        assert!(!notebook.has_conflict(), "{name}");
    }
}

#[gpui::test]
async fn test_a_changed_version_3_notebook_is_saved_as_version_4(cx: &mut TestAppContext) {
    let content = json!({ "metadata": {}, "nbformat": 3, "nbformat_minor": 0 }).to_string();
    let mut notebook = open_notebook(&content, cx).await;

    notebook.dispatch(AddMarkdownBlock);
    notebook.type_into_selected_cell("new");
    notebook.save().await.expect("the notebook saves");

    let id = notebook.ids().remove(0);
    let cell = json!({ "cell_type": "markdown", "id": id, "metadata": {}, "source": ["new"] });
    assert_eq!(notebook.saved_file().await, notebook_of(vec![cell]));
}

#[gpui::test]
async fn test_a_run_the_kernel_cannot_take_changes_nothing(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let requests = start_fake_kernel(&mut notebook);
    drop(requests);
    notebook.select(0);

    notebook.dispatch(Run);

    assert_eq!(notebook.outputs(), 1, "the cell keeps what it showed");
    assert!(!notebook.is_running_a_cell());
    assert!(!notebook.is_dirty());
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.execution_requests.is_empty());
    });
}

#[gpui::test]
async fn test_a_restored_backup_with_its_old_time_is_a_conflict(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let file = PathBuf::from(path!("/project/book.ipynb"));
    let original_time = notebook
        .fs
        .metadata(&file)
        .await
        .expect("the file can be looked at")
        .expect("the file exists")
        .mtime
        .timestamp_for_user();
    notebook.select(0);
    notebook.type_into_selected_cell("saved ");
    notebook.save().await.expect("the notebook saves");
    notebook.cx.run_until_parked();

    notebook.type_into_selected_cell("unsaved ");
    let remove = RemoveOptions {
        recursive: true,
        ignore_if_not_exists: false,
    };
    notebook.put_a_directory_in_the_files_place().await;
    assert!(notebook.save().await.is_err());
    notebook
        .fs
        .remove_dir(&file, remove)
        .await
        .expect("the directory is removed");
    notebook.fs.set_next_mtime(original_time);
    notebook
        .fs
        .insert_file(&file, one_cell("from a backup").into_bytes())
        .await;
    notebook.cx.run_until_parked();

    assert!(notebook.has_conflict());
    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(notebook.cx.has_pending_prompt());
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    assert_eq!(notebook.saved_file().await, one_cell("from a backup"));
}

#[gpui::test]
async fn test_saving_a_copy_leaves_text_from_another_view(cx: &mut TestAppContext) {
    let kept = notebook_of(vec![code_cell("b", "second"), code_cell("c", "third")]);
    for text_is_on_disk in [false, true] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.select(0);
        notebook.dispatch(DeleteCell);
        let theirs = three_cells().replace("third", "replaced elsewhere");
        if text_is_on_disk {
            notebook.write_to_disk(theirs.clone()).await;
        } else {
            notebook.edit_raw_text("third", "replaced elsewhere");
        }

        let project = notebook.project.clone();
        let path = ProjectPath {
            worktree_id: notebook
                .editor
                .read_with(notebook.cx, |editor, _| editor.worktree_id),
            path: rel_path("copy.ipynb").into(),
        };
        let saved = notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.save_as(project, path, window, cx)
            })
            .await;
        notebook.cx.run_until_parked();

        assert_eq!(saved.is_ok(), text_is_on_disk);
        let copy = notebook
            .fs
            .load(path!("/project/copy.ipynb").as_ref())
            .await;
        if text_is_on_disk {
            assert_eq!(copy.expect("the copy exists"), kept);
            assert_eq!(notebook.saved_file().await, theirs);
        } else {
            assert!(copy.is_err(), "no copy is written");
            let buffer = notebook.buffer();
            buffer.read_with(notebook.cx, |buffer, _| assert_eq!(buffer.text(), theirs));
        }
    }
}

fn load_keymaps(notebook: &mut TestNotebook<'_>, keymaps: &[&'static str]) {
    notebook.cx.update(|_, cx| {
        cx.clear_key_bindings();
        for keymap in keymaps {
            let bindings =
                KeymapFile::load_asset_allow_partial_failure(keymap, cx).expect("the keymap loads");
            cx.bind_keys(bindings);
        }
    });
}

impl TestNotebook<'_> {
    /// Types the way the user does, so that a key which is no text at the moment
    /// does whatever it is bound to.
    fn type_keys(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// Puts the cursor at the start of a cell and types there.
    fn edit_cell(&mut self, index: usize, text: &str) {
        self.select(index);
        self.dispatch(EnterEditMode);
        self.type_keys(text);
    }

    fn sources(&mut self) -> Vec<String> {
        self.summary()
            .into_iter()
            .map(|(_, source)| source)
            .collect()
    }

    async fn save_and_settle(&mut self) {
        self.save().await.expect("the notebook saves");
        self.cx.run_until_parked();
    }
}

fn markdown_cell(id: &str, source: &str) -> serde_json::Value {
    json!({ "cell_type": "markdown", "id": id, "metadata": {}, "source": [source] })
}

fn raw_cell(id: &str, source: &str) -> serde_json::Value {
    json!({ "cell_type": "raw", "id": id, "metadata": {}, "source": [source] })
}

#[gpui::test]
async fn test_typing_goes_on_through_a_reload(cx: &mut TestAppContext) {
    for typed in ["import numpy", "ddof"] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
        notebook.edit_cell(1, "x = 1 ");
        notebook.save_and_settle().await;
        let on_disk = notebook.saved_file().await;

        notebook
            .write_to_disk(on_disk.replace("\"third\"", "\"third, by someone else\""))
            .await;
        notebook.type_keys(typed);

        assert_eq!(notebook.ids(), ["a", "b", "c"], "{typed}");
        assert_eq!(
            notebook.summary(),
            [
                ("code", "first".to_string()),
                ("code", format!("x = 1 {typed}second")),
                ("code", "third, by someone else".to_string()),
            ],
            "{typed}"
        );
        for index in 0..3 {
            assert_eq!(notebook.shown_outputs(index), ["out"], "{typed}");
        }
        assert!(notebook.is_dirty());
        assert!(!notebook.has_conflict());
    }
}

#[gpui::test]
async fn test_a_reload_leaves_command_mode_on(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.select(1);

    let on_disk = three_cells().replace("\"third\"", "\"third, by someone else\"");
    notebook.write_to_disk(on_disk).await;
    notebook.cx.simulate_keystrokes("d d");
    notebook.cx.run_until_parked();

    assert_eq!(notebook.ids(), ["a", "c"]);
    assert_eq!(notebook.sources(), ["first", "third, by someone else"]);
}

#[gpui::test]
async fn test_the_cursor_keeps_its_place_when_its_cell_changes_on_disk(cx: &mut TestAppContext) {
    for (source_on_disk, expected) in [
        ("# a note\nx = 1 second", "# a note\nx = 1 ddofsecond"),
        ("x = 1 second\n# a note", "x = 1 ddofsecond\n# a note"),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
        notebook.edit_cell(1, "x = 1 ");
        notebook.save_and_settle().await;

        notebook
            .write_to_disk(notebook_of(vec![
                code_cell("new", "added above"),
                code_cell("a", "first"),
                code_cell("b", source_on_disk),
            ]))
            .await;
        notebook.type_keys("ddof");

        assert_eq!(notebook.sources(), ["added above", "first", expected]);
        assert_eq!(notebook.selected(), 2);
    }
}

#[gpui::test]
async fn test_the_cursor_moves_on_when_its_cell_is_gone(cx: &mut TestAppContext) {
    for (left, expected) in [
        (
            vec![code_cell("a", "first"), code_cell("c", "third")],
            vec!["first", "ddofthird"],
        ),
        (vec![code_cell("a", "first")], vec!["ddoffirst"]),
        (
            vec![code_cell("a", "first"), markdown_cell("m", "words")],
            vec!["first", "ddofwords"],
        ),
        (
            vec![raw_cell("r", "as it is"), raw_cell("s", "too")],
            vec!["as it is", "too"],
        ),
        (vec![], vec![]),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
        notebook.edit_cell(1, "x");
        notebook.save_and_settle().await;

        notebook.write_to_disk(notebook_of(left)).await;
        notebook.type_keys("ddof");

        assert_eq!(notebook.sources(), expected);
    }
}

#[gpui::test]
async fn test_escape_returns_to_command_mode_with_no_cell_to_type_into(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.edit_cell(1, "x");
    notebook.save_and_settle().await;
    notebook
        .write_to_disk(notebook_of(vec![raw_cell("r", "as it is")]))
        .await;

    notebook.type_keys("by");
    assert_eq!(notebook.ids(), ["r"]);
    assert!(!notebook.is_dirty());

    notebook.cx.simulate_keystrokes("escape b");
    notebook.cx.run_until_parked();
    assert_eq!(notebook.ids().len(), 2);
}

#[gpui::test]
async fn test_a_cell_turned_into_markdown_on_disk_keeps_the_cursor(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.edit_cell(1, "x = 1 ");
    notebook.save_and_settle().await;

    notebook
        .write_to_disk(notebook_of(vec![
            code_cell("a", "first"),
            markdown_cell("b", "x = 1 second"),
        ]))
        .await;
    notebook.type_keys("ddof");

    assert_eq!(
        notebook.summary()[1],
        ("markdown", "x = 1 ddofsecond".to_string())
    );
}

#[gpui::test]
async fn test_a_reload_keeps_the_undo_history(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(1);
    notebook.dispatch(EnterEditMode);
    notebook.type_into_selected_cell("x = 1 ");
    notebook.save_and_settle().await;
    let on_disk = notebook.saved_file().await;
    notebook
        .write_to_disk(on_disk.replace("\"first\"", "\"by someone else\""))
        .await;

    notebook.dispatch(editor::actions::Undo);
    assert_eq!(notebook.sources(), ["by someone else", "second", "third"]);

    // What the other program wrote is a step of its own.
    notebook.select(0);
    notebook.dispatch(EnterEditMode);
    notebook.dispatch(editor::actions::Undo);
    assert_eq!(notebook.sources(), ["first", "second", "third"]);
    assert!(notebook.is_dirty());
}

/// Notebooks before version 4.5 name no cells.
#[gpui::test]
async fn test_cells_without_ids_are_recognized_after_a_reload(cx: &mut TestAppContext) {
    let without_ids = |sources: &[&str]| {
        let cells: Vec<_> = sources
            .iter()
            .map(|source| {
                let mut cell = code_cell("", source);
                if let Some(cell) = cell.as_object_mut() {
                    cell.remove("id");
                }
                cell
            })
            .collect();
        json!({ "cells": cells, "metadata": {}, "nbformat": 4, "nbformat_minor": 4 }).to_string()
    };
    let mut notebook = open_notebook(&without_ids(&["first", "second", "third"]), cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.select(1);
    notebook.dispatch(EnterEditMode);
    let ids = notebook.ids();

    let on_disk = without_ids(&["added above", "changed", "second", "third"]);
    notebook.write_to_disk(on_disk.clone()).await;
    notebook.save_and_settle().await;
    assert_eq!(notebook.saved_file().await, on_disk, "nothing was edited");
    notebook.type_keys("ddof");

    assert_eq!(
        notebook.sources(),
        ["added above", "changed", "ddofsecond", "third"]
    );
    assert_eq!(notebook.ids()[2..], ids[1..]);
}

#[gpui::test]
async fn test_a_cell_out_of_sight_keeps_the_keyboard_through_a_reload(cx: &mut TestAppContext) {
    let cells = |first: &str| {
        let mut cells = vec![code_cell("c0", first)];
        cells.extend((1..80).map(|index| code_cell(&format!("c{index}"), "pass")));
        notebook_of(cells)
    };
    let mut notebook = open_notebook(&cells("before"), cx).await;
    load_keymaps(&mut notebook, &["keymaps/default-macos.json"]);
    notebook.edit_cell(0, "");

    // The new cells push the edited one far below the part on screen.
    let mut on_disk: serde_json::Value =
        serde_json::from_str(&cells("before")).expect("the notebook parses");
    if let Some(cells) = on_disk["cells"].as_array_mut() {
        cells.rotate_left(1);
    }
    notebook.write_to_disk(on_disk.to_string()).await;
    notebook.type_keys("ddof");

    assert_eq!(notebook.ids().len(), 80);
    assert_eq!(notebook.sources()[79], "ddofbefore");
}

#[gpui::test]
async fn test_a_change_on_disk_during_a_save_is_kept(cx: &mut TestAppContext) {
    let mut refused_saves = 0;
    for steps in 0..40 {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(FIXTURE, &mut cx).await;
        notebook.select(1);
        notebook.type_into_selected_cell("now_");

        notebook
            .fs
            .insert_file(
                path!("/project/book.ipynb"),
                one_cell("from disk").into_bytes(),
            )
            .await;
        for _ in 0..steps {
            notebook.cx.executor().tick();
        }
        // From here on a save is the answer to a question.
        if notebook.has_conflict() {
            break;
        }
        let saved = notebook.save().await;
        notebook.cx.run_until_parked();

        assert!(saved.is_err(), "after {steps} steps");
        assert!(notebook.has_conflict(), "after {steps} steps");
        assert!(notebook.is_dirty(), "after {steps} steps");
        assert_eq!(notebook.saved_file().await, one_cell("from disk"));
        refused_saves += 1;
    }
    assert!(
        refused_saves > 0,
        "no save was asked for before the change showed"
    );
}

#[gpui::test]
async fn test_a_clean_notebook_is_not_saved_over_a_newer_file(cx: &mut TestAppContext) {
    let mut refused_saves = 0;
    for steps in 0..80 {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook
            .fs
            .insert_file(
                path!("/project/book.ipynb"),
                one_cell("from disk").into_bytes(),
            )
            .await;
        for _ in 0..steps {
            notebook.cx.executor().tick();
        }

        let saved = notebook.save().await;
        notebook.cx.run_until_parked();

        assert_eq!(
            notebook.saved_file().await,
            one_cell("from disk"),
            "after {steps} steps"
        );
        assert_eq!(notebook.sources(), ["from disk"], "after {steps} steps");
        assert!(!notebook.is_dirty(), "after {steps} steps");
        refused_saves += usize::from(saved.is_err());
    }
    assert!(
        refused_saves > 0,
        "no save came before the new text was shown"
    );
}

impl TestNotebook<'_> {
    /// Puts a directory where the file is, so that nothing can be written there.
    /// It has the file's time: a save finds nothing new, and fails at the write.
    async fn put_a_directory_in_the_files_place(&mut self) -> std::time::SystemTime {
        let file = PathBuf::from(path!("/project/book.ipynb"));
        let metadata = self.fs.metadata(&file).await;
        let mtime = metadata
            .expect("the file can be examined")
            .expect("the file exists")
            .mtime
            .timestamp_for_user();
        self.fs
            .remove_file(&file, Default::default())
            .await
            .expect("the file is removed");
        // Every part of the path takes the next time, the directory the last one.
        let first = self.fs.get_and_increment_mtime().timestamp_for_user();
        let second = self.fs.get_and_increment_mtime().timestamp_for_user();
        let step = second.duration_since(first).expect("times go forward");
        self.fs.set_next_mtime(mtime - step);
        self.fs
            .create_dir(&file)
            .await
            .expect("a directory takes its place");
        self.cx.run_until_parked();
        let in_its_place = self.fs.metadata(&file).await;
        let in_its_place = in_its_place
            .expect("the directory can be examined")
            .expect("the directory exists");
        assert!(in_its_place.is_dir);
        assert_eq!(in_its_place.mtime.timestamp_for_user(), mtime);
        mtime
    }

    /// Lets one save fail half-way, after which the disk holds the old file again.
    async fn fail_to_save(&mut self) {
        let file = PathBuf::from(path!("/project/book.ipynb"));
        let content = self.saved_file().await;
        let mtime = self.put_a_directory_in_the_files_place().await;
        assert!(self.save().await.is_err());

        let options = RemoveOptions {
            recursive: true,
            ignore_if_not_exists: false,
        };
        self.fs
            .remove_dir(&file, options)
            .await
            .expect("the directory is removed");
        self.fs.set_next_mtime(mtime);
        self.fs.insert_file(&file, content.into_bytes()).await;
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn test_text_undone_after_a_failed_save_is_not_written(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(EnterEditMode);
    notebook.type_into_selected_cell("broken ");
    notebook.fail_to_save().await;

    notebook.dispatch(editor::actions::Undo);
    assert_eq!(notebook.sources(), ["first", "second", "third"]);
    notebook.save_and_settle().await;

    assert_eq!(notebook.saved_file().await, three_cells());
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
}

#[gpui::test]
async fn test_discarding_leaves_another_tabs_unsaved_text(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    let raw_text = notebook.edit_raw_text("third", "typed in the other tab");

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Discard Mine");
    save.await.expect("discarding is not an error");
    notebook.cx.run_until_parked();

    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| {
        assert_eq!(buffer.text(), raw_text);
        assert!(buffer.is_dirty(), "the other tab still has it to save");
    });
    assert_eq!(notebook.saved_file().await, three_cells());
    assert_eq!(
        notebook.sources(),
        ["first", "second", "typed in the other tab"]
    );
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());

    buffer.update(notebook.cx, |buffer, cx| buffer.undo(cx));
    buffer.read_with(notebook.cx, |buffer, _| {
        assert_eq!(buffer.text(), three_cells());
    });
}

#[gpui::test]
async fn test_discarding_with_another_tab_in_the_middle_of_an_edit(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    let raw_text = notebook.edit_raw_text("\"third\"", "\"third");

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Discard Mine");
    save.await.expect("discarding is not an error");
    notebook.cx.run_until_parked();

    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| {
        assert_eq!(buffer.text(), raw_text);
    });
    assert_eq!(notebook.saved_file().await, three_cells());
    notebook.editor.read_with(notebook.cx, |editor, _| {
        let error = editor.load_error.as_ref().expect("the notebook says why");
        let said = error.contains("can no longer be read as a notebook");
        assert!(said, "{error}");
    });
    assert_eq!(notebook.sources(), ["first", "second", "third"]);
    assert!(!notebook.is_dirty(), "its own changes are dropped");

    // Once the other tab is done, the notebook shows what it saved.
    notebook.edit_raw_text("\"third", "\"finished\"");
    let project = notebook.project.clone();
    project
        .update(notebook.cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .expect("the other tab saves");
    notebook.cx.run_until_parked();
    assert_eq!(notebook.sources(), ["first", "second", "finished"]);
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.load_error.is_none())
    });
}

#[gpui::test]
async fn test_undo_after_discarding_for_the_file_on_disk_is_whole(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_raw_text("third", "typed in the other tab");
    let buffer = notebook.buffer();
    let project = notebook.project.clone();
    project
        .update(notebook.cx, |project, cx| project.save_buffer(buffer, cx))
        .await
        .expect("the other tab saves");
    notebook.cx.run_until_parked();
    notebook.edit_cell(0, "mine ");
    notebook.write_to_disk(one_cell("from disk")).await;
    notebook.reload().await;
    assert_eq!(notebook.sources(), ["from disk"]);

    let buffer = notebook.buffer();
    let mut undone = Vec::new();
    loop {
        let changed = buffer.update(notebook.cx, |buffer, cx| buffer.undo(cx).is_some());
        if !changed {
            break;
        }
        undone.push(buffer.read_with(notebook.cx, |buffer, _| buffer.text()));
    }
    assert_eq!(undone.last(), Some(&three_cells()));
    for text in undone {
        parse_notebook_text(&text).expect("every step back is a notebook");
    }
}

#[gpui::test]
async fn test_a_repeated_key_costs_only_its_own_cell_the_exact_copy(cx: &mut TestAppContext) {
    let exact = r#"[{"data":{"application/json":{"n":123456789012345678901234567890,"v":2.2250738585072011e-308}},"metadata":{},"output_type":"display_data"}]"#;
    let content = format!(
        r#"{{"cells":[{{"cell_type":"code","execution_count":1,"id":"exact","metadata":{{}},"outputs":{exact},"source":["f"]}},{{"cell_type":"code","execution_count":1,"id":"twice","metadata":{{}},"outputs":[],"outputs":[],"source":["d"]}},{{"cell_type":"code","execution_count":null,"id":"edited","metadata":{{}},"outputs":[],"source":["e"]}}],"metadata":{{}},"nbformat":4,"nbformat_minor":5}}"#
    );
    let mut notebook = open_notebook(&content, cx).await;

    notebook.edit_cell(2, "more ");
    notebook.save_and_settle().await;

    let saved = notebook.saved_file().await;
    assert!(saved.contains(exact), "{saved}");
    assert!(saved.contains("more e"), "{saved}");
}

#[gpui::test]
async fn test_a_copy_is_as_editable_as_its_own_path(cx: &mut TestAppContext) {
    for (read_only, copy_is_editable) in [("book.ipynb", true), ("copy.ipynb", false)] {
        let mut cx = cx.new_app();
        let test_project = project_with_notebook(&three_cells(), &mut cx).await;
        test_project.cx.update(|_, cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.project.worktree.read_only_files = Some(vec![read_only.to_string()]);
                });
            });
        });
        let mut notebook = test_project.open_notebook().await;
        let project = notebook.project.clone();
        let path = ProjectPath {
            worktree_id: notebook
                .editor
                .read_with(notebook.cx, |editor, _| editor.worktree_id),
            path: rel_path("copy.ipynb").into(),
        };

        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                assert_eq!(editor.can_save(cx), !copy_is_editable);
                editor.save_as(project, path, window, cx)
            })
            .await
            .expect("the copy is written");
        notebook.cx.run_until_parked();

        assert_eq!(notebook.tab_title(), "copy.ipynb");
        notebook.editor.read_with(notebook.cx, |editor, cx| {
            assert_eq!(editor.can_save(cx), copy_is_editable, "{read_only}");
            for cell in editor.cell_map.values() {
                let cell_editor = cell.editor(cx).expect("a code cell has an editor");
                assert_eq!(cell_editor.read(cx).read_only(cx), !copy_is_editable);
            }
        });
    }
}

#[gpui::test]
async fn test_a_cell_that_keeps_printing_is_saved_after_the_delay(cx: &mut TestAppContext) {
    let test_project = project_with_notebook(&three_cells(), cx).await;
    test_project.cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.workspace.autosave = Some(settings::AutosaveSetting::AfterDelay {
                    milliseconds: settings::DelayMs(1000),
                });
            });
        });
    });
    let mut notebook = test_project.open_notebook().await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);

    let mut saved_steps = Vec::new();
    for step in 0..12 {
        notebook.reply(&request, printed(&format!("step {step}\n")));
        notebook
            .cx
            .executor()
            .advance_clock(std::time::Duration::from_millis(400));
        notebook.cx.run_until_parked();
        let saved = notebook.saved_file().await;
        saved_steps.push((0..=step).rfind(|step| saved.contains(&format!("step {step}\\n"))));
    }

    // Each save has all that was printed until then.
    assert_eq!(saved_steps[1], None);
    assert!(saved_steps[4].is_some(), "{saved_steps:?}");
    assert!(saved_steps[11] >= Some(8), "{saved_steps:?}");

    // The last lines are not left behind, and typing still waits for a pause.
    notebook
        .cx
        .executor()
        .advance_clock(std::time::Duration::from_millis(2500));
    notebook.cx.run_until_parked();
    assert!(notebook.saved_file().await.contains("step 11\\n"));
    assert!(!notebook.is_dirty());
    for _ in 0..4 {
        notebook.edit_cell(1, "x");
        notebook
            .cx
            .executor()
            .advance_clock(std::time::Duration::from_millis(600));
        notebook.cx.run_until_parked();
    }
    assert!(!notebook.saved_file().await.contains("xsecond"));
}

impl TestNotebook<'_> {
    fn draw(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear());
        self.cx.run_until_parked();
    }

    /// Whether a Markdown cell shows its text as it is.
    fn shows_plain_text(&mut self, index: usize) -> bool {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[index]] {
                Cell::Markdown(cell) => cell.read(cx).shows_plain_text(),
                _ => panic!("cell {index} is not a Markdown cell"),
            }
        })
    }
}

fn display(data: serde_json::Value) -> serde_json::Value {
    json!({ "data": data, "metadata": {}, "output_type": "display_data" })
}

const TOO_LARGE: &str = "This output is too large to show. It is kept in the file.";

/// What `shown_outputs` gives for an output that is drawn as more than text.
const DRAWN: &str = "an output without text";

#[gpui::test]
async fn test_deeply_nested_markdown_is_shown_as_plain_text(cx: &mut TestAppContext) {
    // Drawn as Markdown, this overflows the stack.
    let quotes = ">".repeat(5000) + " x";
    let lists = "- ".repeat(5000) + "x";
    let content = notebook_of(vec![
        markdown_cell("quotes", &quotes),
        markdown_cell("lists", &lists),
        code_cell_with_outputs(
            "output",
            "f",
            json!([
                display(json!({ "text/markdown": [quotes], "text/plain": ["<Markdown>"] })),
                display(json!({ "text/html": ["<ul><li>".repeat(150)] })),
            ]),
        ),
        markdown_cell("fine", "> - one\n>   - two"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    assert!(notebook.shows_plain_text(0));
    assert!(notebook.shows_plain_text(1));
    assert!(!notebook.shows_plain_text(3));
    let outputs = notebook.shown_outputs(2);
    assert!(outputs[0].contains(">>>>"), "{outputs:?}");

    // The same goes for a text that becomes too deep, or stops being so.
    for (text, is_plain) in [(quotes.as_str(), true), ("", true), ("> words\n", false)] {
        notebook.select(3);
        notebook.dispatch(EnterEditMode);
        if text.starts_with("> ") {
            notebook.dispatch(editor::actions::SelectAll);
        }
        notebook.type_into_selected_cell(text);
        notebook.dispatch(EnterCommandMode);
        notebook.draw();
        assert_eq!(notebook.shows_plain_text(3), is_plain);
    }
}

/// Markdown nested as deep as it may be, one text for every kind of nesting, and
/// then the same one level deeper.
fn nested_markdown(deeper: usize) -> Vec<String> {
    vec![
        ">".repeat(63 + deeper) + " x",
        "- ".repeat(32 + deeper) + "x",
        "1. ".repeat(32 + deeper) + "x",
        "> - ".repeat(21 + deeper) + "x",
        // Each line is inside the footnote of the line before it.
        "- [^a]:\n".repeat(21 + deeper),
        "1. [^a]: \n".repeat(21 + deeper),
        "> [^a]: \n".repeat(32 + deeper),
        "*a _b ".repeat(31 + deeper) + "x" + &" b_ a*".repeat(31 + deeper),
    ]
}

#[gpui::test]
async fn test_the_deepest_markdown_that_is_drawn_fits_the_stack(cx: &mut TestAppContext) {
    let deepest = nested_markdown(0);
    let mut cells: Vec<_> = deepest
        .iter()
        .enumerate()
        .map(|(index, text)| markdown_cell(&format!("cell-{index}"), text))
        .collect();
    let outputs: Vec<_> = deepest
        .iter()
        .map(|text| display(json!({ "text/markdown": [text] })))
        .collect();
    cells.push(code_cell_with_outputs("outputs", "f", json!(outputs)));
    let mut notebook = open_notebook(&notebook_of(cells), cx).await;
    notebook.draw();
    notebook.draw();

    for index in 0..deepest.len() {
        assert!(!notebook.shows_plain_text(index), "{}", deepest[index]);
    }
    assert_eq!(
        notebook.shown_outputs(deepest.len()),
        vec![DRAWN; deepest.len()]
    );
}

#[gpui::test]
async fn test_markdown_one_level_too_deep_is_shown_as_written(cx: &mut TestAppContext) {
    let too_deep = nested_markdown(1);
    let cells = too_deep
        .iter()
        .enumerate()
        .map(|(index, text)| markdown_cell(&format!("cell-{index}"), text))
        .collect();
    let mut notebook = open_notebook(&notebook_of(cells), cx).await;

    for index in 0..too_deep.len() {
        assert!(notebook.shows_plain_text(index), "{}", too_deep[index]);
    }
    notebook.draw();
}

const NOT_MARKDOWN: &str = "This cell cannot be shown as Markdown. Its text is kept in the file.";
const TOO_LARGE_FOR_MARKDOWN: &str =
    "This cell is too large to show as Markdown. Its text is kept in the file.";
const RICHER_FORM: &str = "A richer form of this output is not shown. It is kept in the file.";
const BEGINNING_LEFT_OUT: &str =
    "The beginning of this output is left out. It is kept in the file.";

fn noted(note: &str, shown: &str) -> String {
    format!("{note}\n{shown}")
}

fn stream(text: &str) -> serde_json::Value {
    json!({ "name": "stdout", "output_type": "stream", "text": [text] })
}

impl TestNotebook<'_> {
    fn markdown_cell<T>(&mut self, index: usize, read: impl FnOnce(&MarkdownCell) -> T) -> T {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[index]] {
                Cell::Markdown(cell) => read(cell.read(cx)),
                _ => panic!("cell {index} is not a Markdown cell"),
            }
        })
    }

    /// The line above a Markdown cell's text that is shown as it is written, and
    /// how much of the text is shown.
    fn shown_as_written(&mut self, index: usize) -> Option<(Option<&'static str>, usize)> {
        self.markdown_cell(index, |cell| {
            cell.shown_as_written()
                .map(|(note, text)| (note, text.len()))
        })
    }

    /// The rows of the terminal of each text output of a cell, `None` for one
    /// that has no terminal.
    fn terminal_rows(&mut self, index: usize) -> Vec<Option<usize>> {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[index]] {
                Cell::Code(cell) => cell
                    .read(cx)
                    .outputs()
                    .iter()
                    .map(|output| match output {
                        Output::Stream { content } | Output::Plain { content, .. } => {
                            content.read(cx).rows()
                        }
                        _ => None,
                    })
                    .collect(),
                _ => panic!("cell {index} is not a code cell"),
            }
        })
    }
}

/// With the old footnotes that the renderer turns on, a list item that starts
/// with a footnote takes every line after it into that footnote.
#[gpui::test]
async fn test_footnotes_in_list_items_are_measured_as_the_parser_nests_them(
    cx: &mut TestAppContext,
) {
    let forms = ["- [^a]:\n", "1. [^a]: \n", "> [^a]: \n"].map(|line| line.repeat(500));
    let mut cells: Vec<_> = forms
        .iter()
        .enumerate()
        .map(|(index, text)| markdown_cell(&format!("cell-{index}"), text))
        .collect();
    cells.push(code_cell_with_outputs(
        "output",
        "f",
        json!([display(json!({ "text/markdown": [forms[0]] }))]),
    ));
    let mut notebook = open_notebook(&notebook_of(cells), cx).await;
    notebook.draw();

    for (index, form) in forms.iter().enumerate() {
        assert_eq!(
            notebook.shown_as_written(index),
            Some((Some(NOT_MARKDOWN), form.len()))
        );
    }
    let outputs = notebook.shown_outputs(forms.len());
    assert!(
        outputs[0].starts_with(&noted(RICHER_FORM, "- [^a]:")),
        "{outputs:?}"
    );
}

#[gpui::test]
async fn test_text_the_markdown_parser_panics_on_is_shown_as_written(cx: &mut TestAppContext) {
    let texts = [
        "- [a]:b\n      ",
        "- [docs]: https://example.org\n      \n- two",
    ];
    let content = notebook_of(vec![
        markdown_cell("short", texts[0]),
        markdown_cell("ordinary", texts[1]),
        code_cell_with_outputs(
            "output",
            "f",
            json!([display(json!({ "text/markdown": [texts[1]] }))]),
        ),
        markdown_cell("typed", "words"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    for (index, text) in texts.iter().enumerate() {
        assert_eq!(
            notebook.shown_as_written(index),
            Some((Some(NOT_MARKDOWN), text.len()))
        );
    }
    let outputs = notebook.shown_outputs(2);
    assert!(outputs[0].starts_with(&noted(RICHER_FORM, "- [docs]: https://example.org\n")));
    assert!(outputs[0].ends_with("\n- two"), "{outputs:?}");

    // Typed, it is shown as written too, and nothing in the file is spoken of.
    notebook.select(3);
    notebook.dispatch(EnterEditMode);
    notebook.dispatch(editor::actions::SelectAll);
    notebook.type_into_selected_cell(texts[0]);
    notebook.dispatch(EnterCommandMode);
    notebook.draw();
    assert_eq!(notebook.shown_as_written(3), Some((None, texts[0].len())));
}

#[gpui::test]
async fn test_markdown_from_a_file_is_drawn_within_a_budget(cx: &mut TestAppContext) {
    // The parser fills every row up to the width of the head, and takes a line
    // with a no-break space for a row.
    let filled_table = format!(
        "{}|\n{}|\n{}",
        "|a".repeat(100),
        "|-".repeat(100),
        "\u{a0}\n".repeat(1000)
    );
    let nested_emphasis = "*a _b ".repeat(2000) + "x" + &" b_ a*".repeat(2000);
    let long_list = "- item\n".repeat(20_000);
    let long_text = "a line of words\n".repeat(140_000);
    let content = notebook_of(vec![
        markdown_cell("table", &filled_table),
        markdown_cell("emphasis", &nested_emphasis),
        markdown_cell("list", &long_list),
        markdown_cell("text", &long_text),
        markdown_cell("usual", &"- item\n".repeat(2000)),
        code_cell("edited", "e"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;

    assert_eq!(
        notebook.shown_as_written(0),
        Some((Some(TOO_LARGE_FOR_MARKDOWN), filled_table.len()))
    );
    assert_eq!(
        notebook.shown_as_written(1),
        Some((Some(NOT_MARKDOWN), nested_emphasis.len()))
    );
    assert_eq!(
        notebook.shown_as_written(2),
        Some((Some(TOO_LARGE_FOR_MARKDOWN), long_list.len()))
    );
    assert_eq!(
        notebook.shown_as_written(3),
        Some((
            Some(
                "This cell is too large to show as Markdown, and only its beginning is \
                    shown. Its text is kept in the file."
            ),
            1024 * 1024
        ))
    );
    assert_eq!(notebook.shown_as_written(4), None);

    // The file keeps what is not shown.
    notebook.edit_cell(5, "more ");
    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await == content.replace("\"e\"", "\"more e\""));
}

#[gpui::test]
async fn test_a_markdown_cell_keeps_the_limits_of_its_file_until_its_text_changes(
    cx: &mut TestAppContext,
) {
    let long_list = "- item\n".repeat(3000);
    let content = notebook_of(vec![
        markdown_cell("list", &long_list),
        code_cell("code", "c"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    let as_written = Some((Some(TOO_LARGE_FOR_MARKDOWN), long_list.len()));
    assert_eq!(notebook.shown_as_written(0), as_written);

    // Looking into the cell changes nothing.
    notebook.select(0);
    notebook.dispatch(EnterEditMode);
    notebook.dispatch(EnterCommandMode);
    assert_eq!(notebook.shown_as_written(0), as_written);

    // What the user writes is theirs, and is shown as Markdown whatever it costs.
    notebook.edit_cell(0, "# Mine\n");
    notebook.dispatch(EnterCommandMode);
    assert_eq!(notebook.shown_as_written(0), None);
}

/// The header of a PNG file that says it is this large, and no pixels.
fn png_header(side: u32) -> String {
    use base64::Engine as _;
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    bytes.extend(side.to_be_bytes());
    bytes.extend(side.to_be_bytes());
    bytes.extend([1, 0, 0, 0, 0]);
    let checksum = bytes.iter().skip(12).fold(u32::MAX, |checksum, byte| {
        (0..8).fold(checksum ^ u32::from(*byte), |checksum, _| {
            (checksum >> 1) ^ (0xEDB8_8320 & (checksum & 1).wrapping_neg())
        })
    });
    bytes.extend((!checksum).to_be_bytes());
    bytes.extend(b"\0\0\0\0IDAT\x35\xaf\x06\x1e");
    base64::prelude::BASE64_STANDARD.encode(bytes)
}

fn data_table(columns: usize, rows: usize) -> serde_json::Value {
    let fields = vec![json!({ "name": "a", "type": "string" }); columns];
    json!({ "schema": { "fields": fields }, "data": vec![json!({}); rows] })
}

/// Text over the length that is shown of any text.
fn long_log() -> String {
    "first line\n".to_string() + &"a line of the log\n".repeat(120_000) + "the result"
}

#[gpui::test]
async fn test_outputs_that_are_too_large_are_not_built(cx: &mut TestAppContext) {
    let wide_text = json!({
        "schema": { "fields": vec![json!({ "name": "a", "type": "string" }); 50] },
        "data": [{ "a": "x".repeat(30_000) }],
    });
    let long_text = long_log();
    let long_html = "<p>x".repeat(100_000);
    let outputs = [
        ("image/png", json!(png_header(20_000))),
        ("text/html", json!(long_html)),
        ("application/vnd.dataresource+json", data_table(200, 200)),
        ("application/vnd.dataresource+json", wide_text),
    ];

    let mut cells: Vec<_> = outputs
        .iter()
        .enumerate()
        .map(|(index, (mime, data))| {
            code_cell_with_outputs(
                &format!("cell-{index}"),
                "f",
                json!([
                    display(json!({ *mime: data, "text/plain": ["in short"] })),
                    display(json!({ *mime: data })),
                    display(json!({ *mime: data, "text/plain": [long_text] })),
                ]),
            )
        })
        .collect();
    cells.push(code_cell("edited", "e"));
    let content = notebook_of(cells);
    let mut notebook = open_notebook(&content, cx).await;

    for (index, (mime, _)) in outputs.iter().enumerate() {
        let shown = notebook.shown_outputs(index);
        assert_eq!(
            shown[..2],
            [noted(RICHER_FORM, "in short"), TOO_LARGE.to_string()],
            "{mime}"
        );
        // The text that stands in for it has limits of its own.
        let notes = noted(
            RICHER_FORM,
            &noted(BEGINNING_LEFT_OUT, "a line of the log\n"),
        );
        assert!(shown[2].starts_with(&notes), "{mime}");
        assert!(shown[2].ends_with("\nthe result"), "{mime}");
    }

    // The file keeps all of it.
    notebook.select(outputs.len());
    notebook.type_into_selected_cell("more ");
    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await == content.replace("\"e\"", "\"more e\""));
}

#[gpui::test]
async fn test_long_text_shows_its_end(cx: &mut TestAppContext) {
    let long_text = long_log();
    let at_limit = "x".repeat(1024 * 1024 - 11) + "\nthe result";
    let content = notebook_of(vec![
        code_cell_with_outputs(
            "text",
            "f",
            json!([
                stream(&long_text),
                display(json!({ "text/plain": [long_text] })),
                { "ename": "E", "evalue": "v", "output_type": "error", "traceback": [long_text] },
                display(json!({ "text/markdown": [long_text], "text/plain": ["in short"] })),
                stream(&at_limit),
            ]),
        ),
        code_cell("edited", "e"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;

    let shown = notebook.shown_outputs(0);
    for output in &shown[..2] {
        assert!(output.starts_with(&noted(BEGINNING_LEFT_OUT, "a line of the log\n")));
        assert!(output.ends_with("\nthe result"));
        assert!(output.lines().count() <= 33);
    }
    assert_eq!(shown[2], noted(BEGINNING_LEFT_OUT, DRAWN), "a traceback");
    // Markdown that is too long is text as well, and not the short form beside it.
    let notes = noted(
        RICHER_FORM,
        &noted(BEGINNING_LEFT_OUT, "a line of the log\n"),
    );
    assert!(shown[3].starts_with(&notes) && shown[3].ends_with("\nthe result"));
    assert!(shown[4].starts_with("xxxx") && shown[4].ends_with("\nthe result"));

    notebook.select(1);
    notebook.type_into_selected_cell("more ");
    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await == content.replace("\"e\"", "\"more e\""));
}

#[gpui::test]
async fn test_a_cell_draws_what_fits_its_budget_and_counts_the_rest(cx: &mut TestAppContext) {
    let full_screen: String = (0..40).map(|line| format!("line {line}\n")).collect();
    let coloured_screen = ("\u{1b}[41m \u{1b}[42m ".repeat(40) + "\u{1b}[0m\n").repeat(40);
    // The parser fills every row up to the width of the head.
    let filled_table = format!(
        "{}|\n{}|\n{}",
        "|a".repeat(100),
        "|-".repeat(100),
        "x\n".repeat(30)
    );
    let content = notebook_of(vec![
        code_cell_with_outputs("screens", "f", json!(vec![stream(&full_screen); 300])),
        code_cell_with_outputs(
            "tree",
            "f",
            json!([
                display(json!({ "application/json": vec![0; 20_000], "text/plain": ["a list"] })),
                saved_display("after the tree"),
            ]),
        ),
        code_cell_with_outputs(
            "tables",
            "f",
            json!([
                display(json!({ "text/markdown": ["- item\n".repeat(2000)] })),
                display(json!({
                    "application/vnd.dataresource+json": data_table(10, 150),
                    "text/plain": ["a small table"],
                })),
                display(json!({ "text/markdown": [filled_table], "text/plain": ["a table"] })),
                saved_display("after the tables"),
            ]),
        ),
        code_cell_with_outputs("next", "f", json!(vec![stream(&full_screen); 2])),
        code_cell_with_outputs("coloured", "f", json!(vec![stream(&coloured_screen); 3])),
        code_cell("edited", "e"),
    ]);
    let mut notebook = open_notebook(&content, cx).await;

    // A screen of these lines takes 257 of the 48,000 that a cell may draw.
    let screens = notebook.shown_outputs(0);
    assert_eq!(screens.len(), 300, "one for each output of the file");
    assert!(
        screens[..186]
            .iter()
            .all(|shown| shown.ends_with("line 39"))
    );
    assert_eq!(
        screens[186],
        "114 more outputs are not shown. They are kept in the file."
    );
    assert!(screens[187..].iter().all(|shown| shown == "not shown"));
    assert_eq!(notebook.terminal_rows(0)[185..188], [Some(32), None, None]);

    // A tree draws the lines that are left, however much of it is opened.
    assert_eq!(
        notebook.shown_outputs(1),
        [DRAWN, "1 more output is not shown. It is kept in the file."]
    );

    // What does not fit beside the others is shown in a smaller form, if it has one.
    let tables = notebook.shown_outputs(2);
    assert_eq!(tables[0], DRAWN);
    assert_eq!(tables[1], noted(RICHER_FORM, "a small table"));
    // Markdown is shown as it is written before any shorter form.
    assert!(
        tables[2].starts_with(&noted(RICHER_FORM, "|-|-|")),
        "{}",
        tables[2]
    );
    assert!(tables[2].ends_with(&"\nx".repeat(30)));
    assert_eq!(tables[3], "after the tables");

    // Every cell has the whole budget.
    assert_eq!(notebook.terminal_rows(3), [Some(32), Some(32)]);

    // A terminal takes what a frame paints of it: of this many colours, one screen.
    assert_eq!(notebook.terminal_rows(4), [Some(32), None, None]);
    assert_eq!(
        notebook.shown_outputs(4)[1..],
        [
            "2 more outputs are not shown. They are kept in the file.",
            "not shown"
        ]
    );

    notebook.select(5);
    notebook.type_into_selected_cell("more ");
    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await == content.replace("\"e\"", "\"more e\""));
}

#[gpui::test]
async fn test_a_notebook_holds_terminals_within_one_budget(cx: &mut TestAppContext) {
    let full_screen: String = (0..40).map(|line| format!("line {line}\n")).collect();
    let mut cells: Vec<_> = (0..14)
        .map(|index| {
            let outputs = json!(vec![stream(&full_screen); 50]);
            code_cell_with_outputs(&format!("cell-{index}"), "f", outputs)
        })
        .collect();
    cells.push(code_cell_with_outputs(
        "small",
        "f",
        json!([stream(""), stream("\u{1b}[2J"), stream("one line")]),
    ));
    cells.push(code_cell("edited", "e"));
    let content = notebook_of(cells);
    let mut notebook = open_notebook(&content, cx).await;

    // A terminal of 32 rows holds 196,608 bytes, and a notebook 128 MiB of them.
    let built: usize = (0..14)
        .map(|index| notebook.terminal_rows(index).iter().flatten().count())
        .sum();
    assert_eq!(built, 682);
    let last = notebook.shown_outputs(13);
    assert!(last[31].ends_with("line 39"));
    assert_eq!(last[32..], vec![TOO_LARGE; 18]);

    // Text that shows nothing takes no terminal, and there is still room for a row.
    assert_eq!(notebook.terminal_rows(14), [None, None, Some(1)]);
    assert_eq!(notebook.shown_outputs(14), ["", "", "one line"]);

    notebook.select(15);
    notebook.type_into_selected_cell("more ");
    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await == content.replace("\"e\"", "\"more e\""));
}

#[gpui::test]
async fn test_small_text_outputs_get_small_terminals(cx: &mut TestAppContext) {
    let content = notebook_of(vec![
        code_cell_with_outputs("empty", "f", json!(vec![stream(""); 2000])),
        code_cell_with_outputs("lines-1", "f", json!(vec![stream("one line"); 700])),
        code_cell_with_outputs("lines-2", "f", json!(vec![stream("one line"); 700])),
        code_cell_with_outputs("lines-3", "f", json!(vec![stream("one line"); 600])),
    ]);
    let mut notebook = open_notebook(&content, cx).await;

    assert_eq!(notebook.terminal_rows(0), vec![None; 2000]);
    assert_eq!(notebook.shown_outputs(0), vec![""; 2000]);
    for (index, outputs) in [(1, 700), (2, 700), (3, 600)] {
        assert_eq!(notebook.terminal_rows(index), vec![Some(1); outputs]);
        assert_eq!(notebook.shown_outputs(index), vec!["one line"; outputs]);
    }
}

#[gpui::test]
async fn test_html_cut_short_by_its_converter_is_not_shown_as_if_whole(cx: &mut TestAppContext) {
    let nested = |depth: usize| {
        format!(
            "<p>shallow text</p>{}deep text{}",
            "<div>".repeat(depth),
            "</div>".repeat(depth)
        )
    };
    let content = notebook_of(vec![code_cell_with_outputs(
        "html",
        "f",
        json!([
            display(json!({ "text/html": [nested(250)], "text/plain": ["in short"] })),
            display(json!({ "text/html": [nested(250)] })),
            display(json!({ "text/html": [nested(150)], "text/plain": ["in short"] })),
        ]),
    )]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    assert_eq!(
        notebook.shown_outputs(0),
        [
            noted(RICHER_FORM, "in short"),
            TOO_LARGE.to_string(),
            DRAWN.to_string()
        ]
    );
}

/// A GIF of this many frames.
fn gif(frames: usize) -> String {
    use base64::Engine as _;
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for _ in 0..frames {
            let frame = image::Frame::new(image::RgbaImage::new(16, 16));
            encoder.encode_frame(frame).expect("a frame is encoded");
        }
    }
    base64::prelude::BASE64_STANDARD.encode(bytes)
}

#[gpui::test]
async fn test_an_image_of_many_frames_in_markdown_is_not_decoded(cx: &mut TestAppContext) {
    let image = |frames: usize| format!("![a plot](data:image/gif;base64,{})", gif(frames));
    let content = notebook_of(vec![
        markdown_cell("still", &image(1)),
        markdown_cell("moving", &image(40)),
        markdown_cell(
            "large",
            &format!("![](data:image/png;base64,{})", png_header(20_000)),
        ),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    let decoded: Vec<_> = (0..3)
        .map(|index| notebook.markdown_cell(index, |cell| cell.decodes_data_images()))
        .collect();
    assert_eq!(decoded, [true, false, false]);
    assert!(
        !notebook.shows_plain_text(1),
        "its alt text is drawn as Markdown"
    );
}

#[gpui::test]
async fn test_outputs_of_the_usual_size_are_drawn(cx: &mut TestAppContext) {
    let row = "<tr><th>0</th>".to_string() + &"<td>0.123456</td>\n".repeat(20) + "</tr>";
    let data_frame = format!(
        "<table><thead>{row}</thead><tbody>{}</tbody></table>",
        row.repeat(60)
    );
    let dot = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let content = notebook_of(vec![code_cell_with_outputs(
        "usual",
        "f",
        json!([
            display(json!({ "text/html": [data_frame], "text/plain": ["in short"] })),
            display(json!({ "image/png": dot, "text/plain": ["in short"] })),
            display(json!({ "text/markdown": ["# Title"], "text/plain": ["in short"] })),
            display(json!({ "application/json": { "a": [1, 2] }, "text/plain": ["in short"] })),
        ]),
    )]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    assert_eq!(notebook.shown_outputs(0), [DRAWN; 4]);
}

#[gpui::test]
async fn test_the_tables_of_data_frames_are_drawn_as_tables(cx: &mut TestAppContext) {
    use crate::outputs::test_tables::{data_frame, styled_data_frame};

    let table = |id: &str, html: String| {
        let output = display(json!({ "text/html": [html], "text/plain": ["in short"] }));
        code_cell_with_outputs(id, "f", json!([output]))
    };
    let content = notebook_of(vec![
        table("plain", data_frame(100, 20)),
        table("styled", styled_data_frame(50, 10)),
    ]);
    let mut notebook = open_notebook(&content, cx).await;
    notebook.draw();

    assert_eq!(notebook.shown_outputs(0), [DRAWN]);
    assert_eq!(notebook.shown_outputs(1), [DRAWN]);
}

/// Every line of a terminal takes 3 KB, so an output of empty lines would take
/// thousands of times its size.
#[gpui::test]
async fn test_an_output_keeps_only_the_lines_it_shows(cx: &mut TestAppContext) {
    let lines: String = (0..9000).map(|line| format!("{line}\n")).collect();
    let output = json!([{ "name": "stdout", "output_type": "stream", "text": [lines] }]);
    let content = notebook_of(vec![code_cell_with_outputs("a", "f", output)]);
    let mut notebook = open_notebook(&content, cx).await;

    let shown = notebook.shown_outputs(0);
    assert!(shown[0].ends_with("8998\n8999"));
    assert!(shown[0].lines().count() <= 32);
}

/// The limits are for what a file holds. What a kernel sends is what the user
/// asked for by running the cell.
#[gpui::test]
async fn test_what_a_kernel_sends_is_shown_whatever_its_size(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    let long_list: String = (0..3000).map(|item| format!("- item {item}\n")).collect();
    // A cell of a file draws one screen of these colours, and not a second one.
    let coloured_screen = ("\u{1b}[41m \u{1b}[42m ".repeat(40) + "\u{1b}[0m\n").repeat(40);

    for markdown in [long_list, ">".repeat(5000) + " x"] {
        notebook.reply(
            &request,
            DisplayData::from(vec![
                MediaType::Markdown(markdown),
                MediaType::Plain("in short".to_string()),
            ]),
        );
    }
    for _ in 0..3 {
        notebook.reply(&request, displayed(&coloured_screen, None));
    }
    notebook.reply(&request, printed("-\u{1b}[300b\n"));

    let shown = notebook.shown_outputs(0);
    assert_eq!(shown[0], DRAWN);
    // Too deep to draw without a crash, so shown as written: nothing of it is in
    // a file yet, and nothing is said of one.
    assert!(shown[1].starts_with(">>>>"), "{}", &shown[1][..40]);
    assert_eq!(shown[5].matches('-').count(), 301);
    assert_eq!(shown.len(), 6);
    assert_eq!(notebook.terminal_rows(0)[1..], vec![Some(32); 5]);

    notebook.save().await.expect("the notebook saves");
    assert!(notebook.saved_file().await.contains("- item 2999"));
}

#[gpui::test]
async fn test_saved_text_cannot_make_the_terminal_repeat_a_character(cx: &mut TestAppContext) {
    let output = json!([
        stream(&"-\u{1b}[65535b".repeat(3)),
        stream("\u{9b}65535b\u{1b}]0;title\u{7}")
    ]);
    let content = notebook_of(vec![code_cell_with_outputs("a", "f", output)]);
    let mut notebook = open_notebook(&content, cx).await;

    // The character that starts a sequence by itself is left out, which leaves
    // the rest of it as text.
    assert_eq!(notebook.shown_outputs(0), ["---", "65535b"]);
    assert_eq!(notebook.terminal_rows(0), [Some(1), Some(1)]);
}

#[gpui::test]
async fn test_a_conflict_is_named_for_what_it_is(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    let raw_text = notebook.edit_raw_text("third", "typed in the other tab");

    let save = notebook.save_through_pane(SaveIntent::Save);
    let (message, _) = notebook.cx.pending_prompt().expect("saving asks first");
    assert!(message.starts_with("Another tab has unsaved changes to this file."));
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| assert_eq!(buffer.text(), raw_text));
    assert!(notebook.is_dirty());

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Overwrite Them");
    save.await.expect("the notebook saves");
    assert_eq!(
        notebook.saved_file().await,
        three_cells().replace("first", "mine first")
    );

    notebook.edit_cell(0, "again ");
    let file = PathBuf::from(path!("/project/book.ipynb"));
    notebook
        .fs
        .insert_file(&file, three_cells().into_bytes())
        .await;
    notebook.cx.run_until_parked();
    let _save = notebook.save_through_pane(SaveIntent::Save);
    let (message, _) = notebook.cx.pending_prompt().expect("saving asks first");
    assert!(message.starts_with("This file has changed on disk"));
    notebook.cx.simulate_prompt_answer("Cancel");
}

impl TestNotebook<'_> {
    /// Each cell's id, kind and number of outputs: what typing a text leaves alone.
    fn cells_and_outputs(&mut self) -> Vec<(String, &'static str, usize)> {
        self.cells()
            .iter()
            .map(|cell| {
                let (kind, outputs) = match cell {
                    NotebookCell::Code { outputs, .. } => ("code", outputs.len()),
                    NotebookCell::Markdown { .. } => ("markdown", 0),
                    NotebookCell::Raw { .. } => ("raw", 0),
                };
                (cell.id().to_string(), kind, outputs)
            })
            .collect()
    }

    /// Types letters that command mode takes for deleting a cell, and checks that
    /// they became text of the cell at `index` and nothing else changed.
    #[track_caller]
    fn assert_typing_reaches_cell(&mut self, index: usize, expected: &str, case: &str) {
        let before = self.cells_and_outputs();
        self.type_keys("ddof");
        assert_eq!(
            self.cells_and_outputs(),
            before,
            "{case}: typing changed the cells or their outputs"
        );
        assert_eq!(self.sources()[index], expected, "{case}");
    }

    fn buffer_text(&mut self) -> String {
        let buffer = self.buffer();
        buffer.read_with(self.cx, |buffer, _| buffer.text())
    }

    fn is_editing_markdown(&mut self, index: usize) -> bool {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[index]] {
                Cell::Markdown(cell) => cell.read(cx).is_editing(),
                _ => panic!("cell {index} is not a Markdown cell"),
            }
        })
    }

    /// Makes the notebook's tab the active one again, the way a click on it does.
    fn activate_tab(&mut self) {
        let pane = self
            .workspace
            .read_with(self.cx, |workspace, _| workspace.active_pane().clone());
        let editor = self.editor.clone();
        pane.update_in(self.cx, |pane, window, cx| {
            let index = pane
                .index_for_item(&editor)
                .expect("the notebook is in the pane");
            pane.activate_item(index, true, true, window, cx);
        });
        self.cx.run_until_parked();
    }

    fn activate_window(&mut self) {
        self.cx.update(|window, _| window.activate_window());
        self.cx.run_until_parked();
    }

    /// The keys of the default keymap, in a window that is the active one, as
    /// the window somebody types in is. Only there is anything told of the focus.
    fn take_the_keyboard(&mut self) {
        load_keymaps(self, &["keymaps/default-macos.json"]);
        self.activate_window();
    }
}

const OTHER_TAB_TEXT: &str = "typed in the other tab";

#[gpui::test]
async fn test_typing_goes_on_after_every_answer_to_a_prompt(cx: &mut TestAppContext) {
    for (prompt, intent, answer, keeps_changes) in [
        ("changed on disk", SaveIntent::Save, "Overwrite", true),
        ("changed on disk", SaveIntent::Save, "Discard", false),
        ("changed on disk", SaveIntent::Save, "Cancel", true),
        ("another tab", SaveIntent::Save, "Overwrite Them", true),
        ("another tab", SaveIntent::Save, "Discard Mine", false),
        ("another tab", SaveIntent::Save, "Cancel", true),
        ("closing", SaveIntent::Close, "Save", true),
        ("closing", SaveIntent::Close, "Don't Save", false),
        ("closing", SaveIntent::Close, "Cancel", true),
    ] {
        let case = format!("{prompt}, {answer}");
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.take_the_keyboard();
        notebook.edit_cell(1, "x = 1 ");
        match prompt {
            "changed on disk" => {
                let on_disk = three_cells().replace("\"third\"", "\"third, by someone else\"");
                notebook.write_to_disk(on_disk).await;
            }
            "another tab" => {
                notebook.edit_raw_text("third", OTHER_TAB_TEXT);
            }
            _ => {}
        }

        let save = notebook.save_through_pane(intent);
        assert!(notebook.cx.has_pending_prompt(), "{case}");
        notebook.cx.simulate_prompt_answer(answer);
        save.await.expect("no answer is an error");
        notebook.cx.run_until_parked();

        let expected = if keeps_changes {
            "x = 1 ddofsecond"
        } else {
            "ddofsecond"
        };
        notebook.assert_typing_reaches_cell(1, expected, &case);
    }
}

#[gpui::test]
async fn test_typing_goes_on_after_switching_to_another_tab_and_back(cx: &mut TestAppContext) {
    let test_project = project_with_notebook(&three_cells(), cx).await;
    test_project
        .fs
        .insert_file(path!("/project/notes.txt"), b"notes".to_vec())
        .await;
    let mut notebook = test_project.open_notebook().await;
    notebook.take_the_keyboard();
    notebook.edit_cell(1, "x = 1 ");

    let worktree_id = notebook
        .editor
        .read_with(notebook.cx, |editor, _| editor.worktree_id);
    let notes = notebook
        .workspace
        .update_in(notebook.cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("notes.txt")), None, true, window, cx)
        })
        .await
        .expect("the other file opens")
        .downcast::<editor::Editor>()
        .expect("a text file opens in an editor");
    notebook.cx.run_until_parked();
    notebook.type_keys("dd");
    assert_eq!(
        notes.read_with(notebook.cx, |notes, cx| notes.text(cx)),
        "ddnotes",
        "the other tab has the keyboard"
    );
    assert_eq!(notebook.sources(), ["first", "x = 1 second", "third"]);

    notebook.activate_tab();

    notebook.assert_typing_reaches_cell(1, "x = 1 ddofsecond", "back in the notebook's tab");
}

fn with_a_markdown_cell() -> String {
    notebook_of(vec![
        code_cell("a", "first"),
        markdown_cell("b", "words"),
        code_cell("c", "third"),
    ])
}

#[gpui::test]
async fn test_typing_goes_on_in_a_markdown_cell_after_leaving_the_window(cx: &mut TestAppContext) {
    for changed_on_disk_meanwhile in [false, true] {
        let case = format!("changed on disk meanwhile: {changed_on_disk_meanwhile}");
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&with_a_markdown_cell(), &mut cx).await;
        notebook.take_the_keyboard();
        notebook.edit_cell(1, "some ");
        notebook.save_and_settle().await;
        let on_disk = notebook.saved_file().await;

        notebook.cx.deactivate_window();
        notebook.cx.run_until_parked();
        if changed_on_disk_meanwhile {
            notebook
                .write_to_disk(on_disk.replace("third", "third, by someone else"))
                .await;
        }
        notebook.activate_window();

        notebook.assert_typing_reaches_cell(1, "some ddofwords", &case);
        if changed_on_disk_meanwhile {
            assert_eq!(notebook.sources()[2], "third, by someone else");
        }
    }
}

#[gpui::test]
async fn test_a_markdown_cell_is_edited_until_the_user_leaves_it(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&with_a_markdown_cell(), cx).await;
    notebook.take_the_keyboard();
    assert!(!notebook.is_editing_markdown(1));

    notebook.edit_cell(1, "some ");
    assert!(notebook.is_editing_markdown(1));
    notebook.cx.deactivate_window();
    notebook.cx.run_until_parked();
    assert!(
        notebook.is_editing_markdown(1),
        "leaving the window is not leaving the cell"
    );
    notebook.activate_window();
    let save = notebook.save_through_pane(SaveIntent::Close);
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    notebook.cx.run_until_parked();
    assert!(
        notebook.is_editing_markdown(1),
        "a prompt is not leaving the cell"
    );

    notebook.cx.simulate_keystrokes("escape");
    notebook.cx.run_until_parked();
    assert!(!notebook.is_editing_markdown(1), "command mode leaves it");

    notebook.cx.simulate_keystrokes("enter");
    notebook.cx.run_until_parked();
    assert!(notebook.is_editing_markdown(1));
    notebook
        .editor
        .update_in(notebook.cx, |editor, window, cx| {
            let other_cell = editor
                .cell_order
                .first()
                .and_then(|id| editor.cell_map.get(id))
                .and_then(|cell| cell.editor(cx).cloned())
                .expect("the first cell has an editor");
            window.focus(&other_cell.focus_handle(cx), cx);
        });
    notebook.cx.run_until_parked();
    assert!(!notebook.is_editing_markdown(1), "another cell leaves it");

    notebook.edit_cell(1, "more ");
    assert!(notebook.is_editing_markdown(1));
    notebook.cx.simulate_keystrokes("shift-enter");
    notebook.cx.run_until_parked();
    assert!(!notebook.is_editing_markdown(1), "running it leaves it");
    assert_eq!(notebook.sources()[1], "some more words");
}

#[gpui::test]
async fn test_converting_the_cell_being_typed_in_keeps_the_cursor(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.take_the_keyboard();
    notebook.edit_cell(1, "x = 1 ");

    notebook.dispatch(ConvertToMarkdown);
    assert_eq!(notebook.summary()[1].0, "markdown");
    notebook.assert_typing_reaches_cell(1, "x = 1 ddofsecond", "turned into Markdown");

    notebook.dispatch(ConvertToCode);
    assert_eq!(notebook.summary()[1].0, "code");
    notebook.assert_typing_reaches_cell(1, "x = 1 ddofddofsecond", "turned into code");
    assert_eq!(notebook.ids(), ["a", "b", "c"]);
}

#[gpui::test]
async fn test_after_escape_the_same_letters_are_commands(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.take_the_keyboard();
    notebook.edit_cell(1, "x = 1 ");
    let save = notebook.save_through_pane(SaveIntent::Close);
    notebook.cx.simulate_prompt_answer("Cancel");
    save.await.expect("cancelling is not an error");
    notebook.cx.run_until_parked();
    notebook.assert_typing_reaches_cell(1, "x = 1 ddofsecond", "in the cell");

    notebook.cx.simulate_keystrokes("escape");
    notebook.cx.run_until_parked();
    // The workspace gives the notebook the keyboard again, as it does after a
    // prompt or a change of tabs. The user left the cell, and that stands.
    notebook.activate_tab();
    notebook.type_keys("dd");
    assert_eq!(notebook.ids(), ["a", "c"]);
    assert_eq!(notebook.sources(), ["first", "third"]);

    notebook.type_keys("b");
    assert_eq!(notebook.ids().len(), 3);
    notebook.type_keys("ddof");
    assert_eq!(notebook.sources(), ["first", "third", "ddof"]);
}

#[gpui::test]
async fn test_a_click_beside_the_cells_leaves_the_cell_and_moving_it_does_not(
    cx: &mut TestAppContext,
) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.take_the_keyboard();
    notebook.edit_cell(0, "x = 1 ");

    notebook.dispatch(MoveCellDown);
    assert_eq!(notebook.ids(), ["b", "a", "c"]);
    notebook.assert_typing_reaches_cell(1, "x = 1 ddoffirst", "moved down");

    // Below the last cell there is nothing but the notebook itself.
    let below_the_cells = notebook.cx.update(|window, _| {
        let size = window.viewport_size();
        gpui::point(size.width / 4., size.height * 0.75)
    });
    notebook
        .cx
        .simulate_click(below_the_cells, gpui::Modifiers::default());
    notebook.cx.run_until_parked();
    // Being handed the keyboard anew does not put the cursor back in the cell.
    notebook.activate_tab();
    notebook.type_keys("dd");
    assert_eq!(notebook.ids(), ["b", "c"]);
}

#[gpui::test]
async fn test_typing_reaches_a_cell_again_when_an_emptied_file_is_written(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.take_the_keyboard();
    notebook.edit_cell(1, "x = 1 ");
    notebook.save_and_settle().await;
    let on_disk = notebook.saved_file().await;

    notebook.write_to_disk(String::new()).await;
    assert!(notebook.ids().is_empty());
    notebook.type_keys("ddof");
    assert!(notebook.ids().is_empty());
    notebook.write_to_disk(on_disk).await;

    notebook.assert_typing_reaches_cell(0, "ddoffirst", "the cells are back");
    assert_eq!(notebook.sources()[1], "x = 1 second");
}

#[gpui::test]
async fn test_closing_an_unchanged_notebook_asks_nothing(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let raw_text = notebook.edit_raw_text("third", OTHER_TAB_TEXT);
    assert!(!notebook.is_dirty());

    assert!(!notebook.has_conflict());
    let close = notebook.save_through_pane(SaveIntent::Close);
    assert!(
        !notebook.cx.has_pending_prompt(),
        "{:?}",
        notebook.cx.pending_prompt()
    );
    close.await.expect("closing is not an error");
    assert_eq!(notebook.buffer_text(), raw_text);
    assert_eq!(notebook.saved_file().await, three_cells());

    // Saving it writes nothing over the other tab's text either.
    let save = notebook.save_through_pane(SaveIntent::Save);
    assert!(!notebook.cx.has_pending_prompt());
    assert!(save.await.is_err());
    assert_eq!(notebook.buffer_text(), raw_text);
    assert_eq!(notebook.saved_file().await, three_cells());
}

/// A notebook opened when another tab already has unsaved text of its file.
async fn open_notebook_another_tab_is_editing<'a>(cx: &'a mut TestAppContext) -> TestNotebook<'a> {
    let test_project = project_with_notebook(&three_cells(), cx).await;
    let path = ProjectPath {
        worktree_id: test_project.worktree_id,
        path: rel_path("book.ipynb").into(),
    };
    let buffer = test_project
        .project
        .update(test_project.cx, |project, cx| project.open_buffer(path, cx))
        .await
        .expect("the file opens as text");
    buffer.update(test_project.cx, |buffer, cx| {
        let start = buffer.text().find("third").expect("the file has this text");
        buffer.edit([(start..start + "third".len(), OTHER_TAB_TEXT)], None, cx);
    });
    let mut notebook = test_project.open_notebook().await;
    assert_eq!(notebook.buffer(), buffer);
    assert_eq!(notebook.sources()[2], OTHER_TAB_TEXT);
    notebook
}

impl TestNotebook<'_> {
    #[track_caller]
    fn assert_the_other_tab_has_its_text(&mut self) {
        let buffer = self.buffer();
        buffer.read_with(self.cx, |buffer, _| {
            assert!(buffer.text().contains(OTHER_TAB_TEXT), "{}", buffer.text());
            assert!(buffer.is_dirty(), "the other tab still has it to save");
        });
    }
}

#[gpui::test]
async fn test_not_saving_leaves_text_another_tab_typed_before(cx: &mut TestAppContext) {
    let mut notebook = open_notebook_another_tab_is_editing(cx).await;
    notebook.edit_cell(0, "mine ");

    let close = notebook.save_through_pane(SaveIntent::Close);
    notebook.cx.simulate_prompt_answer("Don't Save");
    close.await.expect("not saving is not an error");
    notebook.cx.run_until_parked();

    notebook.assert_the_other_tab_has_its_text();
    assert_eq!(notebook.sources(), ["first", "second", OTHER_TAB_TEXT]);
    assert!(!notebook.is_dirty());
}

#[gpui::test]
async fn test_closing_without_asking_leaves_text_another_tab_typed_before(cx: &mut TestAppContext) {
    let mut notebook = open_notebook_another_tab_is_editing(cx).await;
    assert!(!notebook.is_dirty());

    let close = notebook.save_through_pane(SaveIntent::Skip);
    close.await.expect("closing is not an error");
    notebook.cx.run_until_parked();

    notebook.assert_the_other_tab_has_its_text();
}

#[gpui::test]
async fn test_not_saving_leaves_text_that_an_earlier_discard_kept(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    notebook.edit_raw_text("third", OTHER_TAB_TEXT);
    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Discard Mine");
    save.await.expect("discarding is not an error");
    notebook.cx.run_until_parked();
    notebook.assert_the_other_tab_has_its_text();

    notebook.edit_cell(1, "mine again ");
    let close = notebook.save_through_pane(SaveIntent::Close);
    notebook.cx.simulate_prompt_answer("Don't Save");
    close.await.expect("not saving is not an error");
    notebook.cx.run_until_parked();

    notebook.assert_the_other_tab_has_its_text();
    assert_eq!(notebook.sources(), ["first", "second", OTHER_TAB_TEXT]);
}

const DISK_AND_TAB_PROMPT: &str = "This file has changed on disk, and another tab has unsaved \
     changes to it. Do you want to write this notebook over both?";

#[gpui::test]
async fn test_discarding_leaves_text_that_an_earlier_discard_kept(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    notebook.edit_raw_text("third", OTHER_TAB_TEXT);
    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Discard Mine");
    save.await.expect("discarding is not an error");
    notebook.cx.run_until_parked();

    notebook.edit_cell(1, "mine again ");
    notebook.write_to_disk(one_cell("from disk")).await;
    let save = notebook.save_through_pane(SaveIntent::Save);
    let (message, _) = notebook.cx.pending_prompt().expect("saving asks first");
    assert_eq!(message, DISK_AND_TAB_PROMPT);
    notebook.cx.simulate_prompt_answer("Discard Mine");
    save.await.expect("discarding is not an error");
    notebook.cx.run_until_parked();

    notebook.assert_the_other_tab_has_its_text();
    assert_eq!(notebook.sources(), ["first", "second", OTHER_TAB_TEXT]);
    assert_eq!(notebook.saved_file().await, one_cell("from disk"));
}

#[gpui::test]
async fn test_the_prompt_names_the_disk_and_the_other_tab_when_both_changed(
    cx: &mut TestAppContext,
) {
    for answer in ["Cancel", "Discard Mine", "Overwrite Both"] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.take_the_keyboard();
        notebook.edit_cell(1, "x = 1 ");
        let raw_text = notebook.edit_raw_text("third", OTHER_TAB_TEXT);
        notebook.write_to_disk(one_cell("from disk")).await;

        let save = notebook.save_through_pane(SaveIntent::Save);
        let (message, _) = notebook.cx.pending_prompt().expect("saving asks first");
        assert_eq!(message, DISK_AND_TAB_PROMPT);
        notebook.cx.simulate_prompt_answer(answer);
        save.await.expect("no answer is an error");
        notebook.cx.run_until_parked();

        let mine = three_cells().replace("second", "x = 1 second");
        match answer {
            "Overwrite Both" => {
                assert_eq!(notebook.saved_file().await, mine);
                assert_eq!(notebook.buffer_text(), mine);
                notebook.assert_typing_reaches_cell(1, "x = 1 ddofsecond", answer);
            }
            "Discard Mine" => {
                assert_eq!(notebook.saved_file().await, one_cell("from disk"));
                assert_eq!(notebook.buffer_text(), raw_text);
                assert_eq!(notebook.sources()[2], OTHER_TAB_TEXT);
                notebook.assert_typing_reaches_cell(1, "ddofsecond", answer);
            }
            _ => {
                assert_eq!(notebook.saved_file().await, one_cell("from disk"));
                assert_eq!(notebook.buffer_text(), raw_text);
                notebook.assert_typing_reaches_cell(1, "x = 1 ddofsecond", answer);
            }
        }
    }
}

#[gpui::test]
async fn test_undoing_the_last_change_shows_what_the_file_holds_now(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(EnterEditMode);
    notebook.type_into_selected_cell("mine ");
    notebook.write_to_disk(one_cell("from disk")).await;
    assert_eq!(notebook.sources(), ["mine first", "second", "third"]);
    assert!(notebook.has_conflict());

    notebook.dispatch(editor::actions::Undo);

    assert_eq!(notebook.sources(), ["from disk"]);
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
}

#[gpui::test]
async fn test_a_failed_save_puts_the_shared_text_back(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(EnterEditMode);
    notebook.type_into_selected_cell("broken ");

    notebook.fail_to_save().await;

    let buffer = notebook.buffer();
    buffer.read_with(notebook.cx, |buffer, _| {
        assert_eq!(buffer.text(), three_cells());
        assert!(
            !buffer.is_dirty(),
            "nothing is left for another tab to save"
        );
    });
    assert!(notebook.is_dirty());
    assert!(!notebook.has_conflict());
    let steps_in_history = buffer.update(notebook.cx, |buffer, cx| {
        usize::from(buffer.undo(cx).is_some()) + usize::from(buffer.redo(cx).is_some())
    });
    assert_eq!(steps_in_history, 0, "another tab has nothing of it to undo");

    // Clean again, the notebook follows the file.
    notebook.dispatch(editor::actions::Undo);
    assert!(!notebook.is_dirty());
    notebook.write_to_disk(one_cell("from disk")).await;
    assert_eq!(notebook.sources(), ["from disk"]);
    assert!(!notebook.is_dirty());
    assert!(!notebook.has_conflict());
}

#[gpui::test]
async fn test_a_failed_save_puts_back_the_text_of_another_tab(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.edit_cell(0, "mine ");
    let raw_text = notebook.edit_raw_text("third", OTHER_TAB_TEXT);
    let file = PathBuf::from(path!("/project/book.ipynb"));
    notebook.put_a_directory_in_the_files_place().await;

    let save = notebook.save_through_pane(SaveIntent::Save);
    notebook.cx.simulate_prompt_answer("Overwrite Them");
    assert!(save.await.is_err());
    notebook.cx.run_until_parked();

    assert_eq!(notebook.buffer_text(), raw_text);
    notebook.assert_the_other_tab_has_its_text();
    assert!(notebook.is_dirty());
    assert!(
        notebook.has_conflict(),
        "the other tab's text is still there"
    );
    assert!(notebook.fs.is_dir(&file).await);
}

#[gpui::test]
async fn test_typing_while_changes_are_being_discarded_is_kept(cx: &mut TestAppContext) {
    let mut discarded_at = Vec::new();
    let mut kept_at = Vec::new();
    for steps in 0..60 {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.take_the_keyboard();
        notebook.edit_cell(1, "mine ");
        let project = notebook.project.clone();
        let reload = notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.reload(project, window, cx)
            });
        for _ in 0..steps {
            notebook.cx.executor().tick();
        }
        notebook.cx.simulate_input("typed ");
        let discarded = reload.await.is_ok();
        notebook.cx.run_until_parked();

        let expected = if discarded {
            discarded_at.push(steps);
            "typed second"
        } else {
            kept_at.push(steps);
            "mine typed second"
        };
        assert_eq!(notebook.sources()[1], expected, "after {steps} steps");
        assert_eq!(notebook.is_dirty(), true, "after {steps} steps");
        assert_eq!(notebook.ids(), ["a", "b", "c"], "after {steps} steps");
    }
    assert!(!kept_at.is_empty(), "no typing came before the new cells");
    assert!(!discarded_at.is_empty(), "no typing came after them");
}

#[gpui::test]
async fn test_the_error_goes_when_the_file_can_be_read_again(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(1);
    notebook.dispatch(EnterEditMode);
    notebook.write_to_disk("{ <<<<<<< HEAD".to_string()).await;
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert!(editor.load_error.is_some(), "the user is told why");
    });
    notebook.type_into_selected_cell("x = 1 ");

    notebook
        .write_to_disk(three_cells().replace("third", "mended"))
        .await;

    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert_eq!(editor.load_error, None);
    });
    assert_eq!(notebook.sources(), ["first", "x = 1 second", "third"]);
    assert!(notebook.is_dirty());
    assert!(notebook.has_conflict());
}

fn clipboard_text(notebook: &mut TestNotebook<'_>) -> String {
    notebook
        .cx
        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .unwrap_or_default()
}

fn numbered_lines(count: usize) -> String {
    (0..count).map(|line| format!("line {line}\n")).collect()
}

fn stream_output(text: &str) -> serde_json::Value {
    json!({ "name": "stdout", "output_type": "stream", "text": text })
}

fn notebook_showing(outputs: serde_json::Value) -> String {
    notebook_of(vec![code_cell_with_outputs("a", "x", outputs)])
}

impl TestNotebook<'_> {
    /// The text of the editor that "Open in Buffer" added.
    fn opened_text(&mut self) -> String {
        self.workspace.read_with(self.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<Editor>())
                .map(|editor| editor.read(cx).text(cx))
                .unwrap_or_default()
        })
    }
}

#[gpui::test]
async fn test_copying_an_output_gives_all_of_it(cx: &mut TestAppContext) {
    // Longer than the lines on screen, and than what is read of a text to draw it.
    let text = numbered_lines(200_000);
    assert!(text.len() > 1024 * 1024);
    let coloured = format!("\u{1b}[31mred\u{1b}[0m\n50%\r100%\n{text}");
    let mut notebook =
        open_notebook(&notebook_showing(json!([stream_output(&coloured)])), cx).await;

    click(&mut notebook, "ICON-Copy");

    assert_eq!(clipboard_text(&mut notebook), format!("red\n100%\n{text}"));
}

#[gpui::test]
async fn test_opening_an_output_in_a_buffer_gives_all_of_it(cx: &mut TestAppContext) {
    let text = numbered_lines(500);
    let mut notebook = open_notebook(&notebook_showing(json!([stream_output(&text)])), cx).await;

    click(&mut notebook, "ICON-FileTextOutlined");

    assert_eq!(notebook.opened_text(), text);
}

#[gpui::test]
async fn test_what_a_run_prints_is_copied_whole(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    let text = numbered_lines(100);

    notebook.reply(&request, printed(&text));
    notebook.reply(&request, printed("the end\n"));
    notebook.select(0);
    click(&mut notebook, "ICON-Copy");

    assert_eq!(clipboard_text(&mut notebook), format!("{text}the end\n"));
}

#[gpui::test]
async fn test_copying_an_error_gives_the_whole_traceback(cx: &mut TestAppContext) {
    let traceback = (0..100)
        .map(|line| format!("\u{1b}[0;31mframe {line}\u{1b}[0m"))
        .collect::<Vec<_>>();
    let error = json!({
        "ename": "ValueError", "evalue": "bad", "output_type": "error", "traceback": traceback,
    });
    let mut notebook = open_notebook(&notebook_showing(json!([error])), cx).await;

    click(&mut notebook, "ICON-Copy");

    let frames = (0..100)
        .map(|line| format!("frame {line}"))
        .collect::<Vec<_>>();
    assert_eq!(
        clipboard_text(&mut notebook),
        format!("ValueError: bad\n{}", frames.join("\n"))
    );
}

impl TestNotebook<'_> {
    fn draw_window(&mut self) {
        let (size, root) = self.cx.update(|window, _| {
            (
                window.viewport_size(),
                window.root::<MultiWorkspace>().flatten(),
            )
        });
        let root = root.expect("the window shows a workspace");
        self.cx.draw(gpui::point(px(0.), px(0.)), size, |_, _| {
            root.into_any_element()
        });
    }

    /// Turns the wheel over the outputs of the first cell that has one on screen.
    fn scroll_output(&mut self, lines: f32) {
        self.draw_window();
        let bounds = self
            .cx
            .debug_bounds("cell-outputs-a")
            .expect("the outputs are on screen");
        self.cx.simulate_event(gpui::ScrollWheelEvent {
            position: bounds.origin + gpui::point(px(20.), px(20.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    /// The lines that the first output of the first cell has on screen.
    fn visible_output(&mut self) -> Vec<String> {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[0]] {
                Cell::Code(cell) => match &cell.read(cx).outputs()[0] {
                    Output::Stream { content } | Output::Plain { content, .. } => {
                        content.read(cx).visible_lines()
                    }
                    _ => panic!("not a text output"),
                },
                _ => panic!("cell 0 is not a code cell"),
            }
        })
    }

    fn list_position(&mut self) -> (usize, gpui::Pixels) {
        self.editor.read_with(self.cx, |editor, _| {
            let top = editor.cell_list.logical_scroll_top();
            (top.item_ix, top.offset_in_item)
        })
    }
}

#[gpui::test]
async fn test_a_long_output_scrolls_in_its_box(cx: &mut TestAppContext) {
    let mut cells = vec![code_cell_with_outputs(
        "a",
        "x",
        json!([stream_output(&numbered_lines(200))]),
    )];
    cells.extend((0..20).map(|index| code_cell(&format!("cell-{index}"), "y")));
    let mut notebook = open_notebook(&notebook_of(cells), cx).await;
    assert_eq!(
        notebook.visible_output().last().map(String::as_str),
        Some("line 199")
    );
    let position = notebook.list_position();

    notebook.scroll_output(10_000.);

    assert_eq!(
        notebook.visible_output().first().map(String::as_str),
        Some("line 0")
    );
    assert_eq!(
        notebook.list_position(),
        position,
        "the notebook stays where it is"
    );

    notebook.scroll_output(-10_000.);

    assert_eq!(
        notebook.visible_output().last().map(String::as_str),
        Some("line 199")
    );
    assert_eq!(notebook.list_position(), position);

    // At its end the box lets the wheel go to the notebook.
    notebook.scroll_output(-3.);

    assert_ne!(notebook.list_position(), position);
}

#[gpui::test]
async fn test_what_is_printed_while_scrolled_back_does_not_move_the_box(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    notebook.reply(&request, printed(&numbered_lines(100)));
    notebook.scroll_output(10.);
    let seen = notebook.visible_output();

    let more: String = (0..50).map(|line| format!("more {line}\n")).collect();
    notebook.reply(&request, printed(&more));
    notebook.reply(&request, printed("the end\n"));

    assert_eq!(notebook.visible_output(), seen);
    // As far down as the box was up: what has been printed since lies below that.
    // The row the cursor was on holds the first of it.
    notebook.scroll_output(-10.);
    assert_eq!(
        notebook.visible_output().last().map(String::as_str),
        Some("more 0")
    );
    notebook.scroll_output(-10_000.);
    assert_eq!(
        notebook.visible_output().last().map(String::as_str),
        Some("the end")
    );
}

fn svg_output(svg: &str) -> serde_json::Value {
    json!({ "data": { "image/svg+xml": svg }, "metadata": {}, "output_type": "display_data" })
}

fn svg(attributes: &str, content: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" {attributes}>{content}</svg>"#
    )
}

/// The checksum that closes each part of a PNG.
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1))
        })
    })
}

fn png_address(width: u32, height: u32) -> String {
    // Only the header says how large a picture is, so that is all that is written.
    let mut header = b"IHDR".to_vec();
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\r".to_vec();
    bytes.extend(&header);
    bytes.extend(crc32(&header).to_be_bytes());
    // The size is read up to where the picture's data begins.
    bytes.extend(1000u32.to_be_bytes());
    bytes.extend(b"IDAT");
    format!(
        "data:image/png;base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes)
    )
}

impl TestNotebook<'_> {
    /// The size of each output of the first cell that is a picture, and the text
    /// of each that is not.
    fn pictures(&mut self) -> Vec<Result<(u32, u32), String>> {
        self.editor.read_with(self.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[0]] {
                Cell::Code(cell) => cell
                    .read(cx)
                    .outputs()
                    .iter()
                    .map(|output| match output {
                        Output::Image { content, .. } => Ok(content.read(cx).size()),
                        Output::Svg { content, .. } if content.read(cx).picture().is_some() => {
                            Ok(content
                                .read(cx)
                                .picture()
                                .expect("it is drawn")
                                .read(cx)
                                .size())
                        }
                        other => Err(other.shown(cx)),
                    })
                    .collect(),
                _ => panic!("cell 0 is not a code cell"),
            }
        })
    }
}

impl TestNotebook<'_> {
    fn first_svg_pixels(&mut self) -> Arc<gpui::RenderImage> {
        self.editor.read_with(self.cx, |editor, cx| {
            let Cell::Code(cell) = &editor.cell_map[&editor.cell_order[0]] else {
                panic!("cell 0 is not a code cell");
            };
            let Output::Svg { content, .. } = &cell.read(cx).outputs()[0] else {
                panic!("not an SVG");
            };
            let picture = content.read(cx).picture().expect("it is drawn");
            picture.read(cx).pixels()
        })
    }
}

#[gpui::test]
async fn test_an_svg_output_is_drawn(cx: &mut TestAppContext) {
    // As matplotlib writes one.
    let declared = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"no\"?>\n<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\"\n  \"http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd\">\n{}",
        svg(
            r#"width="30pt" height="15pt" viewBox="0 0 30 15""#,
            r#"<defs><clipPath id="c"><rect width="30" height="15"/></clipPath></defs><!-- <g> --><g clip-path="url(#c)"><rect width="30" height="15" fill="red"/></g>"#,
        )
    );
    let picture = svg(
        r#"viewBox="0 0 12 6""#,
        &format!(
            r#"<image width="1" height="1" xlink:href="{}"/><a href="https://example.com"><path d="M0 0h6v6z"/></a>"#,
            png_address(1, 1)
        ),
    );
    let sized_by_view_box = svg(r#"width="50%" height="100%" viewBox="0,0,40,8""#, "");
    let mut notebook = open_notebook(
        &notebook_showing(json!([
            svg_output(&declared),
            svg_output(&picture),
            svg_output(&sized_by_view_box),
        ])),
        cx,
    )
    .await;

    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(
        notebook.pictures(),
        [Ok((40, 20)), Ok((12, 6)), Ok((20, 8))]
    );
    notebook.draw_window();
}

#[gpui::test]
async fn test_an_svg_that_a_kernel_sends_is_drawn(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);

    notebook.reply(
        &request,
        DisplayData::from(vec![MediaType::Svg(svg(r#"width="7" height="3""#, ""))]),
    );

    assert_eq!(notebook.pictures(), [Ok((7, 3))]);

    // Too large for any picture, whoever sends it.
    notebook.reply(
        &request,
        DisplayData::from(vec![MediaType::Svg(svg(r#"width="20000" height="1""#, ""))]),
    );
    assert_eq!(notebook.pictures()[1], Err(SVG_TOO_LARGE.to_string()));
}

/// The line for an SVG that would take too much to draw.
const SVG_TOO_LARGE: &str = "The picture is not shown: it is too large.";

#[gpui::test]
async fn test_an_svg_that_reaches_outside_itself_is_not_drawn(cx: &mut TestAppContext) {
    let size = r#"width="4" height="4""#;
    let nested = "data:image/svg+xml;base64,PHN2Zy8+";
    let outside = [
        r#"<image width="4" height="4" href="/etc/passwd"/>"#.to_string(),
        r#"<image width="4" height="4" xlink:href="\\host\share\a.png"/>"#.to_string(),
        r#"<image width="4" height="4" xlink:href="https://example.com/a.png"/>"#.to_string(),
        format!(r#"<image width="4" height="4" href="{nested}"/>"#),
        r#"<filter id="f"><feImage href="secret.png"/></filter>"#.to_string(),
        r#"<pattern id="p" width="100000" height="100000" patternUnits="userSpaceOnUse"/>"#
            .to_string(),
    ];
    let outputs = outside
        .iter()
        .map(|content| svg_output(&svg(size, content)))
        .collect::<Vec<_>>();
    let mut notebook = open_notebook(&notebook_showing(json!(outputs)), cx).await;

    notebook.dispatch(DrawSvgOutputs);
    let pictures = notebook.pictures();

    assert_eq!(pictures.len(), outside.len());
    for (picture, content) in pictures.iter().zip(&outside) {
        assert!(
            matches!(picture, Err(message) if message.starts_with("The picture is not shown: ")),
            "{content}: {picture:?}"
        );
    }
}

#[gpui::test]
async fn test_a_malformed_svg_is_refused_as_other_images_are(cx: &mut TestAppContext) {
    let malformed = [
        "<svg><rect></svg>".to_string(),
        "<html/>".to_string(),
        "not markup".to_string(),
        format!(
            "<!DOCTYPE svg [<!ENTITY a \"aaaa\">]>{}",
            svg(r#"width="4" height="4""#, "&a;")
        ),
        // Its size would be that of what it draws, which nothing bounds.
        svg("", r#"<rect width="1000000" height="1000000"/>"#),
        svg(
            r#"xmlns:s="http://www.w3.org/2000/svg" s:width="100000""#,
            "",
        ),
    ];
    let outputs = malformed
        .iter()
        .map(|text| svg_output(text))
        .collect::<Vec<_>>();
    let mut notebook = open_notebook(&notebook_showing(json!(outputs)), cx).await;

    notebook.dispatch(DrawSvgOutputs);
    let pictures = notebook.pictures();

    assert_eq!(pictures.len(), malformed.len());
    for (picture, text) in pictures.iter().zip(&malformed) {
        assert!(
            matches!(picture, Err(message) if message.starts_with("The picture is not shown: ")),
            "{text}: {picture:?}"
        );
    }
}

#[gpui::test]
async fn test_an_oversized_svg_is_refused_as_other_images_are(cx: &mut TestAppContext) {
    let size = r#"width="4" height="4""#;
    let oversized = [
        svg(r#"width="100000" height="100000""#, ""),
        svg(r#"width="1e9" height="1""#, ""),
        svg(r#"width="4em" height="4" font-size="100000""#, ""),
        svg(
            r#"width="100%" height="100%" viewBox="0 0 100000 100000""#,
            "",
        ),
        svg(
            size,
            &format!(r#"<image href="{}"/>"#, png_address(100_000, 100_000)),
        ),
        svg(
            size,
            &format!("{}{}", "<g>".repeat(1_000), "</g>".repeat(1_000)),
        ),
        // A quoted `>` in the declaration does not hide what follows it.
        format!(
            "<!DOCTYPE svg SYSTEM \"><!--\">{}<!-- -->",
            svg(
                size,
                &format!("{}{}", "<g>".repeat(1_000), "</g>".repeat(1_000))
            )
        ),
        svg(size, &" ".repeat(9 * 1024 * 1024)),
        // Sizes that the renderer does not read, so that the view box sets one.
        svg(r#"width="4 " height="4 " viewBox="0 0 100000 100000""#, ""),
        svg(
            r#"width="&#160;4" height="&#160;4" viewBox="0 0 100000 100000""#,
            "",
        ),
    ];
    let outputs = oversized
        .iter()
        .map(|text| svg_output(text))
        .collect::<Vec<_>>();
    let mut notebook = open_notebook(&notebook_showing(json!(outputs)), cx).await;

    notebook.dispatch(DrawSvgOutputs);
    let pictures = notebook.pictures();

    let refused = vec![Err(SVG_TOO_LARGE.to_string()); oversized.len()];
    assert_eq!(pictures, refused);
}

impl TestNotebook<'_> {
    fn undo(&mut self) {
        self.dispatch(UndoCellChange);
    }

    fn redo(&mut self) {
        self.dispatch(RedoCellChange);
    }

    async fn save_and_read(&mut self) -> String {
        self.save().await.expect("the notebook saves");
        self.saved_file().await
    }
}

#[gpui::test]
async fn test_undoing_a_delete_restores_the_saved_bytes(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(FIXTURE, cx).await;

    for index in 0..3 {
        notebook.select(index);
        notebook.dispatch(DeleteCell);
        assert_eq!(notebook.ids().len(), 2);

        notebook.undo();

        assert_eq!(notebook.ids(), ["intro", "compute", "notes"]);
        assert_eq!(notebook.selected(), index);
        assert!(notebook.is_dirty());
        assert_eq!(notebook.save_and_read().await, FIXTURE);
    }
}

#[gpui::test]
async fn test_redo_deletes_the_cell_again(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(FIXTURE, cx).await;
    notebook.select(1);
    notebook.dispatch(DeleteCell);
    let without_it = notebook.save_and_read().await;
    assert_ne!(without_it, FIXTURE);

    // Undo after a save, then there and back again.
    notebook.undo();
    assert_eq!(notebook.save_and_read().await, FIXTURE);
    notebook.redo();
    assert_eq!(notebook.ids(), ["intro", "notes"]);
    assert_eq!(notebook.save_and_read().await, without_it);
    notebook.undo();
    assert_eq!(notebook.save_and_read().await, FIXTURE);
}

#[gpui::test]
async fn test_deletes_are_undone_in_turn(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.dispatch(DeleteCell);
    notebook.dispatch(DeleteCell);
    assert_eq!(notebook.summary(), [("code", String::new())]);

    notebook.undo();
    assert_eq!(
        notebook.ids(),
        ["c"],
        "the empty cell that stood in is gone"
    );
    notebook.undo();
    notebook.undo();
    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    notebook.undo();
    assert_eq!(notebook.ids(), ["a", "b", "c"], "nothing is left to undo");

    // As the Edit menu asks for it.
    notebook.dispatch(editor::actions::Redo);
    assert_eq!(notebook.ids(), ["b", "c"]);
    notebook.dispatch(editor::actions::Undo);
    assert_eq!(notebook.ids(), ["a", "b", "c"]);

    notebook.redo();
    notebook.redo();
    notebook.redo();
    assert_eq!(notebook.summary(), [("code", String::new())]);
    notebook.editor.read_with(notebook.cx, |editor, _| {
        assert_eq!(editor.cell_list.item_count(), 1);
    });
}

#[gpui::test]
async fn test_what_was_typed_beside_a_deleted_cell_stays(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "first")]), cx).await;
    notebook.select(0);
    notebook.dispatch(DeleteCell);
    notebook.type_into_selected_cell("typed");

    notebook.undo();

    assert_eq!(
        notebook.summary(),
        [("code", "first".to_string()), ("code", "typed".to_string())]
    );
}

#[gpui::test]
async fn test_undoing_a_conversion_restores_the_saved_bytes(cx: &mut TestAppContext) {
    // As a file written on Windows may hold the text of a raw cell.
    let with_carriage_returns = notebook_of(vec![json!({
        "cell_type": "raw", "id": "raw", "metadata": {}, "source": ["a\r\n", "b\r\n", "c"],
    })]);
    let mut conversions = 0;
    for content in [FIXTURE, PRECISE_FIXTURE, &with_carriage_returns] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(content, &mut cx).await;
        let original = notebook.save_and_read().await;
        for index in 0..notebook.ids().len() {
            for to_markdown in [true, false] {
                notebook.select(index);
                let before = notebook.summary();
                if to_markdown {
                    notebook.dispatch(ConvertToMarkdown);
                } else {
                    notebook.dispatch(ConvertToCode);
                }
                let after = notebook.summary();
                if after == before {
                    continue;
                }
                conversions += 1;
                let converted = notebook.save_and_read().await;

                notebook.undo();
                assert_eq!(notebook.summary(), before);
                assert_eq!(notebook.save_and_read().await, original);
                notebook.redo();
                assert_eq!(notebook.summary(), after);
                assert_eq!(notebook.save_and_read().await, converted);
                notebook.undo();
                assert_eq!(notebook.save_and_read().await, original);
            }
        }
    }
    // A raw cell can become either kind, the others only the other one.
    assert_eq!(conversions, 10);
}

#[gpui::test]
async fn test_undoing_a_conversion_keeps_what_was_typed_since(cx: &mut TestAppContext) {
    for first in [0, 1, 2] {
        let mut cx = cx.new_app();
        let content = notebook_of(vec![
            code_cell("a", "text"),
            markdown_cell("b", "text"),
            raw_cell("c", "text"),
        ]);
        let mut notebook = open_notebook(&content, &mut cx).await;
        let kind = notebook.summary()[first].0;
        notebook.select(first);
        if kind == "markdown" {
            notebook.dispatch(ConvertToCode);
        } else {
            notebook.dispatch(ConvertToMarkdown);
        }
        notebook.select(first);
        notebook.dispatch(EnterEditMode);
        notebook.type_into_selected_cell("more ");
        notebook.select(first);
        let typed = notebook.summary()[first].1.clone();
        assert_ne!(typed, "text");

        notebook.undo();
        assert_eq!(notebook.summary()[first], (kind, typed.clone()));
        notebook.redo();
        assert_eq!(notebook.summary()[first].1, typed);
    }
}

#[gpui::test]
async fn test_the_undo_keys_reach_the_text_in_a_cell_and_the_cells_outside_it(
    cx: &mut TestAppContext,
) {
    for (keymap, undo, redos) in [
        (
            "keymaps/default-windows.json",
            "ctrl-z",
            ["ctrl-y", "ctrl-shift-z"],
        ),
        (
            "keymaps/default-linux.json",
            "ctrl-z",
            ["ctrl-y", "ctrl-shift-z"],
        ),
        (
            "keymaps/default-macos.json",
            "cmd-z",
            ["cmd-y", "cmd-shift-z"],
        ),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        load_keymaps(&mut notebook, &[keymap]);
        notebook.select(1);
        notebook.dispatch(DeleteCell);

        notebook.edit_cell(0, "x");
        assert_eq!(notebook.sources(), ["xfirst", "third"]);
        notebook.cx.simulate_keystrokes(undo);
        assert_eq!(notebook.sources(), ["first", "third"], "{keymap}");
        // With no text left to undo, the key still stays in the cell.
        notebook.cx.simulate_keystrokes(undo);
        assert_eq!(notebook.sources(), ["first", "third"], "{keymap}");

        for (undo, redo) in [(undo, redos[0]), (undo, redos[1]), ("z", "shift-z")] {
            notebook.select(0);
            notebook.cx.simulate_keystrokes(undo);
            assert_eq!(
                notebook.sources(),
                ["first", "second", "third"],
                "{keymap} {undo}"
            );
            notebook.select(0);
            notebook.cx.simulate_keystrokes(redo);
            assert_eq!(notebook.sources(), ["first", "third"], "{keymap} {redo}");
        }
    }
}

#[gpui::test]
async fn test_vim_keys_undo_and_redo_the_cells(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    load_keymaps(
        &mut notebook,
        &["keymaps/default-linux.json", "keymaps/vim.json"],
    );
    notebook.select(1);
    notebook.dispatch(DeleteCell);
    notebook.select(0);

    notebook.cx.simulate_keystrokes("u");
    assert_eq!(notebook.sources(), ["first", "second", "third"]);
    notebook.select(0);
    notebook.cx.simulate_keystrokes("ctrl-r");
    assert_eq!(notebook.sources(), ["first", "third"]);
}

#[gpui::test]
async fn test_a_reload_forgets_what_could_be_undone(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(1);
    notebook.dispatch(DeleteCell);
    notebook.reload().await;

    notebook.undo();

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    assert!(!notebook.is_dirty());
}

#[gpui::test]
async fn test_a_restored_running_cell_is_not_left_running(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    notebook.run(0, &mut requests);
    notebook.select(0);
    notebook.dispatch(DeleteCell);

    notebook.undo();

    assert_eq!(notebook.ids(), ["a", "b", "c"]);
    notebook.editor.read_with(notebook.cx, |editor, cx| {
        match &editor.cell_map[&editor.cell_order[0]] {
            Cell::Code(cell) => assert!(!cell.read(cx).is_executing()),
            _ => panic!("cell 0 is not a code cell"),
        }
    });
}

/// The notebook's workspace, saved so that its items can be.
async fn saved_workspace(notebook: &mut TestNotebook<'_>) -> workspace::WorkspaceId {
    let database = notebook
        .cx
        .update(|_, cx| workspace::WorkspaceDb::global(cx));
    let workspace_id = database.next_id().await.expect("a workspace is saved");
    notebook.workspace.update(notebook.cx, |workspace, _| {
        workspace.set_database_id(workspace_id)
    });
    workspace_id
}

impl TestNotebook<'_> {
    /// Saves what the tab is, as the workspace does. `None` if the tab asks not
    /// to be saved.
    async fn serialize(&mut self, item_id: u64, closing: bool) -> Option<()> {
        let editor = self.editor.clone();
        let task = self.workspace.update_in(self.cx, |workspace, window, cx| {
            editor.update(cx, |editor, cx| {
                workspace::SerializableItem::serialize(
                    editor, workspace, item_id, closing, window, cx,
                )
            })
        })?;
        task.await.expect("the tab is saved");
        Some(())
    }

    async fn restore(
        &mut self,
        workspace_id: workspace::WorkspaceId,
        item_id: u64,
    ) -> anyhow::Result<Entity<NotebookEditor>> {
        let project = self.project.clone();
        let workspace = self.workspace.downgrade();
        let task = self.cx.update(|window, cx| {
            <NotebookEditor as workspace::SerializableItem>::deserialize(
                project,
                workspace,
                workspace_id,
                item_id,
                window,
                cx,
            )
        });
        let restored = task.await;
        self.cx.run_until_parked();
        restored
    }
}

#[gpui::test]
async fn test_a_notebook_tab_is_saved_and_restored(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let is_saved_by_the_workspace = notebook.cx.update(|_, cx| {
        workspace::item::ItemHandle::to_serializable_item_handle(&notebook.editor, cx).is_some()
    });
    assert!(is_saved_by_the_workspace);
    let workspace_id = saved_workspace(&mut notebook).await;

    assert_eq!(notebook.serialize(7, false).await, Some(()));
    let restored = notebook
        .restore(workspace_id, 7)
        .await
        .expect("the tab comes back");

    let ids = restored.read_with(notebook.cx, |editor, cx| {
        editor
            .to_notebook(cx)
            .cells
            .iter()
            .map(|cell| cell.id().to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(ids, ["a", "b", "c"]);
}

#[gpui::test]
async fn test_a_notebook_that_is_gone_or_unreadable_restores_no_tab(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let workspace_id = saved_workspace(&mut notebook).await;
    assert_eq!(notebook.serialize(7, false).await, Some(()));
    assert!(
        notebook.restore(workspace_id, 8).await.is_err(),
        "nothing was saved"
    );
    let fs = notebook.fs.clone();

    fs.remove_file(
        path!("/project/book.ipynb").as_ref(),
        RemoveOptions::default(),
    )
    .await
    .expect("the file is removed");
    notebook.cx.run_until_parked();
    assert!(notebook.restore(workspace_id, 7).await.is_err());

    fs.insert_file(path!("/project/book.ipynb"), b"{ not a notebook".to_vec())
        .await;
    notebook.cx.run_until_parked();
    assert!(notebook.restore(workspace_id, 7).await.is_err());
}

#[gpui::test]
async fn test_closing_does_not_keep_a_tab_with_unsaved_changes(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    saved_workspace(&mut notebook).await;
    assert_eq!(notebook.serialize(7, true).await, Some(()));

    notebook.select(1);
    notebook.dispatch(DeleteCell);

    // Saved for the next start, the tab would be closed without asking.
    assert_eq!(notebook.serialize(7, true).await, None);
    assert_eq!(notebook.serialize(7, false).await, Some(()));
}

#[gpui::test]
async fn test_a_new_change_forgets_what_was_undone(cx: &mut TestAppContext) {
    for is_delete in [true, false] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        notebook.select(1);
        notebook.dispatch(DeleteCell);
        notebook.undo();
        notebook.select(0);
        if is_delete {
            notebook.dispatch(DeleteCell);
        } else {
            notebook.dispatch(ConvertToMarkdown);
        }
        let changed = notebook.summary();

        notebook.redo();

        assert_eq!(notebook.summary(), changed);
    }
}

#[gpui::test]
async fn test_nothing_is_undone_in_a_read_only_notebook(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(1);
    notebook.dispatch(DeleteCell);
    let toggle = |notebook: &mut TestNotebook<'_>| {
        notebook
            .editor
            .update_in(notebook.cx, |editor, window, cx| {
                editor.toggle_read_only(window, cx)
            });
        notebook.cx.run_until_parked();
    };

    toggle(&mut notebook);
    notebook.undo();
    assert_eq!(notebook.ids(), ["a", "c"]);

    toggle(&mut notebook);
    notebook.undo();
    assert_eq!(notebook.ids(), ["a", "b", "c"]);
}

#[gpui::test]
async fn test_a_conversion_that_was_run_since_is_not_taken_back(cx: &mut TestAppContext) {
    for has_printed in [true, false] {
        let mut cx = cx.new_app();
        let content = notebook_of(vec![markdown_cell("a", "1 + 1"), code_cell("b", "second")]);
        let mut notebook = open_notebook(&content, &mut cx).await;
        let mut requests = start_fake_kernel(&mut notebook);
        notebook.select(1);
        notebook.dispatch(DeleteCell);
        notebook.select(0);
        notebook.dispatch(ConvertToCode);
        let request = notebook.run(0, &mut requests);
        if has_printed {
            notebook.reply(&request, printed("result\n"));
        }
        notebook.select(0);

        notebook.undo();

        assert_eq!(
            notebook.summary()[0],
            ("code", "1 + 1".to_string()),
            "the run stays"
        );
        assert_eq!(notebook.ids(), ["a", "b"], "the change before it is undone");
        notebook.editor.read_with(notebook.cx, |editor, cx| {
            match &editor.cell_map[&editor.cell_order[0]] {
                Cell::Code(cell) => {
                    let cell = cell.read(cx);
                    assert_eq!(cell.has_outputs(), has_printed);
                    assert!(cell.is_executing());
                }
                _ => panic!("cell 0 is not a code cell"),
            }
        });
    }
}

#[gpui::test]
async fn test_a_redo_does_not_take_away_a_later_run(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    notebook.select(0);
    notebook.dispatch(ConvertToMarkdown);
    notebook.undo();
    let request = notebook.run(0, &mut requests);
    notebook.reply(&request, printed("again\n"));
    notebook.select(0);

    notebook.redo();

    assert_eq!(notebook.summary()[0].0, "code");
    assert_eq!(notebook.shown_outputs(0), ["again"]);
}

#[gpui::test]
async fn test_the_oldest_changes_are_forgotten(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    notebook.select(1);
    notebook.dispatch(DeleteCell);
    notebook.select(0);
    for _ in 0..25 {
        notebook.dispatch(ConvertToMarkdown);
        notebook.dispatch(ConvertToCode);
    }

    for _ in 0..60 {
        notebook.undo();
    }

    assert_eq!(notebook.ids(), ["a", "c"], "the delete is 51 changes back");
}

#[gpui::test]
async fn test_a_cell_put_back_takes_no_updates_for_the_run_it_left(cx: &mut TestAppContext) {
    for is_conversion in [false, true] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&three_cells(), &mut cx).await;
        let mut requests = start_fake_kernel(&mut notebook);
        let first = notebook.run(0, &mut requests);
        notebook.reply(&first, displayed("0%", Some("progress")));
        notebook.select(0);
        if is_conversion {
            notebook.dispatch(ConvertToMarkdown);
        } else {
            notebook.dispatch(DeleteCell);
        }
        notebook.undo();

        let second = notebook.run(1, &mut requests);
        let update =
            UpdateDisplayData::new(MediaType::Plain("100%".to_string()).into(), "progress");
        notebook.reply(&second, update);

        assert_eq!(notebook.shown_outputs(0), ["0%"]);
    }
}

#[gpui::test]
async fn test_tabs_of_one_file_take_turns_saving(cx: &mut TestAppContext) {
    let mut notebook = open_notebook(&three_cells(), cx).await;
    let workspace_id = saved_workspace(&mut notebook).await;
    assert_eq!(notebook.serialize(7, false).await, Some(()));
    let first = notebook
        .restore(workspace_id, 7)
        .await
        .expect("the tab comes back");
    let second = notebook
        .restore(workspace_id, 7)
        .await
        .expect("the tab comes back");

    // As a file opened by hand in a second pane.
    let pane = notebook
        .workspace
        .update_in(notebook.cx, |workspace, window, cx| {
            workspace.split_pane(
                workspace.active_pane().clone(),
                workspace::SplitDirection::Right,
                window,
                cx,
            )
        });
    let worktree_id = notebook.project.read_with(notebook.cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .map(|worktree| worktree.read(cx).id())
            .expect("the project has a worktree")
    });
    let by_hand = notebook
        .workspace
        .update_in(notebook.cx, |workspace, window, cx| {
            workspace.open_path(
                (worktree_id, rel_path("book.ipynb")),
                Some(pane.downgrade()),
                true,
                window,
                cx,
            )
        })
        .await
        .expect("the file opens")
        .downcast::<NotebookEditor>()
        .expect("in the notebook editor");

    let turn = |editor: &Entity<NotebookEditor>, cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, cx| {
            editor.notebook_item.read(cx).save_turn.clone()
        })
    };
    let original = turn(&notebook.editor, notebook.cx);
    assert_ne!(by_hand.entity_id(), notebook.editor.entity_id());
    for (other, name) in [
        (&by_hand, "opened by hand"),
        (&first, "restored"),
        (&second, "restored beside it"),
    ] {
        assert!(Arc::ptr_eq(&turn(other, notebook.cx), &original), "{name}");
    }
}

/// The bytes that the first output of the first cell holds beside the file's.
fn held_bytes(notebook: &mut TestNotebook<'_>) -> usize {
    notebook.editor.read_with(notebook.cx, |editor, cx| {
        let text_of = |output: &Output| match output {
            Output::Stream { content } | Output::Plain { content, .. } => {
                content.read(cx).held_bytes()
            }
            Output::ErrorOutput(error) => error.traceback.read(cx).held_bytes(),
            _ => panic!("not a text output"),
        };
        match &editor.cell_map[&editor.cell_order[0]] {
            Cell::Code(cell) => text_of(&cell.read(cx).outputs()[0]),
            _ => panic!("cell 0 is not a code cell"),
        }
    })
}

#[gpui::test]
async fn test_printed_text_is_not_held_twice(cx: &mut TestAppContext) {
    let text = numbered_lines(100);
    for output in [
        stream_output(&text),
        saved_display(&text),
        json!({ "ename": "E", "evalue": "v", "output_type": "error", "traceback": [text] }),
    ] {
        let mut cx = cx.new_app();
        let mut notebook = open_notebook(&notebook_showing(json!([output])), &mut cx).await;

        assert_eq!(held_bytes(&mut notebook), 0, "{output}");
    }

    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    notebook.reply(&request, printed(&text));
    notebook.reply(&request, printed("more\n"));

    assert_eq!(held_bytes(&mut notebook), 0);
    click(&mut notebook, "ICON-Copy");
    assert_eq!(clipboard_text(&mut notebook), format!("{text}more\n"));
}

#[gpui::test]
async fn test_copied_text_leaves_out_what_the_screen_erased(cx: &mut TestAppContext) {
    let text = "Downloading 100%\r\u{1b}[KDone\nfirst\u{1b}[2Ksecond\nabc\u{1b}[1Kx\n";
    let expected = "Done\n     second\n   x\n";
    let shown = ["Done", "     second", "   x"];

    let mut file_cx = cx.new_app();
    let mut from_file = open_notebook(
        &notebook_showing(json!([stream_output(text)])),
        &mut file_cx,
    )
    .await;
    from_file.draw_window();
    assert_eq!(from_file.visible_output(), shown);
    click(&mut from_file, "ICON-Copy");
    assert_eq!(clipboard_text(&mut from_file), expected);

    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    notebook.reply(&request, printed(text));
    assert_eq!(notebook.visible_output(), shown);
    click(&mut notebook, "ICON-Copy");
    assert_eq!(clipboard_text(&mut notebook), expected);
}

#[gpui::test]
async fn test_a_refused_svg_gives_way_to_the_text_beside_it(cx: &mut TestAppContext) {
    let hatched = svg(r#"width="4" height="4""#, r#"<pattern id="p"/>"#);
    let huge = svg(r#"width="100000" height="4""#, "");
    let outputs = json!([
        display(json!({ "image/svg+xml": hatched, "text/plain": ["<Figure>"] })),
        display(json!({ "image/svg+xml": huge, "text/plain": ["<Figure>"] })),
    ]);
    let expected = [
        "The picture is not shown: patterns are not drawn.\n<Figure>",
        "The picture is not shown: it is too large.\n<Figure>",
    ];
    let mut file_cx = cx.new_app();
    let mut from_file = open_notebook(&notebook_showing(outputs), &mut file_cx).await;
    from_file.dispatch(DrawSvgOutputs);
    assert_eq!(from_file.shown_outputs(0), expected);

    let mut notebook = open_notebook(&notebook_of(vec![code_cell("a", "x")]), cx).await;
    let mut requests = start_fake_kernel(&mut notebook);
    let request = notebook.run(0, &mut requests);
    for text in [hatched, huge] {
        notebook.reply(
            &request,
            DisplayData::from(vec![
                MediaType::Svg(text),
                MediaType::Plain("<Figure>".to_string()),
            ]),
        );
    }
    assert_eq!(notebook.shown_outputs(0), expected);
}

/// A figure as matplotlib writes one: glyphs and markers drawn with `use`, lines
/// and points clipped to the axes, and one style for everything.
fn matplotlib_figure() -> String {
    let lines: String = (0..20)
        .map(|line| {
            let path: String = (0..100)
                .map(|step| format!(" L {} {}", 58 + step * 3, 60 + (step * 7 + line * 11) % 230))
                .collect();
            format!(
                r#"<g id="line2d_{line}"><path d="M 58 60{path}" clip-path="url(#p5e6f7a8b90)" style="fill: none; stroke: #1f77b4; stroke-width: 1.5; stroke-linecap: square"/></g>"#
            )
        })
        .collect();
    let points: String = (0..500)
        .map(|point| {
            format!(
                r##"<use xlink:href="#C0_0_1a2b3c" x="{}" y="{}" style="fill: #ff7f0e; stroke: #ff7f0e"/>"##,
                60 + point * 37 % 350,
                45 + point * 53 % 260,
            )
        })
        .collect();
    let labels: String = (0..6)
        .map(|label| {
            format!(
                r##"<g id="text_{label}"><!-- 0.0 --><g transform="translate({} 322.18) scale(0.1 -0.1)"><defs><path id="DejaVuSans-30_{label}" d="M 2034 4250 Q 1547 4250 1301 3770 Q 1056 3291 1056 2328 Q 1056 1369 1301 889 Q 1547 409 2034 409 Q 2525 409 2770 889 Q 3016 1369 3016 2328 Q 3016 3291 2770 3770 Q 2525 4250 2034 4250 z" transform="scale(0.015625)"/></defs><use xlink:href="#DejaVuSans-30_{label}"/><use xlink:href="#DejaVuSans-30_{label}" transform="translate(95.4 0)"/></g></g>"##,
                66 + label * 60,
            )
        })
        .collect();
    format!(
        r##"<?xml version="1.0" encoding="utf-8" standalone="no"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN"
  "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd">
<svg xmlns:xlink="http://www.w3.org/1999/xlink" width="460.8pt" height="345.6pt" viewBox="0 0 460.8 345.6" xmlns="http://www.w3.org/2000/svg" version="1.1">
 <metadata><rdf:RDF xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:cc="http://creativecommons.org/ns#" xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><cc:Work><dc:type rdf:resource="http://purl.org/dc/dcmitype/StillImage"/><dc:format>image/svg+xml</dc:format></cc:Work></rdf:RDF></metadata>
 <defs><style type="text/css">*{{stroke-linejoin: round; stroke-linecap: butt}}</style></defs>
 <g id="figure_1">
  <g id="patch_1"><path d="M 0 345.6 L 460.8 345.6 L 460.8 0 L 0 0 z" style="fill: #ffffff"/></g>
  <g id="axes_1">
   <g id="patch_2"><path d="M 57.6 307.584 L 414.72 307.584 L 414.72 41.472 L 57.6 41.472 z" style="fill: #ffffff"/></g>
   <g id="matplotlib.axis_1"><g id="line2d_0x"><defs><path id="m9a8b7c6d5e" d="M 0 0 L 0 3.5" style="stroke: #000000; stroke-width: 0.8"/></defs><g><use xlink:href="#m9a8b7c6d5e" x="73.83" y="307.584" style="stroke: #000000; stroke-width: 0.8"/></g></g>{labels}</g>
   {lines}
   <g id="PathCollection_1"><defs><path id="C0_0_1a2b3c" d="M 0 3 C 0.795 3 1.559 2.684 2.121 2.121 C 2.684 1.559 3 0.795 3 0 C 3 -0.795 2.684 -1.559 2.121 -2.121 C 1.559 -2.684 0.795 -3 0 -3 C -0.795 -3 -1.559 -2.684 -2.121 -2.121 C -2.684 -1.559 -3 -0.795 -3 0 C -3 0.795 -2.684 1.559 -2.121 2.121 C -1.559 2.684 -0.795 3 0 3 z" style="stroke: #1f77b4"/></defs><g clip-path="url(#p5e6f7a8b90)">{points}</g></g>
  </g>
 </g>
 <defs><clipPath id="p5e6f7a8b90"><rect x="57.6" y="41.472" width="357.12" height="266.112"/></clipPath></defs>
</svg>"##
    )
}

#[gpui::test]
async fn test_an_svg_like_matplotlib_writes_is_drawn(cx: &mut TestAppContext) {
    let figure = matplotlib_figure();
    let mut notebook = open_notebook(&notebook_showing(json!([svg_output(&figure)])), cx).await;
    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(notebook.pictures(), [Ok((614, 461))]);
    let drawn = notebook.cx.update(|_, cx| {
        gpui::Image::from_bytes(gpui::ImageFormat::Svg, figure.into_bytes())
            .to_image_data(cx.svg_renderer())
    });
    let drawn = drawn.expect("the renderer draws it");
    assert_eq!((drawn.size(0).width.0, drawn.size(0).height.0), (1228, 921));
    let shown = notebook.first_svg_pixels();
    assert_eq!(shown.size(0), drawn.size(0));
    assert!(
        shown.as_bytes(0) == drawn.as_bytes(0),
        "the pixels are those that gpui makes"
    );
}

#[gpui::test]
async fn test_an_svg_is_drawn_off_the_ui_thread(cx: &mut TestAppContext) {
    let picture = svg(
        r#"width="8" height="8""#,
        r#"<rect width="8" height="8" fill="red"/>"#,
    );
    let mut notebook = open_notebook(&notebook_showing(json!([svg_output(&picture)])), cx).await;

    // Dispatching the action would also run what it starts in the background.
    notebook
        .editor
        .update(notebook.cx, |editor, cx| editor.draw_svg_outputs(cx));

    assert_eq!(
        notebook.pictures(),
        [Err("Drawing the picture…".to_string())],
        "asking for it does not wait for it"
    );
    notebook.cx.run_until_parked();
    notebook.draw_window();
    assert_eq!(notebook.pictures(), [Ok((8, 8))]);
}

#[gpui::test]
async fn test_a_picture_in_a_file_is_charged_for_every_place_it_is_drawn(cx: &mut TestAppContext) {
    // Eight megabytes of pixels that a few bytes declare, in a hundred places.
    let places = r##"<use xlink:href="#i"/>"##.repeat(100);
    let picture = svg(
        r#"width="4" height="4""#,
        &format!(
            r#"<defs><image id="i" width="1" height="1" xlink:href="{}"/></defs>{places}"#,
            png_address(2048, 1024)
        ),
    );
    let mut notebook = open_notebook(&notebook_showing(json!([svg_output(&picture)])), cx).await;
    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(notebook.pictures(), [Err(SVG_TOO_LARGE.to_string())]);
}

#[gpui::test]
async fn test_an_svg_shown_in_place_of_a_richer_form_says_so(cx: &mut TestAppContext) {
    let picture = svg(r#"width="4" height="4""#, "");
    let output = display(json!({
        "text/html": "<br>".repeat(9_000),
        "image/svg+xml": picture,
        "text/plain": ["<Figure>"],
    }));
    let mut notebook = open_notebook(&notebook_showing(json!([output])), cx).await;
    notebook.dispatch(DrawSvgOutputs);

    assert_eq!(
        notebook.pictures(),
        [Err(
            "A richer form of this output is not shown. It is kept in the file.\nan output without text"
                .to_string()
        )]
    );
}
