//! The sizes of the Zode design, in the design's own pixels.
//!
//! Every value is a row of `docs/system/design-tokens.md` (sections 6.1 to 6.3).
//! Keeping them here means a component asks for "the primary button's radius"
//! rather than carrying its own literal, and a later change to the design is one
//! edit. Heights and paddings that must follow the user's UI scale are passed
//! through [`rems_from_px`](crate::rems_from_px) by the component; radii and
//! hairlines stay in pixels.

use gpui::{AbsoluteLength, Div, Hsla, Pixels, Styled, div};

/// Button heights and corner radii, by [`ButtonSize`](crate::ButtonSize).
pub mod button {
    pub const LARGE_HEIGHT: f32 = 36.;
    pub const LARGE_RADIUS: f32 = 9.;
    pub const MEDIUM_HEIGHT: f32 = 32.;
    pub const MEDIUM_RADIUS: f32 = 8.;
    pub const DEFAULT_HEIGHT: f32 = 28.;
    pub const DEFAULT_RADIUS: f32 = 7.;
    pub const COMPACT_HEIGHT: f32 = 24.;
    pub const COMPACT_RADIUS: f32 = 6.;
    pub const NONE_HEIGHT: f32 = 16.;
    pub const NONE_RADIUS: f32 = 4.;
}

/// The settings "select" trigger: a dropdown that shows its current value.
pub mod select {
    pub const MIN_WIDTH: f32 = 130.;
}

/// The settings window: navigation, page, setting cards and their controls.
pub mod settings {
    pub const NAV_WIDTH: f32 = 230.;
    pub const NAV_PADDING_X: f32 = 10.;
    pub const NAV_PADDING_Y: f32 = 12.;
    pub const SEARCH_HEIGHT: f32 = 32.;
    pub const SEARCH_RADIUS: f32 = 8.;
    pub const PAGE_PADDING_X: f32 = 28.;
    pub const FILES_HEADER_HEIGHT: f32 = 52.;
    pub const FILES_HEADER_PADDING_X: f32 = 20.;
    pub const FILE_SEGMENT_HEIGHT: f32 = 26.;
    pub const PAGE_PADDING_TOP: f32 = 22.;
    pub const CARD_RADIUS: f32 = 12.;
    pub const ROW_PADDING_X: f32 = 16.;
    pub const ROW_PADDING_Y: f32 = 14.;
    pub const ROW_GAP: f32 = 24.;
    pub const SECTION_GAP: f32 = 14.;
    pub const PAGE_TITLE_SIZE: f32 = 18.;
    pub const SECTION_HEADER_SIZE: f32 = 11.;
    pub const DESCRIPTION_LINE_HEIGHT: f32 = 1.45;
    pub const STEPPER_HEIGHT: f32 = 32.;
    pub const STEPPER_RADIUS: f32 = 8.;
    pub const STEPPER_BUTTON_WIDTH: f32 = 32.;
    pub const STEPPER_VALUE_WIDTH: f32 = 56.;
}

/// The data table: header strip, rows and cell padding.
pub mod table {
    pub const HEADER_HEIGHT: f32 = 32.;
    pub const ROW_HEIGHT: f32 = 32.;
    /// The result grid of the database panel, one notch tighter than a list.
    pub const GRID_ROW_HEIGHT: f32 = 30.;
    pub const CELL_PADDING_X: f32 = 12.;
}

/// The database panel: toolbar, result status bar and the history popover.
pub mod database {
    pub const TOOLBAR_HEIGHT: f32 = 44.;
    pub const STATUS_BAR_HEIGHT: f32 = 34.;
    pub const STATUS_BAR_PADDING_X: f32 = 12.;
    pub const STATUS_CHIP_PADDING_X: f32 = 8.;
    pub const HISTORY_WIDTH: f32 = 340.;
    pub const HISTORY_SEARCH_HEIGHT: f32 = 38.;
    pub const HISTORY_PADDING: f32 = 6.;
    pub const HISTORY_ROW_GAP: f32 = 2.;
    pub const HISTORY_ROW_RADIUS: f32 = 8.;
    pub const HISTORY_ROW_PADDING_X: f32 = 10.;
    pub const HISTORY_ROW_PADDING_Y: f32 = 7.;
    pub const HISTORY_FOOTER_PADDING_X: f32 = 12.;
    pub const HISTORY_FOOTER_PADDING_Y: f32 = 8.;
    pub const TREE_ROW_HEIGHT: f32 = 24.;
    pub const TREE_ROW_GAP: f32 = 7.;
    pub const TREE_INDENT: f32 = 16.;
    pub const TREE_PADDING_X: f32 = 8.;
}

