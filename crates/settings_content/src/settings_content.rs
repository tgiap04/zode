mod action;
mod agent;
mod editor;
mod extension;
mod fallible_options;
mod language;
mod language_model;
pub mod merge_from;
mod project;
mod serde_helper;
mod terminal;
mod theme;
mod title_bar;
mod workspace;

pub use action::{ActionName, ActionWithArguments};
pub use agent::*;
pub use editor::*;
pub use extension::*;
pub use fallible_options::*;
pub use language::*;
pub use language_model::*;
pub use merge_from::MergeFrom as MergeFromTrait;
pub use project::*;
use serde::de::DeserializeOwned;
pub use serde_helper::{
    serialize_f32_with_two_decimal_places, serialize_optional_f32_with_two_decimal_places,
};
use settings_json::parse_json_with_comments;
pub use terminal::*;
pub use theme::*;
pub use title_bar::*;
pub use workspace::*;

use collections::{HashMap, IndexMap};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

/// Defines a settings override struct where each field is
/// `Option<Box<SettingsContent>>`, along with:
/// - `OVERRIDE_KEYS`: a `&[&str]` of the field names (the JSON keys)
/// - `get_by_key(&self, key) -> Option<&SettingsContent>`: accessor by key
///
/// The field list is the single source of truth for the override key strings.
macro_rules! settings_overrides {
    (
        $(#[$attr:meta])*
        pub struct $name:ident { $($field:ident),* $(,)? }
    ) => {
        $(#[$attr])*
        pub struct $name {
            $(pub $field: Option<Box<SettingsContent>>,)*
        }

        impl $name {
            /// The JSON override keys, derived from the field names on this struct.
            pub const OVERRIDE_KEYS: &[&str] = &[$(stringify!($field)),*];

            /// Look up an override by its JSON key name.
            pub fn get_by_key(&self, key: &str) -> Option<&SettingsContent> {
                match key {
                    $(stringify!($field) => self.$field.as_deref(),)*
                    _ => None,
                }
            }
        }
    }
}
use std::collections::{BTreeMap, BTreeSet};
use std::hash::Hash;
use std::sync::Arc;
pub use util::serde::default_true;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseStatus {
    /// Settings were parsed successfully
    Success,
    /// Settings file was not changed, so no parsing was performed
    Unchanged,
    /// Settings failed to parse
    Failed { error: String },
}

#[with_fallible_options]
#[derive(Debug, PartialEq, Default, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct SettingsContent {
    #[serde(flatten)]
    pub project: ProjectSettingsContent,

    #[serde(flatten)]
    pub theme: Box<ThemeSettingsContent>,

    #[serde(flatten)]
    pub extension: ExtensionSettingsContent,

    #[serde(flatten)]
    pub workspace: WorkspaceSettingsContent,

    #[serde(flatten)]
    pub editor: EditorSettingsContent,

    #[serde(flatten)]
    pub remote: RemoteSettingsContent,

    /// Settings related to the file finder.
    pub file_finder: Option<FileFinderSettingsContent>,

    pub git_panel: Option<GitPanelSettingsContent>,

    pub branch_panel: Option<BranchPanelSettingsContent>,

    pub tabs: Option<ItemSettingsContent>,
    pub tab_bar: Option<TabBarSettingsContent>,
    pub status_bar: Option<StatusBarSettingsContent>,

    pub preview_tabs: Option<PreviewTabsSettingsContent>,

    pub agent_servers: Option<AllAgentServersSettings>,

    /// Configuration of audio in Zode.
    pub audio: Option<AudioSettingsContent>,

    /// This base keymap settings adjusts the default keybindings in Zode to be similar
    /// to other common code editors. By default, Zode's keymap closely follows VSCode's
    /// keymap, with minor adjustments, this corresponds to the "VSCode" setting.
    ///
    /// Default: VSCode
    pub base_keymap: Option<BaseKeymapContent>,

    pub debugger: Option<DebuggerSettingsContent>,

    /// Configuration for Diagnostics-related features.
    pub diagnostics: Option<DiagnosticsSettingsContent>,

    /// Configuration for Git-related features
    pub git: Option<GitSettings>,

    /// Common language server settings.
    pub global_lsp_settings: Option<GlobalLspSettingsContent>,

    /// The settings for the image viewer.
    pub image_viewer: Option<ImageViewerSettingsContent>,

    /// The settings for the in-IDE browser.
    pub browser: Option<BrowserSettingsContent>,

    pub repl: Option<ReplSettingsContent>,

    /// Whether or not to enable Helix mode.
    ///
    /// Default: false
    pub helix_mode: Option<bool>,

    /// Whether to keep the display lit while a tab -- agent, task or shell -- is
    /// producing output.
    ///
    /// While this holds, the machine will not dim, sleep or reach a
    /// time-based lock screen. That is the point of it, and it is also the cost:
    /// an editor left in a public place stays readable.
    ///
    /// Released automatically while running on battery, and whenever nothing is
    /// producing output.
    ///
    /// Default: true
    pub keep_display_awake: Option<bool>,

    /// Whether to keep the display lit for as long as a Zode window is open,
    /// whatever the tabs are doing, until this is turned off.
    ///
    /// Independent of `keep_display_awake`, and not released on battery: it is
    /// switched on by hand, so it is held on the user's word rather than on a
    /// guess about whether anything needs the screen.
    ///
    /// Default: false
    pub keep_display_awake_always: Option<bool>,

    /// Whether to keep the computer from sleeping while an agent is producing
    /// output, leaving the display free to dim and turn off.
    ///
    /// Has no effect while `keep_display_awake` or `keep_display_awake_always`
    /// is keeping the display lit, which already keeps the computer awake.
    /// Released while running on battery. macOS and Windows.
    ///
    /// Default: false
    pub keep_system_awake: Option<bool>,

    /// Whether to post an OS notification when an agent finishes answering or
    /// its CLI exits.
    pub agent_finished_notification: Option<AgentFinishedNotificationContent>,

    /// What agents may do beyond answering in their tab.
    pub agents: Option<AgentsContent>,

    /// Reminders to drink water, rest the eyes and stand up, and a focus timer
    /// that alternates work and breaks. Each interval is yours to set.
    pub reminders: Option<RemindersContent>,

    /// Whether to show the Zode icon in the system tray (the macOS menu bar).
    /// Clicking it opens the reminders panel.
    ///
    /// Default: true
    pub tray_icon: Option<bool>,

    /// Lets another of your devices, signed in to the same account, watch and
    /// type into the agents and terminals running in this Zode.
    pub remote_control: Option<RemoteControlSettingsContent>,

    /// What the `zode` command may do besides opening files. Only the user's
    /// settings are read for it, never a project's.
    pub cli: Option<CliSettingsContent>,

    /// Whether to show the combined CPU and RAM footprint of each tracked
    /// project's child processes in the status bar.
    ///
    /// Default: true
    pub project_footprint_indicator: Option<bool>,

    pub database: Option<DatabaseSettingsContent>,

    /// The font of the Docker and Database views.
    pub data_tools: Option<DataToolsSettingsContent>,

    pub journal: Option<JournalSettingsContent>,

    /// Translating the selected text with a keyboard shortcut.
    pub translate: Option<TranslateSettingsContent>,

    /// Speaking text into the focused field.
    pub dictation: Option<DictationSettingsContent>,

    /// How the usage of agents with a saved key is asked for.
    pub agent_usage: Option<AgentUsageSettingsContent>,

    /// A map of log scopes to the desired log level.
    /// Useful for filtering out noisy logs or enabling more verbose logging.
    ///
    /// Example: {"log": {"client": "warn"}}
    pub log: Option<HashMap<String, String>>,

    pub line_indicator_format: Option<LineIndicatorFormat>,

    pub outline_panel: Option<OutlinePanelSettingsContent>,

    pub project_panel: Option<ProjectPanelSettingsContent>,

    pub devices_panel: Option<DevicesPanelSettingsContent>,

    /// Simulators and emulators.
    pub devices: Option<DevicesSettingsContent>,

    pub github_panel: Option<GithubPanelSettingsContent>,

    /// Configuration for Node-related features
    pub node: Option<NodeBinarySettings>,

    pub proxy: Option<String>,

    /// The URL of the server Zode fetches extensions from.
    pub server_url: Option<String>,

    /// Configuration for session-related features
    pub session: Option<SessionSettingsContent>,
    /// Control what info is collected by Zode.
    pub telemetry: Option<TelemetrySettingsContent>,

    /// Configuration of the terminal in Zode.
    pub terminal: Option<TerminalSettingsContent>,

    pub title_bar: Option<TitleBarSettingsContent>,

    /// Whether or not to enable Vim mode.
    ///
    /// Default: false
    pub vim_mode: Option<bool>,

    // Settings related to calls in Zode
    /// Settings for the which-key popup.
    pub which_key: Option<WhichKeySettingsContent>,

    /// Settings related to Vim mode in Zode.
    pub vim: Option<VimSettingsContent>,

    /// Number of lines to search for modelines at the beginning and end of files.
    /// Modelines contain editor directives (e.g., vim/emacs settings) that configure
    /// the editor behavior for specific files.
    ///
    /// Default: 5
    pub modeline_lines: Option<usize>,

    /// Local overrides for feature flags, keyed by flag name.
    pub feature_flags: Option<FeatureFlagsMap>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, MergeFrom)]
