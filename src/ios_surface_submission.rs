/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */

use std::rc::Rc;

/// An exact surface draw issued during one compositor traversal. The caller
/// drops this token if that traversal exits before its window swap returns.
pub(crate) struct DrawnSurface<T>(Rc<T>);

#[derive(Default)]
pub(super) struct Submission {
    drew_surface: bool,
    swap_returned: bool,
}

impl Submission {
    pub(super) fn draw<T>(
        &mut self,
        expected: &Rc<T>,
        drawn: &Rc<T>,
    ) -> Option<(DrawnSurface<T>, bool)> {
        if !Rc::ptr_eq(expected, drawn) {
            return None;
        }
        let first = !std::mem::replace(&mut self.drew_surface, true);
        Some((DrawnSurface(drawn.clone()), first))
    }

    /// Call only after the actual window swap returns. This records host
    /// submission and does not establish when pixels reach the display.
    pub(super) fn record_swap<T>(&mut self, expected: &Rc<T>, drawn: DrawnSurface<T>) -> bool {
        if !self.drew_surface || !Rc::ptr_eq(expected, &drawn.0) {
            return false;
        }
        !std::mem::replace(&mut self.swap_returned, true)
    }

    pub(super) fn drew_surface(&self) -> bool {
        self.drew_surface
    }

    pub(super) fn swap_returned(&self) -> bool {
        self.swap_returned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abandoned_draw_cannot_count_as_a_swap() {
        let mut submission = Submission::default();
        let surface = Rc::new(17);
        let unrelated = Rc::new(17);
        assert!(submission.draw(&surface, &unrelated).is_none());
        assert!(!submission.drew_surface());
        let (abandoned, first) = submission.draw(&surface, &surface).unwrap();
        assert!(first);
        drop(abandoned);
        assert!(submission.drew_surface());
        assert!(!submission.swap_returned());
        let (drawn, first) = submission.draw(&surface, &surface).unwrap();
        assert!(!first);
        assert!(submission.record_swap(&surface, drawn));
        assert!(submission.swap_returned());
    }

    #[test]
    fn a_swap_cannot_acknowledge_a_different_surfaces_draw() {
        let original = Rc::new(19);
        let replacement = Rc::new(19);
        let mut old = Submission::default();
        let mut new = Submission::default();
        let (old_draw, _) = old.draw(&original, &original).unwrap();
        let (new_draw, _) = new.draw(&replacement, &replacement).unwrap();
        assert!(!new.record_swap(&replacement, old_draw));
        assert!(!new.swap_returned());
        assert!(new.record_swap(&replacement, new_draw));
        let (duplicate, _) = new.draw(&replacement, &replacement).unwrap();
        assert!(!new.record_swap(&replacement, duplicate));
        assert!(new.swap_returned());
    }
}