/// The Docker panel: its header, list and the open row.
pub mod container {
    pub const LIST_HEADER_HEIGHT: f32 = 46.;
    pub const DETAIL_HEADER_HEIGHT: f32 = 48.;
    pub const HEADER_GAP: f32 = 10.;
    pub const HEADER_PADDING_X: f32 = 12.;
    pub const LIST_SEGMENT_HEIGHT: f32 = 26.;
    pub const DETAIL_SEGMENT_HEIGHT: f32 = 28.;
    pub const COUNT_PADDING_X: f32 = 8.;
    pub const ROW_HEIGHT: f32 = 32.;
    pub const LOG_FONT_SIZE: f32 = 12.;
    pub const LOG_LINE_HEIGHT: f32 = 1.7;
    pub const LOG_PADDING_X: f32 = 16.;
    pub const LOG_PADDING_Y: f32 = 12.;
    pub const STAT_CARD_RADIUS: f32 = 12.;
    pub const STAT_CARD_PADDING: f32 = 16.;
    pub const STAT_CARD_GAP: f32 = 10.;
    pub const STAT_VALUE_SIZE: f32 = 22.;
    pub const STAT_BAR_HEIGHT: f32 = 6.;
    pub const STAT_BAR_RADIUS: f32 = 3.;
    pub const SECTION_RADIUS: f32 = 12.;
    pub const SECTION_HEADER_HEIGHT: f32 = 36.;
    pub const SECTION_ROW_HEIGHT: f32 = 30.;
    pub const SECTION_PADDING_X: f32 = 14.;
    pub const INSPECT_PADDING_X: f32 = 20.;
    pub const INSPECT_GAP: f32 = 12.;
    pub const INSPECT_LABEL_WIDTH: f32 = 240.;
    pub const INSPECT_SEGMENT_HEIGHT: f32 = 24.;
}

/// The project search page and its search fields.
pub mod search {
    pub const LANDING_TITLE_SIZE: f32 = 14.;
    pub const LANDING_GAP: f32 = 10.;
    pub const LANDING_OPTION_GAP: f32 = 6.;
    pub const LANDING_MIN_WIDTH: f32 = 340.;
    /// A 32px search field is rounded one notch less than a 36px input.
    pub const FIELD_RADIUS: f32 = 8.;
}

/// The markdown preview and the markdown element's block styles.
pub mod markdown {
    /// The size of a label in the Settings window, `TextSize::Default`.
    pub const BODY_SIZE: f32 = 13.;
    pub const BODY_LINE_HEIGHT: f32 = 1.6;
    /// H1 to H6, from the title of a Settings page down to its descriptions.
    pub const HEADING_SIZES: [f32; 6] =
        [super::settings::PAGE_TITLE_SIZE, 16., 14.5, 13.5, 13., 12.];
    pub const H2_RULE_PADDING_BOTTOM: f32 = 6.;
    pub const CODE_SIZE: f32 = 12.;
    pub const CODE_LINE_HEIGHT: f32 = 1.6;
    pub const CODE_RADIUS: f32 = 10.;
    pub const CODE_PADDING_X: f32 = 16.;
    pub const CODE_PADDING_Y: f32 = 14.;
    pub const TABLE_RADIUS: f32 = 10.;
    pub const TABLE_CELL_PADDING_X: f32 = 14.;
    pub const TABLE_CELL_PADDING_Y: f32 = 9.;
    pub const ARTICLE_MAX_WIDTH: f32 = 880.;
    pub const ARTICLE_PADDING: f32 = 28.;
}

/// The tab, the tab bar that holds it, and the segmented control.
pub mod tab {
    use crate::IconSize;

    /// The file icon and the close glyph; the design draws both at 11px.
    pub const ICON_SIZE: IconSize = IconSize::XSmall;
    pub const HEIGHT: f32 = 30.;
    pub const RADIUS: f32 = 8.;
    pub const GAP: f32 = 6.;
    pub const PADDING: f32 = 14.;
    pub const PADDING_WITH_CLOSE: f32 = 8.;
    pub const BAR_HEIGHT: f32 = 40.;
    /// The floating window's strip: a shorter bar of smaller, ringed pills.
    pub const COMPACT_BAR_HEIGHT: f32 = 36.;
    pub const COMPACT_HEIGHT: f32 = 26.;
    pub const COMPACT_RADIUS: f32 = 7.;
    pub const COMPACT_BAR_PADDING_X: f32 = 8.;
    pub const COMPACT_GAP: f32 = 6.;
    pub const COMPACT_PADDING: f32 = 10.;
    pub const COMPACT_TEXT_SIZE: f32 = 12.;
    /// The space between a tab's file icon and its name.
    pub const CONTENT_GAP: f32 = 8.;
    pub const SEGMENT_TRACK_PADDING: f32 = 3.;
    pub const SEGMENT_GAP: f32 = 2.;
    pub const SEGMENT_TRACK_RADIUS: f32 = 9.;
    pub const SEGMENT_RADIUS: f32 = 6.;
}

