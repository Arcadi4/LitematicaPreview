/// The Minecraft dimension used to light the scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum World {
    Overworld,
    Nether,
    End,
}
