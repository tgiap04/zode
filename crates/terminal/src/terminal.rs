pub mod mappings;

pub use alacritty_terminal;

mod agent_image_hints;
#[cfg(test)]
mod kept_terminal_tests;
mod keyboard_protocol;
mod predictive_echo;
mod pty_info;
mod terminal_color_scheme;
mod terminal_color_scheme_import;
mod terminal_hyperlinks;
pub mod terminal_images;
mod terminal_kitty_config;
mod terminal_remote_snapshot;
pub mod terminal_settings;

use predictive_echo::{CursorRow, PredictiveEcho};
pub use predictive_echo::{PredictedCell, PredictionOverlay};
use terminal_images::{CellMetrics, ImageOutputFilter, TerminalImages};

pub use terminal_remote_snapshot::{
    REMOTE_SNAPSHOT_HISTORY_LINES, REMOTE_TAP_QUEUE_BYTES, REMOTE_TAP_QUEUE_CAPACITY,
    RemoteOutputChunk, RemoteSnapshot, RemoteTap,
};
use terminal_remote_snapshot::{RemoteTapSlot, render_snapshot};

pub use agent_image_hints::{insert_agent_image_hints, insert_remote_agent_image_hints};
pub use terminal_color_scheme::{
    ImportedScheme, init_color_schemes, selected_scheme_name, terminal_theme,
};
pub use terminal_color_scheme_import::{
    GhosttyConfig, GhosttyTheme, is_dark, parse_ghostty, parse_warp, scheme_name,
};
pub use terminal_kitty_config::{KittyLine, kitty_lines, set_kitty_color};

use alacritty_terminal::{
    Term,
    event::{Event as AlacTermEvent, EventListener, Notify, WindowSize},
    event_loop::{EventLoop, Msg, Notifier},
    grid::{Dimensions, Grid, Row, Scroll as AlacScroll},
    index::{Boundary, Column, Direction as AlacDirection, Line, Point as AlacPoint},
    selection::{Selection, SelectionRange, SelectionType},
    sync::FairMutex,
    term::{
        Config, RenderableCursor, TermMode,
        cell::{Cell, Flags},
        search::{Match, RegexIter, RegexSearch},
    },
    tty::{self},
    vi_mode::{ViModeCursor, ViMotion},
    vte::ansi::{
        ClearMode, CursorStyle as AlacCursorStyle, Handler, NamedPrivateMode, PrivateMode,
    },
};
use anyhow::{Context as _, Result, bail};
use log::trace;

use futures::{
    FutureExt,
    channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded},
};

use itertools::Itertools as _;
use mappings::mouse::{
    alt_scroll, grid_point, grid_point_and_side, mouse_button_report, mouse_moved_report,
    scroll_report,
};

use collections::{HashMap, VecDeque};
use futures::StreamExt;
use pty_info::{ProcessIdGetter, PtyProcessInfo};
pub use pty_info::{ProcessInfo, running_process};
use serde::{Deserialize, Serialize};
use settings::{Settings, SettingsStore};
use smol::channel::{Receiver, Sender};
use task::{HideStrategy, Shell, ShellKind, SpawnInTerminal};
use terminal_hyperlinks::RegexSearches;
use terminal_settings::{AlternateScroll, CursorShape, TerminalSettings};
use theme::Theme;
use urlencoding;
use util::{ResultExt as _, paths::PathStyle, truncate_and_trailoff};

#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::{
    borrow::Cow,
    cmp::{self, min},
    fmt::Display,
    ops::{Deref, RangeInclusive},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thiserror::Error;

use gpui::{
    App, AppContext as _, BackgroundExecutor, Bounds, ClipboardItem, Context, EventEmitter, Hsla,
    Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Rgba, ScrollWheelEvent, Size, Task, TouchPhase, Window, actions, black, px,
};

use crate::mappings::colors::to_alac_rgb;

actions!(
    terminal,
    [
        /// Clears the terminal screen.
        Clear,
        /// Leaves the mouse, paste, screen and keyboard modes a program left the
        /// terminal in, without ending it or losing the scrollback.
        ResetTerminal,
        /// Copies selected text to the clipboard.
        Copy,
        /// Pastes from the clipboard.
        Paste,
        /// Shows the character palette for special characters.
        ShowCharacterPalette,
        /// Searches for text in the terminal.
        SearchTest,
        /// Scrolls up by one line.
        ScrollLineUp,
        /// Scrolls down by one line.
        ScrollLineDown,
        /// Scrolls up by one page.
        ScrollPageUp,
        /// Scrolls down by one page.
        ScrollPageDown,
        /// Scrolls up by half a page.
        ScrollHalfPageUp,
        /// Scrolls down by half a page.
        ScrollHalfPageDown,
        /// Scrolls to the top of the terminal buffer.
        ScrollToTop,
        /// Scrolls to the bottom of the terminal buffer.
        ScrollToBottom,
        /// Toggles vi mode in the terminal.
        ToggleViMode,
        /// Selects all text in the terminal.
        SelectAll,
    ]
);

const DEBUG_TERMINAL_WIDTH: Pixels = px(500.);
const DEBUG_TERMINAL_HEIGHT: Pixels = px(30.);
const DEBUG_CELL_WIDTH: Pixels = px(5.);
const DEBUG_LINE_HEIGHT: Pixels = px(5.);

/// Inserts Zode-specific environment variables for terminal sessions.
/// Used by both local terminals and remote terminals (via SSH).
pub fn insert_zed_terminal_env(
    env: &mut HashMap<String, String>,
    version: &impl std::fmt::Display,
) {
    env.insert("ZODE_TERM".to_string(), "true".to_string());
    env.insert("TERM_PROGRAM".to_string(), "zode".to_string());
    env.insert("TERM".to_string(), "xterm-256color".to_string());
    env.insert("COLORTERM".to_string(), "truecolor".to_string());
    env.insert("TERM_PROGRAM_VERSION".to_string(), version.to_string());

    // `alacritty_terminal` sets these unconditionally when it spawns the pty, but we only
    // use it as a pty backend — Alacritty's built-in glyph renderer, which draws box
    // drawing, block and sextant characters without font support, lives in the `alacritty`
    // binary crate and is not part of Zode. Programs that key off `ALACRITTY_WINDOW_ID`
    // therefore emit glyphs we cannot draw (Expo renders its QR code with
    // U+1FB00..=U+1FB3B, which no bundled or system font covers). `WINDOWID` is wrong for
    // a second reason: the id is a GPUI `WindowId`, a slotmap key, never an X11 XID.
    //
    // Blanking is the only lever available here: the pty applies this map after its own
    // inserts, but `Command::env_remove` is not reachable through its API.
    env.insert("ALACRITTY_WINDOW_ID".to_string(), String::new());
    env.insert("WINDOWID".to_string(), String::new());
}

///Upward flowing events, for changing the title and such
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    TitleChanged,
    BreadcrumbsChanged,
    CloseTerminal,
    Bell,
    Wakeup,
    BlinkChanged(bool),
    SelectionsChanged,
    NewNavigationTarget(Option<MaybeNavigationTarget>),
    Open(MaybeNavigationTarget),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathLikeTarget {
    /// File system path, absolute or relative, existing or not.
    /// Might have line and column number(s) attached as `file.rs:1:23`
    pub maybe_path: String,
    /// Current working directory of the terminal
    pub terminal_dir: Option<PathBuf>,
}

/// A string inside terminal, potentially useful as a URI that can be opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaybeNavigationTarget {
    /// HTTP, git, etc. string determined by the `URL_REGEX` regex.
    Url(String),
    /// File system path, absolute or relative, existing or not.
    /// Might have line and column number(s) attached as `file.rs:1:23`
    PathLike(PathLikeTarget),
}

#[derive(Clone)]
enum InternalEvent {
    Resize(TerminalBounds),
    Clear,
    // FocusNextMatch,
    Scroll(AlacScroll),
    ScrollToAlacPoint(AlacPoint),
    SetSelection(Option<(Selection, AlacPoint)>),
    UpdateSelection(Point<Pixels>),
    FindHyperlink(Point<Pixels>, bool),
    /// A link the program printed with an explicit target (OSC 8) was clicked.
    OpenHyperlinkTarget(String),
    ProcessHyperlink((String, bool, Match), bool),
    // Whether keep selection when copy
    Copy(Option<bool>),
    // Vi mode events
    ToggleViMode,
    ViMotion(ViMotion),
    MoveViCursorToAlacPoint(AlacPoint),
}

///A translation struct for Alacritty to communicate with us from their event loop
#[derive(Clone)]
pub struct ZodeListener {
    events: UnboundedSender<AlacTermEvent>,
    replaying: Arc<AtomicBool>,
}

impl ZodeListener {
    fn new(events: UnboundedSender<AlacTermEvent>) -> Self {
        Self {
            events,
            replaying: Arc::default(),
        }
    }
}

impl EventListener for ZodeListener {
    fn send_event(&self, event: AlacTermEvent) {
        // Old output asks its questions again, rings its bells and copies its
        // text again. All of that was dealt with when it was new.
        if self.replaying.load(Ordering::Relaxed)
            && !matches!(event, AlacTermEvent::Title(_) | AlacTermEvent::ResetTitle)
        {
            return;
        }
        self.events.unbounded_send(event).ok();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalBounds {
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub bounds: Bounds<Pixels>,
}

impl TerminalBounds {
    pub fn new(line_height: Pixels, cell_width: Pixels, bounds: Bounds<Pixels>) -> Self {
        TerminalBounds {
            cell_width,
            line_height,
            bounds,
        }
    }

    pub fn num_lines(&self) -> usize {
        // Tolerance to prevent f32 precision from losing a row:
        // `N * line_height / line_height` can be N-epsilon, which floor()
        // would round down, pushing the first line into invisible scrollback.
        let raw = self.bounds.size.height / self.line_height;
        raw.next_up().floor() as usize
    }

    pub fn num_columns(&self) -> usize {
        let raw = self.bounds.size.width / self.cell_width;
        raw.next_up().floor() as usize
    }

    pub fn height(&self) -> Pixels {
        self.bounds.size.height
    }

    pub fn width(&self) -> Pixels {
        self.bounds.size.width
    }

    pub fn cell_width(&self) -> Pixels {
        self.cell_width
    }

    pub fn line_height(&self) -> Pixels {
        self.line_height
    }
}

impl Default for TerminalBounds {
    fn default() -> Self {
        TerminalBounds::new(
            DEBUG_LINE_HEIGHT,
            DEBUG_CELL_WIDTH,
            Bounds {
                origin: Point::default(),
                size: Size {
                    width: DEBUG_TERMINAL_WIDTH,
                    height: DEBUG_TERMINAL_HEIGHT,
                },
            },
        )
    }
}

impl From<TerminalBounds> for WindowSize {
    fn from(val: TerminalBounds) -> Self {
        WindowSize {
            num_lines: val.num_lines() as u16,
            num_cols: val.num_columns() as u16,
            cell_width: f32::from(val.cell_width()) as u16,
            cell_height: f32::from(val.line_height()) as u16,
        }
    }
}

impl Dimensions for TerminalBounds {
    /// Note: this is supposed to be for the back buffer's length,
    /// but we exclusively use it to resize the terminal, which does not
    /// use this method. We still have to implement it for the trait though,
    /// hence, this comment.
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }

    fn screen_lines(&self) -> usize {
        self.num_lines()
    }

    fn columns(&self) -> usize {
        self.num_columns()
    }
}

#[derive(Error, Debug)]
pub struct TerminalError {
    pub directory: Option<PathBuf>,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub title_override: Option<String>,
    pub source: std::io::Error,
}

impl TerminalError {
    pub fn fmt_directory(&self) -> String {
        self.directory
            .clone()
            .map(|path| {
                match path
                    .into_os_string()
                    .into_string()
                    .map_err(|os_str| format!("<non-utf8 path> {}", os_str.to_string_lossy()))
                {
                    Ok(s) => s,
                    Err(s) => s,
                }
            })
            .unwrap_or_else(|| "<none specified>".to_string())
    }

    pub fn fmt_shell(&self) -> String {
        if let Some(title_override) = &self.title_override {
            format!(
                "{} {} ({})",
                self.program.as_deref().unwrap_or("<system defined shell>"),
                self.args.as_ref().into_iter().flatten().format(" "),
                title_override
            )
        } else {
            format!(
                "{} {}",
                self.program.as_deref().unwrap_or("<system defined shell>"),
                self.args.as_ref().into_iter().flatten().format(" ")
            )
        }
    }
}

impl Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let dir_string: String = self.fmt_directory();
        let shell = self.fmt_shell();

        write!(
            f,
            "Working directory: {} Shell command: `{}`, IOError: {}",
            dir_string, shell, self.source
        )
    }
}

// https://github.com/alacritty/alacritty/blob/cb3a79dbf6472740daca8440d5166c1d4af5029e/extra/man/alacritty.5.scd?plain=1#L207-L213
const DEFAULT_SCROLL_HISTORY_LINES: usize = 10_000;

/// How many pty write timestamps are kept. Bounded on purpose: a streaming
/// program writes hundreds of times a second, and the question this history
/// answers -- steady or occasional -- is settled long before sixteen.
///
/// Public because a caller's "quiet" threshold has to sit below it: a count
/// saturates here, so a threshold above it could never read as busy.
pub const PTY_OUTPUT_HISTORY: usize = 16;

/// How long after a scroll is sent to the pty its output is taken as the
/// program's answer to that scroll rather than as work of its own.
///
/// A TUI in mouse mode or on the alternate screen repaints for every wheel
/// tick it is sent, so a few seconds of scrolling writes as often as an agent
/// streaming a reply and lit the tab's busy mark. The repaint follows the
/// scroll within milliseconds; the margin covers a slow remote round trip.
const SCROLL_REPAINT_WINDOW: Duration = Duration::from_millis(300);
pub const MAX_SCROLL_HISTORY_LINES: usize = 100_000;

/// The longest program copy kept as text. The same as the highest limit a
/// translation accepts, so a longer copy is only ever reported by its length.
pub const PROGRAM_COPY_MAX_CHARACTERS: usize = 30_000;

/// How long a program copy is offered to the user after the program made it.
/// Short, because the copy is text the program chose: it should be offered
/// to the translator only right after the user's own drag in that program.
pub const PROGRAM_COPY_LIFETIME: Duration = Duration::from_secs(30);

/// How soon after the user releases the mouse over a program a copy by that
/// program still counts as the user's own selection.
pub const USER_COPY_WINDOW: Duration = Duration::from_secs(2);

/// What the program in a terminal last put on the clipboard (OSC 52).
///
/// TUIs that read the mouse themselves (Claude Code's full-screen mode, vim
/// with `mouse=a`) select text on their own screen and copy it this way, so
/// the terminal has no selection of its own to offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramCopy {
    Text(String),
    /// Over [`PROGRAM_COPY_MAX_CHARACTERS`]; only its length in characters is kept.
    TooLong(usize),
}

impl ProgramCopy {
    fn new(text: String) -> Self {
        if text.chars().nth(PROGRAM_COPY_MAX_CHARACTERS).is_some() {
            Self::TooLong(text.chars().count())
        } else {
            Self::Text(text)
        }
    }
}

pub struct TerminalBuilder {
    terminal: Terminal,
    events_rx: UnboundedReceiver<AlacTermEvent>,
}

impl TerminalBuilder {
    pub fn new_display_only(
        cursor_shape: CursorShape,
        alternate_scroll: AlternateScroll,
        max_scroll_history_lines: Option<usize>,
        window_id: u64,
        background_executor: &BackgroundExecutor,
        path_style: PathStyle,
    ) -> Result<TerminalBuilder> {
        Self::surface(
            TerminalType::DisplayOnly,
            SurfaceOptions::default(),
            cursor_shape,
            alternate_scroll,
            max_scroll_history_lines,
            window_id,
            background_executor,
            path_style,
        )
    }

    /// A terminal whose process lives somewhere else. What the process prints
    /// is fed in with [`Terminal::feed_remote_output`], and what is typed, and
    /// every new size, leaves through `commands`.
    pub fn new_remote_backed(
        commands: UnboundedSender<RemoteTerminalCommand>,
        options: RemoteBackedOptions,
        cursor_shape: CursorShape,
        alternate_scroll: AlternateScroll,
        max_scroll_history_lines: Option<usize>,
        window_id: u64,
        background_executor: &BackgroundExecutor,
        path_style: PathStyle,
    ) -> Result<TerminalBuilder> {
        let max_scroll_history_lines = if options.task.is_some() {
            // A task's output is read after the fact, so keep all of it, as a
            // local task terminal does.
            Some(MAX_SCROLL_HISTORY_LINES)
        } else {
            max_scroll_history_lines
        };
        Self::surface(
            TerminalType::RemoteBacked { commands },
            SurfaceOptions {
                task: options.task,
                completion_tx: options.completion_tx,
                title_override: options.title_override,
                is_remote_terminal: options.local_process.is_none(),
                local_process: options.local_process,
            },
            cursor_shape,
            alternate_scroll,
            max_scroll_history_lines,
            window_id,
            background_executor,
            path_style,
        )
    }

    fn surface(
        terminal_type: TerminalType,
        options: SurfaceOptions,
        cursor_shape: CursorShape,
        alternate_scroll: AlternateScroll,
        max_scroll_history_lines: Option<usize>,
        window_id: u64,
        background_executor: &BackgroundExecutor,
        path_style: PathStyle,
    ) -> Result<TerminalBuilder> {
        let default_cursor_style = AlacCursorStyle::from(cursor_shape);
        let scrolling_history = max_scroll_history_lines
            .unwrap_or(DEFAULT_SCROLL_HISTORY_LINES)
            .min(MAX_SCROLL_HISTORY_LINES);
        let config = Config {
            scrolling_history,
            default_cursor_style,
            kitty_keyboard: true,
            ..Config::default()
        };

        let (events_tx, events_rx) = unbounded();
        let listener = ZodeListener::new(events_tx);
        let replaying = listener.replaying.clone();
        let mut term = Term::new(config.clone(), &TerminalBounds::default(), listener);

        if let AlternateScroll::Off = alternate_scroll {
            term.unset_private_mode(PrivateMode::Named(NamedPrivateMode::AlternateScroll));
        }

        let term = Arc::new(FairMutex::new(term));

        let terminal_type_is_remote = matches!(terminal_type, TerminalType::RemoteBacked { .. });
        let kept = options
            .local_process
            .as_ref()
            .and_then(|process| Some((process.pid, process.kept.as_ref()?)));
        let kept_process =
            kept.map(|(pid, kept)| Arc::new(PtyProcessInfo::reported(pid, kept.foreground)));
        let shell = kept.map_or(Shell::System, |(_, kept)| {
            Shell::Program(kept.shell_program.clone())
        });
        #[cfg(windows)]
        let shell_program = kept.map(|(_, kept)| {
            Self::resolve_path(&kept.shell_program)
                .log_err()
                .unwrap_or(kept.shell_program.clone())
        });
        let terminal = Terminal {
            kept_process,
            task: options.task,
            terminal_type,
            completion_tx: options.completion_tx,
            term,
            term_config: config,
            pre_hibernate_scroll_history: None,
            title_override: options.title_override,
            events: VecDeque::with_capacity(10),
            last_content: Default::default(),
            last_mouse: None,
            matches: Vec::new(),

            selection_head: None,
            breadcrumb_text: String::new(),
            scroll_px: px(0.),
            next_link_id: 0,
            selection_phase: SelectionPhase::Ended,
            hyperlink_regex_searches: options.local_process.as_ref().map_or_else(
                RegexSearches::default,
                |process| {
                    RegexSearches::new(
                        &process.path_hyperlink_regexes,
                        process.path_hyperlink_timeout_ms,
                    )
                },
            ),
            replaying,
            local_process: options.local_process,
            vi_mode_enabled: false,
            is_remote_terminal: options.is_remote_terminal,
            started_on_host: None,
            last_mouse_move_time: Instant::now(),
            recent_pty_output: VecDeque::new(),
            program_copy: None,
            last_mouse_release_to_program: None,
            last_scroll_sent_to_pty: None,
            last_hyperlink_search_position: None,
            mouse_down_hyperlink: None,
            #[cfg(windows)]
            shell_program,
            activation_script: Vec::new(),
            template: CopyTemplate {
                shell,
                env: HashMap::default(),
                cursor_shape,
                alternate_scroll,
                max_scroll_history_lines,
                path_hyperlink_regexes: Vec::default(),
                path_hyperlink_timeout_ms: 0,
                window_id,
            },
            child_exited: None,
            keyboard_input_sent: false,
            last_input_at: None,
            unsent_input: UnsentInput::default(),
            last_enter_at: None,
            pressed_keys: Vec::new(),
            event_loop_task: Task::ready(Ok(())),
            background_executor: background_executor.clone(),
            path_style,
            remote_tap_slot: Arc::default(),
            // `subscribe` reads the setting, and nothing is fed to this
            // terminal before then.
            images: new_terminal_images(true),
            remote_image_filter: None,
            predictive_echo: None,
            prediction_expiry: None,
            remote_parser: terminal_type_is_remote.then(RemoteParser::new),
            remote_sync_expiry: None,
            #[cfg(any(test, feature = "test-support"))]
            input_log: Vec::new(),
        };

        Ok(TerminalBuilder {
            terminal,
            events_rx,
        })
    }

