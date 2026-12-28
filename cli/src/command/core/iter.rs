use std::collections::HashMap;

/// Reorders `(usize, T)` items into index order, buffering out-of-order items.
///
/// Used to preserve original argument order when parallel processing may
/// produce results in arbitrary order.
///
/// # Gap Handling
///
/// This iterator expects indices to be contiguous starting at `start`.
/// If any index in the expected sequence is missing from the input (a "gap"),
/// the iterator skips to the next available index, ensuring all buffered
/// items are eventually yielded.
///
/// # Duplicate Indices
///
/// Each index should appear at most once. If duplicate indices are provided,
/// only the last item with that index will be retained (earlier items are
/// silently overwritten).
#[derive(Debug)]
pub(crate) struct ReorderByIndex<I, T>
where
    I: Iterator<Item = (usize, T)>,
{
    iter: I,
    next: usize,
    buffer: HashMap<usize, T>,
    exhausted: bool,
}

impl<I, T> ReorderByIndex<I, T>
where
    I: Iterator<Item = (usize, T)>,
{
    /// Creates a `ReorderByIndex` that yields items in ascending index order starting from 0.
    ///
    /// `iter` is the underlying iterator that yields `(index, item)` pairs;
    /// out-of-order items are buffered until their index becomes the next expected value.
    pub(crate) fn new(iter: I) -> Self {
        Self::with_start(iter, 0)
    }

    /// Creates a `ReorderByIndex` iterator that yields items starting from `start`
    /// and buffers out-of-order items until their index becomes the next expected.
    ///
    /// `iter` must produce `(usize, T)` pairs where the `usize` is the item's
    /// original index. The resulting iterator emits `T` values in ascending index
    /// order beginning at `start`.
    ///
    /// See the struct-level documentation for preconditions regarding index
    /// contiguity and uniqueness.
    pub(crate) fn with_start(iter: I, start: usize) -> Self {
        Self {
            iter,
            next: start,
            buffer: HashMap::new(),
            exhausted: false,
        }
    }
}

impl<I, T> Iterator for ReorderByIndex<I, T>
where
    I: Iterator<Item = (usize, T)>,
{
    type Item = T;

    /// Advances the iterator and yields the next item whose index matches
    /// the current expected index.
    ///
    /// Returns the next buffered or incoming item in ascending index order.
    /// If a gap is detected (missing index), skips to the next available index.
    /// When the underlying iterator is exhausted and no buffered items remain,
    /// iteration ends.
    fn next(&mut self) -> Option<Self::Item> {
        if !self.buffer.is_empty()
            && let Some(item) = self.buffer.remove(&self.next)
        {
            self.next += 1;
            return Some(item);
        }
        if !self.exhausted {
            for (idx, item) in &mut self.iter {
                if idx == self.next {
                    self.next += 1;
                    return Some(item);
                }
                self.buffer.insert(idx, item);
            }
            self.exhausted = true;
        }
        self.next = *self.buffer.keys().min()?;
        let item = self.buffer.remove(&self.next);
        self.next += 1;
        item
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorders_out_of_order_items() {
        let items = vec![(2, 'c'), (0, 'a'), (1, 'b')];
        let out: Vec<_> = ReorderByIndex::new(items.into_iter()).collect();
        assert_eq!(out, vec!['a', 'b', 'c']);
    }

    #[test]
    fn skips_missing_indices_after_input_is_exhausted() {
        let items = vec![(4, 'e'), (0, 'a'), (2, 'c')];
        let out: Vec<_> = ReorderByIndex::new(items.into_iter()).collect();
        assert_eq!(out, vec!['a', 'c', 'e']);
    }

    #[test]
    fn replaces_duplicate_buffered_indices() {
        let items = [(2, 'x'), (2, 'c'), (0, 'a'), (1, 'b')];
        let out: Vec<_> = ReorderByIndex::new(items.into_iter()).collect();
        assert_eq!(out, vec!['a', 'b', 'c']);
    }

    #[test]
    fn reorders_without_calling_by_ref() {
        struct NextOnly<I>(I);

        impl<I: Iterator> Iterator for NextOnly<I> {
            type Item = I::Item;

            fn next(&mut self) -> Option<Self::Item> {
                self.0.next()
            }

            fn by_ref(&mut self) -> &mut Self {
                panic!("unexpected by_ref call")
            }
        }

        let items = NextOnly([(2, 'c'), (0, 'a'), (1, 'b')].into_iter());
        let out: Vec<_> = ReorderByIndex::new(items).collect();
        assert_eq!(out, vec!['a', 'b', 'c']);
    }

    #[test]
    fn does_not_resume_input_after_exhaustion() {
        let mut items = [Some((2, 'c')), None, Some((0, 'a'))].into_iter();
        {
            let mut reordered = ReorderByIndex::new(std::iter::from_fn(|| items.next().flatten()));
            assert_eq!(reordered.next(), Some('c'));
            assert_eq!(reordered.next(), None);
            assert_eq!(reordered.next(), None);
        }
        assert_eq!(items.next(), Some(Some((0, 'a'))));
    }

    #[test]
    fn with_start_reorders_from_given_index() {
        let items = vec![(3, 'b'), (4, 'c'), (2, 'a')];
        let out: Vec<_> = ReorderByIndex::with_start(items.into_iter(), 2).collect();
        assert_eq!(out, vec!['a', 'b', 'c']);
    }
}
