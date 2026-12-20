// SPDX-License-Identifier: GPL-3.0-only
//! Placement of two private extents for a forked image. All offsets are
//! page indices. The lower extent reserves the two read-only ELF ranges
//! (needed if mprotect detaches them) and the deeper part of the stack.
//! The upper extent packs private data and the top four stack pages. Both
//! are charged at fork. No allocator calls are needed on a stack fault.
use core::ops::Range;

#[derive(Clone, Copy)]
pub(crate) struct Cluster {
    base: u32,
    first_end: u16,
    loader: u16,
    loader_end: u16,
    data_pages: u16,
    stack_split: u16,
    count: u16,
}

impl Cluster {
    pub(crate) fn plan(
        image: usize,
        stack: usize,
        [main, mut second]: [Range<usize>; 2],
        end: usize,
    ) -> Option<Self> {
        if second.is_empty() {
            second = image..image;
        }
        if main.start != 0 || main.end > second.start || second.end > image {
            return None;
        }
        let text = main.len() + second.len();
        let data = image - text;
        let tail = stack.min(4);
        // Preserve the ordinary contiguous layout for small/private images.
        if text < 16 || data > 32 {
            return None;
        }
        let count = data + tail;
        Some(Self {
            base: end.checked_sub(count)?.try_into().ok()?,
            first_end: main.end.try_into().ok()?,
            loader: second.start.try_into().ok()?,
            loader_end: second.end.try_into().ok()?,
            data_pages: data as u16,
            stack_split: (stack - tail).try_into().ok()?,
            count: count as u16,
        })
    }

    pub(crate) fn pages(self) -> Range<usize> {
        let start = self.base as usize;
        start..start + usize::from(self.count)
    }

    // True selects the upper extent. Segments are never split internally.
    pub(crate) fn image_page(self, page: usize) -> (bool, usize) {
        let first = usize::from(self.first_end);
        let second = usize::from(self.loader);
        let end = usize::from(self.loader_end);
        if page < first {
            (false, page)
        } else if page < second {
            (true, page - first)
        } else if page < end {
            (false, first + (page - second))
        } else {
            (true, second - first + (page - end))
        }
    }

    pub(crate) fn stack_page(self, page: usize) -> (bool, usize) {
        if page >= usize::from(self.stack_split) {
            (
                true,
                usize::from(self.data_pages) + page - usize::from(self.stack_split),
            )
        } else {
            (
                false,
                usize::from(self.first_end) + (self.loader_end - self.loader) as usize + page,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A private copy after mprotect must always have its own physical
    // page, including in a nested fork from an already detached parent.
    fn permutation(image: usize, stack: usize, text: [Range<usize>; 2]) {
        let plan = Cluster::plan(image, stack, text.clone(), 4096).unwrap();
        let tail = plan.pages();
        let lower = image + stack - tail.len();
        let mut used = vec![false; image + stack];
        for page in 0..image + stack {
            let (upper, n) = if page < image {
                let pos = plan.image_page(page);
                assert_eq!(pos.0, !text.iter().any(|r| r.contains(&page)));
                pos
            } else {
                plan.stack_page(page - image)
            };
            assert!(n < if upper { tail.len() } else { lower });
            let slot = if upper { lower + n } else { n };
            assert!(
                !core::mem::replace(&mut used[slot], true),
                "aliased page {page}"
            );
        }
        assert!(used.into_iter().all(|b| b));
    }

    #[test]
    fn both_text_regions_and_every_stack_page_are_disjoint() {
        for stack in [1, 4, 5, 16, 128] {
            permutation(175, stack, [0..4, 6..171]);
            permutation(49, stack, [0..4, 6..45]);
            permutation(175, stack, [0..0, 6..171]);
            permutation(175, stack, [0..170, 0..0]);
            permutation(175, stack, [0..4, 4..175]);
        }
    }

    #[test]
    fn declined_placements_keep_the_contiguous_layout() {
        assert!(Cluster::plan(8, 12, [0..0, 0..0], 1024).is_none());
        assert!(Cluster::plan(175, 128, [0..4, 6..171], 5).is_none());
        assert!(Cluster::plan(175, 128, [0..7, 6..171], 1024).is_none());
        assert!(Cluster::plan(175, 128, [0..4, 6..176], 1024).is_none());
    }
}