#[serde(transparent)]
pub struct FeatureFlagsMap(pub HashMap<String, String>);

// A manual `JsonSchema` impl keeps this type's schema registered under a
// unique name. The derived impl on a `#[serde(transparent)]` newtype around
// `HashMap<String, String>` would inline to the map's own schema name (`Map_of_string`),
// which is shared with every other `HashMap<String, String>` setting field in
// `SettingsContent`. A named placeholder lets `json_schema_store` find and
// replace just this field's schema at runtime without clobbering the others.
impl JsonSchema for FeatureFlagsMap {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "FeatureFlagsMap".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "object",
            "additionalProperties": { "type": "string" }
        })
    }
}

impl std::ops::Deref for FeatureFlagsMap {
    type Target = HashMap<String, String>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for FeatureFlagsMap {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl SettingsContent {
    pub fn languages_mut(&mut self) -> &mut HashMap<String, LanguageSettingsContent> {
        &mut self.project.all_languages.languages.0
    }
}

// These impls are there to optimize builds by avoiding monomorphization downstream. Yes, they're repetitive, but using default impls
// break the optimization, for whatever reason.
pub trait RootUserSettings: Sized + DeserializeOwned {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus);
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self>;
}

impl RootUserSettings for SettingsContent {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
}
// Explicit opt-in instead of blanket impl to avoid monomorphizing downstream. Just a hunch though.
impl RootUserSettings for Option<SettingsContent> {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
}
impl RootUserSettings for UserSettingsContent {
    fn parse_json(json: &str) -> (Option<Self>, ParseStatus) {
        fallible_options::parse_json(json)
    }
    fn parse_json_with_comments(json: &str) -> anyhow::Result<Self> {
        parse_json_with_comments(json)
    }
}

settings_overrides! {
    #[with_fallible_options]
    #[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
    pub struct ReleaseChannelOverrides { dev, nightly, preview, stable }
}

settings_overrides! {
    #[with_fallible_options]
    #[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
    pub struct PlatformOverrides { macos, linux, windows }
}

/// Determines what settings a profile starts from before applying its overrides.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum ProfileBase {
    /// Apply profile settings on top of the user's current settings.
    #[default]
    User,
    /// Apply profile settings on top of Zode's default settings, ignoring user customizations.
    Default,
}

/// A named settings profile that can temporarily override settings.
#[with_fallible_options]
#[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct SettingsProfile {
    /// What base settings to start from before applying this profile's overrides.
    ///
    /// - `user`: Apply on top of user's settings (default)
    /// - `default`: Apply on top of Zode's default settings, ignoring user customizations
    #[serde(default)]
    pub base: ProfileBase,

    /// The settings overrides for this profile.
    #[serde(default)]
    pub settings: Box<SettingsContent>,
}

#[with_fallible_options]
#[derive(Debug, Default, PartialEq, Clone, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct UserSettingsContent {
    #[serde(flatten)]
    pub content: Box<SettingsContent>,

    #[serde(flatten)]
    pub release_channel_overrides: ReleaseChannelOverrides,

    #[serde(flatten)]
    pub platform_overrides: PlatformOverrides,

    #[serde(default)]
    pub profiles: IndexMap<String, SettingsProfile>,
}

pub struct ExtensionsSettingsContent {
    pub all_languages: AllLanguageSettingsContent,
}

/// Base key bindings scheme. Base keymaps can be overridden with user keymaps.
///
/// Default: VSCode
#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    Default,
    strum::VariantArray,
)]
pub enum BaseKeymapContent {
    #[default]
    VSCode,
    JetBrains,
    SublimeText,
    Atom,
    TextMate,
    Emacs,
    Cursor,
    None,
}

impl strum::VariantNames for BaseKeymapContent {
    const VARIANTS: &'static [&'static str] = &[
        "VSCode",
        "JetBrains",
        "Sublime Text",
        "Atom",
        "TextMate",
        "Emacs",
        "Cursor",
        "None",
    ];
}

