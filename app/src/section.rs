//! Layer section model and rail geometry shared by the renderer and the rail UI.
//!
//! The scene clips to an inclusive range of source block layers. The rail maps
//! that range onto a vertical track with a minimum-size band so a one-layer
//! section stays as easy to grab as a tall one.

use litematica_preview_core::Liquid;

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

/// Liquids a view leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HiddenLiquids {
    pub water: bool,
    pub lava: bool,
}

impl HiddenLiquids {
    pub(crate) fn hides(self, liquid: Liquid) -> bool {
        match liquid {
            Liquid::Water => self.water,
            Liquid::Lava => self.lava,
        }
    }

    pub(crate) fn any(self) -> bool {
        self.water || self.lava
    }

    pub(crate) fn toggle(&mut self, liquid: Liquid) {
        match liquid {
            Liquid::Water => self.water ^= true,
            Liquid::Lava => self.lava ^= true,
        }
    }
}

/// Every source block layer in the loaded schematic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub min: i32,
    pub max: i32,
}

impl Bounds {
    fn span(self) -> f32 {
        (self.max - self.min).max(1) as f32
    }

    /// The whole schematic, which the rail draws as no section at all.
    pub(crate) fn all(self) -> LayerRange {
        LayerRange {
            low: self.min,
            high: self.max,
        }
    }

    /// Clamps `range` to the schematic; the whole range means no section.
    pub(crate) fn section(self, range: LayerRange) -> Option<LayerRange> {
        let low = range.low.clamp(self.min, self.max);
        let high = range.high.clamp(low, self.max);
        (low > self.min || high < self.max).then_some(LayerRange { low, high })
    }

    /// Steps the free edge; a one-layer section moves as a whole.
    pub(crate) fn step(self, section: Option<LayerRange>, delta: i32) -> Option<LayerRange> {
        let current = section.unwrap_or_else(|| self.all());
        let next = if current.low == current.high {
            let layer = (current.low + delta).clamp(self.min, self.max);
            LayerRange {
                low: layer,
                high: layer,
            }
        } else if current.high < self.max {
            current.with_edge(Edge::High, current.high + delta, self)
        } else if current.low > self.min {
            current.with_edge(Edge::Low, current.low + delta, self)
        } else if delta < 0 {
            LayerRange {
                low: self.min,
                high: self.max - 1,
            }
        } else {
            return section;
        };
        self.section(next)
    }
}

/// An inclusive range of source block layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayerRange {
    pub low: i32,
    pub high: i32,
}

impl LayerRange {
    pub(crate) fn new(low: i32, high: i32) -> Self {
        Self {
            low: low.min(high),
            high: low.max(high),
        }
    }

    pub(crate) fn span(self) -> i32 {
        self.high - self.low
    }

    pub(crate) fn edge(self, edge: Edge) -> i32 {
        match edge {
            Edge::High => self.high,
            Edge::Low => self.low,
        }
    }

    /// Moves one edge, keeping the other fixed and the edges ordered.
    pub(crate) fn with_edge(self, edge: Edge, layer: i32, bounds: Bounds) -> Self {
        match edge {
            Edge::High => Self::new(self.low, layer.clamp(self.low, bounds.max)),
            Edge::Low => Self::new(layer.clamp(bounds.min, self.high), self.high),
        }
    }

    /// Whether the rail shows the layer picker instead of a numeric readout.
    pub(crate) fn is_thin(self) -> bool {
        self.span() <= FINE_SPAN
    }
}

/// The drawn band and the exact edge positions before the minimum size is applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Band {
    pub top: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Zone {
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
struct Grab {
    /// Layer under the pointer at the press.
    layer: i32,
    offset: f32,
    rail_h: f32,
}

impl Grab {
    fn new(y: f32, layer: i32, bounds: Bounds, rail_h: f32) -> Self {
        Self {
            layer,
            offset: y - edge_y(layer, bounds, rail_h),
            rail_h,
        }
    }

    fn layer_at(self, y: f32, bounds: Bounds) -> i32 {
        layer_at(y - self.offset, bounds, self.rail_h)
    }
}

/// What a rail gesture changes as the pointer moves.
#[derive(Clone, Copy, Debug)]
enum Axis {
    Edge { edge: Edge, fixed: i32 },
    Body { start_low: i32, span: i32 },
}

/// One rail gesture, from press to release. A press alone changes nothing; only
/// a move does, so a click on the full band leaves the section untouched.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Drag {
    axis: Axis,
    grab: Grab,
    /// The section to restore when the gesture is cancelled; `None` when it
    /// started from every layer.
    from: Option<LayerRange>,
}

