//! Pan, tilt and zoom moves, the same for every brand.

/// One move of a PTZ camera: a direction on each axis (-1, 0 or 1). Pan 1 is right, tilt 1
/// is up, zoom 1 is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtzMove {
    pub pan: i8,
    pub tilt: i8,
    pub zoom: i8,
}

impl PtzMove {
    pub const LEFT: Self = Self::new(-1, 0, 0);
    pub const RIGHT: Self = Self::new(1, 0, 0);
    pub const UP: Self = Self::new(0, 1, 0);
    pub const DOWN: Self = Self::new(0, -1, 0);
    pub const ZOOM_IN: Self = Self::new(0, 0, 1);
    pub const ZOOM_OUT: Self = Self::new(0, 0, -1);

    /// Each axis is clamped to a direction.
    pub const fn new(pan: i8, tilt: i8, zoom: i8) -> Self {
        Self {
            pan: sign(pan),
            tilt: sign(tilt),
            zoom: sign(zoom),
        }
    }

    /// Whether the move goes nowhere.
    pub fn is_still(self) -> bool {
        self.pan == 0 && self.tilt == 0 && self.zoom == 0
    }

    /// Words for the audit log, like "pan right" or "zoom in".
    pub fn label(self) -> &'static str {
        match (self.pan, self.tilt, self.zoom) {
            (_, _, 1) => "zoom in",
            (_, _, -1) => "zoom out",
            (-1, 0, _) => "pan left",
            (1, 0, _) => "pan right",
            (0, 1, _) => "tilt up",
            (0, -1, _) => "tilt down",
            (0, 0, _) => "stop",
            _ => "move diagonally",
        }
    }
}

const fn sign(v: i8) -> i8 {
    if v > 0 {
        1
    } else if v < 0 {
        -1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::PtzMove;

    #[test]
    fn moves_are_directions_with_labels() {
        assert_eq!(PtzMove::new(9, -9, 0), PtzMove::new(1, -1, 0));
        assert!(PtzMove::new(0, 0, 0).is_still());
        assert_eq!(PtzMove::LEFT.label(), "pan left");
        assert_eq!(PtzMove::ZOOM_OUT.label(), "zoom out");
    }
}
