//! Line differences found the way the npm `diff` package finds them, so that
//! the same edit is shown as the same additions and removals.

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Same,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    pub text: String,
}

/// Consecutive lines of one kind; `previous` indexes the arena.
#[derive(Clone, Copy)]
struct Run {
    kind: ChangeKind,
    count: usize,
    previous: Option<usize>,
}

/// The furthest position reached on one diagonal of the edit graph.
#[derive(Clone, Copy)]
struct Path {
    /// Number of old lines consumed.
    old: i64,
    last: Option<usize>,
}

struct Search<'a> {
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    runs: Vec<Run>,
    best: HashMap<i64, Path>,
    lowest: i64,
    highest: i64,
}

pub fn diff_lines(old: &str, new: &str) -> Vec<Change> {
    let mut search = Search {
        old: old.split_inclusive('\n').collect(),
        new: new.split_inclusive('\n').collect(),
        runs: Vec::new(),
        best: HashMap::new(),
        lowest: i64::MIN,
        highest: i64::MAX,
    };
    let last = search.run();
    search.changes(last)
}

fn line<'a>(lines: &[&'a str], index: i64) -> Option<&'a str> {
    lines.get(usize::try_from(index).ok()?).copied()
}

impl Search<'_> {
    fn sizes(&self) -> (i64, i64) {
        (self.old.len() as i64, self.new.len() as i64)
    }

    fn run(&mut self) -> Option<usize> {
        let start = Path { old: 0, last: None };
        let start = self.follow(start, 0);
        if self.is_done(start, 0) {
            return start.last;
        }
        self.best.insert(0, start);
        let (old, new) = self.sizes();
        (1..=old + new).find_map(|length| self.round(length))?
    }

    /// Try every diagonal with `length` edits.
    fn round(&mut self, length: i64) -> Option<Option<usize>> {
        let mut diagonal = self.lowest.max(-length);
        while diagonal <= self.highest.min(length) {
            if let Some(path) = self.step(diagonal) {
                if self.is_done(path, diagonal) {
                    return Some(path.last);
                }
                self.best.insert(diagonal, path);
                self.narrow(path, diagonal);
            } else {
                self.best.remove(&diagonal);
            }
            diagonal += 2;
        }
        None
    }

    /// Reach `diagonal` from the better neighbour.
    fn step(&mut self, diagonal: i64) -> Option<Path> {
        let (old, new) = self.sizes();
        let above = self.best.remove(&(diagonal - 1));
        let below = self.best.get(&(diagonal + 1)).copied();
        let add = below.filter(|path| (0..new).contains(&(path.old - 1 - diagonal)));
        let remove = above.filter(|path| path.old < old);
        let path = match (add, remove) {
            (None, None) => return None,
            (Some(add), Some(remove)) if remove.old >= add.old => self.removal(remove),
            (Some(add), _) => self.extend(add, ChangeKind::Added),
            (None, Some(remove)) => self.removal(remove),
        };
        Some(self.follow(path, diagonal))
    }

    fn removal(&mut self, path: Path) -> Path {
        let mut path = self.extend(path, ChangeKind::Removed);
        path.old += 1;
        path
    }

    fn extend(&mut self, path: Path, kind: ChangeKind) -> Path {
        let last = path.last.map(|index| self.runs[index]);
        self.runs.push(match last {
            Some(run) if run.kind == kind => Run {
                count: run.count + 1,
                ..run
            },
            _ => Run {
                kind,
                count: 1,
                previous: path.last,
            },
        });
        Path {
            last: Some(self.runs.len() - 1),
            ..path
        }
    }

    /// Skip over equal lines.
    fn follow(&mut self, mut path: Path, diagonal: i64) -> Path {
        let mut count = 0;
        while let Some(old) = line(&self.old, path.old)
            && line(&self.new, path.old - diagonal) == Some(old)
        {
            path.old += 1;
            count += 1;
        }
        if count > 0 {
            self.runs.push(Run {
                kind: ChangeKind::Same,
                count,
                previous: path.last,
            });
            path.last = Some(self.runs.len() - 1);
        }
        path
    }

    fn is_done(&self, path: Path, diagonal: i64) -> bool {
        let (old, new) = self.sizes();
        path.old >= old && path.old - diagonal >= new
    }

    /// Stop considering diagonals beyond an edge that was reached.
    fn narrow(&mut self, path: Path, diagonal: i64) {
        let (old, new) = self.sizes();
        if path.old >= old {
            self.highest = self.highest.min(diagonal - 1);
        }
        if path.old - diagonal >= new {
            self.lowest = self.lowest.max(diagonal + 1);
        }
    }

    fn changes(&self, last: Option<usize>) -> Vec<Change> {
        let mut runs = Vec::new();
        let mut next = last;
        while let Some(index) = next {
            runs.push(self.runs[index]);
            next = self.runs[index].previous;
        }
        let (mut old, mut new) = (0, 0);
        let mut changes = Vec::new();
        for run in runs.into_iter().rev() {
            let text = if run.kind == ChangeKind::Removed {
                self.old[old..old + run.count].concat()
            } else {
                self.new[new..new + run.count].concat()
            };
            if run.kind != ChangeKind::Added {
                old += run.count;
            }
            if run.kind != ChangeKind::Removed {
                new += run.count;
            }
            changes.push(Change {
                kind: run.kind,
                text,
            });
        }
        changes
    }
}
