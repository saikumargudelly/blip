//! Row-accordion metrics shared by the macOS (AppKit) and Windows (egui) frontends
//! so both expand to the same height at the same speed.

/// Height of a collapsed history row, in points.
pub const COMPACT_ROW_HEIGHT: f64 = 28.0;
/// Height of a hover-expanded history row, in points.
pub const EXPANDED_ROW_HEIGHT: f64 = 148.0;
/// Duration of the hover expand/collapse transition, in seconds.
pub const ROW_EXPAND_SECS: f64 = 0.18;
