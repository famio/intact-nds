//! What a host needs to draw the 3D engine's picture again on a GPU, finer than the console does,
//! and to lay it among the 2D layers as the console does with its own. Most hosts need none of it.
//!
//! [`Nds::set_fine`](crate::Nds::set_fine) has it kept, and [`Nds::fine`](crate::Nds::fine) gives it
//! for a screen after each frame. The console's picture is drawn all the same, for the game to capture
//! and for hosts that have no GPU. After a state is loaded there is nothing until the next frame.

pub use crate::fine::{
    BY_W, Captured, Dots, Draw, Kind, PALETTES, POINT, POLYGON, REGS, SLOTS, Scene, Shown, Textures, dot, last,
    shape,
};