/// The switch, in its regular and small sizes.
pub mod switch {
    pub const WIDTH: f32 = 38.;
    pub const HEIGHT: f32 = 22.;
    pub const KNOB: f32 = 16.;
    pub const SMALL_WIDTH: f32 = 30.;
    pub const SMALL_HEIGHT: f32 = 18.;
    pub const SMALL_KNOB: f32 = 12.;
}

/// Text fields.
pub mod input {
    pub const HEIGHT: f32 = 36.;
    pub const RADIUS: f32 = 9.;
    pub const PADDING_X: f32 = 12.;
    pub const FOCUS_RING_WIDTH: f32 = 3.;
}

/// The commit message box and its Commit button in the Source Control panel.
pub mod commit_box {
    pub const RADIUS: f32 = 10.;
    pub const EDITOR_MIN_HEIGHT: f32 = 38.;
    pub const PADDING_X: f32 = 10.;
    pub const GAP: f32 = 10.;
    pub const CHEVRON_WIDTH: f32 = 40.;
}

/// List, tree and settings-navigation rows.
pub mod row {
    pub const RADIUS: f32 = 6.;
    pub const TREE_HEIGHT: f32 = 25.;
    pub const TREE_INDENT: f32 = 16.;
    /// Between a tree row's icon and its name.
    pub const ICON_TEXT_GAP: f32 = 10.;
    pub const NAV_HEIGHT: f32 = 28.;
    pub const NAV_RADIUS: f32 = 7.;
    pub const HEADER_HEIGHT: f32 = 32.;
}

/// Kbd chip, count pill, status chip, status dot and progress bar.
pub mod badge {
    pub const KBD_RADIUS: f32 = 4.;
    pub const COUNT_HEIGHT: f32 = 16.;
    pub const COUNT_RADIUS: f32 = 10.;
    pub const CHIP_RADIUS: f32 = 6.;
    pub const DOT: f32 = 7.;
    pub const DOT_SMALL: f32 = 6.;
    pub const PROGRESS_HEIGHT: f32 = 6.;
    pub const PROGRESS_RADIUS: f32 = 3.;
    pub const PROGRESS_COMPACT_HEIGHT: f32 = 4.;
    pub const PROGRESS_COMPACT_RADIUS: f32 = 2.;
}

/// The editor's own chrome: the toolbar with the breadcrumbs, and the gutter beside the code.
pub mod editor {
    /// The row that holds the breadcrumbs and the editor's quick actions.
    pub const TOOLBAR_HEIGHT: f32 = 36.;
    pub const TOOLBAR_PADDING_X: f32 = 14.;
    pub const BREADCRUMB_GAP: f32 = 6.;
    pub const BREADCRUMB_FONT_SIZE: f32 = 12.;
    /// The space between a line number's right edge and the code.
    pub const GUTTER_NUMBER_RIGHT_PADDING: f32 = 20.;
    /// The bar down the leading edge of the active line.
    pub const ACTIVE_LINE_BAR_WIDTH: f32 = 2.;
}

/// The diff view: the bar down a changed line, the stripes on the side that has
/// no line, and the file header.
pub mod diff {
    /// The bar down the leading edge of an added or deleted line.
    pub const BAR_WIDTH: f32 = 3.;
    /// The design's stripes are two 6 px bands at 135 degrees, so a band repeats
    /// every 12 px across and every 12 x sqrt(2) px down a column.
    pub const STRIPE_REPEAT_DOWN: f32 = 17.;
    pub const FILE_HEADER_RADIUS: f32 = 8.;
    pub const FILE_HEADER_CHIP_RADIUS: f32 = 5.;
    pub const FILE_HEADER_CHIP_PADDING_X: f32 = 7.;
    pub const FILE_HEADER_CHIP_SIZE: f32 = 11.;
}

/// A checkout's card in the worktrees panel.
pub mod worktree_card {
    pub const RADIUS: f32 = 10.;
    pub const PADDING_X: f32 = 14.;
    pub const PADDING_Y: f32 = 12.;
    pub const GAP: f32 = 6.;
}

/// A commit's row in the Source Control panel.
pub mod commit_row {
    pub const HEIGHT: f32 = 30.;
    pub const RADIUS: f32 = 7.;
    pub const PADDING_X: f32 = 6.;
    pub const LIST_INSET: f32 = 8.;
    pub const GAP: f32 = 8.;
    pub const AVATAR: f32 = 18.;
}