    pub fn new(
        working_directory: Option<PathBuf>,
        task: Option<TaskState>,
        shell: Shell,
        mut env: HashMap<String, String>,
        cursor_shape: CursorShape,
        alternate_scroll: AlternateScroll,
        max_scroll_history_lines: Option<usize>,
        path_hyperlink_regexes: Vec<String>,
        path_hyperlink_timeout_ms: u64,
        is_remote_terminal: bool,
        window_id: u64,
        completion_tx: Option<Sender<Option<ExitStatus>>>,
        cx: &App,
        activation_script: Vec<String>,
        path_style: PathStyle,
    ) -> Task<Result<TerminalBuilder>> {
        let version = release_channel::AppVersion::global(cx);
        let background_executor = cx.background_executor().clone();
        let inline_images = inline_images_enabled(cx);
        let fut = async move {
            // Remove SHLVL so the spawned shell initializes it to 1, matching
            // the behavior of standalone terminal emulators like iTerm2/Kitty/Alacritty.
            env.remove("SHLVL");

            // If the parent environment doesn't have a locale set
            // (As is the case when launched from a .app on MacOS),
            // and the Project doesn't have a locale set, then
            // set a fallback for our child environment to use.
            if std::env::var("LANG").is_err() {
                env.entry("LANG".to_string())
                    .or_insert_with(|| "en_US.UTF-8".to_string());
            }

            insert_zed_terminal_env(&mut env, &version);

            #[derive(Default)]
            struct ShellParams {
                program: String,
                args: Option<Vec<String>>,
                title_override: Option<String>,
            }

            impl ShellParams {
                fn new(
                    program: String,
                    args: Option<Vec<String>>,
                    title_override: Option<String>,
                ) -> Self {
                    log::debug!("Using {program} as shell");
                    Self {
                        program,
                        args,
                        title_override,
                    }
                }
            }

            let shell_params = match shell.clone() {
                Shell::System => {
                    if cfg!(windows) {
                        Some(ShellParams::new(
                            util::shell::get_windows_system_shell(),
                            None,
                            None,
                        ))
                    } else {
                        None
                    }
                }
                Shell::Program(program) => Some(ShellParams::new(program, None, None)),
                Shell::WithArguments {
                    program,
                    args,
                    title_override,
                } => Some(ShellParams::new(program, Some(args), title_override)),
            };
            let terminal_title_override =
                shell_params.as_ref().and_then(|e| e.title_override.clone());

            #[cfg(windows)]
            let shell_program = shell_params.as_ref().map(|params| {
                Self::resolve_path(&params.program)
                    .log_err()
                    .unwrap_or(params.program.clone())
            });

            // Note: when remoting, this shell_kind will scrutinize `ssh` or
            // `wsl.exe` as a shell and fall back to posix or powershell based on
            // the compilation target. This is fine right now due to the restricted
            // way we use the return value, but would become incorrect if we
            // supported remoting into windows.
            let shell_kind = shell.shell_kind(cfg!(windows));

            // Not kept in the environment that copies of this terminal start
            // from: each of them asks the setting again.
            let mut spawn_env = env.clone();
            agent_image_hints::hint_spawned_program(&mut spawn_env, inline_images);

            let pty_options = {
                let alac_shell = shell_params.as_ref().map(|params| {
                    alacritty_terminal::tty::Shell::new(
                        params.program.clone(),
                        params.args.clone().unwrap_or_default(),
                    )
                });

                alacritty_terminal::tty::Options {
                    shell: alac_shell,
                    working_directory: working_directory.clone(),
                    drain_on_exit: true,
                    env: spawn_env.into_iter().collect(),
                    #[cfg(windows)]
                    escape_args: shell_kind.tty_escape_args(),
                }
            };

            let default_cursor_style = AlacCursorStyle::from(cursor_shape);
            let scrolling_history = if task.is_some() {
                // Tasks like `cargo build --all` may produce a lot of output, ergo allow maximum scrolling.
                // After the task finishes, we do not allow appending to that terminal, so small tasks output should not
                // cause excessive memory usage over time.
                MAX_SCROLL_HISTORY_LINES
            } else {
                max_scroll_history_lines
                    .unwrap_or(DEFAULT_SCROLL_HISTORY_LINES)
                    .min(MAX_SCROLL_HISTORY_LINES)
            };
            let config = Config {
                scrolling_history,
                default_cursor_style,
                kitty_keyboard: true,
                ..Config::default()
            };

            //Setup the pty...
            let pty = match tty::new(&pty_options, TerminalBounds::default().into(), window_id) {
                Ok(pty) => pty,
                Err(error) => {
                    bail!(TerminalError {
                        directory: working_directory,
                        program: shell_params.as_ref().map(|params| params.program.clone()),
                        args: shell_params.as_ref().and_then(|params| params.args.clone()),
                        title_override: terminal_title_override,
                        source: error,
                    });
                }
            };

            //Spawn a task so the Alacritty EventLoop can communicate with us
            //TODO: Remove with a bounded sender which can be dispatched on &self
            let (events_tx, events_rx) = unbounded();
            //Set up the terminal...
            let mut term = Term::new(
                config.clone(),
                &TerminalBounds::default(),
                ZodeListener::new(events_tx.clone()),
            );

            //Alacritty defaults to alternate scrolling being on, so we just need to turn it off.
            if let AlternateScroll::Off = alternate_scroll {
                term.unset_private_mode(PrivateMode::Named(NamedPrivateMode::AlternateScroll));
            }

            let term = Arc::new(FairMutex::new(term));

            let pty_info = PtyProcessInfo::new(&pty);

            //And connect them together
            let mut event_loop = EventLoop::new(
                term.clone(),
                ZodeListener::new(events_tx),
                pty,
                pty_options.drain_on_exit,
                false,
            )
            .context("failed to create event loop")?;

            // The event loop takes its tap only before it spawns, so the tap is
            // always installed and the slot behind it decides whether anything
            // is listening.
            let remote_tap_slot = Arc::new(RemoteTapSlot::default());
            event_loop.set_output_tap(Some(remote_tap_slot.output_tap()));

            let images = new_terminal_images(inline_images);
            event_loop.set_output_filter(Some(Box::new(ImageOutputFilter::new(images.clone(), {
                let pty = Notifier(event_loop.channel());
                move |reply| pty.notify(reply)
            }))));

            let pty_tx = event_loop.channel();
            let _io_thread = event_loop.spawn(); // DANGER

            let no_task = task.is_none();
            let terminal = Terminal {
                task,
                terminal_type: TerminalType::Pty {
                    pty_tx: Notifier(pty_tx),
                    info: Arc::new(pty_info),
                },
                completion_tx,
                term,
                term_config: config,
                pre_hibernate_scroll_history: None,
                title_override: terminal_title_override,
                events: VecDeque::with_capacity(10), //Should never get this high.
                last_content: Default::default(),
                last_mouse: None,
                matches: Vec::new(),

                selection_head: None,
                breadcrumb_text: String::new(),
                scroll_px: px(0.),
                next_link_id: 0,
                selection_phase: SelectionPhase::Ended,
                hyperlink_regex_searches: RegexSearches::new(
                    &path_hyperlink_regexes,
                    path_hyperlink_timeout_ms,
                ),
                replaying: Arc::default(),
                local_process: None,
                kept_process: None,
                vi_mode_enabled: false,
                is_remote_terminal,
                started_on_host: None,
                last_mouse_move_time: Instant::now(),
                recent_pty_output: VecDeque::new(),
                program_copy: None,
                last_mouse_release_to_program: None,
                last_scroll_sent_to_pty: None,
                last_hyperlink_search_position: None,
                mouse_down_hyperlink: None,
                #[cfg(windows)]
                shell_program,
                activation_script: activation_script.clone(),
                template: CopyTemplate {
                    shell,
                    env,
                    cursor_shape,
                    alternate_scroll,
                    max_scroll_history_lines,
                    path_hyperlink_regexes,
                    path_hyperlink_timeout_ms,
                    window_id,
                },
                child_exited: None,
                keyboard_input_sent: false,
                last_input_at: None,
                unsent_input: UnsentInput::default(),
                last_enter_at: None,
                pressed_keys: Vec::new(),
                event_loop_task: Task::ready(Ok(())),
                background_executor,
                path_style,
                remote_tap_slot,
                images,
                remote_image_filter: None,
                predictive_echo: None,
                prediction_expiry: None,
                remote_parser: None,
                remote_sync_expiry: None,
                #[cfg(any(test, feature = "test-support"))]
                input_log: Vec::new(),
            };

            let builder = TerminalBuilder {
                terminal,
                events_rx,
            };
            if no_task {
                builder.type_activation_script(activation_script, shell_kind);
            }
            Ok(builder)
        };
        // the thread we spawn things on has an effect on signal handling
        if !cfg!(target_os = "windows") {
            cx.spawn(async move |_| fut.await)
        } else {
            cx.background_spawn(fut)
        }
    }

    /// Types into a shell that just started what activates its environment.
    pub fn type_activation_script(&self, activation_script: Vec<String>, shell_kind: ShellKind) {
        if activation_script.is_empty() {
            return;
        }
        let terminal = &self.terminal;
        for activation_script in activation_script {
            terminal.write_to_pty(activation_script.into_bytes());
            // Simulate enter key press
            // NOTE(PowerShell): using `\r\n` will put PowerShell in a continuation mode (infamous >> character)
            // and generally mess up the rendering.
            terminal.write_to_pty(b"\x0d");
        }
        // In order to clear the screen at this point, we have two options:
        // 1. We can send a shell-specific command such as "clear" or "cls"
        // 2. We can "echo" a marker message that we will then catch when handling a Wakeup event
        //    and clear the screen using `terminal.clear()` method
        // We cannot issue a `terminal.clear()` command at this point as alacritty is evented
        // and while we have sent the activation script to the pty, it will be executed asynchronously.
        // Therefore, we somehow need to wait for the activation script to finish executing before we
        // can proceed with clearing the screen.
        terminal.write_to_pty(shell_kind.clear_screen_command().as_bytes());
        // Simulate enter key press
        terminal.write_to_pty(b"\x0d");
    }

    /// Reads what runs in a kept terminal, so that its tab has its title and
    /// its folder from the start. Blocking.
    pub fn read_kept_process(&self) {
        if let Some(process) = &self.terminal.kept_process {
            process.load();
        }
    }

    /// [`Terminal::replay_size`] before there is a terminal to show.
    pub fn replay_size(&mut self, columns: u16, rows: u16) {
        self.terminal.replay_size(columns, rows);
    }

    /// [`Terminal::replay_output`] before there is a terminal to show, so that
    /// a long history can be drawn on a background thread.
    pub fn replay_output(&mut self, bytes: &[u8]) {
        self.terminal.replaying.store(true, Ordering::Relaxed);
        // A synchronized update left open is watched once subscribed.
        self.terminal.draw_remote_output(bytes);
        self.terminal.replaying.store(false, Ordering::Relaxed);
    }

    pub fn subscribe(mut self, cx: &mut Context<Terminal>) -> Terminal {
        let open_sync = self
            .terminal
            .remote_parser
            .as_ref()
            .and_then(|parser| parser.sync_timeout().sync_timeout());
        self.terminal.watch_remote_sync(open_sync, cx);
        //Event loop
        self.terminal.event_loop_task = cx.spawn(async move |terminal, cx| {
            while let Some(event) = self.events_rx.next().await {
                terminal.update(cx, |terminal, cx| {
                    //Process the first event immediately for lowered latency
                    terminal.process_event(event, cx);
                })?;

                'outer: loop {
                    let mut events = Vec::new();

                    #[cfg(any(test, feature = "test-support"))]
                    let mut timer = cx.background_executor().simulate_random_delay().fuse();
                    #[cfg(not(any(test, feature = "test-support")))]
                    let mut timer = cx
                        .background_executor()
                        .timer(std::time::Duration::from_millis(4))
                        .fuse();

                    let mut wakeup = false;
                    loop {
                        futures::select_biased! {
                            _ = timer => break,
                            event = self.events_rx.next() => {
                                if let Some(event) = event {
                                    if matches!(event, AlacTermEvent::Wakeup) {
                                        wakeup = true;
                                    } else {
                                        events.push(event);
                                    }

                                    if events.len() > 100 {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            },
                        }
                    }

                    if events.is_empty() && !wakeup {
                        smol::future::yield_now().await;
                        break 'outer;
                    }

                    terminal.update(cx, |this, cx| {
                        if wakeup {
                            this.process_event(AlacTermEvent::Wakeup, cx);
                        }

                        for event in events {
                            this.process_event(event, cx);
                        }
                    })?;
                    smol::future::yield_now().await;
                }
            }
            anyhow::Ok(())
        });
        self.terminal.apply_settings(cx);
        cx.observe_global::<SettingsStore>(|terminal, cx| {
            terminal.apply_settings(cx);
            cx.notify();
        })
        .detach();
        cx.on_release(|terminal, cx| terminal.release_images(None, cx))
            .detach();
        self.terminal
    }

    #[cfg(windows)]
    fn resolve_path(path: &str) -> Result<String> {
        use windows::Win32::Storage::FileSystem::SearchPathW;
        use windows::core::HSTRING;

        let path = if path.starts_with(r"\\?\") || !path.contains(&['/', '\\']) {
            path.to_string()
        } else {
            r"\\?\".to_string() + path
        };

        let required_length = unsafe { SearchPathW(None, &HSTRING::from(&path), None, None, None) };
        let mut buf = vec![0u16; required_length as usize];
        let size = unsafe { SearchPathW(None, &HSTRING::from(&path), None, Some(&mut buf), None) };

        Ok(String::from_utf16(&buf[..size as usize])?)
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct IndexedCell {
    pub point: AlacPoint,
    pub cell: Cell,
}

impl Deref for IndexedCell {
    type Target = Cell;

    #[inline]
    fn deref(&self) -> &Cell {
        &self.cell
    }
}

// TODO: Un-pub
#[derive(Clone)]
pub struct TerminalContent {
    pub cells: Vec<IndexedCell>,
    pub mode: TermMode,
    pub display_offset: usize,
    pub selection_text: Option<String>,
    pub selection: Option<SelectionRange>,
    pub cursor: RenderableCursor,
    pub cursor_char: char,
    pub terminal_bounds: TerminalBounds,
    pub last_hovered_word: Option<HoveredWord>,
    pub scrolled_to_top: bool,
    pub scrolled_to_bottom: bool,
    /// What was typed and is drawn before its echo has arrived.
    pub prediction: Option<PredictionOverlay>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct HoveredWord {
    pub word: String,
    pub word_match: RangeInclusive<AlacPoint>,
    pub id: usize,
}

impl Default for TerminalContent {
    fn default() -> Self {
        TerminalContent {
            cells: Default::default(),
            mode: Default::default(),
            display_offset: Default::default(),
            selection_text: Default::default(),
            selection: Default::default(),
            cursor: RenderableCursor {
                shape: alacritty_terminal::vte::ansi::CursorShape::Block,
                point: AlacPoint::new(Line(0), Column(0)),
            },
            cursor_char: Default::default(),
            terminal_bounds: Default::default(),
            last_hovered_word: None,
            scrolled_to_top: false,
            scrolled_to_bottom: false,
            prediction: None,
        }
    }
}

#[derive(PartialEq, Eq)]
pub enum SelectionPhase {
    Selecting,
    Ended,
}

enum TerminalType {
    Pty {
        pty_tx: Notifier,
        info: Arc<PtyProcessInfo>,
    },
    DisplayOnly,
    /// The process runs on another machine; see [`TerminalBuilder::new_remote_backed`].
    RemoteBacked {
        commands: UnboundedSender<RemoteTerminalCommand>,
    },
}

type RemoteParser =
    alacritty_terminal::vte::ansi::Processor<alacritty_terminal::vte::ansi::StdSyncHandler>;

/// Whether pictures are taken out of a terminal's output and drawn. Read with
/// the setting's default where no settings are loaded, as in a test.
fn inline_images_enabled(cx: &App) -> bool {
    TerminalSettings::try_get(cx).is_none_or(|settings| settings.inline_images)
}

fn cell_metrics(bounds: &TerminalBounds) -> CellMetrics {
    CellMetrics {
        cell_width: f32::from(bounds.cell_width),
        cell_height: f32::from(bounds.line_height),
        columns: u32::try_from(bounds.num_columns()).unwrap_or(u32::MAX),
        rows: u32::try_from(bounds.num_lines()).unwrap_or(u32::MAX),
    }
}

/// The images of a terminal that has not been laid out yet. A program may
/// print one before then, and it is sized by the grid the terminal starts
/// with, as its text is.
fn new_terminal_images(enabled: bool) -> Arc<TerminalImages> {
    let images = TerminalImages::new(enabled);
    images.set_metrics(cell_metrics(&TerminalBounds::default()));
    images
}

/// What the emulator answers to "primary device attributes", and the answer
/// that also names sixel graphics.
const DEVICE_ATTRIBUTES: &str = "\x1b[?6c";
const DEVICE_ATTRIBUTES_WITH_SIXEL: &str = "\x1b[?62;4c";

/// A wait for `deadline`: the one that ends a synchronized update of a
/// remote-backed terminal, or the one that gives up on an echo. Dropping it
/// cancels the wait.
struct ExpiryTimer {
    deadline: Instant,
    _task: Task<()>,
}

/// What a remote-backed terminal asks of the process it stands in for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteTerminalCommand {
    Input(Vec<u8>),
    Resize {
        columns: u16,
        rows: u16,
    },
    /// The terminal wants the remote process gone: a task was cancelled.
    Close,
    /// The user reset a kept terminal: whoever replays its output later is to
    /// draw this too. It is not for the program.
    Reset(Vec<u8>),
}

#[derive(Default)]
pub struct RemoteBackedOptions {
    pub task: Option<TaskState>,
    pub completion_tx: Option<Sender<Option<ExitStatus>>>,
    pub title_override: Option<String>,
    /// Set when the process, though not this one's child, runs on this machine.
    pub local_process: Option<LocalProcess>,
}

/// A process on this machine that another one started and holds the pty of.
#[derive(Clone, Default)]
pub struct LocalProcess {
    pub pid: u32,
    pub working_directory: Option<PathBuf>,
    pub path_hyperlink_regexes: Vec<String>,
    pub path_hyperlink_timeout_ms: u64,
    /// Set for an ordinary terminal, whose title and folder follow what runs
    /// in it.
    pub kept: Option<KeptTerminal>,
}

/// An ordinary terminal that another process keeps running, so that it outlives
/// the app.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptTerminal {
    /// What it is found by again.
    pub id: String,
    pub shell_program: String,
    pub foreground: Option<u32>,
    /// Whether it was started for a tab that has yet to be there. Should that
    /// not come to be, nobody would ever end it.
    pub awaits_tab: bool,
}

#[derive(Default)]
struct SurfaceOptions {
    task: Option<TaskState>,
    completion_tx: Option<Sender<Option<ExitStatus>>>,
    title_override: Option<String>,
    is_remote_terminal: bool,
    local_process: Option<LocalProcess>,
}

fn is_enter(input: &[u8]) -> bool {
    matches!(input, b"\r" | b"\x1b[13u")
}

/// What was typed at the program's prompt since it was last sent or dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsentInput {
    /// This many characters, all typed at the end.
    Characters(usize),
    /// The same, where Enter need not send: it is a line break after a
    /// backslash, and takes a suggestion while a file is being named by `@`.
    Open { count: usize, until: OpenUntil },
    /// Something that is not followed here.
    Unknown {
        until: Option<OpenUntil>,
        last: LastKeys,
    },
}

/// What a draft that is not followed was last given, which tells whether Enter
/// surely sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastKeys {
    /// Keys such as an arrow: Enter may choose from a list, which can bring an
    /// earlier prompt back.
    Edits,
    /// Enter, that may have sent it or not. A turn that begins shows that it
    /// did: see [`Terminal::enter_has_sent`].
    Enter,
    /// Text alone since then, or since there was nothing. Enter sends it.
    Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenUntil {
    /// Whatever comes after the backslash.
    NextKey,
    /// The end of the word.
    Space,
}

impl Default for UnsentInput {
    fn default() -> Self {
        Self::Characters(0)
    }
}

impl UnsentInput {
    fn on_input(&mut self, input: &[u8]) {
        *self = match (input, *self) {
            // Shift-Tab, Page Up and Page Down, and being looked at or not;
            // Ctrl-O and Ctrl-T, which show more or less.
            (
                b"\x1b[Z" | b"\x1b[5~" | b"\x1b[6~" | b"\x1b[I" | b"\x1b[O" | b"\x0f" | b"\x14",
                unsent,
            ) => unsent,
            // Home and End, with nothing there to move in.
            (
                b"\x1b[H" | b"\x1b[F" | b"\x1bOH" | b"\x1bOF" | b"\x1b[1~" | b"\x1b[4~",
                Self::Characters(0),
            ) => Self::default(),
            // Dropped with Ctrl-C.
            (b"\x03" | b"\x1b[99;5u", _) => Self::default(),
            (
                input,
                Self::Characters(_)
                | Self::Unknown {
                    until: None,
                    last: LastKeys::Text,
                },
            ) if is_enter(input) => Self::default(),
            (input, Self::Open { until, .. }) if is_enter(input) => Self::entered(Some(until)),
            (input, Self::Unknown { until, .. }) if is_enter(input) => Self::entered(until),
            // Escape closes a menu and leaves a draft where it is.
            (b"\x1b" | b"\x1b[27u", unsent) => unsent,
            (b"\x7f" | b"\x08", Self::Characters(count)) => {
                Self::Characters(count.saturating_sub(1))
            }
            (b"\x7f" | b"\x08", Self::Open { count: 0 | 1, .. }) => Self::default(),
            // What is before it may be of either kind.
            (b"\x7f" | b"\x08", Self::Open { count, .. }) => Self::Open {
                count: count - 1,
                until: OpenUntil::Space,
            },
            (b"\x7f" | b"\x08", Self::Unknown { until, last }) => Self::Unknown {
                until: until.map(|_| OpenUntil::Space),
                last,
            },
            (input, unsent) => unsent.after(input),
        };
    }

    fn entered(until: Option<OpenUntil>) -> Self {
        Self::Unknown {
            // A folder that was picked is gone on with.
            until: until.filter(|until| *until == OpenUntil::Space),
            last: LastKeys::Enter,
        }
    }

    fn after(self, input: &[u8]) -> Self {
        let pasted = input
            .strip_prefix(b"\x1b[200~")
            .and_then(|input| input.strip_suffix(b"\x1b[201~"));
        let (count, before, last) = match self {
            Self::Characters(count) => (Some(count), None, LastKeys::Text),
            Self::Open { count, until } => (Some(count), Some(until), LastKeys::Text),
            Self::Unknown { until, last } => (None, until, last),
        };
        // A line feed is Shift-Enter: a new line of the draft.
        let is_text = |text: &&str| {
            pasted.is_some()
                || text
                    .chars()
                    .all(|typed| typed == '\n' || !typed.is_control())
        };
        let text = std::str::from_utf8(pasted.unwrap_or(input))
            .ok()
            .filter(is_text);
        let Some(text) = text else {
            // Such as an arrow, which can pick another of the files suggested.
            return Self::Unknown {
                until: before,
                last: LastKeys::Edits,
            };
        };
        let until = open_until(before, text);
        match (count, until) {
            (Some(count), None) if pasted.is_none() => {
                Self::Characters(count + text.chars().count())
            }
            (Some(count), Some(until)) if pasted.is_none() => Self::Open {
                count: count + text.chars().count(),
                until,
            },
            // What is pasted may be shown as one thing, and deleted as one.
            _ => Self::Unknown {
                until,
                last: match last {
                    LastKeys::Enter => LastKeys::Text,
                    last => last,
                },
            },
        }
    }
}

/// Whether Enter need not send once `text` is typed, `before` having been so.
fn open_until(before: Option<OpenUntil>, text: &str) -> Option<OpenUntil> {
    let word = text.rsplit(char::is_whitespace).next().unwrap_or(text);
    let goes_on = word.len() == text.len();
    if text.ends_with('\\') {
        Some(OpenUntil::NextKey)
    } else if word.contains('@') || (before == Some(OpenUntil::Space) && goes_on) {
        Some(OpenUntil::Space)
    } else {
        None
    }
}

#[cfg(test)]
mod unsent_input_tests {
    use super::UnsentInput;

    fn after(keys: &[&str]) -> UnsentInput {
        let mut unsent = UnsentInput::default();
        for key in keys {
            unsent.on_input(key.as_bytes());
        }
        unsent
    }

    #[test]
    fn a_draft_stays_until_it_is_sent_or_deleted() {
        let none = UnsentInput::default();
        assert_eq!(after(&[]), none);
        assert_eq!(after(&["h", "\u{1ec7}", "\r"]), none);
        assert_eq!(after(&["h", "i", "\u{7f}", "\u{7f}"]), none);
        assert_eq!(after(&["h", "\u{3}"]), none);
        assert_eq!(after(&["\u{1b}"]), none);
        assert_eq!(after(&["\u{1b}[Z", "\u{1b}[5~"]), none);
        assert_eq!(after(&["\u{f}", "\u{14}", "\u{1b}[H", "\u{1b}[F"]), none);
        assert_eq!(after(&["a@b.c is ok", "\r"]), none);
        assert_eq!(after(&["see @src ", "now", "\r"]), none);
        assert_eq!(after(&["\\", "n", "\r"]), none);
        assert_eq!(after(&["@", "\u{7f}", "\r"]), none);
        // A choice made from a list, and then a prompt.
        assert_eq!(after(&["\u{1b}[B", "\r", "go on", "\r"]), none);
        assert_eq!(after(&["\u{1b}[200~some text\u{1b}[201~", "\r"]), none);
        assert_eq!(after(&["see @s", "\r", " now", "\r"]), none);
        for draft in [
            &["a", "\n"][..],
            // A line break, and a suggestion taken.
            &["a", "\\", "\r"],
            &["see ", "@", "s", "r", "\r"],
            &["see @src", "\r"],
            // And a second one.
            &["see @s", "\r", " and @t", "\r"],
            &["a\\", "\r", "b\\", "\r"],
            &["\u{1b}[200~a\nb\u{1b}[201~", "\\", "\r"],
            &["see @s", "\u{1b}[B", "\r"],
            // A folder picked, and a file in it.
            &["see @s", "\r", "ma", "\r"],
            // Goes back to an earlier prompt, which is there to be edited.
            &["\u{1b}", "\u{1b}", "\u{1b}[A", "\r", "\r"],
            &["a", "\u{1b}[H"],
            &["a", "\u{1b}"],
            &["ab", "\u{7f}"],
            // The cursor moved, so a Backspace need not delete anything.
            &["a", "\u{1b}[D", "\u{7f}"],
            // Recalls the last prompt.
            &["\u{1b}[A"],
        ] {
            assert_ne!(after(draft), none, "{draft:?}");
        }
    }
}

pub struct Terminal {
    terminal_type: TerminalType,
    completion_tx: Option<Sender<Option<ExitStatus>>>,
    term: Arc<FairMutex<Term<ZodeListener>>>,
    term_config: Config,
    /// FR3/FR6 (Phase 5 of multi-project-window-switching): this
    /// terminal's `term_config.scrolling_history` value from before
    /// `limit_scroll_history` last shrank it, or `None` if it was never
    /// shrunk (the common case). Lets `restore_scroll_history_limit`
    /// return each terminal to its own real cap on wake -- an interactive
    /// terminal's user-configured limit and a task terminal's
    /// `MAX_SCROLL_HISTORY_LINES` are different values, so there is no
    /// single "the default" to restore to without remembering this.
    pre_hibernate_scroll_history: Option<usize>,
    events: VecDeque<InternalEvent>,
    /// This is only used for mouse mode cell change detection
    last_mouse: Option<(AlacPoint, AlacDirection)>,
    pub matches: Vec<RangeInclusive<AlacPoint>>,
    pub last_content: TerminalContent,
    pub selection_head: Option<AlacPoint>,