impl Drag {
    /// The gesture a press at `y` starts. Inside the full band a press anchors
    /// the end nearest to the pointer, so dragging opens a section from there.
    pub(crate) fn start(section: Option<LayerRange>, y: f32, bounds: Bounds, rail_h: f32) -> Self {
        let current = section.unwrap_or_else(|| bounds.all());
        let layer = layer_at(y, bounds, rail_h);
        let edge = |edge, fixed, seed| Self {
            axis: Axis::Edge { edge, fixed },
            grab: Grab::new(y, seed, bounds, rail_h),
            from: section,
        };
        match zone(y, current, bounds, rail_h) {
            Zone::HighCap => edge(Edge::High, current.low, current.high),
            Zone::LowCap => edge(Edge::Low, current.high, current.low),
            Zone::Body if section.is_none() && y <= rail_h * 0.5 => {
                edge(Edge::Low, bounds.max, layer)
            }
            Zone::Body if section.is_none() => edge(Edge::High, bounds.min, layer),
            Zone::Body => Self {
                axis: Axis::Body {
                    start_low: current.low,
                    span: current.span(),
                },
                grab: Grab::new(y, layer, bounds, rail_h),
                from: section,
            },
            Zone::Above => edge(Edge::High, current.low.min(layer), layer),
            Zone::Below => edge(Edge::Low, current.high.max(layer), layer),
        }
    }

    /// The section this gesture shows at pointer position `y`.
    pub(crate) fn range(self, y: f32, bounds: Bounds) -> LayerRange {
        let layer = self.grab.layer_at(y, bounds);
        match self.axis {
            Axis::Edge {
                edge: Edge::High,
                fixed,
            } => LayerRange::new(fixed, layer),
            Axis::Edge {
                edge: Edge::Low,
                fixed,
            } => LayerRange::new(layer, fixed),
            Axis::Body { start_low, span } => {
                let low = start_low + layer - self.grab.layer;
                let low = low.clamp(bounds.min, bounds.max - span);
                LayerRange {
                    low,
                    high: low + span,
                }
            }
        }
    }

    /// The edge this gesture drags, if it drags one.
    pub(crate) fn edge(self) -> Option<Edge> {
        match self.axis {
            Axis::Edge { edge, .. } => Some(edge),
            Axis::Body { .. } => None,
        }
    }

    /// The section to restore when the gesture is cancelled.
    pub(crate) fn from(self) -> Option<LayerRange> {
        self.from
    }

    /// The layer the layer picker centres on.
    pub(crate) fn picker_centre(self, current: LayerRange) -> i32 {
        match self.axis {
            Axis::Edge {
                edge: Edge::High, ..
            } => current.high,
            Axis::Edge { .. } | Axis::Body { .. } => current.low,
        }
    }
}

/// What the rail shows above its band besides the section readout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Overlay {
    Readout(LayerRange),
    Picker { centre: i32, interactive: bool },
}