/// Configuration of audio in Zode.
#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct AudioSettingsContent {
    /// Automatically increase or decrease you microphone's volume. This affects how
    /// loud you sound to others.
    ///
    /// Recommended: off (default)
    /// Microphones are too quite in zed, until everyone is on experimental
    /// audio and has auto speaker volume on this will make you very loud
    /// compared to other speakers.
    #[serde(rename = "experimental.auto_microphone_volume")]
    pub auto_microphone_volume: Option<bool>,
    /// Remove background noises. Works great for typing, cars, dogs, AC. Does
    /// not work well on music.
    /// Select specific output audio device.
    #[serde(rename = "experimental.output_audio_device")]
    pub output_audio_device: Option<AudioOutputDeviceName>,
    /// Select specific input audio device.
    #[serde(rename = "experimental.input_audio_device")]
    pub input_audio_device: Option<AudioInputDeviceName>,
}

#[derive(Clone, Default, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq)]
#[serde(transparent)]
pub struct AudioOutputDeviceName(pub Option<String>);

impl AsRef<Option<String>> for AudioInputDeviceName {
    fn as_ref(&self) -> &Option<String> {
        &self.0
    }
}

impl From<Option<String>> for AudioInputDeviceName {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

#[derive(Clone, Default, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq)]
#[serde(transparent)]
pub struct AudioInputDeviceName(pub Option<String>);

impl AsRef<Option<String>> for AudioOutputDeviceName {
    fn as_ref(&self) -> &Option<String> {
        &self.0
    }
}

impl From<Option<String>> for AudioOutputDeviceName {
    fn from(value: Option<String>) -> Self {
        Self(value)
    }
}

/// Control what info is collected by Zode.
#[with_fallible_options]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Debug, MergeFrom)]
pub struct TelemetrySettingsContent {
    /// Send debug info like crash reports.
    ///
    /// Default: true
    pub diagnostics: Option<bool>,
    /// Send anonymized usage data like what languages you're using Zode with.
    ///
    /// Default: true
    pub metrics: Option<bool>,
}

impl Default for TelemetrySettingsContent {
    fn default() -> Self {
        Self {
            diagnostics: Some(true),
            metrics: Some(true),
        }
    }
}

#[with_fallible_options]
#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Clone, MergeFrom)]
pub struct DebuggerSettingsContent {
    /// Determines the stepping granularity.
    ///
    /// Default: line
    pub stepping_granularity: Option<SteppingGranularity>,
    /// Whether the breakpoints should be reused across Zode sessions.
    ///
    /// Default: true
    pub save_breakpoints: Option<bool>,
    /// Whether to show the debug button in the status bar.
    ///
    /// Default: true
    pub button: Option<bool>,
    /// Time in milliseconds until timeout error when connecting to a TCP debug adapter
    ///
    /// Default: 2000ms
    pub timeout: Option<u64>,
    /// Whether to log messages between active debug adapters and Zode
    ///
    /// Default: true
    pub log_dap_communications: Option<bool>,
    /// Whether to format dap messages in when adding them to debug adapter logger
    ///
    /// Default: true
    pub format_dap_log_messages: Option<bool>,
    /// The dock position of the debug panel
    ///
    /// Default: Bottom
    pub dock: Option<DockPosition>,
}

/// The granularity of one 'step' in the stepping requests `next`, `stepIn`, `stepOut`, and `stepBack`.
#[derive(
    PartialEq,
    Eq,
    Debug,
    Hash,
    Clone,
    Copy,
    Deserialize,
    Serialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum SteppingGranularity {
    /// The step should allow the program to run until the current statement has finished executing.
    /// The meaning of a statement is determined by the adapter and it may be considered equivalent to a line.
    /// For example 'for(int i = 0; i < 10; i++)' could be considered to have 3 statements 'int i = 0', 'i < 10', and 'i++'.
    Statement,
    /// The step should allow the program to run until the current source line has executed.
    Line,
    /// The step should allow one instruction to execute (e.g. one x86 instruction).
    Instruction,
}

#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum DockPosition {
    Left,
    Bottom,
    Right,
}

#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct GitPanelSettingsContent {
    /// Whether to show the panel button in the status bar.
    ///
    /// Default: true
    pub button: Option<bool>,
    /// Where to dock the panel.
    ///
    /// Default: left
    pub dock: Option<DockPosition>,
    /// Default width of the panel in pixels.
    ///
    /// Default: 360
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,
    /// How entry statuses are displayed.
    ///
    /// Default: icon
    pub status_style: Option<StatusStyle>,

    /// Whether to show file icons in the git panel.
    ///
    /// Default: false
    pub file_icons: Option<bool>,

    /// Whether to show folder icons or chevrons for directories in the git panel.
    ///
    /// Default: true
    pub folder_icons: Option<bool>,

    /// How and when the scrollbar should be displayed.
    ///
    /// Default: inherits editor scrollbar settings
    pub scrollbar: Option<ScrollbarSettings>,

    /// What the default branch name should be when
    /// `init.defaultBranch` is not set in git
    ///
    /// Default: main
    pub fallback_branch_name: Option<String>,

    /// Whether to sort entries in the panel by path
    /// or by status (the default).
    ///
    /// Default: false
    pub sort_by_path: Option<bool>,

    /// Whether to collapse untracked files in the diff panel.
    ///
    /// Default: false
    pub collapse_untracked_diff: Option<bool>,

    /// Whether to show entries with tree or flat view in the panel
    ///
    /// Default: false
    pub tree_view: Option<bool>,

    /// Whether to show the addition/deletion change count next to each file in the Git panel.
    ///
    /// Default: true
    pub diff_stats: Option<bool>,

    /// Whether to show a badge on the git panel icon with the count of uncommitted changes.
    ///
    /// Default: false
    pub show_count_badge: Option<bool>,

    /// Whether the git panel should open on startup.
    ///
    /// Default: false
    pub starts_open: Option<bool>,

    /// How the commit box's "Generate Commit Message" button writes a message.
    pub commit_message: Option<CommitMessageSettingsContent>,
}

/// Writing a commit message with one of the agent CLIs the user has installed.
///
/// The staged diff is sent to that agent's provider.
#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct CommitMessageSettingsContent {
    /// Which agent's CLI writes the message. "ask" asks the first time the
    /// button is used, and saves the answer here.
    ///
    /// Default: ask
    pub agent: Option<CommitMessageAgent>,
    /// The model to ask for, in the agent's own naming ("haiku", "gpt-5-mini",
    /// "anthropic/claude-haiku-4-5" for opencode). Empty uses the agent's default.
    ///
    /// Default: ""
    pub model: Option<CommitMessageModel>,
    /// Instructions that replace the built-in ones. Empty uses the built-in ones.
    ///
    /// Default: ""
    pub prompt: Option<String>,
    /// Whether to show the agent the subjects of the last few commits, so the
    /// message follows the repository's style.
    ///
    /// Default: true
    pub include_recent_commits: Option<bool>,
}