/// The branch picker popover.
pub mod branch_picker {
    pub const POPOVER_WIDTH: f32 = 390.;
}

/// The GitHub page.
pub mod github {
    pub const PAGE_PADDING_X: f32 = 20.;
    pub const HEADER_PADDING_TOP: f32 = 16.;
    pub const HEADER_PADDING_BOTTOM: f32 = 12.;
    pub const TITLE_SIZE: f32 = 16.;
    pub const TABS_PADDING_Y: f32 = 12.;
    pub const WELL_MARGIN_BOTTOM: f32 = 16.;
    pub const WELL_RADIUS: f32 = 12.;
    pub const ISSUE_ROW_PADDING_X: f32 = 14.;
    pub const ISSUE_ROW_GAP: f32 = 12.;
    pub const PULL_REQUEST_ROW_HEIGHT: f32 = 40.;
    pub const PULL_REQUEST_COLUMN_GAP: f32 = 8.;
    pub const PULL_REQUEST_NUMBER_WIDTH: f32 = 56.;
    pub const PULL_REQUEST_BRANCHES_WIDTH: f32 = 280.;
    pub const PULL_REQUEST_CHECKS_WIDTH: f32 = 110.;
    pub const PULL_REQUEST_STATE_WIDTH: f32 = 90.;
    pub const PULL_REQUEST_AUTHOR_WIDTH: f32 = 130.;
    pub const PULL_REQUEST_DATE_WIDTH: f32 = 90.;
    pub const PILL_RADIUS: f32 = 10.;

    /// An issue's or pull request's own tab.
    pub const DETAIL_PADDING_TOP: f32 = 22.;
    pub const DETAIL_PADDING_X: f32 = 32.;
    pub const DETAIL_GAP: f32 = 16.;
    pub const DETAIL_TITLE_SIZE: f32 = 20.;
    pub const DETAIL_TITLE_LINE_HEIGHT: f32 = 27.;
    pub const STATE_PILL_RADIUS: f32 = 12.;
    pub const ACTION_BUTTON_HEIGHT: f32 = 26.;
    pub const ACTION_BUTTON_RADIUS: f32 = 7.;
    pub const CARD_RADIUS: f32 = 12.;
    pub const CARD_BODY_PADDING_X: f32 = 18.;
    pub const CARD_BODY_PADDING_Y: f32 = 16.;
    pub const CARD_BODY_TEXT_SIZE: f32 = 13.5;
    pub const CARD_HEADER_PADDING_X: f32 = 14.;
    pub const CARD_HEADER_PADDING_Y: f32 = 8.;
    pub const COMMENT_AVATAR: f32 = 30.;
    pub const COMMENT_GAP: f32 = 12.;
    pub const COMMENT_TEXT_SIZE: f32 = 13.;
    pub const BADGE_RADIUS: f32 = 5.;
    pub const COMPOSER_RADIUS: f32 = 12.;
    pub const COMPOSER_SEGMENT_HEIGHT: f32 = 24.;
    pub const COMPOSER_FOOTER_BUTTON_HEIGHT: f32 = 30.;
    pub const COMPOSER_MIN_BODY_HEIGHT: f32 = 84.;

    /// A pull request's tab.
    pub const PR_HEADER_PADDING_X: f32 = 28.;
    pub const PR_TAB_HEIGHT: f32 = 36.;
    pub const PR_SIDEBAR_WIDTH: f32 = 280.;
    pub const PR_COLUMN_GAP: f32 = 24.;
    pub const SIDEBAR_CARD_PADDING_X: f32 = 14.;
    pub const SIDEBAR_CARD_PADDING_Y: f32 = 12.;
    pub const BRANCH_PILL_RADIUS: f32 = 6.;
}

/// The space around the cells of a terminal pane: Orca's 4px on every side,
/// so the cells run close to the pane's edge.
pub mod terminal {
    pub const CONTENT_PADDING_X: f32 = 4.;
    pub const CONTENT_PADDING_Y: f32 = 4.;
}

/// The strip between two split panes, and the grip drawn on it.
pub mod split_handle {
    pub const SIZE: f32 = 6.;
    pub const GRIP_LENGTH: f32 = 36.;
    pub const GRIP_THICKNESS: f32 = 2.;
    pub const GRIP_RADIUS: f32 = 2.;
}

/// The floating window's frame and title strip.
pub mod floating_window {
    pub const RADIUS: f32 = 12.;
    pub const TITLE_HEIGHT: f32 = 36.;
    pub const DOT_SIZE: f32 = 11.;
    pub const DOT_GAP: f32 = 7.;
}

