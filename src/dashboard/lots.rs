//! Which lot of the World's island each room stands on.
//!
//! The dashboard holds the lots in memory, one set for both its listeners, so
//! that every page draws the same island. A new room takes the lowest free lot
//! and a deleted room frees its own; no other room moves. Rooms that are first
//! seen together take theirs in the order they were founded, those with no
//! founding counter last, by name. Nothing is saved: after a restart the lots
//! are given afresh, so rooms close the gaps that deletions left.

use std::collections::{HashMap, HashSet};

use crate::bus::LiveRoom;

/// The lot of each room, by folded name.
#[derive(Debug, Default)]
pub(crate) struct Lots(HashMap<String, u32>);

impl Lots {
    /// Give every room of `rooms` a lot, free those of rooms that are gone,
    /// and return the lots in the order of `rooms`.
    pub(crate) fn settle(&mut self, rooms: &[LiveRoom]) -> Vec<u32> {
        let keys: Vec<String> = rooms.iter().map(|r| r.name.to_ascii_lowercase()).collect();
        let held = keys.iter().filter(|k| self.0.contains_key(*k)).count();
        if held != keys.len() || held != self.0.len() {
            let there: HashSet<&str> = keys.iter().map(String::as_str).collect();
            self.0.retain(|k, _| there.contains(k.as_str()));
            let mut fresh: Vec<(bool, Option<u64>, &String)> = rooms
                .iter()
                .zip(&keys)
                .filter(|(_, key)| !self.0.contains_key(*key))
                .map(|(room, key)| (room.founded.is_none(), room.founded, key))
                .collect();
            fresh.sort_unstable();
            let taken: HashSet<u32> = self.0.values().copied().collect();
            let free = (0..).filter(|lot| !taken.contains(lot));
            for ((_, _, key), lot) in fresh.into_iter().zip(free) {
                self.0.insert(key.clone(), lot);
            }
        }
        keys.iter().map(|k| self.0[k]).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(name: &str, founded: Option<u64>) -> LiveRoom {
        LiveRoom {
            name: name.into(),
            members: vec![],
            admins: vec![],
            private: false,
            secure: false,
            paused: false,
            last_id: 0,
            founded,
            topics: vec![],
            system: None,
        }
    }

    /// Rooms first seen together take lots as they were founded, not as they
    /// are listed; rooms with no founding counter come last, by name.
    #[test]
    fn test_first_lots_go_by_founding_then_name() {
        let rooms = [
            room("Attic", None),
            room("basement", Some(30)),
            room("Cellar", Some(10)),
            room("abbey", None),
            room("den", Some(20)),
        ];
        assert_eq!(Lots::default().settle(&rooms), [4, 2, 0, 3, 1]);
    }

    /// A deletion moves no other room, and the next new room takes the gap,
    /// whatever its founding counter says. Name case does not matter.
    #[test]
    fn test_a_new_room_takes_the_lowest_free_lot() {
        let mut lots = Lots::default();
        let (a, b, c) = (room("a", Some(1)), room("b", Some(2)), room("c", Some(3)));
        assert_eq!(lots.settle(&[a.clone(), b.clone(), c.clone()]), [0, 1, 2]);
        assert_eq!(lots.settle(&[room("A", Some(1)), c.clone()]), [0, 2]);
        let d = room("d", Some(0));
        let e = room("e", Some(4));
        assert_eq!(
            lots.settle(&[a.clone(), c.clone(), d.clone(), e.clone()]),
            [0, 2, 1, 3]
        );
        // One room for another in a single look: the count is the same.
        assert_eq!(lots.settle(&[a, b, c, e]), [0, 1, 2, 3]);
    }
}
