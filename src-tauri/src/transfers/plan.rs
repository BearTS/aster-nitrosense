//! How a file is shared out between connections. Pure functions, nothing is read or sent here.
use serde::{Deserialize, Serialize};

/// Smaller pieces cost more in requests than they win in speed.
pub(super) const MIN_SEGMENT: u64 = 8 * 1024 * 1024;
/// Far more than one write, so the split point is always ahead of the bytes on their way to the disk.
const MIN_STEAL: u64 = 4 * 1024 * 1024;

/// Bytes `start..end` of the file, of which the first `written` are on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Segment {
    pub start: u64,
    pub end: u64,
    pub written: u64,
}

impl Segment {
    /// The offset of the next byte to ask for.
    pub(super) fn next(&self) -> u64 { self.start + self.written }
    pub(super) fn left(&self) -> u64 { self.end.saturating_sub(self.next()) }
}

/// How many connections a file of `size` bytes deserves.
pub(super) fn connections(size: u64, ceiling: usize, host_limit: usize) -> usize {
    ceiling.min(host_limit).min(usize::try_from(size / MIN_SEGMENT).unwrap_or(usize::MAX)).max(1)
}

pub(super) fn split(size: u64, connections: usize) -> Vec<Segment> {
    if size == 0 { return Vec::new(); }
    let count = (connections as u64).clamp(1, size);
    let (each, extra) = (size / count, size % count);
    let mut start = 0;
    (0..count).map(|index| {
        let end = start + each + u64::from(index < extra);
        let segment = Segment { start, end, written: 0 };
        start = end;
        segment
    }).collect()
}

/// Cuts the segment with the most left in half and returns the index of the new one, for a connection that
/// has nothing to do. `None` when every segment is nearly finished.
pub(super) fn steal(segments: &mut Vec<Segment>) -> Option<usize> {
    let index = (0..segments.len()).max_by_key(|index| segments[*index].left())?;
    let segment = &mut segments[index];
    if segment.left() < MIN_STEAL { return None; }
    let middle = segment.next() + segment.left() / 2;
    let taken = Segment { start: middle, end: segment.end, written: 0 };
    segment.end = middle;
    segments.push(taken);
    Some(segments.len() - 1)
}

pub(super) fn written(segments: &[Segment]) -> u64 { segments.iter().map(|segment| segment.written).sum() }

/// Whether the segments cover `0..size` once, with no hole and no overlap.
pub(super) fn covers(segments: &[Segment], size: u64) -> bool {
    let mut sorted: Vec<_> = segments.iter().collect();
    sorted.sort_by_key(|segment| segment.start);
    let mut at = 0;
    for segment in sorted {
        if segment.start != at || segment.end <= segment.start || segment.written > segment.end - segment.start { return false; }
        at = segment.end;
    }
    at == size
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn a_split_covers_every_byte_once() {
        for size in [1, 2, 15, 16, 17, 100 * MIB + 3] {
            for connections in [0, 1, 3, 16, 32] {
                let segments = split(size, connections);
                assert!(covers(&segments, size), "{size} over {connections}");
                assert!(segments.len() <= connections.max(1));
                let sizes: Vec<_> = segments.iter().map(Segment::left).collect();
                assert!(sizes.iter().max().unwrap() - sizes.iter().min().unwrap() <= 1);
            }
        }
        assert!(split(0, 16).is_empty());
    }

    #[test]
    fn small_files_and_shy_hosts_get_fewer_connections() {
        assert_eq!(connections(0, 16, 32), 1);
        assert_eq!(connections(7 * MIB, 16, 32), 1);
        assert_eq!(connections(24 * MIB, 16, 32), 3);
        assert_eq!(connections(10_000 * MIB, 16, 32), 16);
        assert_eq!(connections(10_000 * MIB, 16, 4), 4);
        assert_eq!(connections(u64::MAX, 32, 0), 1);
    }

    #[test]
    fn stealing_halves_what_is_left_of_the_largest() {
        let mut segments = split(200 * MIB, 2);
        segments[0].written = 100 * MIB;
        segments[1].written = 20 * MIB;
        let new = steal(&mut segments).unwrap();
        assert_eq!(new, 2);
        assert_eq!(segments[1], Segment { start: 100 * MIB, end: 160 * MIB, written: 20 * MIB });
        assert_eq!(segments[2], Segment { start: 160 * MIB, end: 200 * MIB, written: 0 });
        assert!(covers(&segments, 200 * MIB));
        assert_eq!(written(&segments), 120 * MIB);
    }

    #[test]
    fn stealing_stops_when_little_is_left() {
        let mut segments = split(MIN_STEAL - 1, 1);
        assert_eq!(steal(&mut segments), None);
        assert_eq!(steal(&mut Vec::new()), None);
        let mut segments = split(1000 * MIB, 3);
        while steal(&mut segments).is_some() { assert!(segments.len() < 1000); }
        assert!(covers(&segments, 1000 * MIB) && segments.iter().all(|segment| segment.left() < MIN_STEAL));
    }

    #[test]
    fn holes_overlaps_and_impossible_counts_are_noticed() {
        let segment = |start, end, written| Segment { start, end, written };
        assert!(covers(&[segment(5, 10, 0), segment(0, 5, 5)], 10));
        assert!(!covers(&[segment(0, 5, 0), segment(6, 10, 0)], 10));
        assert!(!covers(&[segment(0, 6, 0), segment(5, 10, 0)], 10));
        assert!(!covers(&[segment(0, 10, 11)], 10));
        assert!(!covers(&[segment(0, 9, 0)], 10));
        assert!(!covers(&[], 10));
    }
}