/// The in-IDE browser's toolbar and new-tab page.
pub mod browser {
    pub const TOOLBAR_HEIGHT: f32 = 44.;
    pub const TOOLBAR_GAP: f32 = 4.;
    pub const TOOLBAR_PADDING_X: f32 = 8.;
    pub const ADDRESS_HEIGHT: f32 = 30.;
    pub const ADDRESS_RADIUS: f32 = 8.;
    pub const ADDRESS_MARGIN_X: f32 = 6.;
    pub const NEW_TAB_TILE: f32 = 44.;
    pub const NEW_TAB_TILE_RADIUS: f32 = 12.;
    pub const NEW_TAB_ICON: f32 = 20.;
    pub const NEW_TAB_GAP: f32 = 16.;
}

/// A page that says there is nothing here yet.
pub mod empty_state {
    pub const TILE: f32 = 52.;
    pub const TILE_RADIUS: f32 = 14.;
    pub const TILE_ICON: f32 = 24.;
    pub const GAP: f32 = 14.;
    pub const TEXT_GAP: f32 = 4.;
    pub const TITLE_SIZE: f32 = 14.;
    pub const BODY_SIZE: f32 = 12.;
    pub const BUTTON_GAP: f32 = 8.;
}

/// Menus, popovers, modals, toasts, tooltips and the bars that sit around the page.
pub mod overlay {
    pub const SURFACE_RADIUS: f32 = 8.;
    pub const MENU_RADIUS: f32 = 12.;
    pub const MENU_PADDING: f32 = 6.;
    pub const MODAL_RADIUS: f32 = 14.;
    pub const TOAST_RADIUS: f32 = 12.;
    pub const TOAST_TILE: f32 = 22.;
    pub const TOAST_TILE_RADIUS: f32 = 6.;
    pub const TOAST_PADDING_Y: f32 = 10.;
    pub const TOAST_PADDING_LEFT: f32 = 12.;
    pub const TOAST_PADDING_RIGHT: f32 = 10.;
    pub const TOAST_GAP: f32 = 10.;
    pub const TOOLTIP_RADIUS: f32 = 9.;
    pub const TOOLTIP_PADDING_Y: f32 = 8.;
    pub const TOOLTIP_PADDING_X: f32 = 10.;
    pub const MENU_ITEM_HEIGHT: f32 = 27.;
    pub const MENU_CHECKABLE_ITEM_HEIGHT: f32 = 28.;
    pub const MENU_ITEM_RADIUS: f32 = 7.;
    /// Account and New (+) menu rows.
    pub const MENU_ITEM_HEIGHT_LARGE: f32 = 30.;
    /// The floating window's launcher rows.
    pub const MENU_ITEM_HEIGHT_LAUNCHER: f32 = 29.;
    /// The project rail menu's rows.
    pub const MENU_ITEM_HEIGHT_PROJECT: f32 = 29.;
    /// New Session rows, which carry an icon tile.
    pub const MENU_ITEM_HEIGHT_TALL: f32 = 34.;
    pub const MENU_TILE_SIZE: f32 = 20.;
    pub const MENU_TILE_RADIUS: f32 = 6.;
    pub const MENU_TILE_GAP: f32 = 10.;
    pub const ACCOUNT_MENU_WIDTH: f32 = 260.;
    pub const NEW_MENU_WIDTH: f32 = 300.;
    pub const LAUNCHER_MENU_WIDTH: f32 = 240.;
    pub const PROJECT_MENU_WIDTH: f32 = 240.;
    /// The status bar's remote-control menu.
    pub const REMOTE_MENU_WIDTH: f32 = 300.;
    pub const MENU_ITEM_HEIGHT_REMOTE: f32 = 30.;
    pub const REMOTE_MENU_HEADER_GAP: f32 = 8.;
    pub const REMOTE_MENU_DOT: f32 = 8.;
    pub const MENU_ITEM_PADDING_X: f32 = 10.;
    pub const MENU_CHECK_COLUMN: f32 = 14.;
    /// Where a row's text starts, from the row's left edge, once the menu reserves
    /// a check column: 6 of padding, the 14px column, a 4px gap.
    pub const MENU_CHECK_LABEL_OFFSET: f32 = 24.;
    pub const MENU_CHECK_GAP: f32 = 4.;
    /// A check-column row pads 6px on the left where other rows pad
    /// `MENU_ITEM_PADDING_X`.
    pub const MENU_CHECK_ROW_PADDING_LEFT: f32 = 6.;
    pub const MENU_NOTE_MARGIN_TOP: f32 = 6.;
    pub const MENU_NOTE_PADDING_Y: f32 = 8.;
    pub const MENU_CAPTION_PADDING_Y: f32 = 4.;
    /// Past this the menu cuts a label with `…` instead of widening further.
    pub const MENU_MAX_WIDTH: f32 = 480.;
    pub const MENU_SEPARATOR_MARGIN_Y: f32 = 5.;
    pub const MENU_SEPARATOR_MARGIN_X: f32 = 4.;
    pub const MODAL_HEADER_PADDING_X: f32 = 18.;
    pub const MODAL_HEADER_PADDING_TOP: f32 = 16.;
    /// Between a header's tile and its title.
    pub const MODAL_HEADER_TILE_GAP: f32 = 12.;
    pub const MODAL_BODY_PADDING_Y: f32 = 10.;
    pub const MODAL_BODY_PADDING_X: f32 = 18.;
    pub const MODAL_FOOTER_PADDING_Y: f32 = 12.;
    pub const MODAL_FOOTER_PADDING_X: f32 = 18.;
    pub const MODAL_FOOTER_GAP: f32 = 8.;
    pub const COMMAND_PALETTE_WIDTH: f32 = 520.;
    pub const COMMAND_PALETTE_INPUT_HEIGHT: f32 = 48.;
    pub const COMMAND_PALETTE_ITEM_HEIGHT: f32 = 32.;
    pub const COMMAND_PALETTE_ITEM_RADIUS: f32 = 8.;
    pub const QUICK_OPEN_WIDTH: f32 = 500.;
    pub const QUICK_OPEN_INPUT_HEIGHT: f32 = 44.;
    pub const QUICK_OPEN_RADIUS: f32 = 12.;
    pub const TITLE_BAR_HEIGHT: f32 = 40.;
    pub const TITLE_BAR_PADDING_X: f32 = 12.;
    pub const TITLE_BAR_MENU_PADDING_X: f32 = 8.;
    pub const TITLE_BAR_MENU_PADDING_Y: f32 = 5.;
    pub const TITLE_BAR_MENU_RADIUS: f32 = 6.;
    pub const SEARCH_PILL_WIDTH: f32 = 420.;
    pub const SEARCH_PILL_HEIGHT: f32 = 26.;
    pub const SEARCH_PILL_RADIUS: f32 = 8.;
    pub const STATUS_BAR_HEIGHT: f32 = 28.;
    pub const STATUS_BAR_PADDING_X: f32 = 14.;
    pub const STATUS_BAR_GAP: f32 = 8.;
    /// The space between a status item's own parts, such as a bar and its words.
    pub const STATUS_BAR_ITEM_GAP: f32 = 6.;
    pub const USAGE_BAR_WIDTH: f32 = 48.;
    pub const USAGE_BAR_HEIGHT: f32 = 6.;
    /// Between two usage chips, by how much each says.
    pub const USAGE_CHIP_GAP_DETAILED: f32 = 12.;
    pub const USAGE_CHIP_GAP_COMPACT: f32 = 14.;
    /// The usage item gives way to its neighbours down to this.
    pub const USAGE_AREA_MIN_WIDTH: f32 = 64.;
    /// How far past its bounds the usage row may draw before it is cut off.
    pub const USAGE_CLIP_MARGIN: f32 = 3.;
    /// The `+N` pill that stands for the chips that do not fit.
    pub const USAGE_MORE_HEIGHT: f32 = 16.;
    pub const USAGE_MORE_PADDING_X: f32 = 6.;
    /// The usage popover: its width, the least left of the window's on the
    /// sides, and its distance above the bar.
    pub const USAGE_PANEL_WIDTH: f32 = 440.;
    pub const USAGE_PANEL_MARGIN: f32 = 16.;
    pub const USAGE_PANEL_OFFSET: f32 = 8.;
    /// What the popover leaves of the window's height for the bar and above.
    pub const USAGE_PANEL_BOTTOM_ROOM: f32 = 64.;
    pub const USAGE_PANEL_ROW_PADDING_X: f32 = 14.;
    pub const USAGE_PANEL_ROW_PADDING_Y: f32 = 10.;
    pub const USAGE_PANEL_HEADER_PADDING_TOP: f32 = 12.;
    pub const USAGE_PANEL_HEADER_PADDING_BOTTOM: f32 = 8.;
    pub const USAGE_PANEL_ROW_GAP: f32 = 10.;
    /// Where a line under a row's name starts: the icon and the gap after it.
    pub const USAGE_PANEL_INDENT: f32 = 30.;
    pub const USAGE_PANEL_ICON_BOX: f32 = 20.;
    pub const USAGE_PANEL_ICON_RADIUS: f32 = 6.;
    pub const USAGE_PANEL_NAME_SIZE: f32 = 13.;
    pub const USAGE_PANEL_STATUS_SIZE: f32 = 11.;
    pub const USAGE_PANEL_SMALL_SIZE: f32 = 10.;
    pub const USAGE_PANEL_VALUE_SIZE: f32 = 12.;
    pub const USAGE_PANEL_VALUE_WIDTH: f32 = 36.;
    pub const USAGE_PANEL_POOL_MAX_WIDTH: f32 = 96.;
    pub const USAGE_PANEL_METER_BAR: f32 = 28.;
    pub const USAGE_PANEL_SUMMARY_BAR: f32 = 30.;
    pub const USAGE_PANEL_BAR_HEIGHT: f32 = 5.;
    /// A row's detail beside the list: the space between the two, and its bars.
    pub const USAGE_DETAIL_GAP: f32 = 4.;
    pub const USAGE_DETAIL_BAR_HEIGHT: f32 = 6.;
    /// The gauge of a row in the account list, and its stacked windows.
    pub const USAGE_GAUGE_WIDTH: f32 = 192.;
    pub const USAGE_GAUGE_LABEL_WIDTH: f32 = 36.;
    pub const USAGE_GAUGE_BAR_HEIGHT: f32 = 4.;
    pub const USAGE_OPTIONS_WIDTH: f32 = 240.;
}

