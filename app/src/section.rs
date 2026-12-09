//! Layer section geometry and drag state shared by the renderer and the rail UI.
//!
//! The scene clips to an inclusive range of source block layers. The rail maps
//! that range onto a vertical track with a minimum-size band so a one-layer
//! section stays as easy to grab as a tall one.

/// Visible track height in points.
pub(crate) const RAIL_HEIGHT: f32 = 340.0;
/// Container width: the fine ruler or readout sits left of the track, the end
/// labels right of it.
pub(crate) const RAIL_WIDTH: f32 = 170.0;
/// Track centre from the container's left edge.
pub(crate) const TRACK_X: f32 = 140.0;
pub(crate) const TRACK_WIDTH: f32 = 6.0;
pub(crate) const KNOB_WIDTH: f32 = 12.0;
/// Handle width; grips sit proud of the band so they read as draggable edges.
pub(crate) const CAP_WIDTH: f32 = 22.0;
/// Height of each edge grip and of the fine ruler's rows.
pub(crate) const CAP_HEIGHT: f32 = 10.0;
/// The band never draws shorter than this, even for one layer.
pub(crate) const MIN_BAND_HEIGHT: f32 = 30.0;
/// Sections up to this many extra layers show the layer picker while dragging.
pub(crate) const FINE_SPAN: i32 = 2;
pub(crate) const RULER_ROWS: usize = 9;
pub(crate) const RULER_ROW_HEIGHT: f32 = 16.0;
pub(crate) const RULER_HEIGHT: f32 = RULER_ROWS as f32 * RULER_ROW_HEIGHT + 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub min: i32,
    pub max: i32,
}

impl Bounds {
    fn span(self) -> f32 {
        (self.max - self.min).max(1) as f32
    }
}

/// The drawn band and the exact edge positions before the minimum size is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Band {
    pub top: f32,
    pub height: f32,
    pub high_y: f32,
    pub low_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Zone {
    HighCap,
    LowCap,
    Body,
    Above,
    Below,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edge {
    High,
    Low,
}

/// The pointer's held point relative to a layer's rail position. Preserving it
/// keeps a grabbed edge or band under the pointer instead of snapping to the
/// layer under the press point.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grab {
    pub start_layer: i32,
    pub offset: f32,
    pub rail_h: f32,
}

impl Grab {
    pub(crate) fn new(y: f32, layer: i32, bounds: Bounds, rail_h: f32) -> Self {
        Self {
            start_layer: layer,
            offset: y - edge_y(layer, bounds, rail_h),
            rail_h,
        }
    }

    pub(crate) fn layer_at(self, y: f32, bounds: Bounds) -> i32 {
        layer_at(y - self.offset, bounds, self.rail_h)
    }
}

/// One rail gesture, including the full-band gesture that has not made a
/// section yet. A press alone changes nothing; only a move does.
#[derive(Clone, Copy, Debug)]
pub(crate) enum SectionDrag {
    New {
        edge: Edge,
    },
    Edge {
        edge: Edge,
        fixed: i32,
        grab: Grab,
        start: [i32; 2],
    },
    Body {
        start_low: i32,
        span: i32,
        grab: Grab,
        start: [i32; 2],
    },
}

impl SectionDrag {
    pub(crate) fn picker_visible(self, low: i32, high: i32) -> bool {
        is_thin(low, high)
    }

    pub(crate) fn picker_centre(self, low: i32, high: i32) -> i32 {
        match self {
            Self::New { edge: Edge::High }
            | Self::Edge {
                edge: Edge::High, ..
            } => high,
            Self::New { edge: Edge::Low }
            | Self::Edge {
                edge: Edge::Low, ..
            } => low,
            Self::Body { .. } => low,
        }
    }

    /// The section to restore when the gesture is cancelled.
    pub(crate) fn start_section(self) -> Option<[i32; 2]> {
        match self {
            Self::New { .. } => None,
            Self::Edge { start, .. } | Self::Body { start, .. } => Some(start),
        }
    }
}

