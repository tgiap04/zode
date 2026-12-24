use ui::SharedString;

/// A table cell with its content
#[derive(Clone, Debug)]
pub enum TableCell {
    /// Cell existing in the CSV
    Real {
        /// Cached display value (for performance)
        cached_value: SharedString,
    },
}

impl TableCell {
    /// Get the display value for this cell
    pub fn display_value(&self) -> Option<&SharedString> {
        let TableCell::Real { cached_value } = self;
        Some(cached_value)
    }
}