/// A one-pixel ring drawn just inside a parent's padding box.
///
/// GPUI has no inset `box-shadow`, so the design's `inset 0 0 0 1px` ring (the
/// selected row, a primary button's rim) is an absolutely positioned overlay
/// instead. It adds nothing to layout, so a row can show and hide it without
/// moving. The parent must be `relative()`.
pub fn inset_ring(color: Hsla, radius: Pixels) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(AbsoluteLength::Pixels(radius))
        .border_1()
        .border_color(color)
}

/// The design's `inset 0 1px 0` highlight: a one-pixel line along the top edge,
/// following the parent's corners. The parent must be `relative()`.
pub fn inset_top_highlight(color: Hsla, radius: Pixels) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(AbsoluteLength::Pixels(radius))
        .border_t_1()
        .border_color(color)
}

/// The cards, wells and banners inside a dialog body.
pub mod dialog {
    pub const CARD_RADIUS: f32 = 10.;
    /// The colour dialog's preset grid.
    pub const SWATCH_COLUMNS: u16 = 8;
    pub const SWATCH_GAP: f32 = 8.;
    pub const SWATCH_RADIUS: f32 = 8.;
    pub const BANNER_PADDING_X: f32 = 12.;
    pub const BANNER_PADDING_Y: f32 = 10.;
    pub const BANNER_GAP: f32 = 10.;
    /// Widths of the account dialogs, which fill their column of the design.
    pub const KEY_WIDTH: f32 = 500.;
    pub const DEVICES_WIDTH: f32 = 480.;
    pub const OTHER_ZODES_WIDTH: f32 = 530.;
    pub const PROJECT_FORM_WIDTH: f32 = 440.;
    /// The recovery key's header tile, and the well that holds the key.
    pub const KEY_TILE: f32 = 34.;
    pub const KEY_TILE_RADIUS: f32 = 9.;
    pub const KEY_TILE_ICON: f32 = 16.;
    pub const KEY_WELL_PADDING: f32 = 16.;
    pub const KEY_WELL_GAP: f32 = 12.;
    pub const KEY_SIZE: f32 = 17.;
    /// A card that says there is nothing in it yet.
    pub const EMPTY_PADDING: f32 = 20.;
    pub const EMPTY_GAP: f32 = 6.;
    pub const EMPTY_TILE: f32 = 36.;
    pub const EMPTY_TILE_RADIUS: f32 = 10.;
    pub const EMPTY_TILE_ICON: f32 = 16.;
    pub const MODAL_BODY_X: f32 = 18.;
    /// A row of a card: the sync dialog's three transfers.
    pub const ROW_PADDING_X: f32 = 14.;
    pub const ROW_PADDING_Y: f32 = 12.;
    pub const ROW_GAP: f32 = 12.;
    /// The pair of joined buttons at the end of such a row.
    pub const SEGMENT_PAIR_RADIUS: f32 = 8.;
    /// A row of the other-Zodes list: its tile, padding and the small button.
    pub const DEVICE_ROW_TILE: f32 = 28.;
    pub const DEVICE_ROW_TILE_ICON: f32 = 13.;
    pub const DEVICE_ROW_PADDING_X: f32 = 8.;
    pub const DEVICE_ROW_PADDING_Y: f32 = 7.;
    pub const DEVICE_ROW_GAP: f32 = 10.;
    pub const DEVICE_ROW_RADIUS: f32 = 8.;
    pub const DEVICE_ROW_BUTTON_HEIGHT: f32 = 26.;
    pub const DEVICE_ROW_DOT: f32 = 6.;
    pub const DEVICE_LIST_INSET: f32 = 10.;
    /// The boxes a code read between two screens is set in, one per character.
    pub const CODE_BOX_WIDTH: f32 = 34.;
    pub const CODE_BOX_HEIGHT: f32 = 40.;
    pub const CODE_BOX_RADIUS: f32 = 8.;
    pub const CODE_BOX_GAP: f32 = 6.;
    pub const CODE_BOX_FONT: f32 = 18.;
    /// The project-appearance dialogs: the preview tile in their header and the
    /// two controls the colour one holds.
    pub const PREVIEW_TILE: f32 = 44.;
    pub const PREVIEW_TILE_RADIUS: f32 = 12.;
    pub const PREVIEW_TILE_FONT: f32 = 15.;
    pub const INITIALS_INPUT_HEIGHT: f32 = 38.;
    pub const COLOUR_SWATCH: f32 = 28.;
    pub const COLOUR_SWATCH_RADIUS: f32 = 7.;
    pub const COLOUR_HEX_HEIGHT: f32 = 32.;
    pub const COLOUR_HEX_RADIUS: f32 = 8.;
    pub const COLOUR_HEX_FONT: f32 = 12.5;
}

