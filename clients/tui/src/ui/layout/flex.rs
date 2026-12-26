//! Sizes and places the children of one element.

use super::{Mode, Space, Tree};

/// One container being solved.
struct Pass {
    id: usize,
    main: usize,
    cross: usize,
    wraps: bool,
    gap: f32,
    /// Space inside padding and border; undefined sizes are NaN.
    inner: [f32; 2],
    mode: [Mode; 2],
    overflows: bool,
    place: bool,
}

/// The children that share one line.
#[derive(Default)]
struct Line {
    items: Vec<usize>,
    consumed: f32,
    grow: f32,
    shrink: f32,
    free: f32,
    cross: f32,
}

fn limited(size: f32) -> Mode {
    if size.is_nan() {
        Mode::Unlimited
    } else {
        Mode::AtMost
    }
}

/// Turn a main/cross pair into width and height, or back.
fn oriented<T>(main: usize, along: T, across: T) -> [T; 2] {
    if main == 0 {
        [along, across]
    } else {
        [across, along]
    }
}

impl Tree<'_> {
    pub(super) fn compute(&mut self, id: usize, space: Space, place: bool) {
        let item = &mut self.items[id];
        let outer = [0, 1].map(|axis| space.size[axis] - item.margin(axis));
        if let Some(content) = &mut item.content {
            item.measured = content.fit(outer, space.mode);
            return;
        }
        if item.children.is_empty() {
            item.measured = [0, 1].map(|axis| match space.mode[axis] {
                Mode::Exact => item.bound(axis, outer[axis]),
                _ => item.bound(axis, item.inset(axis)),
            });
            return;
        }
        let empty = |axis: usize| space.mode[axis] == Mode::AtMost && outer[axis] <= 0.0;
        if !place && (space.mode == [Mode::Exact; 2] || empty(0) || empty(1)) {
            item.measured = [0, 1].map(|axis| {
                let absent =
                    outer[axis].is_nan() || (space.mode[axis] == Mode::AtMost && outer[axis] < 0.0);
                item.bound(axis, if absent { 0.0 } else { outer[axis] })
            });
            return;
        }
        self.container(id, space, outer, place);
    }

    fn container(&mut self, id: usize, space: Space, outer: [f32; 2], place: bool) {
        let item = &self.items[id];
        let main = usize::from(item.layout.column);
        let inner = [0, 1].map(|axis| {
            let inset = item.inset(axis);
            let low = item.minimum(axis).map_or(0.0, |minimum| minimum - inset);
            let size = outer[axis] - inset;
            if size.is_nan() { size } else { size.max(low) }
        });
        let mut pass = Pass {
            id,
            main,
            cross: 1 - main,
            wraps: item.layout.wrap,
            gap: if main == 0 {
                item.layout.column_gap
            } else {
                0.0
            },
            inner,
            mode: space.mode,
            overflows: false,
            place,
        };
        let children = item.children.clone();
        let total = self.bases(&pass, &children);
        pass.overflows = pass.mode[main] != Mode::Unlimited && total > inner[main];
        if pass.wraps && pass.overflows && pass.mode[main] == Mode::AtMost {
            pass.mode[main] = Mode::Exact;
        }
        let used = self.lines(&pass, &children);
        self.finish(&pass, outer, used);
    }

    fn finish(&mut self, pass: &Pass, outer: [f32; 2], used: [f32; 2]) {
        let item = &self.items[pass.id];
        let content = oriented(pass.main, used[0], used[1] + item.inset(pass.cross));
        let measured = [0, 1].map(|axis| match pass.mode[axis] {
            Mode::Exact => item.bound(axis, outer[axis]),
            _ => item.bound(axis, content[axis]),
        });
        self.items[pass.id].measured = measured;
    }

    /// Find every child's size before flexing. Returns the space they need.
    fn bases(&mut self, pass: &Pass, children: &[usize]) -> f32 {
        let single = self.single_flexible(pass, children);
        let mut total = 0.0;
        for &child in children {
            if pass.place {
                let item = &mut self.items[child];
                item.position = [item.leading_margin(0), item.leading_margin(1)];
            }
            if single == Some(child) {
                self.items[child].basis = Some(0.0);
            } else {
                self.basis(pass, child);
            }
            let item = &self.items[child];
            total += item.basis() + item.margin(pass.main);
        }
        total + pass.gap * (children.len() - 1) as f32
    }

    /// The only child that both grows and shrinks takes all the space, so its
    /// content need not be measured.
    fn single_flexible(&self, pass: &Pass, children: &[usize]) -> Option<usize> {
        if pass.mode[pass.main] != Mode::Exact {
            return None;
        }
        let mut found = None;
        for &child in children {
            let item = &self.items[child];
            if !item.is_flexible() {
                continue;
            }
            if found.is_some() || item.layout.grow == 0.0 || item.layout.shrink == 0.0 {
                return None;
            }
            found = Some(child);
        }
        found
    }

    fn basis(&mut self, pass: &Pass, child: usize) {
        let (main, cross) = (pass.main, pass.cross);
        let item = &self.items[child];
        if let Some(basis) = item.layout.basis
            && !pass.inner[main].is_nan()
        {
            let basis = item.basis.unwrap_or(basis.max(item.inset(main)));
            self.items[child].basis = Some(basis);
            return;
        }
        if let Some(size) = item.fixed(main) {
            self.items[child].basis = Some(size.max(item.inset(main)));
            return;
        }
        let mut size = pass.inner;
        let mut mode = pass.inner.map(limited);
        if let Some(fixed) = item.fixed(cross) {
            size[cross] = fixed + item.margin(cross);
            mode[cross] = Mode::Exact;
        } else if !size[cross].is_nan() && pass.mode[cross] == Mode::Exact {
            mode[cross] = Mode::Exact;
        }
        self.layout(child, Space { size, mode }, false);
        let item = &mut self.items[child];
        item.basis = Some(item.measured[main].max(item.inset(main)));
    }

    /// Solve all lines. Returns the longest line, with padding and border, and
    /// the sum of the line heights.
    fn lines(&mut self, pass: &Pass, children: &[usize]) -> [f32; 2] {
        let mut used = [0.0_f32, 0.0];
        let mut rest = children;
        let mut lines = Vec::new();
        while !rest.is_empty() {
            let mut line = self.collect(pass, rest);
            rest = &rest[line.items.len()..];
            let length = self.line(pass, &mut line, used[1]);
            used = [used[0].max(length), used[1] + line.cross];
            lines.push(line);
        }
        if pass.place && pass.wraps {
            self.stretch_lines(pass, &lines);
        }
        used
    }

    fn collect(&self, pass: &Pass, children: &[usize]) -> Line {
        let main = pass.main;
        let mut line = Line::default();
        for &child in children {
            let item = &self.items[child];
            let gap = if line.items.is_empty() { 0.0 } else { pass.gap };
            let size = item.at_least_minimum(main, item.basis()) + item.margin(main) + gap;
            if pass.wraps && !line.items.is_empty() && line.consumed + size > pass.inner[main] {
                break;
            }
            line.consumed += size;
            line.grow += item.layout.grow;
            line.shrink -= item.layout.shrink * item.basis();
            line.items.push(child);
        }
        if line.grow > 0.0 && line.grow < 1.0 {
            line.grow = 1.0;
        }
        if line.shrink > 0.0 && line.shrink < 1.0 {
            line.shrink = 1.0;
        }
        line
    }

    /// Main-axis space left for the line's children to grow into, or missing.
    fn free_space(&self, pass: &Pass, line: &Line) -> f32 {
        let item = &self.items[pass.id];
        let mut available = pass.inner[pass.main];
        let mut by_content = false;
        if pass.mode[pass.main] != Mode::Exact {
            let minimum = item
                .minimum(pass.main)
                .map(|minimum| minimum - item.inset(pass.main))
                .filter(|minimum| line.consumed < *minimum);
            if let Some(minimum) = minimum {
                available = minimum;
            } else {
                by_content = true;
            }
        }
        if !by_content && !available.is_nan() {
            available - line.consumed
        } else if line.consumed < 0.0 {
            -line.consumed
        } else {
            0.0
        }
    }

    fn line(&mut self, pass: &Pass, line: &mut Line, offset: f32) -> f32 {
        let (main, cross) = (pass.main, pass.cross);
        let skip = !pass.place && pass.mode[cross] == Mode::Exact;
        let free = self.free_space(pass, line);
        line.free = free;
        if !skip {
            self.freeze(pass, line);
            line.free = free - self.flex(pass, line);
        }
        let mut length = self.justify(pass, line, skip);
        let item = &self.items[pass.id];
        length += item.trailing_inset(main);
        if !pass.wraps {
            if pass.mode[cross] == Mode::Exact {
                line.cross = pass.inner[cross];
            }
            let inset = item.inset(cross);
            line.cross = item.bound(cross, line.cross + inset) - inset;
        }
        if pass.place {
            self.align(pass, line, offset);
        }
        length
    }

    /// A child's size after taking its share of the free space.
    fn share(&self, line: &Line, child: usize, main: usize, basis: f32) -> f32 {
        let item = &self.items[child];
        if line.free < 0.0 {
            let scaled = -item.layout.shrink * basis;
            if scaled == 0.0 {
                return basis;
            }
            let part = if line.shrink == 0.0 {
                scaled
            } else {
                line.free / line.shrink * scaled
            };
            return item.bound(main, basis + part);
        }
        if line.free > 0.0 && item.layout.grow != 0.0 {
            return item.bound(main, basis + line.free / line.grow * item.layout.grow);
        }
        basis
    }

    /// Take children that hit their minimum out of the distribution.
    fn freeze(&self, pass: &Pass, line: &mut Line) {
        let mut taken = 0.0;
        for &child in &line.items {
            let item = &self.items[child];
            let basis = item.at_least_minimum(pass.main, item.basis());
            let scaled = -item.layout.shrink * basis;
            if line.free < 0.0 && scaled != 0.0 {
                let wanted = basis + line.free / line.shrink * scaled;
                let size = item.bound(pass.main, wanted);
                if !wanted.is_nan() && wanted != size {
                    taken += size - basis;
                    line.shrink -= -item.layout.shrink * item.basis();
                }
            } else if line.free > 0.0 && item.layout.grow != 0.0 {
                let wanted = basis + line.free / line.grow * item.layout.grow;
                let size = item.bound(pass.main, wanted);
                if !wanted.is_nan() && wanted != size {
                    taken += size - basis;
                    line.grow -= item.layout.grow;
                }
            }
        }
        line.free -= taken;
    }

    /// Give every child its final main size. Returns the space distributed.
    fn flex(&mut self, pass: &Pass, line: &Line) -> f32 {
        let (main, cross) = (pass.main, pass.cross);
        let mut taken = 0.0;
        for &child in &line.items {
            let item = &self.items[child];
            let basis = item.at_least_minimum(main, item.basis());
            let updated = self.share(line, child, main, basis);
            taken += updated - basis;
            let available = pass.inner[cross];
            let stretch = !(pass.wraps && pass.overflows) && pass.mode[cross] == Mode::Exact;
            let (across, mode) = match item.fixed(cross) {
                Some(fixed) => (fixed + item.margin(cross), Mode::Exact),
                None if !available.is_nan() && stretch => (available, Mode::Exact),
                None => (available, limited(available)),
            };
            let place = pass.place && item.fixed(cross).is_some();
            let along = updated + item.margin(main);
            let space = Space {
                size: oriented(main, along, across),
                mode: oriented(main, Mode::Exact, mode),
            };
            self.layout(child, space, place);
        }
        taken
    }

    /// Place children one after another. Returns the line's length without the
    /// trailing inset and records its height.
    fn justify(&mut self, pass: &Pass, line: &mut Line, skip: bool) -> f32 {
        let (main, cross) = (pass.main, pass.cross);
        let mut length = self.items[pass.id].leading_inset(main);
        for (index, &child) in line.items.iter().enumerate() {
            let item = &mut self.items[child];
            if index > 0 {
                length += pass.gap;
            }
            if pass.place {
                item.position[main] += length;
            }
            if skip {
                length += item.margin(main) + item.basis();
                line.cross = pass.inner[cross];
            } else {
                length += item.measured_with_margin(main);
                line.cross = line.cross.max(item.measured_with_margin(cross));
            }
        }
        length
    }

    /// Stretch children across the line.
    fn align(&mut self, pass: &Pass, line: &Line, offset: f32) {
        let (main, cross) = (pass.main, pass.cross);
        let leading = self.items[pass.id].leading_inset(cross) + offset;
        for &child in &line.items {
            let item = &mut self.items[child];
            item.position[cross] += leading;
            if item.fixed(cross).is_some() {
                continue;
            }
            let along = item.measured_with_margin(main);
            let mode = if pass.wraps || line.cross.is_nan() {
                Mode::Unlimited
            } else {
                Mode::Exact
            };
            let space = Space {
                size: oriented(main, along, line.cross),
                mode: oriented(main, Mode::Exact, mode),
            };
            self.layout(child, space, true);
        }
    }

    /// Children of a wrapping container are as tall as their line.
    fn stretch_lines(&mut self, pass: &Pass, lines: &[Line]) {
        let (main, cross) = (pass.main, pass.cross);
        let mut lead = self.items[pass.id].leading_inset(cross);
        for line in lines {
            let height =
                |tree: &Self, child: &usize| tree.items[*child].measured_with_margin(cross);
            let tallest = line
                .items
                .iter()
                .map(|child| height(self, child))
                .fold(0.0, f32::max);
            for &child in &line.items {
                let item = &mut self.items[child];
                item.position[cross] = lead + item.leading_margin(cross);
                if item.fixed(cross).is_some() || item.measured_with_margin(cross) == tallest {
                    continue;
                }
                let along = item.measured_with_margin(main);
                let space = Space {
                    size: oriented(main, along, tallest),
                    mode: [Mode::Exact; 2],
                };
                self.layout(child, space, true);
            }
            lead += tallest;
        }
    }
}
