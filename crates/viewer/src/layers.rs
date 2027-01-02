/// Every source block layer in the loaded schematic or world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub min: i32,
    pub max: i32,
}

impl Bounds {
    pub fn all(self) -> LayerRange {
        LayerRange {
            low: self.min,
            high: self.max,
        }
    }

    /// Clamps `range` to these layers; the whole range means no section.
    pub fn section(self, range: LayerRange) -> Option<LayerRange> {
        let low = range.low.clamp(self.min, self.max);
        let high = range.high.clamp(low, self.max);
        (low > self.min || high < self.max).then_some(LayerRange { low, high })
    }

    /// The section that hides every layer above `high`.
    pub fn ceiling(self, high: i32) -> Option<LayerRange> {
        self.section(LayerRange {
            low: self.min,
            high,
        })
    }

    /// The cut nearest to `marker`: one below it when it is the top layer, which cuts nothing.
    pub fn snap(self, marker: i32) -> i32 {
        marker.min(self.max - 1).max(self.min)
    }

    /// Only the first step down from an uncut world snaps to the highest loaded layer.
    pub fn step_ceiling(
        self,
        section: Option<LayerRange>,
        delta: i32,
        marker: Option<i32>,
    ) -> Option<LayerRange> {
        let high = match (section, marker) {
            (None, Some(marker)) if delta < 0 => self.snap(marker),
            _ => section.map_or(self.max, |cut| cut.high) + delta,
        };
        self.ceiling(high)
    }

    /// Steps the free edge; a one-layer section moves as a whole.
    pub fn step(self, section: Option<LayerRange>, delta: i32) -> Option<LayerRange> {
        let current = section.unwrap_or_else(|| self.all());
        let next = if current.low == current.high {
            current.shifted(delta, self)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    High,
    Low,
}

/// An inclusive range of source block layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerRange {
    pub low: i32,
    pub high: i32,
}

impl LayerRange {
    pub fn new(low: i32, high: i32) -> Self {
        Self {
            low: low.min(high),
            high: low.max(high),
        }
    }

    pub fn span(self) -> i32 {
        self.high - self.low
    }

    pub fn edge(self, edge: Edge) -> i32 {
        match edge {
            Edge::High => self.high,
            Edge::Low => self.low,
        }
    }

    /// Moves one edge, keeping the other fixed and the edges ordered.
    pub fn with_edge(self, edge: Edge, layer: i32, bounds: Bounds) -> Self {
        match edge {
            Edge::High => Self::new(self.low, layer.clamp(self.low, bounds.max)),
            Edge::Low => Self::new(layer.clamp(bounds.min, self.high), self.high),
        }
    }

    /// Moves the whole section within its bounds, preserving the number of layers.
    pub fn shifted(self, delta: i32, bounds: Bounds) -> Self {
        let span = self.span();
        let low = (self.low + delta).clamp(bounds.min, bounds.max - span);
        Self {
            low,
            high: low + span,
        }
    }
}

/// Parses a signed layer number, saturating to `i32` before applying source bounds.
pub fn parse_layer(text: &str) -> Option<i32> {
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

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Bounds = Bounds { min: 12, max: 95 };
    const WORLD: Bounds = Bounds { min: -64, max: 319 };

    #[test]
    fn world_steps_snap_only_down_from_no_cut() {
        let step = |marker, high, delta| {
            let next = WORLD.step_ceiling(WORLD.ceiling(high), delta, marker);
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