/// The model a commit message agent is asked for. Its own type so the
/// settings UI can offer the models the chosen agent's CLI lists, beside the
/// text box.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq)]
#[serde(transparent)]
pub struct CommitMessageModel(pub String);

impl From<String> for CommitMessageModel {
    fn from(model: String) -> Self {
        Self(model)
    }
}

impl From<&str> for CommitMessageModel {
    fn from(model: &str) -> Self {
        Self(model.to_string())
    }
}

impl From<CommitMessageModel> for String {
    fn from(model: CommitMessageModel) -> Self {
        model.0
    }
}

impl AsRef<str> for CommitMessageModel {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// An agent CLI that can write a commit message.
#[derive(
    Copy,
    Clone,
    Default,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum CommitMessageAgent {
    /// Not chosen yet: ask on first use.
    #[default]
    Ask,
    ClaudeCode,
    Codex,
    Copilot,
    Opencode,
    Antigravity,
}

#[with_fallible_options]
#[derive(Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug)]
pub struct BranchPanelSettingsContent {
    /// Whether to show the branch panel button in the rail.
    ///
    /// Default: true
    pub button: Option<bool>,

    /// Where to dock the branch panel.
    ///
    /// Default: left
    pub dock: Option<DockPosition>,

    /// Default width of the branch panel in pixels.
    ///
    /// Default: 280
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,

    /// Whether the branch panel should open on startup.
    ///
    /// Default: false
    pub starts_open: Option<bool>,

    /// Whether a worktree's card shows the pull request of its branch. They
    /// are asked for only once the GitHub tab is signed in.
    ///
    /// Default: true
    pub show_pull_requests: Option<bool>,
}

#[derive(
    Default,
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum StatusStyle {
    #[default]
    Icon,
    LabelColor,
}

#[with_fallible_options]
#[derive(
    Copy, Clone, Default, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq,
)]
pub struct ScrollbarSettings {
    pub show: Option<ShowScrollbar>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct PanelSettingsContent {
    /// Whether to show the panel button in the status bar.
    ///
    /// Default: true
    pub button: Option<bool>,
    /// Where to dock the panel.
    ///
    /// Default: left
    pub dock: Option<DockPosition>,
    /// Default width of the panel in pixels.
    ///
    /// Default: 240
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct FileFinderSettingsContent {
    /// Whether to show file icons in the file finder.
    ///
    /// Default: true
    pub file_icons: Option<bool>,
    /// Determines how much space the file finder can take up in relation to the available window width.
    ///
    /// Default: small
    pub modal_max_width: Option<FileFinderWidthContent>,
    /// Determines whether the file finder should skip focus for the active file in search results.
    ///
    /// Default: true
    pub skip_focus_for_active_in_search: Option<bool>,
    /// Whether to use gitignored files when searching.
    /// Only the file Zode had indexed will be used, not necessary all the gitignored files.
    ///
    /// Default: Smart
    pub include_ignored: Option<IncludeIgnoredContent>,
}

#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum IncludeIgnoredContent {
    /// Use all gitignored files
    All,
    /// Use only the files Zode had indexed
    Indexed,
    /// Be smart and search for ignored when called from a gitignored worktree
    #[default]
    Smart,
}

#[derive(
    Debug,
    PartialEq,
    Eq,
    Clone,
    Copy,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "lowercase")]
pub enum FileFinderWidthContent {
    #[default]
    Small,
    Medium,
    Large,
    XLarge,
    Full,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug, JsonSchema, MergeFrom)]
pub struct VimSettingsContent {
    pub default_mode: Option<ModeContent>,
    pub toggle_relative_line_numbers: Option<bool>,
    pub use_system_clipboard: Option<UseSystemClipboard>,
    pub use_smartcase_find: Option<bool>,
    pub use_regex_search: Option<bool>,
    /// When enabled, the `:substitute` command replaces all matches in a line
    /// by default. The 'g' flag then toggles this behavior.,
    pub gdefault: Option<bool>,
    pub custom_digraphs: Option<HashMap<String, Arc<str>>>,
    pub highlight_on_yank_duration: Option<u64>,
    pub cursor_shape: Option<CursorShapeSettings>,
}

#[derive(
    Copy,
    Clone,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Debug,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ModeContent {
    #[default]
    Normal,
    Insert,
}

/// Controls when to use system clipboard.
#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum UseSystemClipboard {
    /// Don't use system clipboard.
    Never,
    /// Use system clipboard.
    Always,
    /// Use system clipboard for yank operations.
    OnYank,
}

/// Cursor shape configuration for insert mode in Vim.
#[derive(
    Copy,
    Clone,
    Debug,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum VimInsertModeCursorShape {
    /// Inherit cursor shape from the editor's base cursor_shape setting.
    Inherit,
    /// Vertical bar cursor.
    Bar,
    /// Block cursor that surrounds the character.
    Block,
    /// Underline cursor.
    Underline,
    /// Hollow box cursor.
    Hollow,
}

/// The settings for cursor shape.
#[with_fallible_options]
#[derive(
    Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema, MergeFrom,
)]
pub struct CursorShapeSettings {
    /// Cursor shape for the normal mode.
    ///
    /// Default: block
    pub normal: Option<CursorShape>,
    /// Cursor shape for the replace mode.
    ///
    /// Default: underline
    pub replace: Option<CursorShape>,
    /// Cursor shape for the visual mode.
    ///
    /// Default: block
    pub visual: Option<CursorShape>,
    /// Cursor shape for the insert mode.
    ///
    /// The default value follows the primary cursor_shape.
    pub insert: Option<VimInsertModeCursorShape>,
}

/// One database the database column can connect to.
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct DatabaseConnectionContent {
    /// What to call it in the tree. Must be unique -- it is how a project pins
    /// a connection, and how the password is found in the keychain.
    pub name: Option<String>,
    /// Which driver speaks to it: `sqlite`, `postgres`, `mysql`, or the id an
    /// extension declared.
    pub driver: Option<String>,
    /// How the driver reaches it. A file path for SQLite, a DSN for a server.
    ///
    /// **Never the password.** That lives in the OS keychain, put there by the
    /// connection editor; a password written here would sit in plain text in a
    /// file people share and back up.
    pub url: Option<String>,
    /// What the editor does with a statement that changes data on this
    /// connection: ask first, refuse it, or send it without asking.
    ///
    /// This decides what the editor sends, not whether a write succeeds: the
    /// driver or the database user may still refuse it. It guards against
    /// mistakes, not against anyone: it reads the statement the editor is about
    /// to send. For a database nobody must write to, connect as a database user
    /// that has no write privileges.
    ///
    /// Default: confirm_writes
    pub safety: Option<DatabaseSafety>,
}