    pub breadcrumb_text: String,
    title_override: Option<String>,
    scroll_px: Pixels,
    next_link_id: usize,
    selection_phase: SelectionPhase,
    hyperlink_regex_searches: RegexSearches,
    task: Option<TaskState>,
    vi_mode_enabled: bool,
    is_remote_terminal: bool,
    /// `None` unless Zode started this on a remote host; then the folder it was
    /// started in, when one was named.
    started_on_host: Option<Option<PathBuf>>,
    local_process: Option<LocalProcess>,
    /// What runs in a terminal that [`LocalProcess::kept`] is set for.
    kept_process: Option<Arc<PtyProcessInfo>>,
    /// Shared with the emulator's listener; see [`Terminal::replay_output`].
    replaying: Arc<AtomicBool>,
    last_mouse_move_time: Instant,
    /// When the pty last handed us output, most recent last.
    ///
    /// A rate and not a timestamp, because a single write proves nothing: a
    /// TUI sitting at its prompt still repaints -- a cursor, a hint line -- and
    /// one write says "alive", not "working". Only the rate tells a program
    /// producing a response from one waiting for input.
    ///
    /// Only real pty output lands here. The internal wakeups this file emits
    /// for a resize, a clear or a scroll are our own redraws, and counting them
    /// would make an idle terminal look busy every time its pane moved.
    ///
    /// Capped at [`PTY_OUTPUT_HISTORY`], so a fast writer costs a fixed
    /// sixteen timestamps rather than one per write.
    ///
    /// Stamped from `background_executor.now()`, not `Instant::now()`, so this
    /// reads the same clock the scheduler runs on. Production behaviour is
    /// unchanged -- the real scheduler's `now()` is `Instant::now()` -- but a
    /// test can move the executor's clock without moving the wall clock, so
    /// the write-rate window can actually be proven to expire.
    recent_pty_output: VecDeque<Instant>,
    /// The program's last clipboard copy and when it arrived, on the
    /// executor's clock. Cleared by the user's next input.
    program_copy: Option<(ProgramCopy, Instant)>,
    /// When the user last released a mouse button over a program that reads
    /// the mouse, on the executor's clock. A copy right after it is the
    /// user's own selection, made on the program's screen.
    last_mouse_release_to_program: Option<Instant>,
    /// When a scroll was last forwarded to the pty. See [`SCROLL_REPAINT_WINDOW`].
    last_scroll_sent_to_pty: Option<Instant>,
    last_hyperlink_search_position: Option<Point<Pixels>>,
    mouse_down_hyperlink: Option<(String, bool, Match)>,
    #[cfg(windows)]
    shell_program: Option<String>,
    template: CopyTemplate,
    activation_script: Vec<String>,
    child_exited: Option<ExitStatus>,
    keyboard_input_sent: bool,
    last_input_at: Option<Instant>,
    unsent_input: UnsentInput,
    last_enter_at: Option<Instant>,
    /// Keys down whose release the program asked to hear of.
    pressed_keys: Vec<String>,
    event_loop_task: Task<Result<(), anyhow::Error>>,
    background_executor: BackgroundExecutor,
    path_style: PathStyle,
    /// Keeps an escape sequence or a character that straddles two chunks of
    /// remote output whole. Only a remote-backed terminal has one.
    remote_parser: Option<RemoteParser>,
    /// Ends a synchronized update the remote program never closed.
    remote_sync_expiry: Option<ExpiryTimer>,
    /// Where the pty reader thread hands raw output to whoever mirrors this
    /// terminal. Empty until [`Terminal::attach_remote_tap`] fills it.
    remote_tap_slot: Arc<RemoteTapSlot>,
    /// The pictures programs have printed, shared with whoever parses the
    /// output: the pty reader thread, or `remote_image_filter`.
    images: Arc<TerminalImages>,
    /// Takes the pictures out of output that is parsed on this thread. A
    /// terminal with a pty has its filter on the thread that reads the pty.
    remote_image_filter: Option<ImageOutputFilter>,
    /// Draws what is typed before its echo arrives. There only while the
    /// setting asks for it.
    predictive_echo: Option<PredictiveEcho>,
    prediction_expiry: Option<ExpiryTimer>,
    #[cfg(any(test, feature = "test-support"))]
    input_log: Vec<Vec<u8>>,
}

struct CopyTemplate {
    shell: Shell,
    env: HashMap<String, String>,
    cursor_shape: CursorShape,
    alternate_scroll: AlternateScroll,
    max_scroll_history_lines: Option<usize>,
    path_hyperlink_regexes: Vec<String>,
    path_hyperlink_timeout_ms: u64,
    window_id: u64,
}

#[derive(Debug)]
pub struct TaskState {
    pub status: TaskStatus,
    pub completion_rx: Receiver<Option<ExitStatus>>,
    pub spawned_task: SpawnInTerminal,
}

/// A status of the current terminal tab's task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    /// The task had been started, but got cancelled or somehow otherwise it did not
    /// report its exit code before the terminal event loop was shut down.
    Unknown,
    /// The task is started and running currently.
    Running,
    /// After the start, the task stopped running and reported its error code back.
    Completed { success: bool },
}

impl TaskStatus {
    fn register_terminal_exit(&mut self) {
        if self == &Self::Running {
            *self = Self::Unknown;
        }
    }

    fn register_task_exit(&mut self, error_code: i32) {
        *self = TaskStatus::Completed {
            success: error_code == 0,
        };
    }
}

const FIND_HYPERLINK_THROTTLE_PX: Pixels = px(5.0);

impl Terminal {
    fn process_event(&mut self, event: AlacTermEvent, cx: &mut Context<Self>) {
        match event {
            AlacTermEvent::Title(title) => {
                // ignore default shell program title change as windows always sends those events
                // and it would end up showing the shell executable path in breadcrumbs
                #[cfg(windows)]
                {
                    if self
                        .shell_program
                        .as_ref()
                        .map(|e| *e == title)
                        .unwrap_or(false)
                    {
                        return;
                    }
                }

                self.breadcrumb_text = title;
                cx.emit(Event::BreadcrumbsChanged);
            }
            AlacTermEvent::ResetTitle => {
                self.breadcrumb_text = String::new();
                cx.emit(Event::BreadcrumbsChanged);
            }
            AlacTermEvent::ClipboardStore(_, data) => {
                cx.write_to_clipboard(ClipboardItem::new_string(data.clone()));
                self.program_copy = Some((ProgramCopy::new(data), self.background_executor.now()));
            }
            AlacTermEvent::ClipboardLoad(_, format) => {
                self.write_to_pty(
                    match &cx.read_from_clipboard().and_then(|item| item.text()) {
                        // The terminal only supports pasting strings, not images.
                        Some(text) => format(text),
                        _ => format(""),
                    }
                    .into_bytes(),
                )
            }
            AlacTermEvent::PtyWrite(out) => {
                // The emulator answers "what are you" as a VT102. A program
                // looks in that answer for sixel before it prints a picture.
                let out = if out == DEVICE_ATTRIBUTES && self.images.is_enabled() {
                    DEVICE_ATTRIBUTES_WITH_SIXEL.to_string()
                } else {
                    out
                };
                self.write_to_pty(out.into_bytes())
            }
            AlacTermEvent::TextAreaSizeRequest(format) => {
                self.write_to_pty(format(self.last_content.terminal_bounds.into()).into_bytes())
            }
            AlacTermEvent::CursorBlinkingChange => {
                let terminal = self.term.lock();
                let blinking = terminal.cursor_style().blinking;
                cx.emit(Event::BlinkChanged(blinking));
            }
            AlacTermEvent::Bell => {
                cx.emit(Event::Bell);
            }
            AlacTermEvent::Exit => self.register_task_finished(Some(9), cx),
            AlacTermEvent::MouseCursorDirty => {
                //NOOP, Handled in render
            }
            AlacTermEvent::Wakeup => {
                self.record_pty_output();
                cx.emit(Event::Wakeup);

                if let TerminalType::Pty { info, .. } = &self.terminal_type {
                    info.emit_title_changed_if_changed(cx);
                }
            }
            AlacTermEvent::ColorRequest(index, format) => {
                // It's important that the color request is processed here to retain relative order
                // with other PTY writes. Otherwise applications might witness out-of-order
                // responses to requests. For example: An application sending `OSC 11 ; ? ST`
                // (color request) followed by `CSI c` (request device attributes) would receive
                // the response to `CSI c` first.
                // Instead of locking, we could store the colors in `self.last_content`. But then
                // we might respond with out of date value if a "set color" sequence is immediately
                // followed by a color request sequence.
                let color = self.term.lock().colors()[index]
                    .unwrap_or_else(|| to_alac_rgb(get_color_at_index(index, &terminal_theme(cx))));
                self.write_to_pty(format(color).into_bytes());
            }
            AlacTermEvent::ChildExit(raw_status) => {
                self.register_task_finished(Some(raw_status), cx);
            }
        }
    }

    pub fn selection_started(&self) -> bool {
        self.selection_phase == SelectionPhase::Selecting
    }

