//! How many characters a part of a pattern can match. Python wants a look-behind
//! to match a fixed number.

/// The smallest and the largest count.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Width {
    pub(super) least: u64,
    pub(super) most: u64,
}

impl Width {
    pub(super) const ONE: Self = Self { least: 1, most: 1 };

    pub(super) fn or(self, other: Self) -> Self {
        Self {
            least: self.least.min(other.least),
            most: self.most.max(other.most),
        }
    }

    pub(super) fn fixed(self) -> bool {
        self.least == self.most
    }
}

/// The width of a group while it is read.
#[derive(Default)]
pub(super) struct Widths {
    /// The branches before the current one.
    branches: Vec<Width>,
    current: Width,
    /// The last item, which a quantifier may still repeat.
    last: Width,
}

impl Widths {
    pub(super) fn item(&mut self, width: Width) {
        self.current.least = self.current.least.saturating_add(self.last.least);
        self.current.most = self.current.most.saturating_add(self.last.most);
        self.last = width;
    }

    pub(super) fn repeat(&mut self, count: Width) {
        self.last.least = self.last.least.saturating_mul(count.least);
        self.last.most = self.last.most.saturating_mul(count.most);
    }

    pub(super) fn next_branch(&mut self) {
        self.item(Width::default());
        self.branches.push(std::mem::take(&mut self.current));
    }

    /// The width of the whole group. A condition without a second branch may
    /// also match nothing.
    pub(super) fn total(mut self, conditional: bool) -> Width {
        self.next_branch();
        if conditional && self.branches.len() == 1 {
            self.branches.push(Width::default());
        }
        let branches = self.branches.into_iter();
        branches.reduce(Width::or).unwrap_or_default()
    }

    pub(super) fn branches(&self) -> usize {
        self.branches.len() + 1
    }
}
