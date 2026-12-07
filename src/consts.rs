mod attenuation;
mod time_bases;
mod vscale;

pub use attenuation::PROBE_ATTENUATIONS;
pub use time_bases::TIME_BASES;
pub use vscale::VERTICAL_SCALES;

/// Grid division size
pub const GRID_DIV_SIZE_INT: i64 = 25;
pub const GRID_DIV_SIZE: f64 = 25.0;
pub const GRID_DIV_COUNT_HORIZONTAL: f64 = 12.0;
pub const SAMPLES: usize = 300;

/// The lowest and highest sample value the oscilloscope sends; what is beyond is cut off there.
/// Measured on a HDS272S by moving a channel far down and far up.
pub const SCREEN_BOTTOM: f64 = -117.0;
pub const SCREEN_TOP: f64 = 116.0;