/// How a connection treats statements that change data.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq,
)]
#[serde(rename_all = "snake_case")]
pub enum DatabaseSafety {
    /// Sends everything without asking.
    Unrestricted,
    /// Asks, showing the statement, before running one that changes data.
    #[default]
    ConfirmWrites,
    /// Does not send a statement that changes data.
    ReadOnly,
}

/// Settings for the database column.
#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct DatabaseSettingsContent {
    /// Databases available to every project on this machine.
    ///
    /// Global rather than per-project because a database belongs to the machine
    /// you are sitting at, not to a checkout. Which of them a given project
    /// shows is pinned per project instead, and kept out of settings entirely.
    pub connections: Option<Vec<DatabaseConnectionContent>>,
    /// How many rows one page of results holds.
    ///
    /// Default: 200
    pub page_size: Option<u32>,
    /// The most rows one export to a file writes, so a table of unbounded size
    /// cannot fill a disk.
    ///
    /// Default: 1000000
    pub export_row_limit: Option<u64>,
}

/// Settings for the Docker and Database views.
#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct DataToolsSettingsContent {
    /// The font family of the monospace text in the Docker and Database views:
    /// result cells, the SQL box, image names, ports, inspect values and logs.
    /// Fallbacks, features and weight follow the terminal's.
    ///
    /// Default: null (the terminal's font family, else the buffer's)
    pub font_family: Option<FontFamilyName>,
}

/// Settings specific to journaling
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct JournalSettingsContent {
    /// The path of the directory where journal entries are stored.
    ///
    /// Default: `~`
    pub path: Option<String>,
    /// What format to display the hours in.
    ///
    /// Default: hour12
    pub hour_format: Option<HourFormat>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum HourFormat {
    #[default]
    Hour12,
    Hour24,
}

/// Speaking text into the focused field.
///
/// The API key of the transcription service is not a setting: it lives in the
/// system keychain.
#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct DictationSettingsContent {
    /// What turns speech into text.
    ///
    /// Default: automatic
    pub engine: Option<DictationEngineContent>,
    /// The language spoken, such as `vi-VN`. Empty uses the system's.
    ///
    /// Default: ""
    pub language: Option<String>,
    /// The name of the microphone, as the system shows it. Empty uses the
    /// audio input setting, or the system's default.
    ///
    /// Default: ""
    pub microphone: Option<String>,
    /// The address of an OpenAI-compatible transcription service, up to and
    /// including the version segment. `http` is only accepted for this
    /// machine.
    ///
    /// Default: ""
    pub service_address: Option<String>,
    /// The model the service transcribes with.
    ///
    /// Default: "whisper-1"
    pub service_model: Option<String>,
}

#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum DictationEngineContent {
    /// The system's speech recognition on macOS, the service elsewhere.
    #[default]
    Automatic,
    /// The system's speech recognition (macOS only).
    System,
    /// An OpenAI-compatible transcription service.
    Service,
}

/// Settings for translating the selected text.
///
/// API keys are not settings: they live in the system keychain.
#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct TranslateSettingsContent {
    /// Which service translates the text.
    ///
    /// Default: deepl
    pub provider: Option<TranslateProviderContent>,
    /// The OpenAI-compatible chat completions service, used when `provider`
    /// is `openai_compatible` (OpenAI, Ollama, LM Studio, ...).
    pub openai_compatible: Option<OpenAiCompatibleTranslateSettingsContent>,
    /// The longest selection, in characters, that is sent for translation.
    /// A longer one is refused with a warning rather than cut.
    ///
    /// Default: 2000
    pub max_characters: Option<usize>,
    /// How long to wait for a translation before giving up, in seconds.
    ///
    /// Default: 20
    pub timeout_seconds: Option<u64>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct OpenAiCompatibleTranslateSettingsContent {
    /// The base URL of the API, up to and including the version segment.
    /// `http` is only accepted for `localhost` and `127.0.0.1`.
    ///
    /// Default: "http://localhost:11434/v1"
    pub base_url: Option<String>,
    /// The model that translates.
    ///
    /// Default: ""
    pub model: Option<String>,
}

#[derive(
    Copy,
    Clone,
    Debug,
    Default,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    PartialEq,
    Eq,
    Hash,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum TranslateProviderContent {
    /// DeepL. Free keys (ending in `:fx`) use the free endpoint.
    #[default]
    #[strum(serialize = "DeepL")]
    Deepl,
    /// Google Cloud Translation (v2, API key).
    #[strum(serialize = "Google Cloud Translation")]
    Google,
    /// Any service that speaks the OpenAI chat completions API.
    #[strum(serialize = "OpenAI-compatible API")]
    OpenaiCompatible,
    /// Google Translate through its unofficial free web endpoint: no key, but
    /// it may be rate limited or stop working at any time.
    #[strum(serialize = "Google Translate (free, no key)")]
    GoogleFree,
}

