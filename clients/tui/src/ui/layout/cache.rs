//! Reuses earlier measurements the way Yoga does. Text keeps the height it had
//! when it was first wrapped, even if wrapping it again would take more rows.

use super::round::{close, round};
use super::{Mode, Space};

const SLOTS: usize = 8;

#[derive(Default)]
pub(super) struct Cache {
    placed: Option<Entry>,
    measured: Vec<Entry>,
}

struct Entry {
    space: Space,
    size: [f32; 2],
}

fn same(left: f32, right: f32) -> bool {
    (left.is_nan() && right.is_nan()) || close(left.into(), right.into())
}

fn whole(value: f32) -> f32 {
    round(value.into(), false, false) as f32
}

impl Entry {
    /// Containers are only reused for the same request.
    fn is_same(&self, space: &Space) -> bool {
        self.space.mode == space.mode
            && (0..2).all(|axis| same(self.space.size[axis], space.size[axis]))
    }

    /// Text is also reused when its old size still answers the request.
    fn still_fits(&self, space: &Space, axis: usize, margin: f32) -> bool {
        let (mode, last_mode) = (space.mode[axis], self.space.mode[axis]);
        let (outer, last_outer) = (space.size[axis], self.space.size[axis]);
        let (size, last) = (outer - margin, self.size[axis]);
        if mode == last_mode && same(whole(outer), whole(last_outer)) {
            return true;
        }
        match (last_mode, mode) {
            (_, Mode::Exact) => same(size, last),
            (Mode::Unlimited, Mode::AtMost) => size >= last || same(size, last),
            (Mode::AtMost, Mode::AtMost) => last_outer > size && (last <= size || same(size, last)),
            _ => false,
        }
    }
}

impl Cache {
    /// `margin` is given for text only.
    pub fn find(&self, space: &Space, place: bool, margin: Option<[f32; 2]>) -> Option<[f32; 2]> {
        let found = match margin {
            Some(margin) => self.placed.iter().chain(&self.measured).find(|entry| {
                entry.size.iter().all(|size| *size >= 0.0)
                    && (0..2).all(|axis| entry.still_fits(space, axis, margin[axis]))
            }),
            None if place => self.placed.as_ref().filter(|entry| entry.is_same(space)),
            None => self.measured.iter().find(|entry| entry.is_same(space)),
        };
        found.map(|entry| entry.size)
    }

    pub fn store(&mut self, space: Space, place: bool, size: [f32; 2]) {
        let entry = Entry { space, size };
        if place {
            self.placed = Some(entry);
            return;
        }
        if self.measured.len() == SLOTS {
            self.measured.clear();
        }
        self.measured.push(entry);
    }
}
