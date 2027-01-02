//! Layer section model and rail geometry shared by the renderer and the rail UI.
//!
//! The scene clips to an inclusive range of source block layers. The rail maps
//! that range onto a vertical track with a minimum-size band so a one-layer
//! section stays as easy to grab as a tall one. In a world only the top edge
//! moves; see [`Mode`].

use litematica_preview_core::Liquid;

const MAX_RAIL_HEIGHT: f32 = 340.0;
/// Container width: the fine ruler or readout sits left of the track, the end
/// labels right of it.
pub(crate) const RAIL_WIDTH: f32 = 170.0;
/// Track centre from the container's left edge.
pub(crate) const TRACK_X: f32 = 140.0;
pub(crate) const TRACK_WIDTH: f32 = 6.0;
pub(crate) const KNOB_WIDTH: f32 = 12.0;
/// Handle width; grips sit proud of the band so they read as draggable edges.
pub(crate) const CAP_WIDTH: f32 = 22.0;
/// Height of each edge grip.
pub(crate) const CAP_HEIGHT: f32 = 10.0;
/// The band never draws shorter than this, even for one layer.
pub(crate) const MIN_BAND_HEIGHT: f32 = 30.0;
/// Sections up to this many extra layers show the layer picker while dragging.
pub(crate) const FINE_SPAN: i32 = 2;
pub(crate) const RULER_ROWS: usize = 9;
pub(crate) const RULER_ROW_HEIGHT: f32 = 16.0;
pub(crate) const RULER_PADDING: f32 = 8.0;
/// Pointer travel that reaches the rail while a drag is precise.
const PRECISE_SPEED: f32 = 0.125;
/// Rail points either side of the marker where a dragged cut sticks to it.
#[cfg(not(target_arch = "wasm32"))]
const SNAP_DISTANCE: f32 = 6.0;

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
pub(crate) const READOUT_HEIGHT: f32 = 26.0;
const READOUT_GAP: f32 = 4.0;

pub(crate) fn rail_height(stage_height: f32, top: f32, bottom: f32) -> Option<f32> {
    let available = stage_height - top - bottom;
    (available >= MIN_BAND_HEIGHT).then_some(available.min(MAX_RAIL_HEIGHT))
}

/// Every source block layer in the loaded schematic or world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub min: i32,
    pub max: i32,
}

impl Bounds {
    fn span(self) -> f32 {
        (self.max - self.min).max(1) as f32
    }

    /// Every layer, which the rail draws as no section at all.
    pub(crate) fn all(self) -> LayerRange {
        LayerRange {
            low: self.min,
            high: self.max,
        }
    }

    /// Clamps `range` to these layers; the whole range means no section.
    pub(crate) fn section(self, range: LayerRange) -> Option<LayerRange> {
        let low = range.low.clamp(self.min, self.max);
        let high = range.high.clamp(low, self.max);
        (low > self.min || high < self.max).then_some(LayerRange { low, high })
    }