#[with_fallible_options]
#[derive(Clone, Default, Serialize, Deserialize, JsonSchema, MergeFrom, Debug, PartialEq)]
pub struct OutlinePanelSettingsContent {
    /// Whether to show the outline panel button in the status bar.
    ///
    /// Default: true
    pub button: Option<bool>,
    /// Customize default width (in pixels) taken by outline panel
    ///
    /// Default: 240
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub default_width: Option<f32>,
    /// The position of outline panel
    ///
    /// Default: left
    pub dock: Option<DockSide>,
    /// Whether to show file icons in the outline panel.
    ///
    /// Default: true
    pub file_icons: Option<bool>,
    /// Whether to show folder icons or chevrons for directories in the outline panel.
    ///
    /// Default: true
    pub folder_icons: Option<bool>,
    /// Whether to show the git status in the outline panel.
    ///
    /// Default: true
    pub git_status: Option<bool>,
    /// Amount of indentation (in pixels) for nested items.
    ///
    /// Default: 20
    #[serde(serialize_with = "crate::serialize_optional_f32_with_two_decimal_places")]
    pub indent_size: Option<f32>,
    /// Whether to reveal it in the outline panel automatically,
    /// when a corresponding project entry becomes active.
    /// Gitignored entries are never auto revealed.
    ///
    /// Default: true
    pub auto_reveal_entries: Option<bool>,
    /// Whether to fold directories automatically
    /// when directory has only one directory inside.
    ///
    /// Default: true
    pub auto_fold_dirs: Option<bool>,
    /// Settings related to indent guides in the outline panel.
    pub indent_guides: Option<IndentGuidesSettingsContent>,
    /// Scrollbar-related settings
    pub scrollbar: Option<ScrollbarSettingsContent>,
    /// Default depth to expand outline items in the current file.
    /// The default depth to which outline entries are expanded on reveal.
    /// - Set to 0 to collapse all items that have children
    /// - Set to 1 or higher to collapse items at that depth or deeper
    ///
    /// Default: 100
    pub expand_outlines_with_depth: Option<usize>,
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum DockSide {
    Left,
    Right,
}

#[derive(
    Copy,
    Clone,
    Debug,
    PartialEq,
    Eq,
    Deserialize,
    Serialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ShowIndentGuides {
    /// Always draw the guides.
    Always,
    /// Draw them only while the pointer is inside the panel.
    ///
    /// The guides are structure you consult, not structure you read: they earn
    /// their ink while you are working the tree and cost it the rest of the time.
    OnHover,
    /// Never draw the guides.
    Never,
}

#[with_fallible_options]
#[derive(
    Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq, Eq, Default,
)]
pub struct IndentGuidesSettingsContent {
    /// When to draw the indent guides. Shared by every panel that has a tree, so
    /// it names none of them.
    pub show: Option<ShowIndentGuides>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug, JsonSchema, MergeFrom, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineIndicatorFormat {
    Short,
    #[default]
    Long,
}

/// The settings for the image viewer.
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, Default, PartialEq)]
pub struct ImageViewerSettingsContent {
    /// The unit to use for displaying image file sizes.
    ///
    /// Default: "binary"
    pub unit: Option<ImageFileSizeUnit>,
}

#[with_fallible_options]
#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    Default,
    PartialEq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ImageFileSizeUnit {
    /// Displays file size in binary units (e.g., KiB, MiB).
    #[default]
    Binary,
    /// Displays file size in decimal units (e.g., KB, MB).
    Decimal,
}

/// The settings for the in-IDE browser.
#[with_fallible_options]
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, MergeFrom, Default, PartialEq)]
pub struct BrowserSettingsContent {
    /// Where links clicked in the terminal, the editor and previews open.
    ///
    /// Default: "ide"
    pub open_links_in: Option<OpenLinksIn>,
    /// Minutes a hidden browser tab keeps its page alive before the page is
    /// released to free memory; it reloads when the tab is shown again. 0 keeps
    /// hidden pages alive.
    ///
    /// Default: 10
    pub unload_hidden_tabs_after_minutes: Option<u64>,
    /// The search address for text typed into the address bar that is not an
    /// address. `%s` is replaced with the query.
    ///
    /// Default: "https://duckduckgo.com/?q=%s"
    pub search_url: Option<String>,
    /// Whether a link to `localhost` clicked in a remote project is forwarded
    /// over the project's SSH connection, so it opens the remote server rather
    /// than whatever runs on this computer.
    ///
    /// Default: true
    pub forward_remote_localhost: Option<bool>,
    /// Whether links that tools run by an agent tab open (a dev server's
    /// `--open`, a test report) open in a browser tab inside the IDE rather
    /// than the system browser. Applies to agents started afterwards.
    ///
    /// Default: true
    pub agent_urls_open_in_ide: Option<bool>,
    /// Whether an agent tab gets Zode's browser tools over MCP, so the agent
    /// can open, read and click through pages in browser tabs here instead of
    /// a separate browser. The agent only reaches tabs it opened itself.
    /// Local and WSL projects. Applies to agents started afterwards.
    ///
    /// Default: true
    pub agent_browser_tools: Option<bool>,
    /// Whether browser tabs record their page's console, network requests,
    /// storage and load timing for the tab's devtools panels. Turn it off for
    /// a site that misbehaves when its `fetch` or `console` is watched. Takes
    /// effect for pages opened afterwards.
    ///
    /// Default: true
    pub devtools_capture: Option<bool>,
    /// Whether browser tabs offer to save the passwords you sign in with, and
    /// to fill in the ones saved. They are kept encrypted on this computer,
    /// with the key in the system's keychain. Takes effect for pages opened
    /// afterwards.
    ///
    /// Default: false
    pub password_manager: Option<bool>,
    /// The Chrome, Chromium, Edge or Brave program that runs browser tabs on
    /// Linux. Empty finds one that is installed. Other systems use their own
    /// webview.
    ///
    /// Default: ""
    pub chromium_path: Option<String>,
}

#[with_fallible_options]
#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    Default,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum OpenLinksIn {
    /// Opens links in a browser tab inside the IDE.
    #[default]
    Ide,
    /// Opens links in the system's default browser.
    System,
}

#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, MergeFrom, PartialEq)]
pub struct RemoteSettingsContent {
    pub ssh_connections: Option<Vec<SshConnection>>,
    pub wsl_connections: Option<Vec<WslConnection>>,
    pub dev_container_connections: Option<Vec<DevContainerConnection>>,
    pub read_ssh_config: Option<bool>,
    pub use_podman: Option<bool>,
    /// Whether to offer to forward a port that a program starts listening on
    /// on an SSH or container host. A connection's own setting wins.
    ///
    /// Default: ask
    pub offer_port_forwarding: Option<OfferPortForwarding>,
}

#[with_fallible_options]
#[derive(
    Clone,
    Copy,
    Debug,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    Default,
    PartialEq,
    Eq,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum OfferPortForwarding {
    /// Offers a new port once, in a notification. Nothing is forwarded without
    /// being asked for.
    #[default]
    Ask,
    /// Never offers. The ports list still shows them.
    Never,
}

#[with_fallible_options]
#[derive(
    Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema, MergeFrom, Hash,
)]
pub struct DevContainerConnection {
    pub name: String,
    pub remote_user: String,
    pub container_id: String,
    pub use_podman: bool,
    pub extension_ids: Vec<String>,
    pub remote_env: BTreeMap<String, String>,
}

#[with_fallible_options]
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom)]
pub struct SshConnection {
    pub host: String,
    pub username: Option<String>,
    pub port: Option<u16>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub projects: collections::BTreeSet<RemoteProject>,
    /// Name to use for this server in UI.
    pub nickname: Option<String>,
    // By default Zode will download the binary to the host directly.
    // If this is set to true, Zode will download the binary to your local machine,
    // and then upload it over the SSH connection. Useful if your SSH server has
    // limited outbound internet access.
    pub upload_binary_over_ssh: Option<bool>,