    fn process_terminal_event(
        &mut self,
        event: &InternalEvent,
        term: &mut Term<ZodeListener>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            &InternalEvent::Resize(mut new_bounds) => {
                trace!("Resizing: new_bounds={new_bounds:?}");
                new_bounds.bounds.size.height =
                    cmp::max(new_bounds.line_height, new_bounds.height());
                new_bounds.bounds.size.width = cmp::max(new_bounds.cell_width, new_bounds.width());

                self.last_content.terminal_bounds = new_bounds;
                self.images.set_metrics(cell_metrics(&new_bounds));

                match &self.terminal_type {
                    TerminalType::Pty { pty_tx, .. } => {
                        pty_tx.0.send(Msg::Resize(new_bounds.into())).ok();
                    }
                    TerminalType::RemoteBacked { commands } => {
                        self.send_remote_command(
                            commands,
                            RemoteTerminalCommand::Resize {
                                columns: u16::try_from(new_bounds.num_columns())
                                    .unwrap_or(u16::MAX),
                                rows: u16::try_from(new_bounds.num_lines()).unwrap_or(u16::MAX),
                            },
                        );
                    }
                    TerminalType::DisplayOnly => {}
                }

                let size_before = (term.columns(), term.screen_lines());
                term.resize(new_bounds);
                // If there are matches we need to emit a wake up event to
                // invalidate the matches and recalculate their locations
                // in the new terminal layout
                //
                // A mirror of this terminal learns of a new size from the same
                // event, and has no output to learn it from while the program
                // is idle.
                let resized = (term.columns(), term.screen_lines()) != size_before;
                if !self.matches.is_empty() || (resized && self.remote_tap_slot.is_installed()) {
                    cx.emit(Event::Wakeup);
                }
            }
            InternalEvent::Clear => {
                trace!("Clearing");
                // Clear back buffer
                term.clear_screen(ClearMode::Saved);

                let cursor = term.grid().cursor.point;

                // Clear the lines above
                term.grid_mut().reset_region(..cursor.line);

                // Copy the current line up
                let line = term.grid()[cursor.line][..Column(term.grid().columns())]
                    .iter()
                    .cloned()
                    .enumerate()
                    .collect::<Vec<(usize, Cell)>>();

                for (i, cell) in line {
                    term.grid_mut()[Line(0)][Column(i)] = cell;
                }

                // Reset the cursor
                term.grid_mut().cursor.point =
                    AlacPoint::new(Line(0), term.grid_mut().cursor.point.column);
                let new_cursor = term.grid().cursor.point;

                // Clear the lines below the new cursor
                if (new_cursor.line.0 as usize) < term.screen_lines() - 1 {
                    term.grid_mut().reset_region((new_cursor.line + 1)..);
                }

                cx.emit(Event::Wakeup);
            }
            InternalEvent::Scroll(scroll) => {
                trace!("Scrolling: scroll={scroll:?}");
                term.scroll_display(*scroll);
                self.refresh_hovered_word(window);

                if self.vi_mode_enabled {
                    match *scroll {
                        AlacScroll::Delta(delta) => {
                            term.vi_mode_cursor = term.vi_mode_cursor.scroll(term, delta);
                        }
                        AlacScroll::PageUp => {
                            let lines = term.screen_lines() as i32;
                            term.vi_mode_cursor = term.vi_mode_cursor.scroll(term, lines);
                        }
                        AlacScroll::PageDown => {
                            let lines = -(term.screen_lines() as i32);
                            term.vi_mode_cursor = term.vi_mode_cursor.scroll(term, lines);
                        }
                        AlacScroll::Top => {
                            let point = AlacPoint::new(term.topmost_line(), Column(0));
                            term.vi_mode_cursor = ViModeCursor::new(point);
                        }
                        AlacScroll::Bottom => {
                            let point = AlacPoint::new(term.bottommost_line(), Column(0));
                            term.vi_mode_cursor = ViModeCursor::new(point);
                        }
                    }
                    if let Some(mut selection) = term.selection.take() {
                        let point = term.vi_mode_cursor.point;
                        selection.update(point, AlacDirection::Right);
                        term.selection = Some(selection);

                        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                        if let Some(selection_text) = term.selection_to_string() {
                            cx.write_to_primary(ClipboardItem::new_string(selection_text));
                        }

                        self.selection_head = Some(point);
                        cx.emit(Event::SelectionsChanged)
                    }
                }
            }
            InternalEvent::SetSelection(selection) => {
                trace!("Setting selection: selection={selection:?}");
                term.selection = selection.as_ref().map(|(sel, _)| sel.clone());

                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                if let Some(selection_text) = term.selection_to_string() {
                    cx.write_to_primary(ClipboardItem::new_string(selection_text));
                }

                if let Some((_, head)) = selection {
                    self.selection_head = Some(*head);
                }
                cx.emit(Event::SelectionsChanged)
            }
            InternalEvent::UpdateSelection(position) => {
                trace!("Updating selection: position={position:?}");
                if let Some(mut selection) = term.selection.take() {
                    let (point, side) = grid_point_and_side(
                        *position,
                        self.last_content.terminal_bounds,
                        term.grid().display_offset(),
                    );

                    selection.update(point, side);
                    term.selection = Some(selection);

                    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                    if let Some(selection_text) = term.selection_to_string() {
                        cx.write_to_primary(ClipboardItem::new_string(selection_text));
                    }

                    self.selection_head = Some(point);
                    cx.emit(Event::SelectionsChanged)
                }
            }

            InternalEvent::Copy(keep_selection) => {
                trace!("Copying selection: keep_selection={keep_selection:?}");
                if let Some(txt) = term.selection_to_string() {
                    cx.write_to_clipboard(ClipboardItem::new_string(txt));
                    if !keep_selection.unwrap_or_else(|| {
                        let settings = TerminalSettings::get_global(cx);
                        settings.keep_selection_on_copy
                    }) {
                        self.events.push_back(InternalEvent::SetSelection(None));
                    }
                }
            }
            InternalEvent::ScrollToAlacPoint(point) => {
                trace!("Scrolling to point: point={point:?}");
                term.scroll_to_point(*point);
                self.refresh_hovered_word(window);
            }
            InternalEvent::MoveViCursorToAlacPoint(point) => {
                trace!("Move vi cursor to point: point={point:?}");
                term.vi_goto_point(*point);
                self.refresh_hovered_word(window);
            }
            InternalEvent::ToggleViMode => {
                trace!("Toggling vi mode");
                self.vi_mode_enabled = !self.vi_mode_enabled;
                term.toggle_vi_mode();
            }
            InternalEvent::ViMotion(motion) => {
                trace!("Performing vi motion: motion={motion:?}");
                term.vi_motion(*motion);
            }
            InternalEvent::FindHyperlink(position, open) => {
                trace!("Finding hyperlink at position: position={position:?}, open={open:?}");

                let point = grid_point(
                    *position,
                    self.last_content.terminal_bounds,
                    term.grid().display_offset(),
                )
                .grid_clamp(term, Boundary::Grid);

                match terminal_hyperlinks::find_from_grid_point(
                    term,
                    point,
                    &mut self.hyperlink_regex_searches,
                    self.path_style,
                ) {
                    Some(hyperlink) => {
                        self.process_hyperlink(hyperlink, *open, cx);
                    }
                    None => {
                        self.last_content.last_hovered_word = None;
                        cx.emit(Event::NewNavigationTarget(None));
                    }
                }
            }
            InternalEvent::ProcessHyperlink(hyperlink, open) => {
                self.process_hyperlink(hyperlink.clone(), *open, cx);
            }
            InternalEvent::OpenHyperlinkTarget(uri) => {
                cx.emit(Event::Open(MaybeNavigationTarget::Url(uri.clone())));
            }
        }
    }

    fn process_hyperlink(
        &mut self,
        hyperlink: (String, bool, Match),
        open: bool,
        cx: &mut Context<Self>,
    ) {
        let (maybe_url_or_path, is_url, url_match) = hyperlink;
        let prev_hovered_word = self.last_content.last_hovered_word.take();

        let target = if is_url {
            if let Some(path) = maybe_url_or_path.strip_prefix("file://") {
                let decoded_path = urlencoding::decode(path)
                    .map(|decoded| decoded.into_owned())
                    .unwrap_or(path.to_owned());

                MaybeNavigationTarget::PathLike(PathLikeTarget {
                    maybe_path: decoded_path,
                    terminal_dir: self.working_directory(),
                })
            } else {
                MaybeNavigationTarget::Url(maybe_url_or_path.clone())
            }
        } else {
            MaybeNavigationTarget::PathLike(PathLikeTarget {
                maybe_path: maybe_url_or_path.clone(),
                terminal_dir: self.working_directory(),
            })
        };

        if open {
            cx.emit(Event::Open(target));
        } else {
            self.update_selected_word(prev_hovered_word, url_match, maybe_url_or_path, target, cx);
        }
    }

    fn update_selected_word(
        &mut self,
        prev_word: Option<HoveredWord>,
        word_match: RangeInclusive<AlacPoint>,
        word: String,
        navigation_target: MaybeNavigationTarget,
        cx: &mut Context<Self>,
    ) {
        if let Some(prev_word) = prev_word
            && prev_word.word == word
            && prev_word.word_match == word_match
        {
            self.last_content.last_hovered_word = Some(HoveredWord {
                word,
                word_match,
                id: prev_word.id,
            });
            return;
        }

        self.last_content.last_hovered_word = Some(HoveredWord {
            word,
            word_match,
            id: self.next_link_id(),
        });
        cx.emit(Event::NewNavigationTarget(Some(navigation_target)));
        cx.notify()
    }

    fn next_link_id(&mut self) -> usize {
        let res = self.next_link_id;
        self.next_link_id = self.next_link_id.wrapping_add(1);
        res
    }

    pub fn last_content(&self) -> &TerminalContent {
        &self.last_content
    }

    pub fn set_cursor_shape(&mut self, cursor_shape: CursorShape) {
        self.term_config.default_cursor_style = cursor_shape.into();
        self.term.lock().set_options(self.term_config.clone());
    }

    /// FR3/FR5 (Phase 5 of multi-project-window-switching): shrinks this
    /// terminal's scrollback to `lines`, freeing the dropped rows'
    /// allocations immediately (`Term::set_options` -> `Grid::update_history`
    /// -> `Storage::shrink_lines`/`truncate` -- confirmed by reading the
    /// vendored alacritty fork, and empirically in
    /// `test_scrollback_grid_memory_measurement`). This is real,
    /// irrecoverable data loss for the user's scrollback -- see
    /// `workspace.multi_project.background_scroll_history_lines`'s own doc
    /// comment for why the caller must gate this behind that setting
    /// rather than ever calling it unconditionally.
    ///
    /// No-op if already shrunk: hibernate can be requested more than once
    /// for the same reason every other resource-hibernation path in this
    /// plan treats a repeat call as a no-op, and re-shrinking from an
    /// already-shrunk value would overwrite the *real* original with the
    /// already-reduced one, corrupting what `restore_scroll_history_limit`
    /// would restore to.
    pub fn limit_scroll_history(&mut self, lines: usize) {
        if self.pre_hibernate_scroll_history.is_some() {
            return;
        }
        self.pre_hibernate_scroll_history = Some(self.term_config.scrolling_history);
        self.term_config.scrolling_history = lines;
        self.term.lock().set_options(self.term_config.clone());
    }

    /// Undoes `limit_scroll_history`, restoring this terminal's own
    /// original cap (an interactive terminal's user-configured limit and
    /// a task terminal's `MAX_SCROLL_HISTORY_LINES` are different values
    /// -- there is no single shared "default" to restore to). Does **not**
    /// recover the scrollback lines `limit_scroll_history` already
    /// dropped; only lifts the cap so future output isn't artificially
    /// limited to the shrunk value. No-op if this terminal was never
    /// shrunk (e.g. it was created after wake, or the setting was off
    /// when this project last hibernated).
    pub fn restore_scroll_history_limit(&mut self) {
        let Some(original) = self.pre_hibernate_scroll_history.take() else {
            return;
        };
        self.term_config.scrolling_history = original;
        self.term.lock().set_options(self.term_config.clone());
    }

    pub fn write_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        // Inject bytes directly into the terminal emulator and refresh the UI.
        // This bypasses the PTY/event loop for display-only terminals.
        //
        // We first convert LF to CRLF, to get the expected line wrapping in Alacritty.
        // When output comes from piped commands (not a PTY) such as codex-acp, and that
        // output only contains LF (\n) without a CR (\r) after it, such as the output
        // of the `ls` command when running outside a PTY, Alacritty moves the cursor
        // cursor down a line but does not move it back to the initial column. This makes
        // the rendered output look ridiculous. To prevent this, we insert a CR (\r) before
        // each LF that didn't already have one. (Alacritty doesn't have a setting for this.)
        let mut converted = Vec::with_capacity(bytes.len());
        let mut prev_byte = 0u8;
        for &byte in bytes {
            if byte == b'\n' && prev_byte != b'\r' {
                converted.push(b'\r');
            }
            converted.push(byte);
            prev_byte = byte;
        }

        // Images are decoded here, before the terminal is locked.
        let text = self.filter_images(&converted);
        let mut processor = alacritty_terminal::vte::ansi::Processor::<
            alacritty_terminal::vte::ansi::StdSyncHandler,
        >::new();
        {
            let mut term = self.term.lock();
            processor.advance(&mut *term, &text);
            if let Some(filter) = self.remote_image_filter.as_mut() {
                filter.parsed(&mut *term, processor.sync_bytes_count());
            }
        }
        cx.emit(Event::Wakeup);
    }

    pub fn total_lines(&self) -> usize {
        self.term.lock_unfair().total_lines()
    }

    pub fn viewport_lines(&self) -> usize {
        self.term.lock_unfair().screen_lines()
    }

    //To test:
    //- Activate match on terminal (scrolling and selection)
    //- Editor search snapping behavior

    pub fn activate_match(&mut self, index: usize) {
        if let Some(search_match) = self.matches.get(index).cloned() {
            self.set_selection(Some((make_selection(&search_match), *search_match.end())));
            if self.vi_mode_enabled {
                self.events
                    .push_back(InternalEvent::MoveViCursorToAlacPoint(*search_match.end()));
            } else {
                self.events
                    .push_back(InternalEvent::ScrollToAlacPoint(*search_match.start()));
            }
        }
    }

    pub fn select_matches(&mut self, matches: &[RangeInclusive<AlacPoint>]) {
        let matches_to_select = self
            .matches
            .iter()
            .filter(|self_match| matches.contains(self_match))
            .cloned()
            .collect::<Vec<_>>();
        for match_to_select in matches_to_select {
            self.set_selection(Some((
                make_selection(&match_to_select),
                *match_to_select.end(),
            )));
        }
    }

    pub fn select_all(&mut self) {
        let term = self.term.lock();
        let start = AlacPoint::new(term.topmost_line(), Column(0));
        let end = AlacPoint::new(term.bottommost_line(), term.last_column());
        drop(term);
        self.set_selection(Some((make_selection(&(start..=end)), end)));
    }

    fn set_selection(&mut self, selection: Option<(Selection, AlacPoint)>) {
        self.events
            .push_back(InternalEvent::SetSelection(selection));
    }

    pub fn copy(&mut self, keep_selection: Option<bool>) {
        self.events.push_back(InternalEvent::Copy(keep_selection));
    }

    pub fn clear(&mut self) {
        self.events.push_back(InternalEvent::Clear)
    }

    pub fn scroll_line_up(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Delta(1)));
    }

    pub fn scroll_up_by(&mut self, lines: usize) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Delta(lines as i32)));
    }

    pub fn scroll_line_down(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Delta(-1)));
    }

    pub fn scroll_down_by(&mut self, lines: usize) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Delta(-(lines as i32))));
    }

    pub fn scroll_page_up(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::PageUp));
    }

    pub fn scroll_page_down(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::PageDown));
    }

    pub fn scroll_to_top(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Top));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Bottom));
    }

    pub fn scrolled_to_top(&self) -> bool {
        self.last_content.scrolled_to_top
    }

    pub fn scrolled_to_bottom(&self) -> bool {
        self.last_content.scrolled_to_bottom
    }

    ///Resize the terminal and the PTY.
    pub fn set_size(&mut self, new_bounds: TerminalBounds) {
        if self.last_content.terminal_bounds != new_bounds {
            self.events.push_back(InternalEvent::Resize(new_bounds))
        }
    }

    /// Write the Input payload to the PTY, if applicable.
    /// (This is a no-op for display-only terminals.)
    fn write_to_pty(&self, input: impl Into<Cow<'static, [u8]>>) {
        match &self.terminal_type {
            TerminalType::Pty { pty_tx, .. } => {
                let input = input.into();
                if log::log_enabled!(log::Level::Debug) {
                    if let Ok(str) = str::from_utf8(&input) {
                        log::debug!("Writing to PTY: {:?}", str);
                    } else {
                        log::debug!("Writing to PTY: {:?}", input);
                    }
                }
                pty_tx.notify(input);
            }
            TerminalType::RemoteBacked { commands } => {
                self.send_remote_command(
                    commands,
                    RemoteTerminalCommand::Input(input.into().into_owned()),
                );
            }
            TerminalType::DisplayOnly => {}
        }
    }

    fn send_remote_command(
        &self,
        commands: &UnboundedSender<RemoteTerminalCommand>,
        command: RemoteTerminalCommand,
    ) {
        // A closed channel means the remote process is already gone, and
        // there is nobody left to tell.
        if commands.unbounded_send(command).is_err() {
            log::debug!("the remote terminal is gone; dropping what was sent to it");
        }
    }

    /// Draws what a remote process printed. The bytes go in exactly as they
    /// arrived: unlike [`Self::write_output`] no carriage return is added,
    /// because they already come from a real pty that does its own.
    ///
    /// Chunks may end anywhere, even inside an escape sequence or a
    /// multi-byte character: the parser carries its state to the next call.
    /// A snapshot that starts with a full reset is fed the same way.
    pub fn feed_remote_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let sync_deadline = self.draw_remote_output(bytes);
        self.watch_remote_sync(sync_deadline, cx);
        self.record_pty_output();
        cx.emit(Event::Wakeup);
        if let Some(process) = &self.kept_process {
            process.emit_title_changed_if_changed(cx);
        }
    }

    /// Parses `bytes` into the grid; returns when a synchronized update they
    /// left open is to be given up.
    fn draw_remote_output(&mut self, bytes: &[u8]) -> Option<Instant> {
        // Images are decoded here, before the terminal is locked.
        let text = self.filter_images(bytes);
        let parser = self.remote_parser.get_or_insert_with(RemoteParser::new);
        let mut term = self.term.lock();
        if self.local_process.is_some() {
            self.remote_tap_slot.observe(bytes);
        }
        parser.advance(&mut *term, &text);
        if let Some(filter) = self.remote_image_filter.as_mut() {
            filter.parsed(&mut *term, parser.sync_bytes_count());
        }
        parser.sync_timeout().sync_timeout()
    }

    /// What the parser is to be handed in place of `bytes`. Once it has been,
    /// `remote_image_filter` is to be told.
    fn filter_images(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.remote_image_filter.is_none() {
            self.remote_image_filter = Some(ImageOutputFilter::new(
                self.images.clone(),
                self.image_reply_to_remote(),
            ));
        }
        let mut text = Vec::with_capacity(bytes.len());
        if let Some(filter) = self.remote_image_filter.as_mut() {
            filter.filter(bytes, &mut text);
        }
        text
    }

    /// Draws output from before this terminal was there, without acting on it:
    /// an answer to a question asked then would be typed at the program now.
    pub fn replay_output(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        self.replaying.store(true, Ordering::Relaxed);
        self.feed_remote_output(bytes, cx);
        self.replaying.store(false, Ordering::Relaxed);
        self.recent_pty_output.clear();
    }

    /// Has what is replayed next wrapped as it was on a screen of this size.
    /// The process already has it, or had, so it is not told.
    pub fn replay_size(&mut self, columns: u16, rows: u16) {
        let mut bounds = TerminalBounds::default();
        bounds.bounds.size.width = bounds.cell_width * f32::from(columns.max(1));
        bounds.bounds.size.height = bounds.line_height * f32::from(rows.max(1));
        self.last_content.terminal_bounds = bounds;
        self.images.set_metrics(cell_metrics(&bounds));
        self.term.lock().resize(bounds);
    }

    /// The id this terminal is kept running under, when it outlives the app.
    pub fn kept_id(&self) -> Option<&str> {
        let kept = self.local_process.as_ref()?.kept.as_ref()?;
        Some(&kept.id)
    }

    pub fn has_tab(&mut self) {
        if let Some(process) = &mut self.local_process
            && let Some(kept) = &mut process.kept
        {
            kept.awaits_tab = false;
        }
    }

    /// Ends a kept terminal's process, which dropping the terminal does not.
    pub fn end_kept(&self) {
        if self.kept_id().is_some()
            && let TerminalType::RemoteBacked { commands } = &self.terminal_type
        {
            self.send_remote_command(commands, RemoteTerminalCommand::Close);
        }
    }

    /// Takes over a shell that ran before this terminal was there. Its end is
    /// the user's doing whatever its exit code, and not a failure to start.
    pub fn continue_kept(&mut self) {
        self.keyboard_input_sent = true;
    }

    pub fn kept_foreground_changed(&mut self, pid: u32, cx: &mut Context<Self>) {
        if let Some(process) = &self.kept_process {
            process.report(pid, cx);
        }
    }

    /// Prints a line of Zode's own, which no process wrote.
    pub fn say(&mut self, line: &str, cx: &mut Context<Self>) {
        let start = if self.term.lock().grid().cursor.point.column.0 > 0 {
            "\n"
        } else {
            ""
        };
        self.write_output(format!("{start}\x1b[2m[{line}]\x1b[0m\n").as_bytes(), cx);
    }

    /// While a synchronized update is open the parser holds every byte back
    /// until the update is closed. A local terminal's event loop ends it after
    /// a timeout, so a program that dies inside one cannot freeze the screen;
    /// a remote-backed terminal has no event loop, and this timer stands in.
    fn watch_remote_sync(&mut self, deadline: Option<Instant>, cx: &mut Context<Self>) {
        let Some(deadline) = deadline else {
            self.remote_sync_expiry = None;
            return;
        };
        if self
            .remote_sync_expiry
            .as_ref()
            .is_some_and(|expiry| expiry.deadline == deadline)
        {
            return;
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        self.remote_sync_expiry = Some(ExpiryTimer {
            deadline,
            _task: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| this.end_remote_sync(cx))
                    .log_err();
            }),
        });
    }

    fn end_remote_sync(&mut self, cx: &mut Context<Self>) {
        self.remote_sync_expiry = None;
        let Some(parser) = self.remote_parser.as_mut() else {
            return;
        };
        {
            let mut term = self.term.lock();
            parser.stop_sync(&mut *term);
            if let Some(filter) = self.remote_image_filter.as_mut() {
                filter.parsed(&mut *term, parser.sync_bytes_count());
            }
        }
        cx.emit(Event::Wakeup);
    }

    /// Where a remote-backed terminal sends the answer a picture asked for.
    /// Nothing is answered while old output is replayed: the program that
    /// asked is not the one listening now.
    fn image_reply_to_remote(&self) -> impl Fn(Vec<u8>) + Send + 'static + use<> {
        let commands = match &self.terminal_type {
            TerminalType::RemoteBacked { commands } => Some(commands.clone()),
            TerminalType::Pty { .. } | TerminalType::DisplayOnly => None,
        };
        let replaying = self.replaying.clone();
        move |reply| {
            if replaying.load(Ordering::Relaxed) {
                return;
            }
            if let Some(commands) = &commands
                && commands
                    .unbounded_send(RemoteTerminalCommand::Input(reply))
                    .is_err()
            {
                log::debug!("the remote terminal is gone; dropping the answer to a picture");
            }
        }
    }

    /// The remote process ended. `exit_code` is `None` when it was killed by a
    /// signal or its status is not known.
    pub fn remote_process_exited(&mut self, exit_code: Option<i32>, cx: &mut Context<Self>) {
        self.register_task_finished(exit_code.map(raw_status_for_exit_code), cx);
    }

    pub fn input(&mut self, input: impl Into<Cow<'static, [u8]>>) {
        self.send_input(input.into(), None);
    }

    /// Writes what the user typed. `meaning` is what it types for a program
    /// that asked for no keyboard protocol, where that is not what is sent.
    fn send_input(&mut self, input: Cow<'static, [u8]>, meaning: Option<Cow<'static, [u8]>>) {
        self.events
            .push_back(InternalEvent::Scroll(AlacScroll::Bottom));
        self.events.push_back(InternalEvent::SetSelection(None));

        self.keyboard_input_sent = true;
        self.last_input_at = Some(self.background_executor.now());
        // Once the user has typed or pasted, the key is about their own
        // input, not the program's copy from before it.
        self.program_copy = None;
        let meant = meaning.as_deref().unwrap_or(&input);
        self.unsent_input.on_input(meant);
        if is_enter(meant) {
            self.last_enter_at = self.last_input_at;
        }
        #[cfg(any(test, feature = "test-support"))]
        self.input_log.push(input.to_vec());

        if let Some(predictive_echo) = self.predictive_echo.as_mut() {
            let row = CursorRow::of(&self.term.lock_unfair());
            predictive_echo.on_input(meant, row.as_ref(), self.background_executor.now());
        }

        self.write_to_pty(input);
    }

    /// Whether what is typed may be drawn before its echo arrives, so that
    /// whoever shows this terminal draws it again after a key.
    pub fn predicts_typing(&self) -> bool {
        self.predictive_echo.is_some()
    }

    pub fn images(&self) -> &Arc<TerminalImages> {
        &self.images
    }

    /// When something was last typed or pasted into the terminal.
    pub fn last_input_at(&self) -> Option<Instant> {
        self.last_input_at
    }

    /// Whether the last thing typed may still be sitting at the program's
    /// prompt, not sent.
    pub fn has_unsent_input(&self) -> bool {
        self.unsent_input != UnsentInput::Characters(0)
    }

    /// Whether the program takes a paste as one, which a TUI turns on once its
    /// input is there. As it is now, and not as of the last frame: a terminal
    /// that is not shown draws none.
    pub fn takes_bracketed_paste(&self) -> bool {
        self.term
            .lock_unfair()
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
    }

    /// The program began to work on what was typed. If Enter was the last key,
    /// it sent all there was.
    pub fn enter_has_sent(&mut self) {
        if self.last_enter_at.is_some() && self.last_enter_at == self.last_input_at {
            self.unsent_input = UnsentInput::default();
        }
    }

    /// What was typed answered a question of the program's.
    pub fn forget_unsent_input(&mut self) {
        self.unsent_input = UnsentInput::default();
    }

    pub fn unsent_input(&self) -> UnsentInput {
        self.unsent_input
    }

    /// A menu or dialog is gone that took the keys since `before`, which was at
    /// the prompt when it came up and is there again. More than the one key that
    /// answers it, or the Enter that does, may have been typed after it, and is
    /// kept.
    pub fn restore_unsent_input(&mut self, before: UnsentInput) {
        if matches!(
            self.unsent_input,
            UnsentInput::Characters(0 | 1)
                | UnsentInput::Unknown {
                    last: LastKeys::Enter,
                    ..
                }
        ) {
            self.unsent_input = before;
        }
    }

    /// When Enter last went to the program.
    pub fn last_enter_at(&self) -> Option<Instant> {
        self.last_enter_at
    }

    /// What the program last copied (OSC 52), unless the user has sent input
    /// since or [`PROGRAM_COPY_LIFETIME`] has passed.
    pub fn recent_program_copy(&self) -> Option<&ProgramCopy> {
        let (copy, copied_at) = self.program_copy.as_ref()?;
        let age = self
            .background_executor
            .now()
            .saturating_duration_since(*copied_at);
        (age < PROGRAM_COPY_LIFETIME).then_some(copy)
    }

    /// Whether the recent program copy came within [`USER_COPY_WINDOW`] of the
    /// user releasing the mouse over the program -- the program copying what
    /// the user just dragged across on its screen, as Claude Code does. A
    /// copy with no mouse release before it is the program's own doing, which
    /// a remote host can also cause.
    pub fn recent_program_copy_followed_mouse(&self) -> bool {
        let (Some((_, copied_at)), Some(released_at)) = (
            self.program_copy.as_ref(),
            self.last_mouse_release_to_program,
        ) else {
            return false;
        };
        *copied_at >= released_at && copied_at.duration_since(released_at) <= USER_COPY_WINDOW
    }

    /// Like [`Self::recent_program_copy`], and forgets the copy: it is offered
    /// once, so a second key press does not bring back text the user has
    /// already seen and dismissed.
    pub fn take_recent_program_copy(&mut self) -> Option<ProgramCopy> {
        let copy = self.recent_program_copy().cloned();
        self.program_copy = None;
        // One release vouches for one copy; the next one the program makes on
        // its own must not ride on it.
        self.last_mouse_release_to_program = None;
        copy
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn take_input_log(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.input_log)
    }

    /// Whether this terminal is backed by a process, as opposed to being a
    /// surface something else draws on. Only a process produces output worth
    /// mirroring or accepts input worth forwarding.
    pub fn is_pty_backed(&self) -> bool {
        matches!(self.terminal_type, TerminalType::Pty { .. }) || self.local_process.is_some()
    }

    /// Starts handing out this terminal's raw pty output, replacing any
    /// previous tap. `None` for a terminal with no pty, which has none.
    ///
    /// Take the first [`Self::remote_snapshot`] after this, not before: the
    /// snapshot's sequence number is relative to the tap that is installed when
    /// it is taken.
    pub fn attach_remote_tap(&mut self) -> Option<RemoteTap> {
        self.is_pty_backed().then(|| self.remote_tap_slot.install())
    }

    pub fn detach_remote_tap(&mut self) {
        self.remote_tap_slot.remove();
    }

    pub fn has_remote_tap(&self) -> bool {
        self.remote_tap_slot.is_installed()
    }

    /// The emulator's own size in columns and rows, which is what the child
    /// process believes. `last_content` only learns a new size when the view
    /// next draws, so a terminal nobody is looking at would report a stale one.
    pub fn remote_dimensions(&self) -> (u16, u16) {
        let term = self.term.lock_unfair();
        (
            u16::try_from(term.columns()).unwrap_or(u16::MAX),
            u16::try_from(term.screen_lines()).unwrap_or(u16::MAX),
        )
    }

    /// The screen and its scrollback as bytes a fresh emulator can replay,
    /// with the sequence of the last tapped chunk it already contains.
    pub fn remote_snapshot(&self) -> RemoteSnapshot {
        self.remote_snapshot_with_history(REMOTE_SNAPSHOT_HISTORY_LINES)
    }

    /// Like [`Self::remote_snapshot`], carrying at most `history_lines` lines
    /// of scrollback. A snapshot that only has to put the screen right again,
    /// for a reader that lost output, has no use for the scrollback, which is
    /// most of its size.
    pub fn remote_snapshot_with_history(&self, history_lines: usize) -> RemoteSnapshot {
        // The tap runs under this same lock, which is what makes the sequence
        // read below describe exactly the chunks already drawn into the grid.
        let term = self.term.lock();
        let sequence = self.remote_tap_slot.sequence();
        RemoteSnapshot {
            sequence,
            columns: u16::try_from(term.columns()).unwrap_or(u16::MAX),
            rows: u16::try_from(term.screen_lines()).unwrap_or(u16::MAX),
            sync_pending: term.is_sync_pending(),
            alternate_screen: term.mode().contains(TermMode::ALT_SCREEN),
            bytes: render_snapshot(&term, history_lines),
        }
    }

    /// Whether the emulator is holding output back inside a synchronized
    /// update, which is how a caller that took a snapshot in that state knows
    /// when the screen has caught up. It stays true if the child exits inside
    /// an update, so a caller must bound how long it waits.
    pub fn remote_sync_pending(&self) -> bool {
        self.term.lock_unfair().is_sync_pending()
    }

    /// Whether the program is on the alternate screen, which a snapshot sends
    /// without the primary screen behind it.
    pub fn remote_in_alternate_screen(&self) -> bool {
        self.term
            .lock_unfair()
            .mode()
            .contains(TermMode::ALT_SCREEN)
    }

    /// Whether the program has asked for pasted text to be bracketed, so that
    /// text with line breaks in it reaches it as one paste rather than as
    /// keystrokes. Read from the terminal itself, which stays current while
    /// the view is not drawn.
    pub fn accepts_bracketed_paste(&self) -> bool {
        self.term
            .lock_unfair()
            .mode()
            .contains(TermMode::BRACKETED_PASTE)
    }

    pub fn toggle_vi_mode(&mut self) {
        self.events.push_back(InternalEvent::ToggleViMode);
    }

    pub fn vi_motion(&mut self, keystroke: &Keystroke) {
        if !self.vi_mode_enabled {
            return;
        }

        let key: Cow<'_, str> = if keystroke.modifiers.shift {
            Cow::Owned(keystroke.key.to_uppercase())
        } else {
            Cow::Borrowed(keystroke.key.as_str())
        };

        let motion: Option<ViMotion> = match key.as_ref() {
            "h" | "left" => Some(ViMotion::Left),
            "j" | "down" => Some(ViMotion::Down),
            "k" | "up" => Some(ViMotion::Up),
            "l" | "right" => Some(ViMotion::Right),
            "w" => Some(ViMotion::WordRight),
            "b" if !keystroke.modifiers.control => Some(ViMotion::WordLeft),
            "e" => Some(ViMotion::WordRightEnd),
            "%" => Some(ViMotion::Bracket),
            "$" => Some(ViMotion::Last),
            "0" => Some(ViMotion::First),
            "^" => Some(ViMotion::FirstOccupied),
            "H" => Some(ViMotion::High),
            "M" => Some(ViMotion::Middle),
            "L" => Some(ViMotion::Low),
            _ => None,
        };

        if let Some(motion) = motion {
            let cursor = self.last_content.cursor.point;
            let cursor_pos = Point {
                x: cursor.column.0 as f32 * self.last_content.terminal_bounds.cell_width,
                y: cursor.line.0 as f32 * self.last_content.terminal_bounds.line_height,
            };
            self.events
                .push_back(InternalEvent::UpdateSelection(cursor_pos));
            self.events.push_back(InternalEvent::ViMotion(motion));
            return;
        }

        let scroll_motion = match key.as_ref() {
            "g" => Some(AlacScroll::Top),
            "G" => Some(AlacScroll::Bottom),
            "b" if keystroke.modifiers.control => Some(AlacScroll::PageUp),
            "f" if keystroke.modifiers.control => Some(AlacScroll::PageDown),
            "d" if keystroke.modifiers.control => {
                let amount = self.last_content.terminal_bounds.line_height().to_f64() as i32 / 2;
                Some(AlacScroll::Delta(-amount))
            }
            "u" if keystroke.modifiers.control => {
                let amount = self.last_content.terminal_bounds.line_height().to_f64() as i32 / 2;
                Some(AlacScroll::Delta(amount))
            }
            _ => None,
        };

        if let Some(scroll_motion) = scroll_motion {
            self.events.push_back(InternalEvent::Scroll(scroll_motion));
            return;
        }

        match key.as_ref() {
            "v" => {
                let point = self.last_content.cursor.point;
                let selection_type = SelectionType::Simple;
                let side = AlacDirection::Right;
                let selection = Selection::new(selection_type, point, side);
                self.events
                    .push_back(InternalEvent::SetSelection(Some((selection, point))));
            }

            "escape" => {
                self.events.push_back(InternalEvent::SetSelection(None));
            }

            "y" => {
                self.copy(Some(false));
            }

            "i" => {
                self.scroll_to_bottom();
                self.toggle_vi_mode();
            }
            _ => {}
        }
    }

    pub fn try_keystroke(&mut self, keystroke: &Keystroke, option_as_meta: bool) -> bool {
        self.try_key_press(keystroke, false, option_as_meta)
    }

    pub fn try_modifiers_change(
        &mut self,
        modifiers: &Modifiers,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .last_content
            .terminal_bounds
            .bounds
            .contains(&window.mouse_position())
            && modifiers.secondary()
        {
            self.refresh_hovered_word(window);
        }
        cx.notify();
    }

    ///Paste text into the terminal
    pub fn paste(&mut self, text: &str) {
        let paste_text = if self.takes_bracketed_paste() {
            format!("{}{}{}", "\x1b[200~", text.replace('\x1b', ""), "\x1b[201~")
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r")
        };

        self.input(paste_text.into_bytes());
    }

    pub fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let term = self.term.clone();
        let mut terminal = term.lock_unfair();
        //Note that the ordering of events matters for event processing
        while let Some(e) = self.events.pop_front() {
            self.process_terminal_event(&e, &mut terminal, window, cx)
        }

        let prediction = self.predict(&terminal, cx);
        self.last_content = Self::make_content(&terminal, &self.last_content);
        self.last_content.prediction = prediction;
        drop(terminal);
        self.release_images(Some(window), cx);
    }

    /// Follows the settings a terminal reads while it runs.
    fn apply_settings(&mut self, cx: &App) {
        self.images.set_enabled(inline_images_enabled(cx));
        let always = match TerminalSettings::try_get(cx).map(|settings| settings.predictive_echo) {
            None | Some(settings::PredictiveEcho::Off) => None,
            Some(settings::PredictiveEcho::Auto) => Some(false),
            Some(settings::PredictiveEcho::Always) => Some(true),
        };
        // A terminal that only shows output has nobody typing into it.
        let always = always.filter(|_| !matches!(self.terminal_type, TerminalType::DisplayOnly));
        match (always, self.predictive_echo.as_mut()) {
            (None, _) => {
                self.predictive_echo = None;
                self.prediction_expiry = None;
            }
            (Some(always), Some(predictive_echo)) => predictive_echo.set_always(always),
            (Some(always), None) => self.predictive_echo = Some(PredictiveEcho::new(always)),
        }
    }

    /// Tells the guesses what the cursor's row looks like now, and gives back
    /// what is left of them to draw.
    fn predict(
        &mut self,
        term: &Term<ZodeListener>,
        cx: &mut Context<Self>,
    ) -> Option<PredictionOverlay> {
        let predictive_echo = self.predictive_echo.as_mut()?;
        predictive_echo.on_output(CursorRow::of(term).as_ref(), self.background_executor.now());
        let deadline = predictive_echo.next_deadline();
        let overlay = predictive_echo.overlay();
        self.watch_prediction_expiry(deadline, cx);
        overlay
    }

    /// An echo that never comes would leave its guess on screen with nothing
    /// to redraw the terminal, so a timer does once the guess has expired:
    /// `predict` then finds the row unchanged past the deadline and drops it.
    fn watch_prediction_expiry(&mut self, deadline: Option<Instant>, cx: &mut Context<Self>) {
        let Some(deadline) = deadline else {
            self.prediction_expiry = None;
            return;
        };
        if self
            .prediction_expiry
            .as_ref()
            .is_some_and(|expiry| expiry.deadline == deadline)
        {
            return;
        }
        let wait = deadline.saturating_duration_since(self.background_executor.now());
        self.prediction_expiry = Some(ExpiryTimer {
            deadline,
            _task: cx.spawn(async move |this, cx| {
                cx.background_executor().timer(wait).await;
                this.update(cx, |this, cx| {
                    this.prediction_expiry = None;
                    cx.notify();
                })
                .log_err();
            }),
        });
    }

    /// Lets the windows forget the pictures that are shown nowhere any more:
    /// all of them when the terminal itself is going away.
    fn release_images(&mut self, mut window: Option<&mut Window>, cx: &mut App) {
        let dropped = match window {
            Some(_) => self.images.take_dropped(),
            None => self.images.clear(),
        };
        for image in dropped {
            cx.drop_image(image, window.as_deref_mut());
        }
    }

    fn make_content(term: &Term<ZodeListener>, last_content: &TerminalContent) -> TerminalContent {
        let content = term.renderable_content();

        // Pre-allocate with estimated size to reduce reallocations
        let estimated_size = content.display_iter.size_hint().0;
        let mut cells = Vec::with_capacity(estimated_size);

        cells.extend(content.display_iter.map(|ic| IndexedCell {
            point: ic.point,
            cell: ic.cell.clone(),
        }));

        let selection_text = if content.selection.is_some() {
            term.selection_to_string()
        } else {
            None
        };

        TerminalContent {
            cells,
            mode: content.mode,
            display_offset: content.display_offset,
            selection_text,
            selection: content.selection,
            cursor: content.cursor,
            cursor_char: term.grid()[content.cursor.point].c,
            terminal_bounds: last_content.terminal_bounds,
            last_hovered_word: last_content.last_hovered_word.clone(),
            scrolled_to_top: content.display_offset == term.history_size(),
            scrolled_to_bottom: content.display_offset == 0,
            prediction: None,
        }
    }

    pub fn get_content(&self) -> String {
        let term = self.term.lock_unfair();
        let start = AlacPoint::new(term.topmost_line(), Column(0));
        let end = AlacPoint::new(term.bottommost_line(), term.last_column());
        term.bounds_to_string(start, end)
    }

    /// Only the rows on the live screen, one per line, with none of the
    /// scrollback above them. A row that wraps counts as the row it is.
    pub fn visible_content(&self) -> String {
        let term = self.term.lock_unfair();
        let start = AlacPoint::new(Line(0), Column(0));
        let end = AlacPoint::new(Line(term.screen_lines() as i32 - 1), term.last_column());
        term.bounds_to_string(start, end)
    }

    pub fn last_n_non_empty_lines(&self, n: usize) -> Vec<String> {
        let term = self.term.clone();
        let terminal = term.lock_unfair();
        let grid = terminal.grid();
        let mut lines = Vec::new();

        let mut current_line = grid.bottommost_line().0;
        let topmost_line = grid.topmost_line().0;

        while current_line >= topmost_line && lines.len() < n {
            let logical_line_start = self.find_logical_line_start(grid, current_line, topmost_line);
            let logical_line = self.construct_logical_line(grid, logical_line_start, current_line);

            if let Some(line) = self.process_line(logical_line) {
                lines.push(line);
            }

            // Move to the line above the start of the current logical line
            current_line = logical_line_start - 1;
        }

        lines.reverse();
        lines
    }

    fn find_logical_line_start(&self, grid: &Grid<Cell>, current: i32, topmost: i32) -> i32 {
        let mut line_start = current;
        while line_start > topmost {
            let prev_line = Line(line_start - 1);
            let last_cell = &grid[prev_line][Column(grid.columns() - 1)];
            if !last_cell.flags.contains(Flags::WRAPLINE) {
                break;
            }
            line_start -= 1;
        }
        line_start
    }

    fn construct_logical_line(&self, grid: &Grid<Cell>, start: i32, end: i32) -> String {
        let mut logical_line = String::new();
        for row in start..=end {
            let grid_row = &grid[Line(row)];
            logical_line.push_str(&row_to_string(grid_row));
        }
        logical_line
    }

    fn process_line(&self, line: String) -> Option<String> {
        let trimmed = line.trim_end().to_string();
        if !trimmed.is_empty() {
            Some(trimmed)
        } else {
            None
        }
    }

    pub fn focus_in(&self) {
        if self.last_content.mode.contains(TermMode::FOCUS_IN_OUT) {
            self.write_to_pty("\x1b[I".as_bytes());
        }
    }

    pub fn focus_out(&mut self) {
        // Keys still held are let go where this terminal cannot hear it.
        self.pressed_keys.clear();
        if self.last_content.mode.contains(TermMode::FOCUS_IN_OUT) {
            self.write_to_pty("\x1b[O".as_bytes());
        }
    }

    pub fn mouse_changed(&mut self, point: AlacPoint, side: AlacDirection) -> bool {
        match self.last_mouse {
            Some((old_point, old_side)) => {
                if old_point == point && old_side == side {
                    false
                } else {
                    self.last_mouse = Some((point, side));
                    true
                }
            }
            None => {
                self.last_mouse = Some((point, side));
                true
            }
        }
    }

    pub fn mouse_mode(&self, shift: bool) -> bool {
        self.last_content.mode.intersects(TermMode::MOUSE_MODE) && !shift
    }

    pub fn mouse_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if self.mouse_mode(e.modifiers.shift) {
            let (point, side) = grid_point_and_side(
                position,
                self.last_content.terminal_bounds,
                self.last_content.display_offset,
            );

            if self.mouse_changed(point, side)
                && let Some(bytes) =
                    mouse_moved_report(point, e.pressed_button, e.modifiers, self.last_content.mode)
            {
                self.write_to_pty(bytes);
            }
        } else {
            self.schedule_find_hyperlink(e.modifiers, e.position);
        }
        cx.notify();
    }

    fn schedule_find_hyperlink(&mut self, modifiers: Modifiers, position: Point<Pixels>) {
        if self.selection_phase == SelectionPhase::Selecting
            || !modifiers.secondary()
            || !self.last_content.terminal_bounds.bounds.contains(&position)
        {
            self.last_content.last_hovered_word = None;
            return;
        }

        // Throttle hyperlink searches to avoid excessive processing
        let now = Instant::now();
        if self
            .last_hyperlink_search_position
            .map_or(true, |last_pos| {
                // Only search if mouse moved significantly or enough time passed
                let distance_moved = ((position.x - last_pos.x).abs()
                    + (position.y - last_pos.y).abs())
                    > FIND_HYPERLINK_THROTTLE_PX;
                let time_elapsed = now.duration_since(self.last_mouse_move_time).as_millis() > 100;
                distance_moved || time_elapsed
            })
        {
            self.last_mouse_move_time = now;
            self.last_hyperlink_search_position = Some(position);
            self.events.push_back(InternalEvent::FindHyperlink(
                position - self.last_content.terminal_bounds.bounds.origin,
                false,
            ));
        }
    }

    /// The web address under a window position, read straight from the grid,
    /// for a menu that has to know before any hover has been processed.
    pub fn url_at_position(&mut self, window_position: Point<Pixels>) -> Option<String> {
        let position = window_position - self.last_content.terminal_bounds.bounds.origin;
        let term = self.term.lock();
        let point = grid_point(
            position,
            self.last_content.terminal_bounds,
            term.grid().display_offset(),
        )
        .grid_clamp(&*term, Boundary::Grid);
        let (target, is_url, _) = terminal_hyperlinks::find_from_grid_point(
            &term,
            point,
            &mut self.hyperlink_regex_searches,
            self.path_style,
        )?;
        (is_url && !target.starts_with("file://")).then_some(target)
    }

    pub fn select_word_at_event_position(&mut self, e: &MouseDownEvent) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        let (point, side) = grid_point_and_side(
            position,
            self.last_content.terminal_bounds,
            self.last_content.display_offset,
        );
        let selection = Selection::new(SelectionType::Semantic, point, side);
        self.events
            .push_back(InternalEvent::SetSelection(Some((selection, point))));
    }

    pub fn mouse_drag(
        &mut self,
        e: &MouseMoveEvent,
        region: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if !self.mouse_mode(e.modifiers.shift) {
            if let Some((.., hyperlink_range)) = &self.mouse_down_hyperlink {
                let point = grid_point(
                    position,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if !hyperlink_range.contains(&point) {
                    self.mouse_down_hyperlink = None;
                } else {
                    return;
                }
            }

            self.selection_phase = SelectionPhase::Selecting;
            // Alacritty has the same ordering, of first updating the selection
            // then scrolling 15ms later
            self.events
                .push_back(InternalEvent::UpdateSelection(position));

            // Doesn't make sense to scroll the alt screen
            if !self.last_content.mode.contains(TermMode::ALT_SCREEN) {
                let scroll_lines = match self.drag_line_delta(e, region) {
                    Some(value) => value,
                    None => return,
                };

                self.events
                    .push_back(InternalEvent::Scroll(AlacScroll::Delta(scroll_lines)));
            }

            cx.notify();
        }
    }

    fn drag_line_delta(&self, e: &MouseMoveEvent, region: Bounds<Pixels>) -> Option<i32> {
        let top = region.origin.y;
        let bottom = region.bottom_left().y;

        let scroll_lines = if e.position.y < top {
            let scroll_delta = (top - e.position.y).pow(1.1);
            (scroll_delta / self.last_content.terminal_bounds.line_height).ceil() as i32
        } else if e.position.y > bottom {
            let scroll_delta = -((e.position.y - bottom).pow(1.1));
            (scroll_delta / self.last_content.terminal_bounds.line_height).floor() as i32
        } else {
            return None;
        };

        Some(scroll_lines.clamp(-3, 3))
    }

    pub fn mouse_down(&mut self, e: &MouseDownEvent, _cx: &mut Context<Self>) {
        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        let point = grid_point(
            position,
            self.last_content.terminal_bounds,
            self.last_content.display_offset,
        );

        if e.button == MouseButton::Left
            && e.modifiers.secondary()
            && !self.mouse_mode(e.modifiers.shift)
        {
            let term_lock = self.term.lock();
            self.mouse_down_hyperlink = terminal_hyperlinks::find_from_grid_point(
                &term_lock,
                point,
                &mut self.hyperlink_regex_searches,
                self.path_style,
            );
            drop(term_lock);

            if self.mouse_down_hyperlink.is_some() {
                return;
            }
        }

        if self.mouse_mode(e.modifiers.shift) {
            if let Some(bytes) =
                mouse_button_report(point, e.button, e.modifiers, true, self.last_content.mode)
            {
                self.write_to_pty(bytes);
            }
        } else {
            match e.button {
                MouseButton::Left => {
                    let (point, side) = grid_point_and_side(
                        position,
                        self.last_content.terminal_bounds,
                        self.last_content.display_offset,
                    );

                    let selection_type = match e.click_count {
                        0 => return, //This is a release
                        1 => Some(SelectionType::Simple),
                        2 => Some(SelectionType::Semantic),
                        3 => Some(SelectionType::Lines),
                        _ => None,
                    };

                    if selection_type == Some(SelectionType::Simple) && e.modifiers.shift {
                        self.events
                            .push_back(InternalEvent::UpdateSelection(position));
                        return;
                    }

                    let selection = selection_type
                        .map(|selection_type| Selection::new(selection_type, point, side));

                    if let Some(sel) = selection {
                        self.events
                            .push_back(InternalEvent::SetSelection(Some((sel, point))));
                    }
                }
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                MouseButton::Middle => {
                    if let Some(item) = _cx.read_from_primary() {
                        let text = item.text().unwrap_or_default();
                        self.paste(&text);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn mouse_up(&mut self, e: &MouseUpEvent, cx: &Context<Self>) {
        let setting = TerminalSettings::get_global(cx);

        let position = e.position - self.last_content.terminal_bounds.bounds.origin;
        if self.mouse_mode(e.modifiers.shift) {
            let point = grid_point(
                position,
                self.last_content.terminal_bounds,
                self.last_content.display_offset,
            );

            if let Some(bytes) =
                mouse_button_report(point, e.button, e.modifiers, false, self.last_content.mode)
            {
                self.write_to_pty(bytes);
            }
            self.last_mouse_release_to_program = Some(self.background_executor.now());
        } else {
            if e.button == MouseButton::Left && setting.copy_on_select {
                self.copy(Some(true));
            }

            if let Some(mouse_down_hyperlink) = self.mouse_down_hyperlink.take() {
                let point = grid_point(
                    position,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if let Some(mouse_up_hyperlink) = {
                    let term_lock = self.term.lock();
                    terminal_hyperlinks::find_from_grid_point(
                        &term_lock,
                        point,
                        &mut self.hyperlink_regex_searches,
                        self.path_style,
                    )
                } {
                    if mouse_down_hyperlink == mouse_up_hyperlink {
                        self.events
                            .push_back(InternalEvent::ProcessHyperlink(mouse_up_hyperlink, true));
                        self.selection_phase = SelectionPhase::Ended;
                        self.last_mouse = None;
                        return;
                    }
                }
            }

            //Hyperlinks
            if self.selection_phase == SelectionPhase::Ended {
                let mouse_cell_index =
                    content_index_for_mouse(position, &self.last_content.terminal_bounds);
                if let Some(link) = self.last_content.cells[mouse_cell_index].hyperlink() {
                    // Routed like any other link, so the setting decides where it opens.
                    self.events
                        .push_back(InternalEvent::OpenHyperlinkTarget(link.uri().to_string()));
                } else if e.modifiers.secondary() {
                    self.events
                        .push_back(InternalEvent::FindHyperlink(position, true));
                }
            }
        }

        self.selection_phase = SelectionPhase::Ended;
        self.last_mouse = None;
    }

    ///Scroll the terminal
    pub fn scroll_wheel(&mut self, e: &ScrollWheelEvent, scroll_multiplier: f32) {
        let mouse_mode = self.mouse_mode(e.shift);
        let scroll_multiplier = if mouse_mode { 1. } else { scroll_multiplier };

        if let Some(scroll_lines) = self.determine_scroll_lines(e, scroll_multiplier)
            && scroll_lines != 0
        {
            if mouse_mode {
                let point = grid_point(
                    e.position - self.last_content.terminal_bounds.bounds.origin,
                    self.last_content.terminal_bounds,
                    self.last_content.display_offset,
                );

                if let Some(scrolls) = scroll_report(point, scroll_lines, e, self.last_content.mode)
                {
                    self.note_scroll_sent_to_pty();
                    for scroll in scrolls {
                        self.write_to_pty(scroll);
                    }
                };
            } else if self
                .last_content
                .mode
                .contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
                && !e.shift
            {
                self.note_scroll_sent_to_pty();
                self.write_to_pty(alt_scroll(scroll_lines));
            } else {
                let scroll = AlacScroll::Delta(scroll_lines);

                self.events.push_back(InternalEvent::Scroll(scroll));
            }
        }
    }

    fn refresh_hovered_word(&mut self, window: &Window) {
        self.schedule_find_hyperlink(window.modifiers(), window.mouse_position());
    }

    fn determine_scroll_lines(
        &mut self,
        e: &ScrollWheelEvent,
        scroll_multiplier: f32,
    ) -> Option<i32> {
        let line_height = self.last_content.terminal_bounds.line_height;
        match e.touch_phase {
            /* Reset scroll state on started */
            TouchPhase::Started => {
                self.scroll_px = px(0.);
                None
            }
            /* Calculate the appropriate scroll lines */
            TouchPhase::Moved => {
                let old_offset = (self.scroll_px / line_height) as i32;

                self.scroll_px += e.delta.pixel_delta(line_height).y * scroll_multiplier;

                let new_offset = (self.scroll_px / line_height) as i32;

                // Whenever we hit the edges, reset our stored scroll to 0
                // so we can respond to changes in direction quickly
                self.scroll_px %= self.last_content.terminal_bounds.height();

                Some(new_offset - old_offset)
            }
            TouchPhase::Ended => None,
        }
    }

    pub fn find_matches(
        &self,
        mut searcher: RegexSearch,
        cx: &Context<Self>,
    ) -> Task<Vec<RangeInclusive<AlacPoint>>> {
        let term = self.term.clone();
        cx.background_spawn(async move {
            let term = term.lock();

            all_search_matches(&term, &mut searcher).collect()
        })
    }

    /// The kind of shell this terminal runs on this machine, which is what reads
    /// its input. `None` for a terminal on a remote host: the program it runs
    /// here only carries the connection, such as `ssh`.
    pub fn local_shell_kind(&self) -> Option<util::shell::ShellKind> {
        if self.is_remote_terminal {
            return None;
        }
        Some(self.template.shell.shell_kind(cfg!(windows)))
    }

    /// Says that Zode started this on a remote host, in `folder` when one was
    /// named.
    pub fn set_started_on_host(&mut self, folder: Option<PathBuf>) {
        self.started_on_host = Some(folder);
    }

    /// The folder on the remote host this was started in. What runs in it may
    /// have changed folders since.
    pub fn started_in(&self) -> Option<&Path> {
        self.started_on_host.as_ref()?.as_deref()
    }

    /// Whether this shows a terminal of another computer: there is no process
    /// for it here, and Zode started none on a remote host.
    pub fn mirrors_another_computer(&self) -> bool {
        matches!(self.terminal_type, TerminalType::RemoteBacked { .. })
            && self.is_remote_terminal
            && self.started_on_host.is_none()
    }

    pub fn working_directory(&self) -> Option<PathBuf> {
        if self.is_remote_terminal {
            // We can't yet reliably detect the working directory of a shell on the
            // SSH host. Until we can do that, it doesn't make sense to display
            // the working directory on the client and persist that.
            None
        } else {
            self.client_side_working_directory()
        }
    }

    /// Returns the working directory of the process that's connected to the PTY.
    /// That means it returns the working directory of the local shell or program
    /// that's running inside the terminal.
    ///
    /// This does *not* return the working directory of the shell that runs on the
    /// remote host, in case Zode is connected to a remote host.
    fn client_side_working_directory(&self) -> Option<PathBuf> {
        match &self.terminal_type {
            TerminalType::Pty { info, .. } => info
                .current
                .read()
                .as_ref()
                .map(|process| process.cwd.clone()),
            TerminalType::DisplayOnly | TerminalType::RemoteBacked { .. } => {
                let running = self
                    .kept_process
                    .as_ref()
                    .and_then(|process| Some(process.current.read().as_ref()?.cwd.clone()))
                    .filter(|cwd| !cwd.as_os_str().is_empty());
                running.or_else(|| self.local_process.as_ref()?.working_directory.clone())
            }
        }
    }

    pub fn title(&self, truncate: bool) -> String {
        const MAX_CHARS: usize = 25;
        match &self.task {
            Some(task_state) => {
                if truncate {
                    truncate_and_trailoff(&task_state.spawned_task.label, MAX_CHARS)
                } else {
                    task_state.spawned_task.full_label.clone()
                }
            }
            None => self
                .title_override
                .as_ref()
                .map(|title_override| title_override.to_string())
                .unwrap_or_else(|| match self.process_info() {
                    Some(info) => info
                        .current
                        .read()
                        .as_ref()
                        .map(|fpi| {
                            let process_file = fpi
                                .cwd
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default();

                            let argv = fpi.argv.as_slice();
                            let process_name = format!(
                                "{}{}",
                                fpi.name,
                                if !argv.is_empty() {
                                    format!(" {}", (argv[1..]).join(" "))
                                } else {
                                    "".to_string()
                                }
                            );
                            let (process_file, process_name) = if truncate {
                                (
                                    truncate_and_trailoff(&process_file, MAX_CHARS),
                                    truncate_and_trailoff(&process_name, MAX_CHARS),
                                )
                            } else {
                                (process_file, process_name)
                            };
                            format!("{process_file} — {process_name}")
                        })
                        .unwrap_or_else(|| "Terminal".to_string()),
                    None => "Terminal".to_string(),
                }),
        }
    }

    pub fn kill_active_task(&mut self) {
        if let Some(task) = self.task()
            && task.status == TaskStatus::Running
        {
            match &self.terminal_type {
                TerminalType::Pty { info, .. } => {
                    // First kill the foreground process group (the command running in the shell)
                    info.kill_current_process();
                    // Then kill the shell itself so that the terminal exits properly
                    // and wait_for_completed_task can complete
                    info.kill_child_process();
                }
                TerminalType::RemoteBacked { commands } => {
                    self.send_remote_command(commands, RemoteTerminalCommand::Close);
                }
                TerminalType::DisplayOnly => {}
            }
        }
    }

    fn process_info(&self) -> Option<&Arc<PtyProcessInfo>> {
        match &self.terminal_type {
            TerminalType::Pty { info, .. } => Some(info),
            TerminalType::DisplayOnly | TerminalType::RemoteBacked { .. } => {
                self.kept_process.as_ref()
            }
        }
    }

    pub fn pid(&self) -> Option<sysinfo::Pid> {
        match self.process_info() {
            Some(info) => info.pid(),
            None => self
                .local_process
                .as_ref()
                .map(|process| sysinfo::Pid::from_u32(process.pid)),
        }
    }

    /// The program in the foreground of this terminal, as last read. `None` for
    /// a terminal with no process on this machine.
    pub fn foreground_process(&self) -> Option<ProcessInfo> {
        self.process_info()?.current.read().clone()
    }

    pub fn pid_getter(&self) -> Option<&ProcessIdGetter> {
        Some(self.process_info()?.pid_getter())
    }

    fn note_scroll_sent_to_pty(&mut self) {
        self.last_scroll_sent_to_pty = Some(self.background_executor.now());
    }

    fn record_pty_output(&mut self) {
        let now = self.background_executor.now();
        if self
            .last_scroll_sent_to_pty
            .is_some_and(|sent| now.saturating_duration_since(sent) < SCROLL_REPAINT_WINDOW)
        {
            return;
        }
        if self.recent_pty_output.len() == PTY_OUTPUT_HISTORY {
            self.recent_pty_output.pop_front();
        }
        self.recent_pty_output.push_back(now);
    }

    /// How many separate writes the pty has made within `window`.
    ///
    /// Saturates at [`PTY_OUTPUT_HISTORY`]: this answers "is it writing
    /// steadily", and past that many writes in a window the answer no longer
    /// changes.
    pub fn pty_writes_within(&self, window: Duration) -> usize {
        let now = self.background_executor.now();
        self.recent_pty_output
            .iter()
            .filter(|at| now.saturating_duration_since(**at) < window)
            .count()
    }

    pub fn task(&self) -> Option<&TaskState> {
        self.task.as_ref()
    }

    pub fn wait_for_completed_task(&self, cx: &App) -> Task<Option<ExitStatus>> {
        if let Some(task) = self.task() {
            if task.status == TaskStatus::Running {
                let completion_receiver = task.completion_rx.clone();
                return cx.spawn(async move |_| completion_receiver.recv().await.ok().flatten());
            } else if let Ok(status) = task.completion_rx.try_recv() {
                return Task::ready(status);
            }
        }
        Task::ready(None)
    }

    fn register_task_finished(&mut self, raw_status: Option<i32>, cx: &mut Context<Terminal>) {
        let exit_status: Option<ExitStatus> = raw_status.map(|value| {
            #[cfg(unix)]
            {
                std::os::unix::process::ExitStatusExt::from_raw(value)
            }
            #[cfg(windows)]
            {
                std::os::windows::process::ExitStatusExt::from_raw(value as u32)
            }
        });

        if let Some(filter) = self.remote_image_filter.as_mut() {
            filter.program_ended();
        }

        if let Some(tx) = &self.completion_tx {
            tx.try_send(exit_status).ok();
        }
        if let Some(e) = exit_status {
            self.child_exited = Some(e);
        }
        let task = match &mut self.task {
            Some(task) => task,
            None => {
                // For interactive shells (no task), we need to differentiate:
                // 1. User-initiated exits (typed "exit", Ctrl+D, etc.) - always close,
                //    even if the shell exits with a non-zero code (e.g. after `false`).
                // 2. Shell spawn failures (bad $SHELL) - don't close, so the user sees
                //    the error. Spawn failures never receive keyboard input.
                let should_close = if self.keyboard_input_sent {
                    true
                } else {
                    self.child_exited.is_none_or(|e| e.code() == Some(0))
                };
                if should_close {
                    cx.emit(Event::CloseTerminal);
                }
                return;
            }
        };
        if task.status != TaskStatus::Running {
            return;
        }
        match exit_status.and_then(|e| e.code()) {
            Some(error_code) => {
                task.status.register_task_exit(error_code);
            }
            None => {
                task.status.register_terminal_exit();
            }
        };

        let (finished_successfully, task_line, command_line) = task_summary(task, exit_status);
        let mut lines_to_show = Vec::new();
        if task.spawned_task.show_summary {
            lines_to_show.push(task_line.as_str());
        }
        if task.spawned_task.show_command {
            lines_to_show.push(command_line.as_str());
        }

        if !lines_to_show.is_empty() {
            // SAFETY: the invocation happens on non `TaskStatus::Running` tasks, once,
            // after either `AlacTermEvent::Exit` or `AlacTermEvent::ChildExit` events that are spawned
            // when Zode task finishes and no more output is made.
            // After the task summary is output once, no more text is appended to the terminal.
            unsafe { append_text_to_term(&mut self.term.lock(), &lines_to_show) };
        }

        match task.spawned_task.hide {
            HideStrategy::Never => {}
            HideStrategy::Always => {
                cx.emit(Event::CloseTerminal);
            }
            HideStrategy::OnSuccess => {
                if finished_successfully {
                    cx.emit(Event::CloseTerminal);
                }
            }
        }
    }

    pub fn vi_mode_enabled(&self) -> bool {
        self.vi_mode_enabled
    }

    pub fn clone_builder(&self, cx: &App, cwd: Option<PathBuf>) -> Task<Result<TerminalBuilder>> {
        let working_directory = self.working_directory().or_else(|| cwd);
        TerminalBuilder::new(
            working_directory,
            None,
            self.template.shell.clone(),
            self.template.env.clone(),
            self.template.cursor_shape,
            self.template.alternate_scroll,
            self.template.max_scroll_history_lines,
            self.template.path_hyperlink_regexes.clone(),
            self.template.path_hyperlink_timeout_ms,
            self.is_remote_terminal,
            self.template.window_id,
            None,
            cx,
            self.activation_script.clone(),
            self.path_style,
        )
    }
}

// Helper function to convert a grid row to a string
pub fn row_to_string(row: &Row<Cell>) -> String {
    row[..Column(row.len())]
        .iter()
        .map(|cell| cell.c)
        .collect::<String>()
}

const TASK_DELIMITER: &str = "⏵ ";
fn task_summary(task: &TaskState, exit_status: Option<ExitStatus>) -> (bool, String, String) {
    let escaped_full_label = task
        .spawned_task
        .full_label
        .replace("\r\n", "\r")
        .replace('\n', "\r");
    let task_label = |suffix: &str| format!("{TASK_DELIMITER}Task `{escaped_full_label}` {suffix}");
    let (success, task_line) = match exit_status {
        Some(status) => {
            let code = status.code();
            #[cfg(unix)]
            let signal = status.signal();
            #[cfg(not(unix))]
            let signal: Option<i32> = None;

            match (code, signal) {
                (Some(0), _) => (true, task_label("finished successfully")),
                (Some(code), _) => (
                    false,
                    task_label(&format!("finished with exit code: {code}")),
                ),
                (None, Some(signal)) => (
                    false,
                    task_label(&format!("terminated by signal: {signal}")),
                ),
                (None, None) => (false, task_label("finished")),
            }
        }
        None => (false, task_label("finished")),
    };
    let escaped_command_label = task
        .spawned_task
        .command_label
        .replace("\r\n", "\r")
        .replace('\n', "\r");
    let command_line = format!("{TASK_DELIMITER}Command: {escaped_command_label}");
    (success, task_line, command_line)
}

/// Appends a stringified task summary to the terminal, after its output.
///
/// SAFETY: This function should only be called after terminal's PTY is no longer alive.
/// New text being added to the terminal here, uses "less public" APIs,
/// which are not maintaining the entire terminal state intact.
///
///
/// The library
///
/// * does not increment inner grid cursor's _lines_ on `input` calls
///   (but displaying the lines correctly and incrementing cursor's columns)
///
/// * ignores `\n` and \r` character input, requiring the `newline` call instead
///
/// * does not alter grid state after `newline` call
///   so its `bottommost_line` is always the same additions, and
///   the cursor's `point` is not updated to the new line and column values
///
/// * ??? there could be more consequences, and any further "proper" streaming from the PTY might bug and/or panic.
///   Still, subsequent `append_text_to_term` invocations are possible and display the contents correctly.
///
/// Despite the quirks, this is the simplest approach to appending text to the terminal: its alternative, `grid_mut` manipulations,
/// do not properly set the scrolling state and display odd text after appending; also those manipulations are more tedious and error-prone.
/// The function achieves proper display and scrolling capabilities, at a cost of grid state not properly synchronized.
/// This is enough for printing moderately-sized texts like task summaries, but might break or perform poorly for larger texts.
unsafe fn append_text_to_term(term: &mut Term<ZodeListener>, text_lines: &[&str]) {
    term.newline();
    term.grid_mut().cursor.point.column = Column(0);
    for line in text_lines {
        for c in line.chars() {
            term.input(c);
        }
        term.newline();
        term.grid_mut().cursor.point.column = Column(0);
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let kept = self
            .local_process
            .as_ref()
            .and_then(|process| process.kept.as_ref());
        if kept.is_some_and(|kept| kept.awaits_tab) {
            self.end_kept();
        }
        if let TerminalType::Pty { pty_tx, info } =
            std::mem::replace(&mut self.terminal_type, TerminalType::DisplayOnly)
        {
            pty_tx.0.send(Msg::Shutdown).ok();
            info.terminate_child_process();

            let timer = self.background_executor.timer(Duration::from_millis(100));
            self.background_executor
                .spawn(async move {
                    timer.await;
                    info.kill_child_process();
                })
                .detach();
        }
    }
}

impl EventEmitter<Event> for Terminal {}

/// The wait status a local child would have reported for `exit_code`, which
/// is the shape [`Terminal::register_task_finished`] reads.
fn raw_status_for_exit_code(exit_code: i32) -> i32 {
    if cfg!(unix) {
        exit_code << 8
    } else {
        exit_code
    }
}

fn make_selection(range: &RangeInclusive<AlacPoint>) -> Selection {
    let mut selection = Selection::new(SelectionType::Simple, *range.start(), AlacDirection::Left);
    selection.update(*range.end(), AlacDirection::Right);
    selection
}

fn all_search_matches<'a, T>(
    term: &'a Term<T>,
    regex: &'a mut RegexSearch,
) -> impl Iterator<Item = Match> + 'a {
    let start = AlacPoint::new(term.grid().topmost_line(), Column(0));
    let end = AlacPoint::new(term.grid().bottommost_line(), term.grid().last_column());
    RegexIter::new(start, end, AlacDirection::Right, term, regex)
}

fn content_index_for_mouse(pos: Point<Pixels>, terminal_bounds: &TerminalBounds) -> usize {
    let col = (pos.x / terminal_bounds.cell_width()).round() as usize;
    let clamped_col = min(col, terminal_bounds.columns() - 1);
    let row = (pos.y / terminal_bounds.line_height()).round() as usize;
    let clamped_row = min(row, terminal_bounds.screen_lines() - 1);
    clamped_row * terminal_bounds.columns() + clamped_col
}

/// Converts an 8 bit ANSI color to its GPUI equivalent.
/// Accepts `usize` for compatibility with the `alacritty::Colors` interface,
/// Other than that use case, should only be called with values in the `[0,255]` range
pub fn get_color_at_index(index: usize, theme: &Theme) -> Hsla {
    let colors = theme.colors();

    match index {
        // 0-15 are the same as the named colors above
        0 => colors.terminal_ansi_black,
        1 => colors.terminal_ansi_red,
        2 => colors.terminal_ansi_green,
        3 => colors.terminal_ansi_yellow,
        4 => colors.terminal_ansi_blue,
        5 => colors.terminal_ansi_magenta,
        6 => colors.terminal_ansi_cyan,
        7 => colors.terminal_ansi_white,
        8 => colors.terminal_ansi_bright_black,
        9 => colors.terminal_ansi_bright_red,
        10 => colors.terminal_ansi_bright_green,
        11 => colors.terminal_ansi_bright_yellow,
        12 => colors.terminal_ansi_bright_blue,
        13 => colors.terminal_ansi_bright_magenta,
        14 => colors.terminal_ansi_bright_cyan,
        15 => colors.terminal_ansi_bright_white,
        // 16-231 are a 6x6x6 RGB color cube, mapped to 0-255 using steps defined by XTerm.
        // See: https://github.com/xterm-x11/xterm-snapshots/blob/master/256colres.pl
        16..=231 => {
            let (r, g, b) = rgb_for_index(index as u8);
            rgba_color(
                if r == 0 { 0 } else { r * 40 + 55 },
                if g == 0 { 0 } else { g * 40 + 55 },
                if b == 0 { 0 } else { b * 40 + 55 },
            )
        }
        // 232-255 are a 24-step grayscale ramp from (8, 8, 8) to (238, 238, 238).
        232..=255 => {
            let i = index as u8 - 232; // Align index to 0..24
            let value = i * 10 + 8;
            rgba_color(value, value, value)
        }
        // For compatibility with the alacritty::Colors interface
        // See: https://github.com/alacritty/alacritty/blob/master/alacritty_terminal/src/term/color.rs
        256 => colors.terminal_foreground,
        257 => colors.terminal_background,
        258 => theme.players().local().cursor,
        259 => colors.terminal_ansi_dim_black,
        260 => colors.terminal_ansi_dim_red,
        261 => colors.terminal_ansi_dim_green,
        262 => colors.terminal_ansi_dim_yellow,
        263 => colors.terminal_ansi_dim_blue,
        264 => colors.terminal_ansi_dim_magenta,
        265 => colors.terminal_ansi_dim_cyan,
        266 => colors.terminal_ansi_dim_white,
        267 => colors.terminal_bright_foreground,
        268 => colors.terminal_ansi_black, // 'Dim Background', non-standard color

        _ => black(),
    }
}

/// Generates the RGB channels in [0, 5] for a given index into the 6x6x6 ANSI color cube.
///
/// See: [8 bit ANSI color](https://en.wikipedia.org/wiki/ANSI_escape_code#8-bit).
///
/// Wikipedia gives a formula for calculating the index for a given color:
///
/// ```text
/// index = 16 + 36 × r + 6 × g + b (0 ≤ r, g, b ≤ 5)
/// ```
///
/// This function does the reverse, calculating the `r`, `g`, and `b` components from a given index.
fn rgb_for_index(i: u8) -> (u8, u8, u8) {
    debug_assert!((16..=231).contains(&i));
    let i = i - 16;
    let r = (i - (i % 36)) / 36;
    let g = ((i % 36) - (i % 6)) / 6;
    let b = (i % 36) % 6;
    (r, g, b)
}

pub fn rgba_color(r: u8, g: u8, b: u8) -> Hsla {
    Rgba {
        r: (r as f32 / 255.),
        g: (g as f32 / 255.),
        b: (b as f32 / 255.),
        a: 1.,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::*;
    use crate::terminal_images::{
        ImageCell,
        tests::{iterm_file, iterm_multipart, kitty_png, png},
    };
    use crate::{
        IndexedCell, TerminalBounds, TerminalBuilder, TerminalContent, content_index_for_mouse,
        rgb_for_index,
    };
    use alacritty_terminal::{
        index::{Column, Line, Point as AlacPoint},
        term::cell::Cell,
    };
    use collections::HashMap;
    use gpui::{
        BorrowAppContext as _, Entity, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
        MouseUpEvent, Pixels, Point, TestAppContext, bounds, point, size,
    };
    use parking_lot::Mutex;
    use rand::{Rng, distr, rngs::StdRng};
    use smol::channel::Receiver;
    use task::{Shell, ShellBuilder};

    #[test]
    fn a_program_copy_is_kept_as_text_up_to_the_cap() {
        let at_cap = "é".repeat(PROGRAM_COPY_MAX_CHARACTERS);
        assert_eq!(
            ProgramCopy::new(at_cap.clone()),
            ProgramCopy::Text(at_cap),
            "counted in characters, not bytes"
        );
        assert_eq!(
            ProgramCopy::new("é".repeat(PROGRAM_COPY_MAX_CHARACTERS + 1)),
            ProgramCopy::TooLong(PROGRAM_COPY_MAX_CHARACTERS + 1)
        );
    }

    #[gpui::test]
    async fn only_a_terminal_zode_did_not_start_mirrors_another_computer(cx: &mut TestAppContext) {
        init_test(cx);
        let surface = |local_process: Option<LocalProcess>, cx: &mut TestAppContext| {
            let (commands, _sent) = futures::channel::mpsc::unbounded();
            cx.new(|cx| {
                TerminalBuilder::new_remote_backed(
                    commands,
                    RemoteBackedOptions {
                        local_process,
                        ..Default::default()
                    },
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .expect("a terminal")
                .subscribe(cx)
            })
        };

        let here = surface(Some(LocalProcess::default()), cx);
        assert!(!here.read_with(cx, |terminal, _| terminal.mirrors_another_computer()));

        let elsewhere = surface(None, cx);
        elsewhere.read_with(cx, |terminal, _| {
            assert!(terminal.mirrors_another_computer());
            assert_eq!(terminal.started_in(), None);
        });
        elsewhere.update(cx, |terminal, _| terminal.set_started_on_host(None));
        assert!(!elsewhere.read_with(cx, |terminal, _| terminal.mirrors_another_computer()));
        elsewhere.update(cx, |terminal, _| {
            terminal.set_started_on_host(Some("/srv/work".into()))
        });
        elsewhere.read_with(cx, |terminal, _| {
            assert_eq!(terminal.started_in(), Some(Path::new("/srv/work")));
        });
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    /// Helper to build a test terminal running a shell command.
    /// Returns the terminal entity and a receiver for the completion signal.
    async fn build_test_terminal(
        cx: &mut TestAppContext,
        command: &str,
        args: &[&str],
    ) -> (Entity<Terminal>, Receiver<Option<ExitStatus>>) {
        let (completion_tx, completion_rx) = smol::channel::unbounded();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let (program, args) =
            ShellBuilder::new(&Shell::System, false).build(Some(command.to_owned()), &args);
        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::WithArguments {
                        program,
                        args,
                        title_override: None,
                    },
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    Some(completion_tx),
                    cx,
                    vec![],
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        let terminal = cx.new(|cx| builder.subscribe(cx));
        (terminal, completion_rx)
    }

    #[cfg(unix)]
    #[gpui::test]
    async fn test_a_started_program_is_told_of_pictures_only_while_they_are_drawn(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        init_test(cx);
        let inherited = |name: &str| std::env::var(name).ok();

        for (drawn, hint) in [(true, "1"), (false, "")] {
            cx.update(|cx| {
                cx.update_global(|store: &mut SettingsStore, cx| {
                    store.update_user_settings(cx, |content| {
                        content.terminal.get_or_insert_default().inline_images = Some(drawn);
                    });
                });
            });
            let (terminal, completion_rx) = build_test_terminal(
                cx,
                r#"printf 'images=[%s] kitty=[%s]' "$CLAUDE_CODE_FORCE_TERMINAL_IMAGES" "$KITTY_WINDOW_ID""#,
                &[],
            )
            .await;
            completion_rx.recv().await.expect("the program ran");
            let images = inherited("CLAUDE_CODE_FORCE_TERMINAL_IMAGES").unwrap_or(hint.to_string());
            let kitty = inherited("KITTY_WINDOW_ID").unwrap_or_default();
            wait_for_terminal_content(&terminal, &format!("images=[{images}] kitty=[{kitty}]"), cx)
                .await;
        }
    }

    /// The shell a terminal runs is what reads what is typed or dropped into
    /// it, whatever the settings say; a terminal on a remote host has no local
    /// shell to go by.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_terminal_reports_the_kind_of_shell_it_runs(cx: &mut TestAppContext) {
        init_test(cx);
        cx.executor().allow_parking();
        let directory =
            std::env::temp_dir().join(format!("zode-terminal-shell-kind-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join("pwsh");
        std::fs::remove_file(&program).ok();
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();

        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::Program(program.to_string_lossy().into_owned()),
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    None,
                    cx,
                    vec![],
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        let local = cx.new(|cx| builder.subscribe(cx));
        let (commands, _commands_rx) = unbounded();
        let remote = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        assert_eq!(
            local.read_with(cx, |terminal, _| terminal.local_shell_kind()),
            Some(util::shell::ShellKind::Pwsh)
        );
        assert_eq!(
            remote.read_with(cx, |terminal, _| terminal.local_shell_kind()),
            None
        );
        drop(local);
        std::fs::remove_dir_all(&directory).log_err();
    }

    /// A program that cannot start must not leave its SIGCHLD handler behind:
    /// that handler wrote to a pipe nobody reads any more, and the failed write
    /// overwrote `errno` of whichever thread the signal landed on. A read that
    /// had just returned EAGAIN then came back as EPIPE, which failed `git` and
    /// every other child process the app read from on Linux.
    #[cfg(unix)]
    #[gpui::test]
    async fn a_program_that_cannot_start_leaves_errno_alone(cx: &mut TestAppContext) {
        init_test(cx);
        let built = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::WithArguments {
                        program: "/nonexistent/zode-terminal-test-program".to_string(),
                        args: Vec::new(),
                        title_override: None,
                    },
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    None,
                    cx,
                    vec![],
                    PathStyle::local(),
                )
            })
            .await;
        assert!(built.is_err(), "the program does not exist");

        // SAFETY: `close(-1)` only sets `errno`, and `raise` runs whatever
        // SIGCHLD handler is installed on this thread before it returns.
        let raised = unsafe {
            libc::close(-1);
            libc::raise(libc::SIGCHLD)
        };
        let errno = std::io::Error::last_os_error().raw_os_error();
        assert_eq!(raised, 0);
        assert_eq!(errno, Some(libc::EBADF), "errno survives the signal");
    }

    fn init_ctrl_click_hyperlink_test(cx: &mut TestAppContext, output: &[u8]) -> Entity<Terminal> {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });

        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        terminal.update(cx, |terminal, cx| {
            terminal.write_output(output, cx);
        });

        cx.run_until_parked();

        terminal.update(cx, |terminal, _cx| {
            let term_lock = terminal.term.lock();
            terminal.last_content = Terminal::make_content(&term_lock, &terminal.last_content);
            drop(term_lock);

            let terminal_bounds = TerminalBounds::new(
                px(20.0),
                px(10.0),
                bounds(point(px(0.0), px(0.0)), size(px(400.0), px(400.0))),
            );
            terminal.last_content.terminal_bounds = terminal_bounds;
            terminal.events.clear();
        });

        terminal
    }

    fn ctrl_mouse_down_at(
        terminal: &mut Terminal,
        position: Point<Pixels>,
        cx: &mut Context<Terminal>,
    ) {
        let mouse_down = MouseDownEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::secondary_key(),
            click_count: 1,
            first_mouse: true,
        };
        terminal.mouse_down(&mouse_down, cx);
    }

    fn ctrl_mouse_move_to(
        terminal: &mut Terminal,
        position: Point<Pixels>,
        cx: &mut Context<Terminal>,
    ) {
        let terminal_bounds = terminal.last_content.terminal_bounds.bounds;
        let drag_event = MouseMoveEvent {
            position,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::secondary_key(),
        };
        terminal.mouse_drag(&drag_event, terminal_bounds, cx);
    }

    fn ctrl_mouse_up_at(
        terminal: &mut Terminal,
        position: Point<Pixels>,
        cx: &mut Context<Terminal>,
    ) {
        let mouse_up = MouseUpEvent {
            button: MouseButton::Left,
            position,
            modifiers: Modifiers::secondary_key(),
            click_count: 1,
        };
        terminal.mouse_up(&mouse_up, cx);
    }

    /// `completion_rx` fires when the child process exits, which is not the same moment
    /// its bytes have been drained out of the PTY into the emulator grid that
    /// `get_content` reads. Waiting on the exit alone leaves the two orderings free to
    /// swap, and under a full-workspace `cargo nextest` run on Linux they do: the grid
    /// still read empty while the process was already reaped. Poll for the content
    /// instead of inferring it from the exit.
    async fn wait_for_terminal_content(
        terminal: &Entity<Terminal>,
        expected: &str,
        cx: &mut TestAppContext,
    ) -> String {
        let mut content = String::new();
        for _ in 0..200 {
            content = terminal.update(cx, |term, _| term.get_content());
            if content.contains(expected) {
                return content;
            }
            cx.background_executor
                .timer(Duration::from_millis(10))
                .await;
        }
        panic!("timed out waiting for {expected:?} in terminal content, got: {content:?}");
    }

    #[gpui::test]
    async fn test_basic_terminal(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (terminal, completion_rx) = build_test_terminal(cx, "echo", &["hello"]).await;
        assert_eq!(
            completion_rx.recv().await.unwrap(),
            Some(ExitStatus::default())
        );
        let content = wait_for_terminal_content(&terminal, "hello", cx).await;
        assert_eq!(content.trim(), "hello");

        // Inject additional output directly into the emulator (display-only path)
        terminal.update(cx, |term, cx| {
            term.write_output(b"\nfrom_injection", cx);
        });

        let content_after = terminal.update(cx, |term, _| term.get_content());
        assert!(
            content_after.contains("from_injection"),
            "expected injected output to appear, got: {content_after}"
        );
    }

    // TODO should be tested on Linux too, but does not work there well
    #[cfg(target_os = "macos")]
    #[gpui::test(iterations = 10)]
    async fn test_terminal_eof(cx: &mut TestAppContext) {
        init_test(cx);

        cx.executor().allow_parking();

        let (completion_tx, completion_rx) = smol::channel::unbounded();
        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::System,
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    Some(completion_tx),
                    cx,
                    Vec::new(),
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        // Build an empty command, which will result in a tty shell spawned.
        let terminal = cx.new(|cx| builder.subscribe(cx));

        let (event_tx, event_rx) = smol::channel::unbounded::<Event>();
        cx.update(|cx| {
            cx.subscribe(&terminal, move |_, e, _| {
                event_tx.send_blocking(e.clone()).unwrap();
            })
        })
        .detach();
        cx.background_spawn(async move {
            assert_eq!(
                completion_rx.recv().await.unwrap(),
                Some(ExitStatus::default()),
                "EOF should result in the tty shell exiting successfully",
            );
        })
        .detach();

        let first_event = event_rx.recv().await.expect("No wakeup event received");

        terminal.update(cx, |terminal, _| {
            let success = terminal.try_keystroke(&Keystroke::parse("ctrl-c").unwrap(), false);
            assert!(success, "Should have registered ctrl-c sequence");
        });
        terminal.update(cx, |terminal, _| {
            let success = terminal.try_keystroke(&Keystroke::parse("ctrl-d").unwrap(), false);
            assert!(success, "Should have registered ctrl-d sequence");
        });

        let mut all_events = vec![first_event];
        while let Ok(new_event) = event_rx.recv().await {
            all_events.push(new_event.clone());
            if new_event == Event::CloseTerminal {
                break;
            }
        }
        assert!(
            all_events.contains(&Event::CloseTerminal),
            "EOF command sequence should have triggered a TTY terminal exit, but got events: {all_events:?}",
        );
    }

    #[cfg(not(target_os = "windows"))]
    #[gpui::test(iterations = 10)]
    async fn test_terminal_closes_after_nonzero_exit(cx: &mut TestAppContext) {
        init_test(cx);

        cx.executor().allow_parking();

        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::System,
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    vec![],
                    0,
                    false,
                    0,
                    None,
                    cx,
                    Vec::new(),
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        let terminal = cx.new(|cx| builder.subscribe(cx));

        let (event_tx, event_rx) = smol::channel::unbounded::<Event>();
        cx.update(|cx| {
            cx.subscribe(&terminal, move |_, e, _| {
                event_tx.send_blocking(e.clone()).unwrap();
            })
        })
        .detach();

        let first_event = event_rx.recv().await.expect("No wakeup event received");

        terminal.update(cx, |terminal, _| {
            terminal.input(b"false\r".to_vec());
        });
        cx.executor().timer(Duration::from_millis(500)).await;
        terminal.update(cx, |terminal, _| {
            terminal.input(b"exit\r".to_vec());
        });

        let mut all_events = vec![first_event];
        while let Ok(new_event) = event_rx.recv().await {
            all_events.push(new_event.clone());
            if new_event == Event::CloseTerminal {
                break;
            }
        }
        assert!(
            all_events.contains(&Event::CloseTerminal),
            "Shell exiting after `false && exit` should close terminal, but got events: {all_events:?}",
        );
    }

    #[gpui::test(iterations = 10)]
    async fn test_terminal_no_exit_on_spawn_failure(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        let (completion_tx, completion_rx) = smol::channel::unbounded();
        let (program, args) = ShellBuilder::new(&Shell::System, false)
            .build(Some("asdasdasdasd".to_owned()), &["@@@@@".to_owned()]);
        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    None,
                    task::Shell::WithArguments {
                        program,
                        args,
                        title_override: None,
                    },
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    Vec::new(),
                    0,
                    false,
                    0,
                    Some(completion_tx),
                    cx,
                    Vec::new(),
                    PathStyle::local(),
                )
            })
            .await
            .unwrap();
        let terminal = cx.new(|cx| builder.subscribe(cx));

        let all_events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        cx.update({
            let all_events = all_events.clone();
            |cx| {
                cx.subscribe(&terminal, move |_, e, _| {
                    all_events.lock().push(e.clone());
                })
            }
        })
        .detach();
        let completion_check_task = cx.background_spawn(async move {
            // The channel may be closed if the terminal is dropped before sending
            // the completion signal, which can happen with certain task scheduling orders.
            let exit_status = completion_rx.recv().await.ok().flatten();
            if let Some(exit_status) = exit_status {
                assert!(
                    !exit_status.success(),
                    "Wrong shell command should result in a failure"
                );
                #[cfg(target_os = "windows")]
                assert_eq!(exit_status.code(), Some(1));
                #[cfg(not(target_os = "windows"))]
                assert_eq!(exit_status.code(), Some(127)); // code 127 means "command not found" on Unix
            }
        });

        completion_check_task.await;
        cx.executor().timer(Duration::from_millis(500)).await;

        assert!(
            !all_events
                .lock()
                .iter()
                .any(|event| event == &Event::CloseTerminal),
            "Wrong shell command should update the title but not should not close the terminal to show the error message, but got events: {all_events:?}",
        );
    }

    #[test]
    fn test_insert_zed_terminal_env_blanks_alacritty_identity() {
        // The pty backend advertises an Alacritty window id that zode cannot live up to,
        // and inherited values must not survive either.
        let mut env = HashMap::from_iter([
            ("ALACRITTY_WINDOW_ID".to_string(), "21474836553".to_string()),
            ("WINDOWID".to_string(), "21474836553".to_string()),
        ]);

        insert_zed_terminal_env(&mut env, &"0.1.0");

        assert_eq!(env.get("ALACRITTY_WINDOW_ID").map(String::as_str), Some(""));
        assert_eq!(env.get("WINDOWID").map(String::as_str), Some(""));
        assert_eq!(env.get("TERM_PROGRAM").map(String::as_str), Some("zode"));
        assert_eq!(env.get("ZODE_TERM").map(String::as_str), Some("true"));
        assert!(!env.contains_key("ZED_TERM"));
    }

    #[test]
    fn test_rgb_for_index() {
        // Test every possible value in the color cube.
        for i in 16..=231 {
            let (r, g, b) = rgb_for_index(i);
            assert_eq!(i, 16 + 36 * r + 6 * g + b);
        }
    }

    #[gpui::test]
    fn test_mouse_to_cell_test(mut rng: StdRng) {
        const ITERATIONS: usize = 10;
        const PRECISION: usize = 1000;

        for _ in 0..ITERATIONS {
            let viewport_cells = rng.random_range(15..20);
            let cell_size =
                rng.random_range(5 * PRECISION..20 * PRECISION) as f32 / PRECISION as f32;

            let size = crate::TerminalBounds {
                cell_width: Pixels::from(cell_size),
                line_height: Pixels::from(cell_size),
                bounds: bounds(
                    Point::default(),
                    size(
                        Pixels::from(cell_size * (viewport_cells as f32)),
                        Pixels::from(cell_size * (viewport_cells as f32)),
                    ),
                ),
            };

            let cells = get_cells(size, &mut rng);
            let content = convert_cells_to_content(size, &cells);

            for row in 0..(viewport_cells - 1) {
                let row = row as usize;
                for col in 0..(viewport_cells - 1) {
                    let col = col as usize;

                    let row_offset = rng.random_range(0..PRECISION) as f32 / PRECISION as f32;
                    let col_offset = rng.random_range(0..PRECISION) as f32 / PRECISION as f32;

                    let mouse_pos = point(
                        Pixels::from(col as f32 * cell_size + col_offset),
                        Pixels::from(row as f32 * cell_size + row_offset),
                    );

                    let content_index =
                        content_index_for_mouse(mouse_pos, &content.terminal_bounds);
                    let mouse_cell = content.cells[content_index].c;
                    let real_cell = cells[row][col];

                    assert_eq!(mouse_cell, real_cell);
                }
            }
        }
    }

    #[gpui::test]
    fn test_mouse_to_cell_clamp(mut rng: StdRng) {
        let size = crate::TerminalBounds {
            cell_width: Pixels::from(10.),
            line_height: Pixels::from(10.),
            bounds: bounds(
                Point::default(),
                size(Pixels::from(100.), Pixels::from(100.)),
            ),
        };

        let cells = get_cells(size, &mut rng);
        let content = convert_cells_to_content(size, &cells);

        assert_eq!(
            content.cells[content_index_for_mouse(
                point(Pixels::from(-10.), Pixels::from(-10.)),
                &content.terminal_bounds,
            )]
            .c,
            cells[0][0]
        );
        assert_eq!(
            content.cells[content_index_for_mouse(
                point(Pixels::from(1000.), Pixels::from(1000.)),
                &content.terminal_bounds,
            )]
            .c,
            cells[9][9]
        );
    }

    fn get_cells(size: TerminalBounds, rng: &mut StdRng) -> Vec<Vec<char>> {
        let mut cells = Vec::new();

        for _ in 0..size.num_lines() {
            let mut row_vec = Vec::new();
            for _ in 0..size.num_columns() {
                let cell_char = rng.sample(distr::Alphanumeric) as char;
                row_vec.push(cell_char)
            }
            cells.push(row_vec)
        }

        cells
    }

    fn convert_cells_to_content(
        terminal_bounds: TerminalBounds,
        cells: &[Vec<char>],
    ) -> TerminalContent {
        let mut ic = Vec::new();

        for (index, row) in cells.iter().enumerate() {
            for (cell_index, cell_char) in row.iter().enumerate() {
                ic.push(IndexedCell {
                    point: AlacPoint::new(Line(index as i32), Column(cell_index)),
                    cell: Cell {
                        c: *cell_char,
                        ..Default::default()
                    },
                });
            }
        }

        TerminalContent {
            cells: ic,
            terminal_bounds,
            ..Default::default()
        }
    }

    #[gpui::test]
    async fn test_write_output_converts_lf_to_crlf(cx: &mut TestAppContext) {
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // Test simple LF conversion
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"line1\nline2\n", cx);
        });

        // Get the content by directly accessing the term
        let content = terminal.update(cx, |terminal, _cx| {
            let term = terminal.term.lock_unfair();
            Terminal::make_content(&term, &terminal.last_content)
        });

        // If LF is properly converted to CRLF, each line should start at column 0
        // The diagonal staircase bug would cause increasing column positions

        // Get the cells and check that lines start at column 0
        let cells = &content.cells;
        let mut line1_col0 = false;
        let mut line2_col0 = false;

        for cell in cells {
            if cell.c == 'l' && cell.point.column.0 == 0 {
                if cell.point.line.0 == 0 && !line1_col0 {
                    line1_col0 = true;
                } else if cell.point.line.0 == 1 && !line2_col0 {
                    line2_col0 = true;
                }
            }
        }

        assert!(line1_col0, "First line should start at column 0");
        assert!(line2_col0, "Second line should start at column 0");
    }

    fn remote_backed_terminal(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Terminal>,
        futures::channel::mpsc::UnboundedReceiver<RemoteTerminalCommand>,
    ) {
        let (commands, commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        (terminal, commands_rx)
    }

    #[gpui::test]
    async fn test_remote_output_is_not_given_carriage_returns(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"ab\ncd", cx);
        });
        let content = terminal.update(cx, |terminal, _cx| {
            let term = terminal.term.lock_unfair();
            Terminal::make_content(&term, &terminal.last_content)
        });
        // Without a carriage return the line feed only moves down, so the
        // second line starts where the first ended: this is what a real pty
        // sends and what the emulator must be shown as it is.
        let column_of = |character: char| {
            content
                .cells
                .iter()
                .find(|cell| cell.c == character)
                .map(|cell| (cell.point.line.0, cell.point.column.0))
        };
        assert_eq!(column_of('a'), Some((0, 0)));
        assert_eq!(column_of('c'), Some((1, 2)));
    }

    #[gpui::test]
    async fn test_remote_output_split_anywhere_draws_the_same_as_whole(cx: &mut TestAppContext) {
        let whole: &[u8] = "\x1b[31mX\x1b[0m é€ end".as_bytes();
        let cells_after = |cx: &mut TestAppContext, chunks: Vec<&[u8]>| {
            let (terminal, _commands) = remote_backed_terminal(cx);
            for chunk in chunks {
                terminal.update(cx, |terminal, cx| terminal.feed_remote_output(chunk, cx));
            }
            terminal.update(cx, |terminal, _| {
                let term = terminal.term.lock_unfair();
                Terminal::make_content(&term, &terminal.last_content)
                    .cells
                    .into_iter()
                    .map(|cell| (cell.point, cell.c, cell.fg))
                    .collect::<Vec<_>>()
            })
        };
        let expected = cells_after(cx, vec![whole]);
        // Inside the escape sequence, and inside the three-byte euro sign.
        let euro_start = whole
            .windows(3)
            .position(|window| window == "€".as_bytes())
            .expect("the euro sign is in the text");
        for split in [3, 4, euro_start + 1, euro_start + 2] {
            let (first, second) = whole.split_at(split);
            assert_eq!(
                cells_after(cx, vec![first, second]),
                expected,
                "split at byte {split}"
            );
        }
        // One byte at a time is the worst case.
        let singles: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(cells_after(cx, singles), expected);
    }

    #[gpui::test]
    async fn test_a_snapshot_that_starts_with_a_reset_replaces_the_screen(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"old text", cx);
            terminal.feed_remote_output(b"\x1bcnew", cx);
        });
        let content = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(content.contains("new"), "{content}");
        assert!(!content.contains("old"), "{content}");
    }

    #[gpui::test]
    async fn test_remote_backed_input_and_resize_leave_on_the_channel(cx: &mut TestAppContext) {
        let window = cx.add_empty_window();
        let (commands, mut commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = window.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        terminal.update_in(window, |terminal, window, cx| {
            terminal.input(b"ls\r".to_vec());
            terminal.set_size(TerminalBounds::new(
                px(10.),
                px(5.),
                bounds(Point::default(), size(px(500.), px(200.))),
            ));
            // The resize is applied when the view next draws.
            terminal.sync(window, cx);
        });
        assert_eq!(
            commands_rx.try_recv().ok(),
            Some(RemoteTerminalCommand::Input(b"ls\r".to_vec()))
        );
        assert_eq!(
            commands_rx.try_recv().ok(),
            Some(RemoteTerminalCommand::Resize {
                columns: 100,
                rows: 20
            })
        );
        assert!(!terminal.read_with(window, |terminal, _| terminal.is_pty_backed()));
    }

    /// A remote-backed terminal 20 columns by 4 rows, each cell 5 by 10
    /// pixels, in a window so that it can be drawn.
    fn remote_backed_terminal_in_window(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Terminal>,
        futures::channel::mpsc::UnboundedReceiver<RemoteTerminalCommand>,
        &mut gpui::VisualTestContext,
    ) {
        let window = cx.add_empty_window();
        let (commands, mut commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = window.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        terminal.update_in(window, |terminal, window, cx| {
            terminal.set_size(TerminalBounds::new(
                px(10.),
                px(5.),
                bounds(Point::default(), size(px(100.), px(40.))),
            ));
            terminal.sync(window, cx);
        });
        assert_eq!(
            commands_rx.try_recv().ok(),
            Some(RemoteTerminalCommand::Resize {
                columns: 20,
                rows: 4
            })
        );
        (terminal, commands_rx, window)
    }

    fn set_terminal_settings(
        cx: &mut gpui::VisualTestContext,
        update: impl FnOnce(&mut settings::TerminalSettingsContent),
    ) {
        cx.update(|_, cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |content| {
                    update(content.terminal.get_or_insert_default())
                });
            });
        });
    }

    /// Feeds output and draws, as a frame after the output arrived would.
    fn feed_and_draw(
        terminal: &Entity<Terminal>,
        output: impl AsRef<[u8]>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<PredictionOverlay> {
        terminal.update_in(cx, |terminal, window, cx| {
            terminal.feed_remote_output(output.as_ref(), cx);
            terminal.sync(window, cx);
            terminal.last_content().prediction.clone()
        })
    }

    fn type_and_draw(
        terminal: &Entity<Terminal>,
        input: &[u8],
        cx: &mut gpui::VisualTestContext,
    ) -> Option<PredictionOverlay> {
        terminal.update_in(cx, |terminal, window, cx| {
            terminal.input(input.to_vec());
            terminal.sync(window, cx);
            terminal.last_content().prediction.clone()
        })
    }

    /// A terminal that draws what is typed ahead, at a prompt on its third
    /// line. That takes a line that was seen to come back, and a prompt that
    /// has been on screen for a moment.
    fn terminal_that_draws_ahead(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Terminal>,
        futures::channel::mpsc::UnboundedReceiver<RemoteTerminalCommand>,
        &mut gpui::VisualTestContext,
    ) {
        let (terminal, mut commands, cx) = remote_backed_terminal_in_window(cx);
        set_terminal_settings(cx, |terminal| {
            terminal.predictive_echo = Some(settings::PredictiveEcho::Always)
        });
        feed_and_draw(&terminal, "$ ", cx);
        type_and_draw(&terminal, b"\r", cx);
        feed_and_draw(&terminal, "\r\n$ ", cx);
        cx.executor().advance_clock(Duration::from_millis(200));
        type_and_draw(&terminal, b"a", cx);
        feed_and_draw(&terminal, "a", cx);
        type_and_draw(&terminal, b"\r", cx);
        feed_and_draw(&terminal, "\r\n$ ", cx);
        cx.executor().advance_clock(Duration::from_millis(200));
        inputs(&mut commands);
        (terminal, commands, cx)
    }

    fn inputs(
        commands: &mut futures::channel::mpsc::UnboundedReceiver<RemoteTerminalCommand>,
    ) -> Vec<String> {
        let mut inputs = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let RemoteTerminalCommand::Input(bytes) = command {
                inputs.push(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
        inputs
    }

    fn image_cells(
        terminal: &Entity<Terminal>,
        cx: &mut gpui::VisualTestContext,
    ) -> Vec<(i32, usize, ImageCell)> {
        terminal.read_with(cx, |terminal, _| {
            terminal
                .last_content()
                .cells
                .iter()
                .filter_map(|indexed| {
                    Some((
                        indexed.point.line.0,
                        indexed.point.column.0,
                        ImageCell::of(&indexed.cell)?,
                    ))
                })
                .collect()
        })
    }

    #[gpui::test]
    async fn test_typing_is_not_guessed_unless_the_setting_asks_for_it(cx: &mut TestAppContext) {
        init_test(cx);
        let (terminal, _commands, cx) = remote_backed_terminal_in_window(cx);
        assert!(!terminal.read_with(cx, |terminal, _| terminal.predicts_typing()));

        feed_and_draw(&terminal, "$ ", cx);
        assert_eq!(type_and_draw(&terminal, b"l", cx), None);
        feed_and_draw(&terminal, "l", cx);
        assert_eq!(type_and_draw(&terminal, b"s", cx), None);
    }

    #[gpui::test]
    async fn test_a_terminal_nobody_types_into_guesses_nothing(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |content| {
                    content.terminal.get_or_insert_default().predictive_echo =
                        Some(settings::PredictiveEcho::Always)
                });
            });
        });
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        assert!(!terminal.read_with(cx, |terminal, _| terminal.predicts_typing()));
    }

    #[gpui::test]
    async fn test_what_is_typed_is_drawn_until_its_echo_arrives(cx: &mut TestAppContext) {
        init_test(cx);
        let (terminal, mut commands, cx) = terminal_that_draws_ahead(cx);
        assert!(terminal.read_with(cx, |terminal, _| terminal.predicts_typing()));

        // Nothing is drawn before the far side has echoed something typed: a
        // password prompt echoes nothing.
        assert_eq!(type_and_draw(&terminal, b"l", cx), None);
        assert_eq!(feed_and_draw(&terminal, "l", cx), None);

        assert_eq!(
            type_and_draw(&terminal, b"s", cx),
            Some(PredictionOverlay {
                line: 2,
                cells: vec![(3, PredictedCell::Typed('s'))],
                cursor_column: 4,
            })
        );
        // What was typed still goes to the far side as it was typed.
        assert_eq!(inputs(&mut commands), ["l", "s"]);

        assert_eq!(feed_and_draw(&terminal, "s", cx), None);
        assert_eq!(
            terminal
                .read_with(cx, |terminal, _| terminal.visible_content())
                .trim_end(),
            "$\n$ a\n$ ls"
        );
    }

    #[gpui::test]
    async fn test_a_guess_whose_echo_never_comes_is_taken_off_the_screen(cx: &mut TestAppContext) {
        init_test(cx);
        let (terminal, _commands, cx) = terminal_that_draws_ahead(cx);
        type_and_draw(&terminal, b"l", cx);
        feed_and_draw(&terminal, "l", cx);
        assert!(type_and_draw(&terminal, b"s", cx).is_some());

        let redraws = Arc::new(AtomicUsize::new(0));
        let _subscription = cx.update(|_, cx| {
            cx.observe(&terminal, {
                let redraws = redraws.clone();
                move |_, _| {
                    redraws.fetch_add(1, Ordering::Relaxed);
                }
            })
        });
        cx.executor().advance_clock(Duration::from_secs(4));
        cx.run_until_parked();
        assert!(
            redraws.load(Ordering::Relaxed) > 0,
            "the terminal asks to be drawn again"
        );
        let prediction = terminal.update_in(cx, |terminal, window, cx| {
            terminal.sync(window, cx);
            terminal.last_content().prediction.clone()
        });
        assert_eq!(prediction, None);
    }

    #[gpui::test]
    async fn test_turning_the_setting_off_takes_a_guess_off_the_screen(cx: &mut TestAppContext) {
        init_test(cx);
        let (terminal, _commands, cx) = terminal_that_draws_ahead(cx);
        type_and_draw(&terminal, b"l", cx);
        feed_and_draw(&terminal, "l", cx);
        assert!(type_and_draw(&terminal, b"s", cx).is_some());

        set_terminal_settings(cx, |terminal| {
            terminal.predictive_echo = Some(settings::PredictiveEcho::Off)
        });
        let prediction = terminal.update_in(cx, |terminal, window, cx| {
            terminal.sync(window, cx);
            terminal.last_content().prediction.clone()
        });
        assert_eq!(prediction, None);
        assert!(!terminal.read_with(cx, |terminal, _| terminal.predicts_typing()));
    }

    #[gpui::test]
    async fn test_a_picture_that_arrives_before_the_first_layout_takes_the_cells_of_its_size(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (commands, _commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // Nothing has laid the terminal out, so it has the size it was made
        // with: cells of 5 by 5 pixels. 20 by 10 pixels is four cells by two.
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(iterm_file(20, 10).as_bytes(), cx);
        });
        let image_cells = terminal.read_with(cx, |terminal, _| {
            let term = terminal.term.lock();
            let grid = term.grid();
            (0..3)
                .map(|line| {
                    (0..6)
                        .filter(|column| {
                            ImageCell::of(&grid[Line(line)][Column(*column)]).is_some()
                        })
                        .count()
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(image_cells, [4, 4, 0]);
    }

    #[gpui::test]
    async fn test_a_picture_written_to_a_display_only_terminal_is_placed(cx: &mut TestAppContext) {
        init_test(cx);
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        let image_columns = |terminal: &Entity<Terminal>, cx: &mut TestAppContext| {
            terminal.read_with(cx, |terminal, _| {
                let term = terminal.term.lock();
                let row = &term.grid()[Line(0)];
                (0..term.columns())
                    .filter(|column| ImageCell::of(&row[Column(*column)]).is_some())
                    .collect::<Vec<_>>()
            })
        };

        // Cells of 5 by 5 pixels: the picture is two cells by one. It comes
        // in two pieces, as output does.
        let picture = iterm_file(10, 5);
        let (start, end) = picture.split_at(picture.len() / 2);
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(format!("ab{start}").as_bytes(), cx);
            terminal.write_output(format!("{end}cd\nef").as_bytes(), cx);
        });
        assert_eq!(image_columns(&terminal, cx), [2, 3]);
        assert_eq!(
            terminal
                .read_with(cx, |terminal, _| terminal.visible_content())
                .trim_end(),
            "ab  cd\nef"
        );
    }

    #[gpui::test]
    async fn test_a_picture_in_the_output_takes_cells_and_is_sized_in_cells(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (terminal, mut commands, cx) = remote_backed_terminal_in_window(cx);

        // 20 by 20 pixels with cells of 5 by 10: four columns, two rows.
        feed_and_draw(&terminal, format!("ab{}cd", iterm_file(20, 20)), cx);
        let cells = image_cells(&terminal, cx);
        assert_eq!(
            cells
                .iter()
                .map(|(line, column, image)| (*line, *column, image.column, image.row))
                .collect::<Vec<_>>(),
            [
                (0, 2, 0, 0),
                (0, 3, 1, 0),
                (0, 4, 2, 0),
                (0, 5, 3, 0),
                (1, 2, 0, 1),
                (1, 3, 1, 1),
                (1, 4, 2, 1),
                (1, 5, 3, 1)
            ]
        );
        let placed = terminal
            .read_with(cx, |terminal, _| {
                terminal.images().placement(cells[0].2.placement)
            })
            .expect("the picture the cells name");
        assert_eq!((placed.columns, placed.rows), (4.0, 2.0));
        assert_eq!(
            terminal.read_with(cx, |terminal, _| terminal.visible_content()),
            "ab\n      cd\n\n"
        );

        // A program asks what the terminal is before it prints a sixel.
        feed_and_draw(&terminal, "\x1b[c", cx);
        cx.run_until_parked();
        assert_eq!(inputs(&mut commands), ["\x1b[?62;4c"]);

        drop(terminal);
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_a_picture_left_unfinished_by_a_program_that_ended_is_not_drawn(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (terminal, _commands, cx) = remote_backed_terminal_in_window(cx);
        let file = png(10, 20, [1, 2, 3, 255]);
        let (parts, end) = iterm_multipart(file.len() as u64, &file);

        feed_and_draw(&terminal, &parts, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.remote_process_exited(Some(0), cx)
        });
        feed_and_draw(&terminal, &end, cx);

        assert_eq!(image_cells(&terminal, cx), []);
    }

    #[gpui::test]
    async fn test_with_pictures_turned_off_the_output_is_left_alone(cx: &mut TestAppContext) {
        init_test(cx);
        let (terminal, mut commands, cx) = remote_backed_terminal_in_window(cx);
        set_terminal_settings(cx, |terminal| terminal.inline_images = Some(false));

        feed_and_draw(&terminal, format!("ab{}cd\x1b[c", iterm_file(20, 20)), cx);
        cx.run_until_parked();
        assert_eq!(image_cells(&terminal, cx), []);
        assert!(terminal.read_with(cx, |terminal, _| terminal.images().is_empty()));
        assert_eq!(
            terminal
                .read_with(cx, |terminal, _| terminal.visible_content())
                .trim_end(),
            "abcd"
        );
        assert_eq!(inputs(&mut commands), ["\x1b[?6c"]);

        // Turned back on, the next picture is drawn.
        set_terminal_settings(cx, |terminal| terminal.inline_images = Some(true));
        feed_and_draw(&terminal, iterm_file(5, 10), cx);
        assert_eq!(image_cells(&terminal, cx).len(), 1);
    }

    #[gpui::test]
    async fn test_a_picture_is_answered_live_but_not_when_old_output_is_replayed(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        let (terminal, mut commands, cx) = remote_backed_terminal_in_window(cx);

        let picture = kitty_png("a=T,f=100,i=5", 5, 10);
        terminal.update(cx, |terminal, cx| {
            terminal.replay_output(picture.as_bytes(), cx)
        });
        cx.run_until_parked();
        assert_eq!(inputs(&mut commands), [] as [&str; 0]);

        feed_and_draw(&terminal, &picture, cx);
        cx.run_until_parked();
        assert_eq!(inputs(&mut commands), ["\x1b_Gi=5;OK\x1b\\"]);
        // Both were drawn: a replay only keeps the answer back.
        assert_eq!(image_cells(&terminal, cx).len(), 2);
    }

    #[gpui::test]
    async fn test_a_synchronized_update_the_program_never_ends_is_ended_after_a_timeout(
        cx: &mut TestAppContext,
    ) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"before\x1b[?2026hheld back", cx);
        });
        let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(
            screen.contains("before") && !screen.contains("held back"),
            "an open update holds output back: {screen:?}"
        );

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(
            screen.contains("held back"),
            "a program that died inside an update must not freeze the screen: {screen:?}"
        );

        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\r\nprompt$ ", cx);
        });
        let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(screen.contains("prompt$"), "{screen:?}");
    }

    #[gpui::test]
    async fn test_an_update_that_ends_in_time_arms_no_timeout(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[?2026hdrawn\x1b[?2026l", cx);
        });
        let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(screen.contains("drawn"), "{screen:?}");
        assert!(
            terminal.read_with(cx, |terminal, _| terminal.remote_sync_expiry.is_none()),
            "nothing is left to expire once the update ended"
        );
    }

    #[gpui::test]
    async fn test_a_second_update_replaces_the_timeout_of_the_first(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        let held_back = |cx: &mut TestAppContext| {
            let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
            !screen.contains("first") && !screen.contains("second")
        };
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[?2026hfirst", cx);
        });
        let first = terminal.read_with(cx, |terminal, _| {
            terminal
                .remote_sync_expiry
                .as_ref()
                .map(|expiry| expiry.deadline)
        });
        assert!(first.is_some(), "an open update is being timed");

        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[?2026hsecond", cx);
        });
        let second = terminal.read_with(cx, |terminal, _| {
            terminal
                .remote_sync_expiry
                .as_ref()
                .map(|expiry| expiry.deadline)
        });
        assert!(second > first, "a new update gets a fresh timeout");

        // Past when the first update would have ended, and before the second
        // does: only the timer of the second may be running.
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(
            held_back(cx),
            "the first timeout must not end an update that was begun again since"
        );

        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        let screen = terminal.read_with(cx, |terminal, _| terminal.visible_content());
        assert!(
            screen.contains("first") && screen.contains("second"),
            "the second timeout ends it: {screen:?}"
        );
    }

    #[gpui::test]
    async fn test_a_snapshot_with_no_history_leaves_out_the_scrollback(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        terminal.update(cx, |terminal, cx| {
            for number in 0..40 {
                terminal.feed_remote_output(format!("line{number:03}\r\n").as_bytes(), cx);
            }
        });
        let text = |snapshot: RemoteSnapshot| String::from_utf8_lossy(&snapshot.bytes).into_owned();
        let with_history = terminal.read_with(cx, |terminal, _| text(terminal.remote_snapshot()));
        let screen_only = terminal.read_with(cx, |terminal, _| {
            text(terminal.remote_snapshot_with_history(0))
        });
        assert!(with_history.contains("line001"), "scrollback is carried");
        assert!(!screen_only.contains("line001"), "{screen_only:?}");
        assert!(
            screen_only.contains("line039"),
            "the screen itself still is: {screen_only:?}"
        );
        assert!(screen_only.starts_with("\x1bc"));
        assert!(screen_only.len() < with_history.len());
    }

    #[gpui::test]
    async fn test_a_snapshot_says_whether_it_shows_the_alternate_screen(cx: &mut TestAppContext) {
        let (terminal, _commands) = remote_backed_terminal(cx);
        let state = |cx: &mut TestAppContext| {
            terminal.read_with(cx, |terminal, _| {
                (
                    terminal.remote_in_alternate_screen(),
                    terminal.remote_snapshot().alternate_screen,
                )
            })
        };
        terminal.update(cx, |terminal, cx| terminal.feed_remote_output(b"shell", cx));
        assert_eq!(state(cx), (false, false));
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[?1049hfull screen", cx)
        });
        assert_eq!(state(cx), (true, true));
        terminal.update(cx, |terminal, cx| {
            terminal.feed_remote_output(b"\x1b[?1049l", cx)
        });
        assert_eq!(state(cx), (false, false));
    }

    #[gpui::test]
    async fn test_a_new_size_wakes_a_terminal_whose_output_is_being_mirrored(
        cx: &mut TestAppContext,
    ) {
        let window = cx.add_empty_window();
        let (commands, _commands_rx) = futures::channel::mpsc::unbounded();
        let terminal = window.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions::default(),
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        let wakeups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let _subscription = window.update(|_, cx| {
            let wakeups = wakeups.clone();
            cx.subscribe(&terminal, move |_, event: &Event, _| {
                if matches!(event, Event::Wakeup) {
                    wakeups.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
        });
        let resize = |terminal: &Entity<Terminal>, width: f32, cx: &mut gpui::VisualTestContext| {
            terminal.update_in(cx, |terminal, window, cx| {
                terminal.set_size(TerminalBounds::new(
                    px(10.),
                    px(5.),
                    bounds(Point::default(), size(px(width), px(200.))),
                ));
                terminal.sync(window, cx);
            });
        };
        let wakeups_now = || wakeups.load(std::sync::atomic::Ordering::SeqCst);

        resize(&terminal, 500., window);
        assert_eq!(wakeups_now(), 0, "nobody is mirroring it, so nobody asks");

        let _tap = terminal.read_with(window, |terminal, _| terminal.remote_tap_slot.install());
        resize(&terminal, 600., window);
        assert_eq!(
            wakeups_now(),
            1,
            "a mirror learns of a resize without waiting for output"
        );
        resize(&terminal, 600., window);
        assert_eq!(wakeups_now(), 1, "the same size is not news");
    }

    #[gpui::test]
    async fn test_remote_process_exit_finishes_the_task(cx: &mut TestAppContext) {
        init_test(cx);
        let (commands, _commands_rx) = futures::channel::mpsc::unbounded();
        let (completion_tx, completion_rx) = smol::channel::unbounded();
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_remote_backed(
                commands,
                RemoteBackedOptions {
                    task: None,
                    completion_tx: Some(completion_tx),
                    title_override: Some("host".into()),
                    local_process: None,
                },
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });
        terminal.update(cx, |terminal, cx| {
            terminal.remote_process_exited(Some(3), cx)
        });
        let status = completion_rx.try_recv().expect("completion is reported");
        assert_eq!(status.and_then(|status| status.code()), Some(3));
    }

    #[gpui::test]
    async fn test_write_output_preserves_existing_crlf(cx: &mut TestAppContext) {
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // Test that existing CRLF doesn't get doubled
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"line1\r\nline2\r\n", cx);
        });

        // Get the content by directly accessing the term
        let content = terminal.update(cx, |terminal, _cx| {
            let term = terminal.term.lock_unfair();
            Terminal::make_content(&term, &terminal.last_content)
        });

        let cells = &content.cells;

        // Check that both lines start at column 0
        let mut found_lines_at_column_0 = 0;
        for cell in cells {
            if cell.c == 'l' && cell.point.column.0 == 0 {
                found_lines_at_column_0 += 1;
            }
        }

        assert!(
            found_lines_at_column_0 >= 2,
            "Both lines should start at column 0"
        );
    }

    #[gpui::test]
    async fn test_write_output_preserves_bare_cr(cx: &mut TestAppContext) {
        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // Test that bare CR (without LF) is preserved
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"hello\rworld", cx);
        });

        // Get the content by directly accessing the term
        let content = terminal.update(cx, |terminal, _cx| {
            let term = terminal.term.lock_unfair();
            Terminal::make_content(&term, &terminal.last_content)
        });

        let cells = &content.cells;

        // Check that we have "world" at the beginning of the line
        let mut text = String::new();
        for cell in cells.iter().take(5) {
            if cell.point.line.0 == 0 {
                text.push(cell.c);
            }
        }

        assert!(
            text.starts_with("world"),
            "Bare CR should allow overwriting: got '{}'",
            text
        );
    }

    #[gpui::test]
    async fn test_hyperlink_ctrl_click_same_position(cx: &mut TestAppContext) {
        let terminal = init_ctrl_click_hyperlink_test(cx, b"Visit https://zed.dev/ for more\r\n");

        terminal.update(cx, |terminal, cx| {
            let click_position = point(px(80.0), px(10.0));
            ctrl_mouse_down_at(terminal, click_position, cx);
            ctrl_mouse_up_at(terminal, click_position, cx);

            assert!(
                terminal
                    .events
                    .iter()
                    .any(|event| matches!(event, InternalEvent::ProcessHyperlink(_, true))),
                "Should have ProcessHyperlink event when ctrl+clicking on same hyperlink position"
            );
        });
    }

    #[gpui::test]
    async fn test_hyperlink_ctrl_click_drag_outside_bounds(cx: &mut TestAppContext) {
        let terminal = init_ctrl_click_hyperlink_test(
            cx,
            b"Visit https://zed.dev/ for more\r\nThis is another line\r\n",
        );

        terminal.update(cx, |terminal, cx| {
            let down_position = point(px(80.0), px(10.0));
            let up_position = point(px(10.0), px(50.0));

            ctrl_mouse_down_at(terminal, down_position, cx);
            ctrl_mouse_move_to(terminal, up_position, cx);
            ctrl_mouse_up_at(terminal, up_position, cx);

            assert!(
                !terminal
                    .events
                    .iter()
                    .any(|event| matches!(event, InternalEvent::ProcessHyperlink(_, _))),
                "Should NOT have ProcessHyperlink event when dragging outside the hyperlink"
            );
        });
    }

    #[gpui::test]
    async fn test_hyperlink_ctrl_click_drag_within_bounds(cx: &mut TestAppContext) {
        let terminal = init_ctrl_click_hyperlink_test(cx, b"Visit https://zed.dev/ for more\r\n");

        terminal.update(cx, |terminal, cx| {
            let down_position = point(px(70.0), px(10.0));
            let up_position = point(px(130.0), px(10.0));

            ctrl_mouse_down_at(terminal, down_position, cx);
            ctrl_mouse_move_to(terminal, up_position, cx);
            ctrl_mouse_up_at(terminal, up_position, cx);

            assert!(
                terminal
                    .events
                    .iter()
                    .any(|event| matches!(event, InternalEvent::ProcessHyperlink(_, true))),
                "Should have ProcessHyperlink event when dragging within hyperlink bounds"
            );
        });
    }

    /// Test that kill_active_task properly terminates both the foreground process
    /// and the shell, allowing wait_for_completed_task to complete and output to be captured.
    #[cfg(unix)]
    #[gpui::test]
    async fn test_kill_active_task_completes_and_captures_output(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        // Run a command that prints output then sleeps for a long time
        // The echo ensures we have output to capture before killing
        let (terminal, completion_rx) =
            build_test_terminal(cx, "echo", &["test_output_before_kill; sleep 60"]).await;

        // Wait for the echo's output to reach the grid before killing. A fixed
        // sleep races the same PTY drain `wait_for_terminal_content` exists for,
        // and picks an arbitrary number to race it with; polling makes the kill
        // genuinely happen after there is something to preserve.
        wait_for_terminal_content(&terminal, "test_output_before_kill", cx).await;

        // Kill the active task
        terminal.update(cx, |term, _cx| {
            term.kill_active_task();
        });

        // wait_for_completed_task should complete within a reasonable time (not hang)
        let completion_result = completion_rx.recv().await;
        assert!(
            completion_result.is_ok(),
            "wait_for_completed_task should complete after kill_active_task, but it timed out"
        );

        // The exit status should indicate the process was killed (not a clean exit)
        let exit_status = completion_result.unwrap();
        assert!(
            exit_status.is_some(),
            "Should have received an exit status after killing"
        );

        // Verify that output captured before killing is still available
        let content = terminal.update(cx, |term, _| term.get_content());
        assert!(
            content.contains("test_output_before_kill"),
            "Output from before kill should be captured, got: {content}"
        );
    }

    /// Test that kill_active_task on a task that's not running is a no-op
    #[gpui::test]
    async fn test_kill_active_task_on_completed_task_is_noop(cx: &mut TestAppContext) {
        cx.executor().allow_parking();

        // Run a command that exits immediately
        let (terminal, completion_rx) = build_test_terminal(cx, "echo", &["done"]).await;

        // Wait for the command to complete naturally
        let exit_status = completion_rx
            .recv()
            .await
            .expect("Should receive exit status");
        assert_eq!(exit_status, Some(ExitStatus::default()));

        // Now try to kill - should be a no-op since task already completed
        terminal.update(cx, |term, _cx| {
            term.kill_active_task();
        });

        // Content should still be there. Polled rather than read once: the exit
        // status above arrives when the child is reaped, which is not when its
        // bytes reach the grid -- see `wait_for_terminal_content`. A read here
        // times the two orderings against each other, and on Linux under a
        // full-workspace run it loses.
        //
        // Waiting after the kill is also the stronger assertion: a kill that had
        // wrongly discarded the output would leave this polling until it gives up.
        wait_for_terminal_content(&terminal, "done", cx).await;
    }

    // Phase 5 (multi-project-window-switching): a real measurement, not
    // inference, deciding whether shrinking a hibernated project's terminal
    // scrollback is worth building at all. See
    // plans/260805-1913-multi-project-window-switching/reports/terminal-memory-measurement.md
    // for the recorded numbers and the phase's decision. Run with
    // `--nocapture` to see the printed RSS deltas; the `history_size`
    // assertions are the only part of this that's a real correctness check
    // -- raw RSS is inherently noisy across machines, so it's printed for a
    // human to read into the report rather than asserted against a threshold.
    #[gpui::test]
    async fn test_scrollback_grid_memory_measurement(cx: &mut TestAppContext) {
        fn own_rss_bytes() -> u64 {
            let mut system = sysinfo::System::new();
            let pid = sysinfo::get_current_pid().expect("failed to get current process id");
            system.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&[pid]),
                false,
                sysinfo::ProcessRefreshKind::nothing().with_memory(),
            );
            system
                .process(pid)
                .map(|process| process.memory())
                .unwrap_or(0)
        }

        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });

        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // 200 columns, matching the plan's "10k lines x 200 cols" scenario --
        // row count barely matters here, scrollback capacity is independent
        // of the visible screen height.
        terminal.update(cx, |terminal, _| {
            terminal.term.lock().resize(TerminalBounds::new(
                px(20.0),
                px(10.0),
                bounds(point(px(0.), px(0.)), size(px(2000.), px(1000.))),
            ));
        });

        let rss_before_fill = own_rss_bytes();

        // `DEFAULT_SCROLL_HISTORY_LINES` (10_000, matching a fresh
        // interactive terminal's real default) caps how much of this
        // actually lands in scrollback -- write comfortably past it so the
        // grid is genuinely full, not partially warmed up.
        let mut generated = String::new();
        for line in 0..12_000 {
            generated.push_str(&format!(
                "line {line:05}: {}\n",
                "x".repeat(150) // ~200 cols total with the "line NNNNN: " prefix
            ));
        }
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(generated.as_bytes(), cx);
        });
        cx.run_until_parked();

        let history_size_filled =
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size());
        let rss_after_fill = own_rss_bytes();

        assert_eq!(
            history_size_filled, DEFAULT_SCROLL_HISTORY_LINES,
            "scrollback should have filled to the default cap, not partially"
        );

        // Step 2: does `set_options` with a smaller `scrolling_history`
        // actually shrink the grid, or just cap future growth?
        let shrunk_target = 2_000;
        terminal.update(cx, |terminal, _| {
            terminal.term_config.scrolling_history = shrunk_target;
            let config = terminal.term_config.clone();
            terminal.term.lock().set_options(config);
        });

        let history_size_shrunk =
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size());
        let rss_after_shrink = own_rss_bytes();

        assert!(
            history_size_shrunk <= shrunk_target,
            "set_options must shrink existing history immediately, not just cap future growth \
             (history_size={history_size_shrunk}, target={shrunk_target})"
        );

        // Step 3: if shrinking freed the underlying `Vec<Row<Cell>>`
        // allocations (confirmed by reading `Storage::shrink_lines` in the
        // vendored alacritty fork -- it calls `truncate()`, which drops
        // them) but RSS didn't drop, the likely explanation is the
        // allocator keeping those pages in its own free list for reuse
        // rather than returning them to the OS. Growing back to the
        // original size and comparing against `fill_delta` distinguishes
        // that from "the shrink didn't really free anything": a much
        // smaller second-fill delta means the allocator is satisfying the
        // regrowth from memory it already owns, not asking the OS for more.
        terminal.update(cx, |terminal, _| {
            terminal.term_config.scrolling_history = DEFAULT_SCROLL_HISTORY_LINES;
            let config = terminal.term_config.clone();
            terminal.term.lock().set_options(config);
        });
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(generated.as_bytes(), cx);
        });
        cx.run_until_parked();
        let history_size_regrown =
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size());
        let rss_after_regrow = own_rss_bytes();

        eprintln!(
            "PHASE5 MEASUREMENT: rss_before_fill={rss_before_fill} rss_after_fill={rss_after_fill} \
             fill_delta={} history_size_filled={history_size_filled} rss_after_shrink={rss_after_shrink} \
             shrink_delta={} history_size_shrunk={history_size_shrunk} rss_after_regrow={rss_after_regrow} \
             regrow_delta={} history_size_regrown={history_size_regrown}",
            rss_after_fill.saturating_sub(rss_before_fill),
            rss_after_fill.saturating_sub(rss_after_shrink),
            rss_after_regrow.saturating_sub(rss_after_shrink),
        );
    }

    /// FR3/FR6 (Phase 5): functional round-trip for
    /// `limit_scroll_history`/`restore_scroll_history_limit`, independent
    /// of the memory measurement above. Covers: shrinking caps existing
    /// history, restoring lifts the cap back to this terminal's own
    /// original value (not some shared default), a repeat `limit` call is
    /// a no-op that doesn't clobber the remembered original, and `restore`
    /// on a never-shrunk terminal is a no-op.
    #[gpui::test]
    async fn test_limit_and_restore_scroll_history(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
        });

        let terminal = cx.new(|cx| {
            TerminalBuilder::new_display_only(
                CursorShape::default(),
                AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                PathStyle::local(),
            )
            .unwrap()
            .subscribe(cx)
        });

        // Restoring a terminal that was never shrunk must be a no-op, not
        // a panic or a spurious `set_options` call with a garbage value.
        terminal.update(cx, |terminal, _| terminal.restore_scroll_history_limit());
        assert_eq!(
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size()),
            0,
            "restoring a never-shrunk terminal must be a no-op"
        );

        let mut generated = String::new();
        for line in 0..12_000 {
            generated.push_str(&format!("line {line}\n"));
        }
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(generated.as_bytes(), cx)
        });
        cx.run_until_parked();
        let original_history_size =
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size());
        assert_eq!(original_history_size, DEFAULT_SCROLL_HISTORY_LINES);

        terminal.update(cx, |terminal, _| terminal.limit_scroll_history(500));
        assert!(
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size()) <= 500,
            "limit_scroll_history must shrink existing history immediately"
        );

        // A repeat `limit` call must not overwrite the remembered
        // pre-hibernate value with the already-shrunk one -- if it did,
        // `restore` below would only bring the cap back to 100, not the
        // real original of 10_000.
        terminal.update(cx, |terminal, _| terminal.limit_scroll_history(100));
        assert!(
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size()) > 100,
            "a repeat limit_scroll_history call while already shrunk must be a no-op"
        );

        terminal.update(cx, |terminal, _| terminal.restore_scroll_history_limit());
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(generated.as_bytes(), cx)
        });
        cx.run_until_parked();
        assert_eq!(
            terminal.update(cx, |terminal, _| terminal.term.lock().history_size()),
            original_history_size,
            "restore_scroll_history_limit must lift the cap back to this terminal's own \
             original value, letting it regrow past the shrunk limit"
        );
    }

    mod perf {
        use super::super::*;
        use gpui::{
            Entity, Point, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualContext,
            VisualTestContext, point,
        };
        use util::default;
        use util_macros::perf;

        async fn init_scroll_perf_test(
            cx: &mut TestAppContext,
        ) -> (Entity<Terminal>, &mut VisualTestContext) {
            cx.update(|cx| {
                let settings_store = settings::SettingsStore::test(cx);
                cx.set_global(settings_store);
            });

            cx.executor().allow_parking();

            let window = cx.add_empty_window();
            let builder = window
                .update(|window, cx| {
                    let settings = TerminalSettings::get_global(cx);
                    let test_path_hyperlink_timeout_ms = 100;
                    TerminalBuilder::new(
                        None,
                        None,
                        task::Shell::System,
                        HashMap::default(),
                        CursorShape::default(),
                        AlternateScroll::On,
                        None,
                        settings.path_hyperlink_regexes.clone(),
                        test_path_hyperlink_timeout_ms,
                        false,
                        window.window_handle().window_id().as_u64(),
                        None,
                        cx,
                        vec![],
                        PathStyle::local(),
                    )
                })
                .await
                .unwrap();
            let terminal = window.new(|cx| builder.subscribe(cx));

            terminal.update(window, |term, cx| {
                term.write_output("long line ".repeat(1000).as_bytes(), cx);
            });

            (terminal, window)
        }

        #[perf]
        #[gpui::test]
        async fn scroll_long_line_benchmark(cx: &mut TestAppContext) {
            let (terminal, window) = init_scroll_perf_test(cx).await;
            let wobble = point(FIND_HYPERLINK_THROTTLE_PX, px(0.0));
            let mut scroll_by = |lines: i32| {
                window.update_window_entity(&terminal, |terminal, window, cx| {
                    let bounds = terminal.last_content.terminal_bounds.bounds;
                    let center = bounds.origin + bounds.center();
                    let position = center + wobble * lines as f32;

                    terminal.mouse_move(
                        &MouseMoveEvent {
                            position,
                            ..default()
                        },
                        cx,
                    );

                    terminal.scroll_wheel(
                        &ScrollWheelEvent {
                            position,
                            delta: ScrollDelta::Lines(Point::new(0.0, lines as f32)),
                            ..default()
                        },
                        1.0,
                    );

                    assert!(
                        terminal
                            .events
                            .iter()
                            .any(|event| matches!(event, InternalEvent::Scroll(_))),
                        "Should have Scroll event when scrolling within terminal bounds"
                    );
                    terminal.sync(window, cx);
                });
            };

            for _ in 0..20000 {
                scroll_by(1);
                scroll_by(-1);
            }
        }

        #[test]
        fn test_num_lines_float_precision() {
            let line_heights = [
                20.1f32, 16.7, 18.3, 22.9, 14.1, 15.6, 17.8, 19.4, 21.3, 23.7,
            ];
            for &line_height in &line_heights {
                for n in 1..=100 {
                    let height = n as f32 * line_height;
                    let bounds = TerminalBounds::new(
                        px(line_height),
                        px(8.0),
                        Bounds {
                            origin: Point::default(),
                            size: Size {
                                width: px(800.0),
                                height: px(height),
                            },
                        },
                    );
                    assert_eq!(
                        bounds.num_lines(),
                        n,
                        "num_lines() should be {n} for height={height}, line_height={line_height}"
                    );
                }
            }
        }

        #[test]
        fn test_num_columns_float_precision() {
            let cell_widths = [8.1f32, 7.3, 9.7, 6.9, 10.1];
            for &cell_width in &cell_widths {
                for n in 1..=200 {
                    let width = n as f32 * cell_width;
                    let bounds = TerminalBounds::new(
                        px(20.0),
                        px(cell_width),
                        Bounds {
                            origin: Point::default(),
                            size: Size {
                                width: px(width),
                                height: px(400.0),
                            },
                        },
                    );
                    assert_eq!(
                        bounds.num_columns(),
                        n,
                        "num_columns() should be {n} for width={width}, cell_width={cell_width}"
                    );
                }
            }
        }
    }

    /// The rate signal behind an agent's "is it answering" mark.
    ///
    /// The defect these pin: a single write was enough to read as busy, and
    /// these CLIs repaint while idle, so the mark flickered from ready to
    /// working with nothing being asked or answered. Counting writes is what
    /// separates a repaint from a response, and the counting has two edges
    /// worth holding -- the window it looks back over, and the ceiling that
    /// keeps a fast writer from costing one timestamp per write.
    mod pty_write_rate {
        use super::*;

        fn terminal(cx: &mut TestAppContext) -> Entity<Terminal> {
            cx.update(|cx| {
                let settings_store = settings::SettingsStore::test(cx);
                cx.set_global(settings_store);
            });
            cx.new(|cx| {
                TerminalBuilder::new_display_only(
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .unwrap()
                .subscribe(cx)
            })
        }

        #[gpui::test]
        async fn visible_content_holds_the_screen_and_not_the_scrollback(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, cx| {
                let rows = terminal.viewport_lines();
                let output: String = (0..rows * 3).map(|row| format!("row-{row}\r\n")).collect();
                terminal.write_output(output.as_bytes(), cx);

                let visible = terminal.visible_content();
                assert!(
                    visible.contains(&format!("row-{}", rows * 3 - 1)),
                    "the newest row is on screen"
                );
                assert!(!visible.contains("row-0\n"), "scrollback is not searched");
                assert!(visible.lines().count() <= rows);
                assert!(terminal.get_content().contains("row-0\n"));
            });
        }

        #[gpui::test]
        async fn a_fresh_terminal_has_written_nothing(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                assert_eq!(terminal.pty_writes_within(Duration::from_secs(1)), 0);
            });
        }

        #[gpui::test]
        async fn one_repaint_is_one_write(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                terminal.record_pty_output();
                assert_eq!(
                    terminal.pty_writes_within(Duration::from_secs(1)),
                    1,
                    "an idle TUI redrawing its prompt must not look like a stream"
                );
            });
        }

        /// Nothing counts once it falls out of the window, which is what lets
        /// the mark settle back to ready when the answer ends.
        #[gpui::test]
        async fn writes_outside_the_window_do_not_count(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                for _ in 0..5 {
                    terminal.record_pty_output();
                }
                assert_eq!(terminal.pty_writes_within(Duration::from_secs(1)), 5);
                assert_eq!(
                    terminal.pty_writes_within(Duration::ZERO),
                    0,
                    "a window that has already closed holds nothing"
                );
            });
        }

        /// A streaming agent writes hundreds of times a second. The history is
        /// capped so that costs sixteen timestamps, not hundreds.
        #[gpui::test]
        async fn a_fast_writer_costs_a_fixed_amount(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                for _ in 0..500 {
                    terminal.record_pty_output();
                }
                assert_eq!(
                    terminal.pty_writes_within(Duration::from_secs(1)),
                    PTY_OUTPUT_HISTORY,
                    "the count saturates rather than growing with the writer"
                );
                assert_eq!(terminal.recent_pty_output.len(), PTY_OUTPUT_HISTORY);
            });
        }

        /// The window is stamped from the executor's clock, not the wall
        /// clock, so a test can expire it without waiting in real time.
        #[gpui::test]
        async fn writes_age_out_on_the_executor_clock(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                for _ in 0..5 {
                    terminal.record_pty_output();
                }
                assert_eq!(terminal.pty_writes_within(Duration::from_secs(1)), 5);
            });
            cx.executor().advance_clock(Duration::from_secs(2));
            terminal.update(cx, |terminal, _| {
                assert_eq!(
                    terminal.pty_writes_within(Duration::from_secs(1)),
                    0,
                    "advancing the executor's clock must expire the window"
                );
            });
        }
        /// Scrolling a TUI makes it repaint once per wheel tick, as fast as
        /// an agent streams a reply. Those repaints answer the scroll and must
        /// not read as the program working.
        #[gpui::test]
        async fn repaints_answering_a_scroll_do_not_count(cx: &mut TestAppContext) {
            let terminal = terminal(cx);
            terminal.update(cx, |terminal, _| {
                terminal.note_scroll_sent_to_pty();
                for _ in 0..10 {
                    terminal.record_pty_output();
                }
                assert_eq!(
                    terminal.pty_writes_within(Duration::from_secs(1)),
                    0,
                    "output right after a scroll is the scroll's repaint"
                );
            });
            cx.executor().advance_clock(SCROLL_REPAINT_WINDOW);
            terminal.update(cx, |terminal, _| {
                terminal.record_pty_output();
                assert_eq!(
                    terminal.pty_writes_within(Duration::from_secs(1)),
                    1,
                    "once scrolling stops, the program's own output counts again"
                );
            });
        }
    }
}
