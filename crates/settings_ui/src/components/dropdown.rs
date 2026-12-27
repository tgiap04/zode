use std::rc::Rc;

use gpui::{App, ElementId, IntoElement, RenderOnce, SharedString};
use heck::ToTitleCase as _;
use i18n::mark;
use ui::{ContextMenu, DropdownMenu, FluentBuilder as _, IconPosition, px};

// The labels are made from the names of enum variants, so nothing in the source
// spells them out for the check of the translations. Names of products are left
// out: they are the same in every language.
const _: &[&str] = &[
    mark("Active Editor"),
    mark("Add To Existing Window"),
    mark("After Delay"),
    mark("All"),
    mark("All Editors"),
    mark("Always"),
    mark("Always Home"),
    mark("Anywhere"),
    mark("Ask"),
    mark("Auto"),
    mark("Automatic"),
    mark("Background"),
    mark("Bar"),
    mark("Binary"),
    mark("Block"),
    mark("Border"),
    mark("Bottom"),
    mark("Boundary"),
    mark("Bounded"),
    mark("Bubble"),
    mark("Client"),
    mark("Close Window"),
    mark("Cmd Or Ctrl"),
    mark("Combined"),
    mark("Comfortable"),
    mark("Compact"),
    mark("Contained"),
    mark("Current File Directory"),
    mark("Current Project Directory"),
    mark("Custom"),
    mark("Dark"),
    mark("Decimal"),
    mark("Default"),
    mark("Detailed"),
    mark("Dim"),
    mark("Directories First"),
    mark("Disabled"),
    mark("Down"),
    mark("Eager"),
    mark("Editor Width"),
    mark("Empty Tab"),
    mark("Enabled"),
    mark("Error"),
    mark("Errors"),
    mark("Fallback"),
    mark("File Name First"),
    mark("File Path First"),
    mark("Files First"),
    mark("Find All References"),
    mark("First Project Directory"),
    mark("Fixed"),
    mark("Full"),
    mark("Grayscale"),
    mark("Gutter"),
    mark("Hidden"),
    mark("Hide"),
    mark("Hint"),
    mark("History"),
    mark("Hollow"),
    mark("Hover"),
    mark("Icon"),
    mark("In Comments"),
    mark("In Selections"),
    mark("Indent Aware"),
    mark("Indexed"),
    mark("Infer"),
    mark("Info"),
    mark("Information"),
    mark("Inherit"),
    mark("Inlay"),
    mark("Inline"),
    mark("Insert"),
    mark("Instruction"),
    mark("Keep Window Open"),
    mark("Label Color"),
    mark("Large"),
    mark("Last Session"),
    mark("Last Used"),
    mark("Last Workspace"),
    mark("Left"),
    mark("Left Aligned"),
    mark("Left Neighbour"),
    mark("Left Only"),
    mark("Left Open"),
    mark("Light"),
    mark("Line"),
    mark("Lower"),
    mark("Medium"),
    mark("Mixed"),
    mark("Neighbour"),
    mark("Never"),
    mark("Non Utf8"),
    mark("None"),
    mark("Normal"),
    mark("Off"),
    mark("On"),
    mark("On Focus Change"),
    mark("On Hover"),
    mark("On Typing"),
    mark("On Typing And Movement"),
    mark("On Window Change"),
    mark("On Yank"),
    mark("One Page"),
    mark("Open"),
    mark("Open A New Window"),
    mark("Platform Default"),
    mark("Prefer Line"),
    mark("Preserve Indent"),
    mark("Program"),
    mark("Quit App"),
    mark("Remaining"),
    mark("Replace"),
    mark("Replace Subsequence"),
    mark("Replace Suffix"),
    mark("Right"),
    mark("Right Aligned"),
    mark("Right Open"),
    mark("Select"),
    mark("Selection"),
    mark("Server"),
    mark("Service"),
    mark("Small"),
    mark("Smart"),
    mark("Split"),
    mark("Staged Hollow"),
    mark("Standard"),
    mark("Statement"),
    mark("Subtle"),
    mark("Syntax Aware"),
    mark("System"),
    mark("Terminal Controlled"),
    mark("Top"),
    mark("Tracked Files"),
    mark("Trailing"),
    mark("Underline"),
    mark("Unified"),
    mark("Unstaged Hollow"),
    mark("Up"),
    mark("Upper"),
    mark("Used"),
    mark("Vertical Scroll Margin"),
    mark("Warning"),
    mark("With Arguments"),
    mark("Without Permission Prompts"),
    mark("Wrapped"),
    mark("X Large"),
];

fn shown_label(label: &'static str, title_case: bool) -> SharedString {
    if !title_case {
        return label.into();
    }
    let label = label.to_title_case();
    i18n::translated(&label).map_or_else(|| label.into(), SharedString::new_static)
}

#[derive(IntoElement)]
pub struct EnumVariantDropdown<T>
where
    T: strum::VariantArray + strum::VariantNames + Copy + PartialEq + Send + Sync + 'static,
{
    id: ElementId,
    current_value: T,
    variants: &'static [T],
    labels: &'static [&'static str],
    should_do_title_case: bool,
    tab_index: Option<isize>,
    on_change: Rc<dyn Fn(T, &mut ui::Window, &mut App) + 'static>,
}

impl<T> EnumVariantDropdown<T>
where
    T: strum::VariantArray + strum::VariantNames + Copy + PartialEq + Send + Sync + 'static,
{
    pub fn new(
        id: impl Into<ElementId>,
        current_value: T,
        variants: &'static [T],
        labels: &'static [&'static str],
        on_change: impl Fn(T, &mut ui::Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            current_value,
            variants,
            labels,
            should_do_title_case: true,
            tab_index: None,
            on_change: Rc::new(on_change),
        }
    }

    pub fn title_case(mut self, title_case: bool) -> Self {
        self.should_do_title_case = title_case;
        self
    }

    pub fn tab_index(mut self, tab_index: isize) -> Self {
        self.tab_index = Some(tab_index);
        self
    }
}

impl<T> RenderOnce for EnumVariantDropdown<T>
where
    T: strum::VariantArray + strum::VariantNames + Copy + PartialEq + Send + Sync + 'static,
{
    fn render(self, window: &mut ui::Window, cx: &mut ui::App) -> impl gpui::IntoElement {
        let current_value_label = self.labels[self
            .variants
            .iter()
            .position(|v| *v == self.current_value)
            .unwrap()];

        let context_menu = window.use_keyed_state(
            // The menu is built once and holds its labels in one language.
            (
                ElementId::from(current_value_label),
                shown_label(current_value_label, self.should_do_title_case),
            ),
            cx,
            |window, cx| {
                ContextMenu::new(window, cx, move |mut menu, _, _| {
                    for (&value, &label) in std::iter::zip(self.variants, self.labels) {
                        let on_change = self.on_change.clone();
                        let current_value = self.current_value;
                        menu = menu.toggleable_entry(
                            shown_label(label, self.should_do_title_case),
                            value == current_value,
                            IconPosition::End,
                            None,
                            move |window, cx| {
                                on_change(value, window, cx);
                            },
                        );
                    }
                    menu
                })
            },
        );

        DropdownMenu::new(
            self.id,
            shown_label(current_value_label, self.should_do_title_case),
            context_menu,
        )
        .when_some(self.tab_index, |elem, tab_index| elem.tab_index(tab_index))
        .select_trigger()
        .offset(gpui::Point {
            x: px(0.0),
            y: px(2.0),
        })
        .into_any_element()
    }
}