    pub port_forwards: Option<Vec<SshPortForwardOption>>,
    /// Timeout in seconds for SSH connection and downloading the remote server binary.
    /// Defaults to 10 seconds if not specified.
    pub connection_timeout: Option<u16>,
    /// Whether to offer to forward new ports of this host, in place of the
    /// general `offer_port_forwarding`.
    pub offer_port_forwarding: Option<OfferPortForwarding>,
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, JsonSchema, MergeFrom, Debug)]
pub struct WslConnection {
    pub distro_name: String,
    pub user: Option<String>,
    #[serde(default)]
    pub projects: BTreeSet<RemoteProject>,
}

#[with_fallible_options]
#[derive(
    Clone, Debug, Default, Serialize, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema,
)]
pub struct RemoteProject {
    pub paths: Vec<String>,
}

#[with_fallible_options]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema, MergeFrom)]
pub struct SshPortForwardOption {
    pub local_host: Option<String>,
    pub local_port: u16,
    pub remote_host: Option<String>,
    pub remote_port: u16,
}

/// Settings for configuring REPL display and behavior.
#[with_fallible_options]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct ReplSettingsContent {
    /// Maximum number of lines to keep in REPL's scrollback buffer.
    /// Clamped with [4, 256] range.
    ///
    /// Default: 32
    pub max_lines: Option<usize>,
    /// Maximum number of columns to keep in REPL's scrollback buffer.
    /// Clamped with [20, 512] range.
    ///
    /// Default: 128
    pub max_columns: Option<usize>,
    /// Whether to show small single-line outputs inline instead of in a block.
    ///
    /// Default: true
    pub inline_output: Option<bool>,
    /// Maximum number of characters for an output to be shown inline.
    /// Only applies when `inline_output` is true.
    ///
    /// Default: 50
    pub inline_output_max_length: Option<usize>,
    /// Maximum number of lines of output to display before scrolling.
    /// Set to 0 to disable output height limits.
    ///
    /// Default: 0
    pub output_max_height_lines: Option<usize>,
}

/// Reminders and the focus timer.
///
/// Every interval is in minutes and is clamped to 1..=480; a value outside that
/// range is replaced by the default.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct RemindersContent {
    /// Whether reminders run at all. Off stops every reminder and the focus
    /// timer.
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// How a reminder is shown: a bubble under the tray icon, or an OS
    /// notification. A bubble falls back to an OS notification whenever the
    /// tray icon cannot be seen, such as behind a full-screen app.
    ///
    /// Default: bubble
    pub style: Option<ReminderStyle>,
    /// Reminders that come due after this many minutes without any input on
    /// the computer wait until you are back, instead of firing at an empty
    /// desk. Where the system cannot say how long it has been idle (Linux),
    /// nothing is held.
    ///
    /// Default: 5
    pub idle_pause_minutes: Option<u32>,
    /// How long "Snooze" puts a reminder off.
    ///
    /// Default: 5
    pub snooze_minutes: Option<u32>,
    /// A reminder to drink water.
    ///
    /// Default: on, every 45 minutes
    pub water: Option<ReminderContent>,
    /// The 20-20-20 rule: every so often, look at something 20 feet (6 m) away
    /// for 20 seconds.
    ///
    /// Default: on, every 20 minutes
    pub eye_break: Option<ReminderContent>,
    /// A reminder to stand up and move.
    ///
    /// Default: on, every 60 minutes
    pub stand_up: Option<ReminderContent>,
    /// The focus timer (Pomodoro): work, then a short break, and a long break
    /// after a set number of rounds. It runs only when started.
    pub focus: Option<FocusTimerContent>,
}

/// One periodic reminder.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct ReminderContent {
    /// Whether this reminder runs.
    pub enabled: Option<bool>,
    /// Minutes between reminders.
    pub interval_minutes: Option<u32>,
}

/// The focus timer's lengths, in minutes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct FocusTimerContent {
    /// Length of a focus round.
    ///
    /// Default: 25
    pub focus_minutes: Option<u32>,
    /// Length of the break after each round.
    ///
    /// Default: 5
    pub short_break_minutes: Option<u32>,
    /// Length of the break after every `rounds_before_long_break` rounds.
    ///
    /// Default: 15
    pub long_break_minutes: Option<u32>,
    /// How many focus rounds come before a long break.
    ///
    /// Default: 4
    pub rounds_before_long_break: Option<u32>,
}

/// How a reminder is shown.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    JsonSchema,
    MergeFrom,
    strum::VariantArray,
    strum::VariantNames,
)]
#[serde(rename_all = "snake_case")]
pub enum ReminderStyle {
    /// A bubble under the tray icon, or an OS notification when the icon
    /// cannot be seen.
    #[default]
    Bubble,
    /// Always an OS notification.
    System,
}

/// What agents may do beyond answering in their tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AgentsContent {
    /// Whether an agent may start other agents in tabs of their own, give them
    /// tasks and wait for the results. Each one spends tokens of its own and
    /// keeps its permission prompts. For Claude Code, Codex, Copilot and
    /// OpenCode in local and WSL projects; applies to agents started afterwards.
    ///
    /// Default: false
    pub orchestration: Option<bool>,
    /// Whether an agent started by another agent works in a Git worktree of
    /// its own, on a new branch, unless the agent starting it says otherwise.
    ///
    /// Default: false
    pub own_worktree: Option<bool>,
    /// Whether an agent that stopped at its usage limit goes on by itself once
    /// the limit has reset. For Claude Code and Codex in local projects, while
    /// Zode is open.
    ///
    /// Default: true
    pub continue_after_limit: Option<bool>,
    /// Whether to end the process of an agent that has been idle, and start it
    /// again on the same session when its tab is opened. For Claude Code tabs.
    ///
    /// Default: false
    pub hibernate_idle: Option<bool>,
    /// Experimental: the same for idle Codex tabs, apart from the setting
    /// above. Only a tab opened on an existing session, after a turn of its
    /// own; not on Windows or in remote projects.
    ///
    /// Default: false
    pub hibernate_idle_codex: Option<bool>,
    /// Experimental: the same for idle OpenCode tabs. Only a tab opened on an
    /// existing session of its own server, after a turn of its own; not in
    /// remote projects.
    ///
    /// Default: false
    pub hibernate_idle_opencode: Option<bool>,
    /// How long an agent has to be idle for that, in minutes, from 1 to 1440.
    ///
    /// Default: 30
    pub hibernate_after_minutes: Option<u64>,
    /// Whether agents keep running when Zode is closed, to be picked up again
    /// when it is next opened. Closing an agent's tab still ends it. Local
    /// projects; applies to agents started afterwards.
    ///
    /// Default: false
    pub keep_running: Option<bool>,
}

