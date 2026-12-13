//! Which lines changed when a file is reloaded, so they can glow briefly.

use std::ops::Range;
use std::time::Duration;

/// Line ranges (0-based, in `new`) that were inserted or changed. Pure deletions
/// leave nothing to light up.
pub fn changed_lines(old: &str, new: &str) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    // past the deadline the diff gets coarser, never slow (huge reloads)
    let diff = similar::TextDiff::configure().timeout(Duration::from_millis(200)).diff_lines(old, new);
    for op in diff.ops() {
        let r = op.new_range();
        if matches!(op.tag(), similar::DiffTag::Equal) || r.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_lines_simple() {
        assert_eq!(changed_lines("a\nb\nc\n", "a\nB\nc\nd\n"), vec![1..2, 3..4]);
        assert_eq!(changed_lines("x\ny\n", "x\ny\n"), Vec::<Range<usize>>::new());
        assert_eq!(changed_lines("a\nb\n", "a\nb\nc\nd\n"), vec![2..4]);
        assert_eq!(changed_lines("a\nb\nc\n", "a\nc\n"), Vec::<Range<usize>>::new());
        assert_eq!(changed_lines("", "one\ntwo"), vec![0..2]);
        // adjacent changes merge into one range
        assert_eq!(changed_lines("a\nb\nc\n", "A\nB\nc\n"), vec![0..2]);
    }
}
