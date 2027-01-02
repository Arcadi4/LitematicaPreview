//! Viewer data and selection rules shared by the app and renderer.

mod details;
mod layers;
pub mod materials;

pub use details::Details;
pub use layers::{Bounds, Edge, LayerRange, parse_layer};
use litematica_preview_core::Liquid;

/// Liquids a view leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HiddenLiquids {
    pub water: bool,
    pub lava: bool,
}

impl HiddenLiquids {
    pub fn hides(self, liquid: Liquid) -> bool {
        match liquid {
            Liquid::Water => self.water,
            Liquid::Lava => self.lava,
        }
    }

    pub fn any(self) -> bool {
        self.water || self.lava
    }

    pub fn toggle(&mut self, liquid: Liquid) {
        match liquid {
            Liquid::Water => self.water ^= true,
            Liquid::Lava => self.lava ^= true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggling_one_liquid_preserves_the_other() {
        let mut hidden = HiddenLiquids::default();
        hidden.toggle(Liquid::Water);
        hidden.toggle(Liquid::Lava);
        hidden.toggle(Liquid::Water);
        assert!(!hidden.hides(Liquid::Water));
        assert!(hidden.hides(Liquid::Lava));
        assert!(hidden.any());
        hidden.toggle(Liquid::Lava);
        assert!(!hidden.any());
    }
}
