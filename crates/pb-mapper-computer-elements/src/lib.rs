//! Resolve an accessibility element against the tree that produced its ID.
//! Each backend owns its native handles on the GUI thread. The controller
//! keeps a matching history of element bounds for click fallback.
use arraydeque::{ArrayDeque, Wrapping};
use pb_mapper_computer_proto::{Failure, FailureKind};
use std::str::FromStr;

/// Keep the same four trees as Android's `PhoneTree` service.
pub type TreeHistory<T> = ArrayDeque<T, 4, Wrapping>;

/// One entry per device node, in the original order. Filtered views may
/// skip nodes, so a public element ID need not be its index in the view.
pub struct Snapshots<T> {
    next: u32,
    kept: TreeHistory<(u32, Vec<T>)>,
}

impl<T> Default for Snapshots<T> {
    fn default() -> Self {
        Self {
            next: 0,
            kept: TreeHistory::new(),
        }
    }
}

impl<T> Snapshots<T> {
    /// Reserve the number before asking the platform for nodes. A failed
    /// walk consumes its number without evicting a completed tree.
    pub fn begin(&mut self) -> u32 {
        self.next = self.next.wrapping_add(1);
        self.next
    }

    pub fn keep(&mut self, snapshot: u32, nodes: Vec<T>) {
        self.kept.push_back((snapshot, nodes));
    }

    /// Release native handles without recycling the last snapshot number.
    pub fn clear(&mut self) {
        self.kept.clear();
    }

    /// Desktop backends act on the retained native handle.
    pub fn get(&self, id: &str) -> Result<&T, Failure> {
        self.resolve::<usize>(id).map(|(_, _, node)| node)
    }

    /// Android also sends the original snapshot and node index to its
    /// service. Parse in the platform's index type to preserve the boundary
    /// between invalid IDs and well-formed IDs that have gone stale.
    pub fn resolve<I>(&self, id: &str) -> Result<(u32, I, &T), Failure>
    where
        I: FromStr + Copy + TryInto<usize>,
    {
        let (snapshot, index) = id
            .strip_prefix('s')
            .and_then(|s| s.split_once(':'))
            .and_then(|(s, i)| Some((s.parse::<u32>().ok()?, i.parse::<I>().ok()?)))
            .ok_or_else(|| {
                Failure::invalid(format!("{id:?} is not an element id (s<snapshot>:<index>)"))
            })?;
        self.kept
            .iter()
            .find(|(number, _)| *number == snapshot)
            .and_then(|(_, nodes)| nodes.get(index.try_into().ok()?))
            .map(|node| (snapshot, index, node))
            .ok_or_else(|| {
                Failure::new(
                    FailureKind::Stale,
                    format!("{id} is from a tree that is gone; read the tree again"),
                )
            })
    }
}