/// Settings for OS notifications when an agent finishes answering.
///
/// One object rather than two flat keys: `quiet_period_ms` alone means
/// nothing without `enabled` beside it, and alphabetical key order would file
/// the two far apart in both `default.json` and the generated settings docs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AgentFinishedNotificationContent {
    /// Whether to post an OS notification when an agent finishes answering,
    /// is waiting for your approval, or its CLI exits. Posted regardless of
    /// window focus.
    ///
    /// The approval notification is only available for a Claude tab whose
    /// session Zode is tracking. It is read off Claude's permission dialog on
    /// screen, so a dialog Zode fails to recognise only loses that one
    /// notification.
    ///
    /// Default: true
    pub enabled: Option<bool>,
    /// How long an agent must stay quiet after its last output before the
    /// "finished answering" notification fires.
    ///
    /// Applies to every agent without a transcript signal -- everything except
    /// a Claude tab with a tracked session, which is notified when its
    /// transcript records the end of the turn and ignores this value.
    ///
    /// For those agents this is a debounce sitting on top of another debounce,
    /// not a guarantee: an agent that pauses longer than this while running a
    /// tool or waiting on a model reads as finished and notifies early. There
    /// is no protocol-level "reply finished" signal to read instead -- raise
    /// this value if early notifications happen often. Floored at 2000 --
    /// anything lower would fire on every pause inside a single reply.
    ///
    /// Default: 12000
    pub quiet_period_ms: Option<u64>,
    /// Whether to notify when an agent finishes answering.
    ///
    /// Default: true
    pub finished: Option<bool>,
    /// Whether to notify when an agent is waiting for your answer.
    ///
    /// Default: true
    pub needs_you: Option<bool>,
    /// Whether to notify when an agent's CLI exits.
    ///
    /// Default: true
    pub cli_ended: Option<bool>,
    /// The sound of a notification: `"default"` leaves it to the operating
    /// system, `"none"` is silent, and anything else is the path of a sound
    /// file (WAV, AIFF, MP3, FLAC or Ogg Vorbis). A file that is missing or
    /// is not a sound falls back to the default.
    ///
    /// Default: "default"
    pub sound: Option<String>,
    /// How loud a sound file is played, from 0.0 to 1.0. Does not change the
    /// operating system's own notification sound.
    ///
    /// Default: 1.0
    pub volume: Option<f32>,
    /// Whether the macOS Dock icon shows how many agent tabs are waiting for
    /// you.
    ///
    /// Default: true
    pub dock_badge: Option<bool>,
}

/// Settings for controlling this Zode from another device.
///
/// One object rather than two flat keys: `idle_timeout_minutes` means nothing
/// without `enabled` beside it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct RemoteControlSettingsContent {
    /// Whether this Zode may be controlled from another device. While this is
    /// off Zode opens no connection for it and watches no terminal.
    ///
    /// Turning it on also needs you to be signed in, and every device that may
    /// connect has to be approved here first by comparing a six-digit code.
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// How many minutes a connected device may go unused before it is
    /// disconnected. Typing, file and session requests and project requests
    /// count as use; pings and heartbeats do not. 0 turns the limit off.
    ///
    /// Default: 30
    pub idle_timeout_minutes: Option<u64>,
    /// Which agent events are pushed as notifications to the phones and
    /// tablets paired for remote control, while remote control is on. A device
    /// that already shows the agent concerned is not pushed to.
    pub push_notifications: Option<RemoteControlPushContent>,
}

/// What the `zode` command may do besides opening files.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct CliSettingsContent {
    /// Whether `zode worktree`, `zode terminal`, `zode agent` and `zode
    /// automation` may act on the running Zode. A program that can run them,
    /// an agent in a tab included, can then type into other tabs.
    ///
    /// Default: false
    pub allow_control: Option<bool>,
}

/// Which agent events reach paired devices as push notifications.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct RemoteControlPushContent {
    /// An agent is waiting for your approval.
    ///
    /// Default: true
    pub approval: Option<bool>,
    /// An agent finished answering. For agents whose transcript Zode cannot
    /// read this is a guess made after a minute of quiet, which a long-running
    /// command can also cause.
    ///
    /// Default: true
    pub answered: Option<bool>,
    /// An agent's session ended.
    ///
    /// Default: true
    pub ended: Option<bool>,
}

/// Settings for configuring the which-key popup behaviour.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct WhichKeySettingsContent {
    /// Whether to show the which-key popup when holding down key combinations
    ///
    /// Default: false
    pub enabled: Option<bool>,
    /// Delay in milliseconds before showing the which-key popup.
    ///
    /// Default: 700
    pub delay_ms: Option<u64>,
}

// An ExtendingVec in the settings can only accumulate new values.
//
// This is useful for things like private files where you only want
// to allow new values to be added.
//
// Consider using a HashMap<String, bool> instead of this type
// (like auto_install_extensions) so that user settings files can both add
// and remove values from the set.
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExtendingVec<T>(pub Vec<T>);

impl<T> Into<Vec<T>> for ExtendingVec<T> {
    fn into(self) -> Vec<T> {
        self.0
    }
}
impl<T> From<Vec<T>> for ExtendingVec<T> {
    fn from(vec: Vec<T>) -> Self {
        ExtendingVec(vec)
    }
}

impl<T: Clone> merge_from::MergeFrom for ExtendingVec<T> {
    fn merge_from(&mut self, other: &Self) {
        self.0.extend_from_slice(other.0.as_slice());
    }
}

// A SaturatingBool in the settings can only ever be set to true,
// later attempts to set it to false will be ignored.
//
// Used by `disable_ai`.
#[derive(Debug, Default, Copy, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SaturatingBool(pub bool);

impl From<bool> for SaturatingBool {
    fn from(value: bool) -> Self {
        SaturatingBool(value)
    }
}

impl From<SaturatingBool> for bool {
    fn from(value: SaturatingBool) -> bool {
        value.0
    }
}

impl merge_from::MergeFrom for SaturatingBool {
    fn merge_from(&mut self, other: &Self) {
        self.0 |= other.0
    }
}

#[derive(
    Copy,
    Clone,
    Default,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    MergeFrom,
    JsonSchema,
    derive_more::FromStr,
)]
#[serde(transparent)]
pub struct DelayMs(pub u64);

impl From<u64> for DelayMs {
    fn from(n: u64) -> Self {
        Self(n)
    }
}

impl std::fmt::Display for DelayMs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}ms", self.0)
    }
}