/// The rail panel for the current hover and gesture, if any. A thin section
/// shows its neighbouring layers; a tall one shows its range.
pub(crate) fn overlay(
    section: Option<LayerRange>,
    hover: bool,
    drag: Option<Drag>,
) -> Option<Overlay> {
    let range = section?;
    if let Some(drag) = drag {
        return Some(if range.is_thin() {
            Overlay::Picker {
                centre: drag.picker_centre(range),
                interactive: false,
            }
        } else {
            Overlay::Readout(range)
        });
    }
    if !hover {
        return None;
    }
    if range.is_thin() {
        Some(Overlay::Picker {
            centre: range.low,
            interactive: true,
        })
    } else {
        Some(Overlay::Readout(range))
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
pub(crate) fn band(range: LayerRange, bounds: Bounds, rail_h: f32) -> Band {
    let high_y = edge_y(range.high, bounds, rail_h);
    let low_y = edge_y(range.low, bounds, rail_h);
    let top = high_y.min(low_y);
    let bottom = high_y.max(low_y);
    let height = (bottom - top)
        .max(MIN_BAND_HEIGHT)
        .min(rail_h.max(MIN_BAND_HEIGHT));
    let centre = (top + bottom) * 0.5;
    let top = (centre - height * 0.5).clamp(0.0, (rail_h - height).max(0.0));
    Band { top, height }
}

/// Which part of the rail `y` presses.
fn zone(y: f32, range: LayerRange, bounds: Bounds, rail_h: f32) -> Zone {
    let band = band(range, bounds, rail_h);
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
    fn a_single_layer_band_keeps_a_grabbable_height() {
        let band = band(LayerRange::new(37, 37), BOUNDS, HEIGHT);
        assert_eq!(band.height, MIN_BAND_HEIGHT);
        assert!(band.top >= 0.0 && band.top + band.height <= HEIGHT);
        assert!((band.top + band.height * 0.5 - edge_y(37, BOUNDS, HEIGHT)).abs() < 0.01);
    }

    #[test]
    fn zones_cover_caps_body_and_track() {
        let range = LayerRange::new(30, 60);
        let band = band(range, BOUNDS, HEIGHT);
        assert_eq!(zone(band.top - 1.0, range, BOUNDS, HEIGHT), Zone::Above);
        assert_eq!(zone(band.top + 1.0, range, BOUNDS, HEIGHT), Zone::HighCap);
        assert_eq!(
            zone(band.top + band.height * 0.5, range, BOUNDS, HEIGHT),
            Zone::Body
        );
        assert_eq!(
            zone(band.top + band.height - 1.0, range, BOUNDS, HEIGHT),
            Zone::LowCap
        );
        assert_eq!(
            zone(band.top + band.height + 1.0, range, BOUNDS, HEIGHT),
            Zone::Below
        );
    }

    #[test]
    fn a_full_band_drag_anchors_the_nearest_end() {
        let upper = Drag::start(None, HEIGHT * 0.25, BOUNDS, HEIGHT);
        assert_eq!(upper.edge(), Some(Edge::Low));
        let low = upper.range(HEIGHT * 0.4, BOUNDS);
        assert_eq!(low.high, BOUNDS.max);
        assert!(low.low < BOUNDS.max);

        let lower = Drag::start(None, HEIGHT * 0.75, BOUNDS, HEIGHT);
        assert_eq!(lower.edge(), Some(Edge::High));
        let high = lower.range(HEIGHT * 0.6, BOUNDS);
        assert_eq!(high.low, BOUNDS.min);
        assert!(high.high > BOUNDS.min);
    }

    #[test]
    fn an_edge_drag_keeps_the_grab_offset() {
        let range = LayerRange::new(40, 60);
        let y = edge_y(60, BOUNDS, HEIGHT) + 3.0;
        let drag = Drag::start(Some(range), y, BOUNDS, HEIGHT);
        assert_eq!(drag.range(y, BOUNDS), range);
        let moved = drag.range(y + 40.0, BOUNDS);
        assert_eq!(moved.low, range.low);
        assert!(moved.high < range.high);
    }

    #[test]
    fn a_body_drag_keeps_its_span_and_clamps() {
        let range = LayerRange::new(40, 60);
        let y = edge_y(50, BOUNDS, HEIGHT);
        let drag = Drag::start(Some(range), y, BOUNDS, HEIGHT);
        let moved = drag.range(y + HEIGHT, BOUNDS);
        assert_eq!(moved.span(), range.span());
        assert_eq!(moved.low, BOUNDS.min);
        assert_eq!(drag.from(), Some(range));
    }

    #[test]
    fn a_cancelled_new_drag_restores_no_section() {
        let drag = Drag::start(None, HEIGHT * 0.5, BOUNDS, HEIGHT);
        assert_eq!(drag.from(), None);
    }

    #[test]
    fn overlays_follow_hover_and_thinness() {
        let tall = LayerRange::new(30, 60);
        let thin = LayerRange::new(37, 37);
        assert_eq!(overlay(Some(tall), false, None), None);
        assert_eq!(
            overlay(Some(tall), true, None),
            Some(Overlay::Readout(tall))
        );
        assert_eq!(
            overlay(Some(thin), true, None),
            Some(Overlay::Picker {
                centre: 37,
                interactive: true
            })
        );
        let drag = Drag::start(Some(thin), edge_y(37, BOUNDS, HEIGHT), BOUNDS, HEIGHT);
        assert_eq!(
            overlay(Some(thin), false, Some(drag)),
            Some(Overlay::Picker {
                centre: 37,
                interactive: false
            })
        );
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

    #[test]
    fn steps_move_one_layer_or_the_free_edge() {
        assert_eq!(BOUNDS.step(None, 1), None);
        assert_eq!(
            BOUNDS.step(None, -1),
            Some(LayerRange::new(BOUNDS.min, BOUNDS.max - 1))
        );
        let one = Some(LayerRange::new(37, 37));
        assert_eq!(BOUNDS.step(one, 1), Some(LayerRange::new(38, 38)));
        let low = Some(LayerRange::new(30, 40));
        assert_eq!(BOUNDS.step(low, 1), Some(LayerRange::new(30, 41)));
        let high = Some(LayerRange::new(80, 95));
        assert_eq!(BOUNDS.step(high, 1), Some(LayerRange::new(81, 95)));
    }

    #[test]
    fn the_whole_range_is_no_section() {
        assert_eq!(BOUNDS.section(BOUNDS.all()), None);
        assert_eq!(
            BOUNDS.section(LayerRange::new(-10, 200)),
            None,
            "clamping the whole range leaves every layer"
        );
        assert_eq!(
            BOUNDS.section(LayerRange::new(200, 300)),
            Some(LayerRange::new(95, 95))
        );
    }
}
