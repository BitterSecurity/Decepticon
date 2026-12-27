//! Rounds a solved layout to whole cells.

use super::Tree;

pub(super) fn close(left: f64, right: f64) -> bool {
    (left - right).abs() < 0.0001
}

/// Round to a whole number, half up unless a direction is forced.
pub(super) fn round(value: f64, ceil: bool, floor: bool) -> f64 {
    let fraction = value.rem_euclid(1.0);
    let base = value - fraction;
    if close(fraction, 0.0) {
        base
    } else if close(fraction, 1.0) || ceil {
        base + 1.0
    } else if floor {
        base
    } else {
        base + f64::from(u8::from(fraction > 0.5 || close(fraction, 0.5)))
    }
}

impl Tree<'_> {
    /// Sizes follow the rounded edges, so neighbors never overlap or leave gaps.
    pub(super) fn round(&mut self, id: usize, origin: [f64; 2]) {
        let item = &mut self.items[id];
        let is_text = item.content.is_some();
        let mut corner = origin;
        for axis in 0..2 {
            let (position, size) = (f64::from(item.position[axis]), f64::from(item.size[axis]));
            corner[axis] += position;
            let fractional = !close((size + 0.5).floor(), size);
            let end = round(
                corner[axis] + size,
                is_text && fractional,
                is_text && !fractional,
            );
            item.position[axis] = round(position, false, is_text) as f32;
            item.size[axis] = (end - round(corner[axis], false, is_text)) as f32;
        }
        for child in item.children.clone() {
            self.round(child, corner);
        }
    }
}