    /// The section that hides every layer above `high`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn ceiling(self, high: i32) -> Option<LayerRange> {
        self.section(LayerRange {
            low: self.min,
            high,
        })
    }

    /// The cut nearest to `marker`: one below it when it is the top layer, which cuts nothing.
    #[cfg(not(target_arch = "wasm32"))]
    fn snap(self, marker: i32) -> i32 {
        marker.min(self.max - 1).max(self.min)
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

/// Which edges the rail moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Both edges of a schematic's layer range.
    Range,
    /// Only the top edge, hiding everything above it in a world. `marker` is the highest loaded
    /// layer, where drags stick and the first step down from no cut lands.
    #[cfg(not(target_arch = "wasm32"))]
    Ceiling { marker: Option<i32> },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Rail {
    pub bounds: Bounds,
    pub mode: Mode,
}

impl Rail {
    pub(crate) fn is_ceiling(self) -> bool {
        self.mode != Mode::Range
    }

    pub(crate) fn step(self, section: Option<LayerRange>, delta: i32) -> Option<LayerRange> {
        match self.mode {
            Mode::Range => self.bounds.step(section, delta),
            #[cfg(not(target_arch = "wasm32"))]
            Mode::Ceiling { marker } => {
                let high = match (section, marker) {
                    (None, Some(marker)) if delta < 0 => self.bounds.snap(marker),
                    _ => section.map_or(self.bounds.max, |cut| cut.high) + delta,
                };
                self.bounds.ceiling(high)
            }
        }
    }

    pub(crate) fn drag(self, section: Option<LayerRange>, y: f32, rail_h: f32) -> Drag {
        match self.mode {
            Mode::Range => Drag::start(section, y, self.bounds, rail_h),
            #[cfg(not(target_arch = "wasm32"))]
            Mode::Ceiling { marker } => Drag::ceiling(section, y, marker, self.bounds, rail_h),
        }
    }

    pub(crate) fn band(self, range: LayerRange, rail_h: f32) -> Band {
        if !self.is_ceiling() {
            return band(range, self.bounds, rail_h);
        }
        let top = handle_top(range.high, self.bounds, rail_h);
        Band {
            top,
            height: rail_h - top,
        }
    }

    /// Centre of the marker, level with a handle on the same layer.
    pub(crate) fn marker_y(self, rail_h: f32) -> Option<f32> {
        let marker = match self.mode {
            Mode::Range => None,
            #[cfg(not(target_arch = "wasm32"))]
            Mode::Ceiling { marker } => marker,
        };
        Some(handle_top(marker?, self.bounds, rail_h) + CAP_HEIGHT * 0.5)
    }

    /// The rail panel for the current state, if any. A thin range shows its neighbouring
    /// layers. `editing` holds the panel open while a layer is typed.
    pub(crate) fn overlay(
        self,
        section: Option<LayerRange>,
        hover: bool,
        drag: Option<Drag>,
        editing: bool,
        rail_h: f32,
    ) -> Option<Overlay> {
        if !(hover || editing || drag.is_some()) {
            return None;
        }
        let range = section.unwrap_or_else(|| self.bounds.all());
        if !self.is_ceiling() && section.is_some() && range.is_thin() {
            let centre = drag.map_or(range.low, |drag| drag.picker_centre(range));
            let y = edge_y(centre, self.bounds, rail_h);
            if let Some(ruler) = Ruler::layout(centre, y, rail_h, drag.is_none()) {
                return Some(Overlay::Picker(ruler));
            }
        }
        Some(Overlay::Readout(range))
    }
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

/// The rail position a gesture holds. It moves with the pointer from where the press found it,
/// so a grabbed edge or band never jumps to the press point.
#[derive(Clone, Copy, Debug)]
struct Grab {
    /// Layer under the pointer at the press.
    layer: i32,
    /// Rail position held while the pointer was at `origin`.
    held: f32,
    origin: f32,
    pointer: f32,
    precise: bool,
}

impl Grab {
    fn new(y: f32, layer: i32, bounds: Bounds, rail_h: f32) -> Self {
        Self {
            layer,
            held: edge_y(layer, bounds, rail_h),
            origin: y,
            pointer: y,
            precise: false,
        }
    }

    fn position(self) -> f32 {
        let speed = if self.precise { PRECISE_SPEED } else { 1.0 };
        self.held + (self.pointer - self.origin) * speed
    }

    fn hold(&mut self, position: f32) {
        self.held = position;
        self.origin = self.pointer;
    }

    fn follow(&mut self, y: f32, precise: bool, bounds: Bounds, rail_h: f32) -> i32 {
        if precise != self.precise {
            self.hold(self.position().clamp(0.0, rail_h));
            self.precise = precise;
        }
        self.pointer = y;
        layer_at(self.position(), bounds, rail_h)
    }
}

/// Pulls a dragged world cut to the marker while the handle is close to it.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct Magnet {
    /// Fixed at the press, because streaming moves it.
    marker: Option<i32>,
    /// The side of the marker, as a sign, where the cut was placed on purpose. The magnet stays
    /// off until the handle leaves that side or gets out of reach.
    placed: i32,
    stuck: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Magnet {
    fn new(marker: Option<i32>) -> Self {
        Self {
            marker,
            placed: 0,
            stuck: false,
        }
    }

    /// The layer to cut at for a handle at `position`. A `precise` move never sticks.
    fn pull(&mut self, position: f32, precise: bool, bounds: Bounds, rail_h: f32) -> i32 {
        let layer = layer_at(position, bounds, rail_h);
        let Some(marker) = self.marker else {
            return layer;
        };
        let target = bounds.snap(marker);
        let side = (layer - target).signum();
        let near = layer < bounds.max
            && (position - edge_y(target, bounds, rail_h)).abs() <= SNAP_DISTANCE;
        self.placed = if near && (precise || side == self.placed) {
            side
        } else {
            0
        };
        self.stuck = near && !precise && self.placed == 0;
        if self.stuck { target } else { layer }
    }
}

/// What a rail gesture changes as the pointer moves.
#[derive(Clone, Copy, Debug)]
enum Axis {
    Edge {
        edge: Edge,
        fixed: i32,
    },
    Body {
        start_low: i32,
        span: i32,
    },
    /// The top edge of a world cut.
    #[cfg(not(target_arch = "wasm32"))]
    Ceiling(Magnet),
}

/// One rail gesture, from press to release. In a range a press alone changes nothing; only a
/// move does, so a click on the full band leaves the section untouched.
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

    /// The gesture a press at `y` starts on a world cut. Off the handle, the press itself moves
    /// the cut there.
    #[cfg(not(target_arch = "wasm32"))]
    fn ceiling(
        section: Option<LayerRange>,
        y: f32,
        marker: Option<i32>,
        bounds: Bounds,
        rail_h: f32,
    ) -> Self {
        let high = section.map_or(bounds.max, |cut| cut.high);
        let top = handle_top(high, bounds, rail_h);
        let mut magnet = Magnet::new(marker);
        let layer = if (top..=top + CAP_HEIGHT).contains(&y) {
            magnet.pull(edge_y(high, bounds, rail_h), true, bounds, rail_h);
            high
        } else {
            layer_at(y, bounds, rail_h)
        };
        Self {
            axis: Axis::Ceiling(magnet),
            grab: Grab::new(y, layer, bounds, rail_h),
            from: section,
        }
    }

    /// Moves the pointer to `y` and returns the section this gesture shows there. A `precise`
    /// move covers [`PRECISE_SPEED`] of the distance.
    pub(crate) fn follow(
        &mut self,
        y: f32,
        precise: bool,
        bounds: Bounds,
        rail_h: f32,
    ) -> LayerRange {
        #[cfg(not(target_arch = "wasm32"))]
        if let Axis::Ceiling(Magnet {
            marker: Some(marker),
            stuck: true,
            ..
        }) = self.axis
            && precise
        {
            let shown = edge_y(bounds.snap(marker), bounds, rail_h);
            self.grab.hold(shown);
        }
        let layer = self.grab.follow(y, precise, bounds, rail_h);
        match &mut self.axis {
            Axis::Edge {
                edge: Edge::High,
                fixed,
            } => LayerRange::new(*fixed, layer),
            Axis::Edge {
                edge: Edge::Low,
                fixed,
            } => LayerRange::new(layer, *fixed),
            Axis::Body { start_low, span } => {
                let low = *start_low + layer - self.grab.layer;
                let low = low.clamp(bounds.min, bounds.max - *span);
                LayerRange {
                    low,
                    high: low + *span,
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            Axis::Ceiling(magnet) => LayerRange {
                low: bounds.min,
                high: magnet.pull(self.grab.position(), precise, bounds, rail_h),
            },
        }
    }

    /// The edge this gesture drags, if it drags one.
    pub(crate) fn edge(self) -> Option<Edge> {
        match self.axis {
            Axis::Edge { edge, .. } => Some(edge),
            #[cfg(not(target_arch = "wasm32"))]
            Axis::Ceiling(_) => Some(Edge::High),
            Axis::Body { .. } => None,
        }
    }

    /// The section to restore when the gesture is cancelled.
    pub(crate) fn from(self) -> Option<LayerRange> {
        self.from
    }

    /// The marker as it was at the press.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn marker(self) -> Option<i32> {
        match self.axis {
            Axis::Ceiling(magnet) => magnet.marker,
            Axis::Edge { .. } | Axis::Body { .. } => None,
        }
    }

    /// The layer the layer picker centres on.
    pub(crate) fn picker_centre(self, current: LayerRange) -> i32 {
        match self.axis {
            Axis::Edge {
                edge: Edge::High, ..
            } => current.high,
            #[cfg(not(target_arch = "wasm32"))]
            Axis::Ceiling(_) => current.high,
            Axis::Edge { .. } | Axis::Body { .. } => current.low,
        }
    }
}

/// The panel left of the track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Overlay {
    Readout(LayerRange),
    Picker(Ruler),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Ruler {
    pub centre: i32,
    pub trim: usize,
    pub top: f32,
    pub height: f32,
    pub readout_top: Option<f32>,
}

impl Ruler {
    fn layout(centre: i32, y: f32, rail_h: f32, interactive: bool) -> Option<Self> {
        let reserve = if interactive {
            READOUT_HEIGHT + READOUT_GAP
        } else {
            0.0
        };
        // Remove rows in pairs to keep the selected layer centred and at least one neighbour.
        for trim in 0..RULER_ROWS / 2 {
            let height = (RULER_ROWS - 2 * trim) as f32 * RULER_ROW_HEIGHT + 2.0 * RULER_PADDING;
            if height + reserve > rail_h {
                continue;
            }
            let mut top = (y - height * 0.5).clamp(0.0, rail_h - height);
            let readout_top = if !interactive {
                None
            } else if top + height + reserve <= rail_h {
                Some(top + height + READOUT_GAP)
            } else {
                top = top.max(reserve);
                Some(top - reserve)
            };
            return Some(Self {
                centre,
                trim,
                top,
                height,
                readout_top,
            });
        }
        None
    }
}

/// The layer typed as `text`, saturated to `i32`; the rail clamps it to its bounds.
pub(crate) fn parse_layer(text: &str) -> Option<i32> {
    let text = text.trim();
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // Only overflow is left to fail.
    let limit = if text.starts_with('-') {
        i32::MIN
    } else {
        i32::MAX
    };
    Some(text.parse().unwrap_or(limit))
}

/// Vertical position of `layer` on the rail, top layer at zero.
pub(crate) fn edge_y(layer: i32, bounds: Bounds, rail_h: f32) -> f32 {
    if bounds.max <= bounds.min {
        return rail_h * 0.5;
    }
    let t = (bounds.max - layer) as f32 / bounds.span();
    rail_h * t.clamp(0.0, 1.0)
}

/// Top of a world cut's handle, which stays on the rail at the lowest layers.
fn handle_top(layer: i32, bounds: Bounds, rail_h: f32) -> f32 {
    edge_y(layer, bounds, rail_h).min(rail_h - CAP_HEIGHT)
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
fn band(range: LayerRange, bounds: Bounds, rail_h: f32) -> Band {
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

/// Readout top so it sits level with `centre_y`, clamped to the rail.
pub(crate) fn readout_top(centre_y: f32, rail_h: f32) -> f32 {
    (centre_y - READOUT_HEIGHT * 0.5).clamp(0.0, rail_h - READOUT_HEIGHT)
}

/// Ruler panel left so it hugs the rail's left edge, with a gap before the handle.
pub(crate) fn ruler_left(width: f32) -> f32 {
    (TRACK_X - CAP_WIDTH * 0.5 - 10.0 - width).max(0.0)
}

/// Panel width for the widest visible layer number, so single-digit layers do
/// not leave a mostly empty row.
pub(crate) fn ruler_width(rows: &[Option<i32>]) -> f32 {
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
    const HEIGHT: f32 = MAX_RAIL_HEIGHT;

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
        let mut upper = Drag::start(None, HEIGHT * 0.25, BOUNDS, HEIGHT);
        assert_eq!(upper.edge(), Some(Edge::Low));
        let low = upper.follow(HEIGHT * 0.4, false, BOUNDS, HEIGHT);
        assert_eq!(low.high, BOUNDS.max);
        assert!(low.low < BOUNDS.max);

        let mut lower = Drag::start(None, HEIGHT * 0.75, BOUNDS, HEIGHT);
        assert_eq!(lower.edge(), Some(Edge::High));
        let high = lower.follow(HEIGHT * 0.6, false, BOUNDS, HEIGHT);
        assert_eq!(high.low, BOUNDS.min);
        assert!(high.high > BOUNDS.min);
    }

    #[test]
    fn an_edge_drag_keeps_the_grab_offset() {
        let range = LayerRange::new(40, 60);
        let y = edge_y(60, BOUNDS, HEIGHT) + 3.0;
        let mut drag = Drag::start(Some(range), y, BOUNDS, HEIGHT);
        assert_eq!(drag.follow(y, false, BOUNDS, HEIGHT), range);
        let moved = drag.follow(y + 40.0, false, BOUNDS, HEIGHT);
        assert_eq!(moved.low, range.low);
        assert!(moved.high < range.high);
    }

    #[test]
    fn a_body_drag_keeps_its_span_and_clamps() {
        let range = LayerRange::new(40, 60);
        let y = edge_y(50, BOUNDS, HEIGHT);
        let mut drag = Drag::start(Some(range), y, BOUNDS, HEIGHT);
        let moved = drag.follow(y + HEIGHT, false, BOUNDS, HEIGHT);
        assert_eq!(moved.span(), range.span());
        assert_eq!(moved.low, BOUNDS.min);
        assert_eq!(drag.from(), Some(range));
    }

    #[test]
    fn a_precise_drag_covers_an_eighth_without_a_jump() {
        let y = edge_y(90, BOUNDS, HEIGHT);
        let mut drag = Drag::start(Some(LayerRange::new(13, 90)), y, BOUNDS, HEIGHT);
        assert_eq!(drag.follow(y + 40.0, false, BOUNDS, HEIGHT).high, 80);
        assert_eq!(drag.follow(y + 40.0, true, BOUNDS, HEIGHT).high, 80);
        assert_eq!(drag.follow(y + 80.0, true, BOUNDS, HEIGHT).high, 79);
        assert_eq!(drag.follow(y + 80.0, false, BOUNDS, HEIGHT).high, 79);
        assert_eq!(drag.follow(y + 120.0, false, BOUNDS, HEIGHT).high, 69);
    }

    const WORLD: Bounds = Bounds { min: -64, max: 319 };

    fn world(marker: Option<i32>) -> Rail {
        Rail {
            bounds: WORLD,
            mode: Mode::Ceiling { marker },
        }
    }

    /// Drags a world handle along `path` in half-point moves and returns the cut at each one.
    fn trace(drag: &mut Drag, path: &[f32]) -> Vec<(f32, i32)> {
        let mut cuts = Vec::new();
        for ends in path.windows(2) {
            let moves = ((ends[1] - ends[0]).abs() * 2.0).ceil() as i32;
            for step in 1..=moves {
                let y = ends[0] + (ends[1] - ends[0]) * step as f32 / moves as f32;
                cuts.push((y, drag.follow(y, false, WORLD, HEIGHT).high));
            }
        }
        cuts
    }

    #[test]
    fn a_world_drag_follows_the_pointer_and_sticks_to_the_marker_on_every_pass() {
        let grab = 5.0;
        let mut drag = world(Some(150)).drag(None, grab, HEIGHT);
        assert_eq!(drag.follow(grab, false, WORLD, HEIGHT), WORLD.all());
        let marker = edge_y(150, WORLD, HEIGHT);
        let passes = [grab, HEIGHT, grab, marker + 20.0, marker - 20.0, HEIGHT];
        for (y, high) in trace(&mut drag, &passes) {
            let handle = y - grab;
            if (handle - marker).abs() <= SNAP_DISTANCE {
                assert_eq!(high, 150, "at {handle}");
            } else {
                assert_eq!(high, layer_at(handle, WORLD, HEIGHT), "at {handle}");
            }
        }
    }

    #[test]
    fn a_fast_world_drag_past_the_marker_lands_under_the_pointer() {
        let mut drag = world(Some(150)).drag(None, 5.0, HEIGHT);
        let y = |layer| edge_y(layer, WORLD, HEIGHT) + 5.0;
        assert_eq!(drag.follow(y(40), false, WORLD, HEIGHT).high, 40);
        assert_eq!(drag.follow(y(250), false, WORLD, HEIGHT).high, 250);
        assert_eq!(drag.follow(-HEIGHT, false, WORLD, HEIGHT), WORLD.all());
    }

    #[test]
    fn a_handle_placed_beside_the_marker_stays_until_it_is_dragged_there() {
        for (start, toward) in [(148, -0.5), (152, 0.5)] {
            let y = edge_y(start, WORLD, HEIGHT) + 5.0;
            let mut drag = world(Some(150)).drag(WORLD.ceiling(start), y, HEIGHT);
            assert_eq!(drag.follow(y, false, WORLD, HEIGHT).high, start);
            assert_eq!(drag.follow(y - toward, false, WORLD, HEIGHT).high, {
                layer_at(y - 5.0 - toward, WORLD, HEIGHT)
            });
            for step in 4..=12 {
                let high = drag
                    .follow(y + toward * step as f32, false, WORLD, HEIGHT)
                    .high;
                assert_eq!(high, 150, "from {start} after {step} moves");
            }
        }
    }

    #[test]
    fn a_precise_world_drag_reaches_the_layers_beside_the_marker() {
        let marker = edge_y(150, WORLD, HEIGHT) + 5.0;
        for (off, direction, beside) in [(4.0, 1.0, 149), (-4.0, -1.0, 151)] {
            let mut drag = world(Some(150)).drag(None, 5.0, HEIGHT);
            let mut y = marker + off;
            assert_eq!(drag.follow(y, false, WORLD, HEIGHT).high, 150);
            assert_eq!(
                drag.follow(y, true, WORLD, HEIGHT).high,
                150,
                "Shift moved the cut"
            );
            y += direction * 7.0;
            assert_eq!(drag.follow(y, true, WORLD, HEIGHT).high, beside);
            assert_eq!(drag.follow(y, false, WORLD, HEIGHT).high, beside);
            assert_eq!(
                drag.follow(y + direction * 0.2, false, WORLD, HEIGHT).high,
                beside,
                "letting go of Shift pulled the cut back"
            );
            assert_eq!(
                drag.follow(y - direction * 2.0, false, WORLD, HEIGHT).high,
                150
            );
        }
    }

    #[test]
    fn a_marker_at_the_top_still_lets_a_drag_clear_the_cut() {
        for marker in [316, 319] {
            let target = marker.min(318);
            let mut drag = world(Some(marker)).drag(None, 5.0, HEIGHT);
            assert_eq!(drag.follow(5.0, false, WORLD, HEIGHT), WORLD.all());
            assert_eq!(drag.follow(9.0, false, WORLD, HEIGHT).high, target);
            assert_eq!(drag.follow(5.0, false, WORLD, HEIGHT), WORLD.all());
        }
    }

    #[test]
    fn a_world_press_moves_the_top_edge_wherever_it_lands() {
        let pressed = |section, y| {
            let mut drag = world(Some(150)).drag(section, y, HEIGHT);
            assert_eq!(drag.edge(), Some(Edge::High));
            drag.follow(y, false, WORLD, HEIGHT)
        };
        let above = edge_y(223, WORLD, HEIGHT);
        let below = edge_y(32, WORLD, HEIGHT);
        let cut = WORLD.ceiling(0);
        for section in [None, cut] {
            assert_eq!(pressed(section, above), LayerRange::new(-64, 223));
            assert_eq!(pressed(section, below), LayerRange::new(-64, 32));
            let beside = edge_y(153, WORLD, HEIGHT);
            assert_eq!(pressed(section, beside), LayerRange::new(-64, 150));
        }
        assert_eq!(pressed(cut, HEIGHT), LayerRange::new(-64, -64));
    }

    #[test]
    fn world_steps_snap_only_down_from_no_cut() {
        let step = |marker, high, delta| {
            let next = world(marker).step(WORLD.ceiling(high), delta);
            next.map(|cut| cut.high)
        };
        assert_eq!(step(Some(150), 319, -8), Some(150));
        assert_eq!(step(Some(319), 319, -1), Some(318));
        assert_eq!(step(None, 319, -8), Some(311));
        assert_eq!(step(Some(150), 150, -1), Some(149));
        assert_eq!(step(Some(150), 149, 8), Some(157));
        assert_eq!(step(Some(150), 318, 1), None);
        assert_eq!(step(Some(150), 319, 1), None);
        assert_eq!(step(Some(150), -64, -1), Some(-64));
    }

    #[test]
    fn typed_layers_saturate_and_reject_anything_but_a_number() {
        assert_eq!(parse_layer(" -12 "), Some(-12));
        assert_eq!(parse_layer("99999999999"), Some(i32::MAX));
        assert_eq!(parse_layer("-99999999999"), Some(i32::MIN));
        assert_eq!(parse_layer("+7"), Some(7));
        for text in [
            "",
            "-",
            "1.5",
            "y64",
            "+-1",
            "- 1",
            "999999999999x",
            "-999999999999x",
            "999999999999 1",
        ] {
            assert_eq!(parse_layer(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_cancelled_new_drag_restores_no_section() {
        let drag = Drag::start(None, HEIGHT * 0.5, BOUNDS, HEIGHT);
        assert_eq!(drag.from(), None);
    }

    #[test]
    fn overlays_follow_hover_and_thinness() {
        let rail = Rail {
            bounds: BOUNDS,
            mode: Mode::Range,
        };
        let tall = LayerRange::new(30, 60);
        let thin = LayerRange::new(37, 37);
        assert_eq!(rail.overlay(Some(tall), false, None, false, HEIGHT), None);
        for (hover, editing) in [(true, false), (false, true)] {
            let shown = |section| rail.overlay(section, hover, None, editing, HEIGHT);
            assert_eq!(shown(None), Some(Overlay::Readout(BOUNDS.all())));
            assert_eq!(shown(Some(tall)), Some(Overlay::Readout(tall)));
            let Some(Overlay::Picker(picker)) = shown(Some(thin)) else {
                panic!("no picker")
            };
            assert_eq!(picker.centre, 37);
            assert!(picker.readout_top.is_some());
        }
        let drag = Drag::start(Some(thin), edge_y(37, BOUNDS, HEIGHT), BOUNDS, HEIGHT);
        let Some(Overlay::Picker(picker)) =
            rail.overlay(Some(thin), false, Some(drag), false, HEIGHT)
        else {
            panic!("no picker")
        };
        assert_eq!(picker.centre, 37);
        assert!(picker.readout_top.is_none());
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
        let one = [Some(7); RULER_ROWS];
        let two = [Some(42); RULER_ROWS];
        let three = [Some(128); RULER_ROWS];
        assert!(ruler_width(&one) < ruler_width(&two));
        assert!(ruler_width(&two) < ruler_width(&three));
    }

    #[test]
    fn the_ruler_follows_the_selected_layer_until_it_reaches_the_ends() {
        let ruler = |y| Ruler::layout(37, y, HEIGHT, false).unwrap();
        assert_eq!(ruler(0.0).top, 0.0);
        assert_eq!(ruler(HEIGHT).top + ruler(HEIGHT).height, HEIGHT);
        let middle = ruler(HEIGHT * 0.5);
        assert!((middle.top + middle.height * 0.5 - HEIGHT * 0.5).abs() < 0.01);
    }

    #[test]
    fn the_ruler_and_numeric_input_share_the_space_between_controls() {
        let rail = Rail {
            bounds: BOUNDS,
            mode: Mode::Range,
        };
        let (top, bottom) = (54.0, 64.0);
        for stage in [150.0, 216.0, 288.0, 312.0, 320.0, 720.0] {
            let h = rail_height(stage, top, bottom).unwrap();
            assert!(top + h + bottom <= stage);
            for layer in [BOUNDS.min, 54, BOUNDS.max] {
                let range = LayerRange::new(layer, layer);
                let overlay = rail.overlay(Some(range), false, None, true, h).unwrap();
                let input = match overlay {
                    Overlay::Picker(ruler) => {
                        let input = ruler.readout_top.unwrap();
                        assert!(ruler.top >= 0.0 && ruler.top + ruler.height <= h);
                        assert!(
                            input + READOUT_HEIGHT <= ruler.top
                                || input >= ruler.top + ruler.height
                        );
                        input
                    }
                    Overlay::Readout(_) => {
                        assert_eq!(stage, 150.0, "room for neighbouring layers");
                        let band = rail.band(range, h);
                        readout_top(band.top + band.height * 0.5, h)
                    }
                };
                assert!(input >= 0.0 && input + READOUT_HEIGHT <= h);
            }
        }
        assert!(rail_height(128.0, top, bottom).is_none());
    }

    #[test]
    fn a_drag_uses_the_resized_track_and_keeps_the_grab_offset() {
        let mut drag = Drag::start(None, 4.0, BOUNDS, HEIGHT);
        let short = rail_height(220.0, 60.0, 60.0).unwrap();
        let y = edge_y(42, BOUNDS, short) + 4.0;
        assert_eq!(
            drag.follow(y, false, BOUNDS, short),
            LayerRange::new(BOUNDS.min, 42)
        );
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