/// Vertical position of `layer` on the rail, top layer at zero.
pub(crate) fn edge_y(layer: i32, bounds: Bounds, rail_h: f32) -> f32 {
    if bounds.max <= bounds.min {
        return rail_h * 0.5;
    }
    let t = (bounds.max - layer) as f32 / bounds.span();
    rail_h * t.clamp(0.0, 1.0)
}

/// Layer under `y`, clamping beyond either end.
pub(crate) fn layer_at(y: f32, bounds: Bounds, rail_h: f32) -> i32 {
    if rail_h <= 0.0 || bounds.max <= bounds.min {
        return bounds.min;
    }
    let t = (1.0 - y / rail_h).clamp(0.0, 1.0);
    bounds.min + (t * bounds.span()).round() as i32
}

/// Band rectangle after enforcing the minimum grab height and keeping it on the rail.
pub(crate) fn band(low: i32, high: i32, bounds: Bounds, rail_h: f32) -> Band {
    let high_y = edge_y(high, bounds, rail_h);
    let low_y = edge_y(low, bounds, rail_h);
    let top = high_y.min(low_y);
    let bottom = high_y.max(low_y);
    let height = (bottom - top)
        .max(MIN_BAND_HEIGHT)
        .min(rail_h.max(MIN_BAND_HEIGHT));
    let centre = (top + bottom) * 0.5;
    let top = (centre - height * 0.5).clamp(0.0, (rail_h - height).max(0.0));
    Band {
        top,
        height,
        high_y,
        low_y,
    }
}

/// Which part of the rail `y` presses.
pub(crate) fn zone(y: f32, low: i32, high: i32, bounds: Bounds, rail_h: f32) -> Zone {
    let band = band(low, high, bounds, rail_h);
    if y < band.top {
        Zone::Above
    } else if y > band.top + band.height {
        Zone::Below
    } else if y <= band.top + CAP_HEIGHT {
        Zone::HighCap
    } else if y >= band.top + band.height - CAP_HEIGHT {
        Zone::LowCap
    } else {
        Zone::Body
    }
}

/// Whether a section is thin enough to show the layer picker while dragging.
pub(crate) fn is_thin(low: i32, high: i32) -> bool {
    high.saturating_sub(low) <= FINE_SPAN
}

/// Nine consecutive layers centred on `centre`, highest first so the list
/// reads in the same direction as the rail. `None` outside the schematic.
pub(crate) fn ruler_rows(centre: i32, bounds: Bounds) -> [Option<i32>; RULER_ROWS] {
    let start = centre + RULER_ROWS as i32 / 2;
    std::array::from_fn(|index| {
        let layer = start - index as i32;
        (layer >= bounds.min && layer <= bounds.max).then_some(layer)
    })
}

/// Ruler panel top so its centre row sits at `centre_y`, clamped to the rail.
pub(crate) fn ruler_top(centre_y: f32, rail_h: f32) -> f32 {
    (centre_y - RULER_HEIGHT * 0.5).clamp(0.0, (rail_h - RULER_HEIGHT).max(0.0))
}

/// Ruler panel left so it hugs the rail's left edge, with a gap before the handle.
pub(crate) fn ruler_left(width: f32) -> f32 {
    (TRACK_X - CAP_WIDTH * 0.5 - 10.0 - width).max(0.0)
}