/// The status bar's project footprint popover.
pub mod footprint {
    pub const WIDTH: f32 = 440.;
    pub const HEADER_PADDING_Y: f32 = 10.;
    pub const ROW_PADDING_Y: f32 = 8.;
    pub const RAM_COLUMN: f32 = 110.;
    pub const CPU_COLUMN: f32 = 70.;
    pub const DOT: f32 = 6.;
    pub const BAR_WIDTH: f32 = 90.;
    pub const BAR_HEIGHT: f32 = 4.;
    pub const BAR_RADIUS: f32 = 2.;
}

/// The Sessions and Devices panels.
pub mod panel {
    pub const SEARCH_PADDING: f32 = 10.;
    pub const SEARCH_GAP: f32 = 6.;
    pub const SEARCH_HEIGHT: f32 = 32.;
    pub const SEARCH_RADIUS: f32 = 8.;
    pub const SEARCH_PADDING_X: f32 = 10.;
    pub const SEARCH_BUTTON: f32 = 32.;
    pub const HEADER_CAPTION_PADDING: f32 = 14.;
    pub const GROUP_ROW_HEIGHT: f32 = 30.;
    pub const GROUP_ROW_RADIUS: f32 = 7.;
    pub const GROUP_ROW_PADDING_X: f32 = 8.;
    pub const GROUP_ROW_GAP: f32 = 8.;
    pub const GROUP_NESTED_INDENT: f32 = 16.;
    pub const LIST_INSET: f32 = 10.;
    pub const LIST_ROW_GAP: f32 = 2.;
    pub const SESSION_CARD_RADIUS: f32 = 10.;
    pub const SESSION_CARD_TOP_MARGIN: f32 = 6.;
    pub const SESSION_CARD_PADDING_X: f32 = 14.;
    pub const SESSION_CARD_PADDING_Y: f32 = 12.;
    pub const SESSION_CARD_GAP: f32 = 8.;
    pub const SESSION_PREVIEW_LINE_HEIGHT: f32 = 1.5;
    pub const SESSION_CHIP_PADDING_X: f32 = 8.;
    pub const SESSION_CHIP_PADDING_Y: f32 = 2.;
    pub const DEVICE_LIST_INSET: f32 = 8.;
    pub const DEVICE_ROW_PADDING_X: f32 = 8.;
    pub const DEVICE_ROW_PADDING_Y: f32 = 5.;
    pub const DEVICE_ROW_RADIUS: f32 = 8.;
    pub const DEVICE_ROW_GAP: f32 = 10.;
    pub const DEVICE_TEXT_LINE_HEIGHT: f32 = 1.25;
    pub const SECTION_PADDING_X: f32 = 16.;
    pub const FIRST_SECTION_PADDING_TOP: f32 = 8.;
    pub const SECTION_PADDING_TOP: f32 = 12.;
    pub const SUMMARY_PADDING_TOP: f32 = 12.;
    pub const SUMMARY_PADDING_BOTTOM: f32 = 6.;
    pub const WIRELESS_BUTTON_MARGIN_Y: f32 = 8.;
    pub const RELOAD_BUTTON: f32 = 26.;
    pub const RELOAD_RADIUS: f32 = 7.;
    pub const TAG_RADIUS: f32 = 4.;
    pub const UNAVAILABLE_PADDING_X: f32 = 14.;
    pub const UNAVAILABLE_PADDING_Y: f32 = 10.;
    pub const UNAVAILABLE_LINE_HEIGHT: f32 = 1.6;
}
