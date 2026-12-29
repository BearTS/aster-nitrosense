//! The order transfers run in. Pure: the waiting itself is in `mod.rs`.

pub(super) struct Row<T> {
    pub id: String,
    pub running: bool,
    pub handle: T,
}

pub(super) struct Queue<T>(Vec<Row<T>>);

impl<T> Queue<T> {
    pub(super) const fn new() -> Self { Self(Vec::new()) }

    /// Adds a transfer at the end. False when it is already there.
    pub(super) fn add(&mut self, id: &str, handle: T) -> bool {
        if self.get(id).is_some() { return false; }
        self.0.push(Row { id: id.to_owned(), running: false, handle });
        true
    }

    pub(super) fn get(&self, id: &str) -> Option<&Row<T>> { self.0.iter().find(|row| row.id == id) }
    pub(super) fn remove(&mut self, id: &str) { self.0.retain(|row| row.id != id); }

    /// Starts `id` when it is its turn and a place is free; otherwise its place in the line, from 1.
    pub(super) fn turn(&mut self, id: &str, parallel: usize) -> Result<(), usize> {
        let running = self.0.iter().filter(|row| row.running).count();
        let place = self.0.iter().filter(|row| !row.running).position(|row| row.id == id).map_or(1, |index| index + 1);
        if place + running > parallel.max(1) { return Err(place); }
        if let Some(row) = self.0.iter_mut().find(|row| row.id == id) { row.running = true; }
        Ok(())
    }

    /// Puts a waiting transfer before another waiting one, or last. False when either is not waiting.
    pub(super) fn reorder(&mut self, id: &str, before: Option<&str>) -> bool {
        let waiting = |id: &str| self.0.iter().position(|row| row.id == id && !row.running);
        let Some(from) = waiting(id) else { return false };
        if before == Some(id) { return true; }
        if before.is_some_and(|other| waiting(other).is_none()) { return false; }
        let row = self.0.remove(from);
        let to = before.and_then(|other| self.0.iter().position(|row| row.id == other)).unwrap_or(self.0.len());
        self.0.insert(to, row);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(ids: &[&str]) -> Queue<()> {
        let mut queue = Queue::new();
        for id in ids { assert!(queue.add(id, ())); }
        queue
    }

    #[test]
    fn three_run_and_the_rest_wait_in_order() {
        let mut queue = queue(&["a", "b", "c", "d", "e"]);
        assert!(!queue.add("a", ()));
        for id in ["a", "b", "c"] { assert_eq!(queue.turn(id, 3), Ok(())); }
        assert_eq!(queue.turn("d", 3), Err(1));
        assert_eq!(queue.turn("e", 3), Err(2));
        queue.remove("b");
        assert_eq!(queue.turn("e", 3), Err(2), "d is first in line");
        assert_eq!(queue.turn("d", 3), Ok(()));
        assert_eq!(queue.turn("e", 3), Err(1));
        assert_eq!(queue.turn("e", 4), Ok(()), "a raised limit counts at once");
    }

    #[test]
    fn only_waiting_transfers_change_place() {
        let mut queue = queue(&["a", "b", "c", "d"]);
        assert_eq!(queue.turn("a", 1), Ok(()));
        assert!(queue.reorder("d", Some("b")));
        assert_eq!((queue.turn("d", 1), queue.turn("b", 1), queue.turn("c", 1)), (Err(1), Err(2), Err(3)));
        assert!(queue.reorder("d", None));
        assert_eq!(queue.turn("d", 1), Err(3));
        assert!(!queue.reorder("a", Some("b")) && !queue.reorder("b", Some("a")) && !queue.reorder("x", None));
        assert_eq!(queue.turn("b", 1), Err(1));
    }
}