/// Panel width for the widest visible layer number, so single-digit layers do
/// not leave a mostly empty row.
pub(crate) fn ruler_width(rows: &[Option<i32>; RULER_ROWS]) -> f32 {
    let digits = rows
        .iter()
        .flatten()
        .map(|layer| layer.to_string().len())
        .max()
        .unwrap_or(1);
    (24.0 + digits as f32 * 8.0).max(32.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Bounds = Bounds { min: 12, max: 95 };
    const HEIGHT: f32 = RAIL_HEIGHT;

    #[test]
    fn layers_map_to_the_ends_and_round_trip() {
        assert_eq!(edge_y(BOUNDS.max, BOUNDS, HEIGHT), 0.0);
        assert_eq!(edge_y(BOUNDS.min, BOUNDS, HEIGHT), HEIGHT);
        for layer in BOUNDS.min..=BOUNDS.max {
            assert_eq!(
                layer_at(edge_y(layer, BOUNDS, HEIGHT), BOUNDS, HEIGHT),
                layer
            );
        }
    }

    #[test]
    fn beyond_the_rail_clamps_to_the_bounds() {
        assert_eq!(layer_at(-20.0, BOUNDS, HEIGHT), BOUNDS.max);
        assert_eq!(layer_at(HEIGHT + 20.0, BOUNDS, HEIGHT), BOUNDS.min);
    }

    #[test]
    fn a_single_layer_band_keeps_a_grabbable_height() {
        let band = band(37, 37, BOUNDS, HEIGHT);
        assert_eq!(band.height, MIN_BAND_HEIGHT);
        assert!(band.top >= 0.0 && band.top + band.height <= HEIGHT);
        assert!((band.top + band.height * 0.5 - edge_y(37, BOUNDS, HEIGHT)).abs() < 0.01);
    }

    #[test]
    fn zones_cover_caps_body_and_track() {
        let low = 30;
        let high = 60;
        let band = band(low, high, BOUNDS, HEIGHT);
        assert_eq!(zone(band.top - 1.0, low, high, BOUNDS, HEIGHT), Zone::Above);
        assert_eq!(
            zone(band.top + 1.0, low, high, BOUNDS, HEIGHT),
            Zone::HighCap
        );
        assert_eq!(
            zone(band.top + band.height * 0.5, low, high, BOUNDS, HEIGHT),
            Zone::Body
        );
        assert_eq!(
            zone(band.top + band.height - 1.0, low, high, BOUNDS, HEIGHT),
            Zone::LowCap
        );
        assert_eq!(
            zone(band.top + band.height + 1.0, low, high, BOUNDS, HEIGHT),
            Zone::Below
        );
    }

    #[test]
    fn only_thin_sections_show_the_picker() {
        assert!(is_thin(37, 37));
        assert!(is_thin(37, 39));
        assert!(!is_thin(37, 40));
    }

    #[test]
    fn ruler_rows_centre_and_clip_at_the_ends() {
        let rows = ruler_rows(37, BOUNDS);
        assert_eq!(rows[4], Some(37));
        assert_eq!(rows[0], Some(41));
        assert_eq!(rows[8], Some(33));

        let rows = ruler_rows(BOUNDS.min, BOUNDS);
        assert_eq!(rows[4], Some(BOUNDS.min));
        assert_eq!(rows[8], None);
        assert_eq!(rows[0], Some(BOUNDS.min + 4));

        let rows = ruler_rows(BOUNDS.max, BOUNDS);
        assert_eq!(rows[4], Some(BOUNDS.max));
        assert_eq!(rows[0], None);
        assert_eq!(rows[8], Some(BOUNDS.max - 4));
    }

    #[test]
    fn ruler_hugs_the_rail_with_a_gap() {
        let left = ruler_left(40.0);
        assert_eq!(left, 79.0);
        assert_eq!(left + 40.0, TRACK_X - CAP_WIDTH * 0.5 - 10.0);
    }

    #[test]
    fn ruler_width_follows_the_widest_number() {
        let one = std::array::from_fn(|_| Some(7));
        let two = std::array::from_fn(|_| Some(42));
        let three = std::array::from_fn(|_| Some(128));
        assert!(ruler_width(&one) < ruler_width(&two));
        assert!(ruler_width(&two) < ruler_width(&three));
    }

    #[test]
    fn ruler_stays_inside_the_rail() {
        assert_eq!(ruler_top(0.0, HEIGHT), 0.0);
        assert_eq!(ruler_top(HEIGHT, HEIGHT), HEIGHT - RULER_HEIGHT);
        let top = ruler_top(HEIGHT * 0.5, HEIGHT);
        assert!((top + RULER_HEIGHT * 0.5 - HEIGHT * 0.5).abs() < 0.01);
    }
}
