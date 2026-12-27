use gpui::{Bounds, Pixels, Size, point, px, size};
use i18n::mark;

const IPHONE_USER_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";
const IPAD_USER_AGENT: &str = "Mozilla/5.0 (iPad; CPU OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1";

/// A screen size to preview the page at. Mobile presets also send a mobile user
/// agent, so sites that sniff it serve their mobile markup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ViewportPreset {
    Responsive,
    IphoneSe,
    Iphone15,
    Iphone15ProMax,
    Ipad,
    Laptop,
    Desktop,
    FullHd,
}

impl ViewportPreset {
    pub(crate) const ALL: [ViewportPreset; 8] = [
        ViewportPreset::Responsive,
        ViewportPreset::IphoneSe,
        ViewportPreset::Iphone15,
        ViewportPreset::Iphone15ProMax,
        ViewportPreset::Ipad,
        ViewportPreset::Laptop,
        ViewportPreset::Desktop,
        ViewportPreset::FullHd,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            ViewportPreset::Responsive => mark("Responsive"),
            ViewportPreset::IphoneSe => "iPhone SE",
            ViewportPreset::Iphone15 => "iPhone 15",
            ViewportPreset::Iphone15ProMax => "iPhone 15 Pro Max",
            ViewportPreset::Ipad => "iPad",
            ViewportPreset::Laptop => "1280 × 800",
            ViewportPreset::Desktop => "1440 × 900",
            ViewportPreset::FullHd => "1920 × 1080",
        }
    }

    /// Portrait size in logical pixels; `None` fills the pane.
    fn portrait_size(self) -> Option<Size<Pixels>> {
        let (width, height) = match self {
            ViewportPreset::Responsive => return None,
            ViewportPreset::IphoneSe => (375., 667.),
            ViewportPreset::Iphone15 => (393., 852.),
            ViewportPreset::Iphone15ProMax => (430., 932.),
            ViewportPreset::Ipad => (820., 1180.),
            ViewportPreset::Laptop => (800., 1280.),
            ViewportPreset::Desktop => (900., 1440.),
            ViewportPreset::FullHd => (1080., 1920.),
        };
        Some(size(px(width), px(height)))
    }

    /// Desktop sizes are landscape by nature, so "rotated" means portrait for them.
    fn is_landscape_by_default(self) -> bool {
        matches!(
            self,
            ViewportPreset::Laptop | ViewportPreset::Desktop | ViewportPreset::FullHd
        )
    }

    pub(crate) fn user_agent(self) -> Option<&'static str> {
        match self {
            ViewportPreset::IphoneSe
            | ViewportPreset::Iphone15
            | ViewportPreset::Iphone15ProMax => Some(IPHONE_USER_AGENT),
            ViewportPreset::Ipad => Some(IPAD_USER_AGENT),
            _ => None,
        }
    }
}

/// Where the page sits inside the pane for a preset: its size, shrunk to fit
/// when the pane is smaller, centered.
pub(crate) fn viewport_bounds(
    pane: Bounds<Pixels>,
    preset: ViewportPreset,
    rotated: bool,
) -> Bounds<Pixels> {
    let Some(portrait) = preset.portrait_size() else {
        return pane;
    };
    let landscape = preset.is_landscape_by_default() != rotated;
    let wanted = if landscape {
        size(portrait.height, portrait.width)
    } else {
        portrait
    };
    let fitted = size(
        wanted.width.min(pane.size.width),
        wanted.height.min(pane.size.height),
    );
    let origin = point(
        pane.origin.x + (pane.size.width - fitted.width) / 2.,
        pane.origin.y + (pane.size.height - fitted.height) / 2.,
    );
    Bounds::new(origin, fitted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(100.), px(50.)), size(px(width), px(height)))
    }

    #[test]
    fn responsive_fills_the_pane() {
        assert_eq!(
            viewport_bounds(pane(800., 600.), ViewportPreset::Responsive, false),
            pane(800., 600.)
        );
        assert_eq!(
            viewport_bounds(pane(800., 600.), ViewportPreset::Responsive, true),
            pane(800., 600.)
        );
    }

    #[test]
    fn a_phone_is_centered_at_its_size_when_it_fits() {
        let bounds = viewport_bounds(pane(1000., 1000.), ViewportPreset::IphoneSe, false);
        assert_eq!(bounds.size, size(px(375.), px(667.)));
        assert_eq!(bounds.origin, point(px(100. + 312.5), px(50. + 166.5)));
    }

    #[test]
    fn rotating_a_phone_swaps_its_sides() {
        let bounds = viewport_bounds(pane(1000., 1000.), ViewportPreset::IphoneSe, true);
        assert_eq!(bounds.size, size(px(667.), px(375.)));
    }

    #[test]
    fn desktop_presets_are_landscape_unless_rotated() {
        let pane = pane(2000., 2000.);
        assert_eq!(
            viewport_bounds(pane, ViewportPreset::Laptop, false).size,
            size(px(1280.), px(800.))
        );
        assert_eq!(
            viewport_bounds(pane, ViewportPreset::Laptop, true).size,
            size(px(800.), px(1280.))
        );
    }

    #[test]
    fn a_preset_larger_than_the_pane_is_clamped_to_it() {
        let bounds = viewport_bounds(pane(300., 500.), ViewportPreset::Ipad, false);
        assert_eq!(bounds.size, size(px(300.), px(500.)));
        assert_eq!(bounds.origin, point(px(100.), px(50.)));
    }

    #[test]
    fn only_mobile_presets_change_the_user_agent() {
        assert!(ViewportPreset::Iphone15.user_agent().is_some());
        assert!(ViewportPreset::Ipad.user_agent().is_some());
        assert!(ViewportPreset::Responsive.user_agent().is_none());
        assert!(ViewportPreset::FullHd.user_agent().is_none());
    }
}
