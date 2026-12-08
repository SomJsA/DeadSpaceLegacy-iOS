/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::time::{Duration, Instant};

pub(crate) const MAX_PENDING_AGE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PollError<E> {
    TimedOut,
    Fence(E),
}

/// One pending producer copy and one retired frame, never the layer's front.
pub(crate) struct SurfaceQueue<Key, Fence, Frame> {
    key: Option<Key>,
    pending: Option<(Fence, Frame, Instant)>,
    spare: Option<Frame>,
    disabled: bool,
}

impl<Key, Fence, Frame> Default for SurfaceQueue<Key, Fence, Frame> {
    fn default() -> Self {
        Self {
            key: None,
            pending: None,
            spare: None,
            disabled: false,
        }
    }
}

impl<Key: Copy + Eq, Fence, Frame> SurfaceQueue<Key, Fence, Frame> {
    /// A new drawable generation starts with the ordinary synchronous path.
    pub(crate) fn prepare(&mut self, key: Key) -> bool {
        if self.disabled {
            return false;
        }
        if self.key == Some(key) {
            return true;
        }
        self.clear();
        self.key = Some(key);
        false
    }

    pub(crate) fn key(&self) -> Option<Key> {
        self.key
    }

    pub(crate) fn clear(&mut self) {
        self.key = None;
        // Drop the fence before releasing the backing storage of an unfinished copy.
        self.pending = None;
        self.spare = None;
    }

    pub(crate) fn disable(&mut self) {
        self.disabled = true;
        self.clear();
    }

    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn pending_frame(&self) -> Option<&Frame> {
        self.pending.as_ref().map(|(_, frame, _)| frame)
    }

    pub(crate) fn take_spare(&mut self) -> Option<Frame> {
        debug_assert!(!self.is_pending());
        self.spare.take()
    }

    pub(crate) fn retire(&mut self, frame: Frame) {
        debug_assert!(!self.is_pending() && self.spare.is_none());
        self.spare = Some(frame);
    }

    pub(crate) fn submit(&mut self, fence: Fence, frame: Frame, submitted_at: Instant) {
        debug_assert!(!self.is_pending() && self.spare.is_none());
        self.pending = Some((fence, frame, submitted_at));
    }

    pub(crate) fn poll<E>(
        &mut self,
        now: Instant,
        poll_fence: impl FnOnce(&mut Fence) -> Result<bool, E>,
    ) -> Result<Option<Frame>, PollError<E>> {
        let Some((fence, _, submitted_at)) = self.pending.as_mut() else {
            return Ok(None);
        };
        if now.saturating_duration_since(*submitted_at) >= MAX_PENDING_AGE {
            return Err(PollError::TimedOut);
        }
        if !poll_fence(fence).map_err(PollError::Fence)? {
            return Ok(None);
        }
        Ok(self.pending.take().map(|(_, frame, _)| frame))
    }
}

#[cfg(test)]
mod tests {
    use super::{PollError, SurfaceQueue, MAX_PENDING_AGE};
    use std::time::Instant;
    use std::{cell::RefCell, rc::Rc};

    struct Resource(&'static str, Rc<RefCell<Vec<&'static str>>>);

    impl Drop for Resource {
        fn drop(&mut self) {
            self.1.borrow_mut().push(self.0);
        }
    }

    #[test]
    fn busy_producer_keeps_front_and_only_recycles_after_promotion() {
        let mut q = SurfaceQueue::default();
        assert!(!q.prepare(1));
        assert!(q.prepare(1));
        assert_eq!(q.take_spare(), None);
        let now = Instant::now();
        q.submit(10, "new", now);
        assert!(q.is_pending());
        assert_eq!(q.poll(now, |_| Ok::<_, ()>(false)), Ok(None));
        assert!(q.is_pending());
        assert_eq!(q.poll(now, |_| Ok::<_, ()>(true)), Ok(Some("new")));
        assert!(!q.is_pending());
        q.retire("old");
        assert_eq!(q.take_spare(), Some("old"));
    }

    #[test]
    fn producer_wait_failure_can_disable_without_releasing_pixels_first() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut q = SurfaceQueue::default();
        q.prepare(1);
        let now = Instant::now();
        q.submit(
            Resource("fence", events.clone()),
            Resource("pixels", events.clone()),
            now,
        );
        assert!(matches!(
            q.poll(now, |_| Err(())),
            Err(PollError::Fence(()))
        ));
        assert!(q.is_pending());
        q.disable();
        assert_eq!(&*events.borrow(), &["fence", "pixels"]);
        assert!(!q.prepare(1));
        assert!(!q.prepare(2));
    }

    #[test]
    fn consumer_failure_discards_retired_slot_instead_of_reusing_it() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut q = SurfaceQueue::<u8, (), _>::default();
        q.prepare(1);
        q.retire(Resource("retired", events.clone()));
        q.disable();
        assert_eq!(&*events.borrow(), &["retired"]);
        assert!(q.take_spare().is_none());
        assert!(!q.prepare(1));
    }

    #[test]
    fn new_generation_drains_pending_before_releasing_storage() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut q = SurfaceQueue::default();
        q.prepare((1, 1170, 2532));
        q.submit(
            Resource("fence", events.clone()),
            Resource("pixels", events.clone()),
            Instant::now(),
        );
        assert!(!q.prepare((1, 2532, 1170)));
        assert_eq!(&*events.borrow(), &["fence", "pixels"]);
        assert!(!q.is_pending());
        assert!(q.prepare((1, 2532, 1170)));
    }

    #[test]
    fn stalled_copy_expires_without_polling_or_retiring_the_front() {
        let mut q = SurfaceQueue::default();
        let now = Instant::now();
        q.prepare(1);
        q.submit(1, "pending", now);
        assert_eq!(q.pending_frame(), Some(&"pending"));
        assert_eq!(q.poll(now, |_| Ok::<_, ()>(false)), Ok(None));
        assert_eq!(
            q.poll::<()>(now + MAX_PENDING_AGE, |_| panic!("past deadline")),
            Err(PollError::TimedOut)
        );
        q.disable();
        assert!(!q.is_pending());
        assert!(q.take_spare().is_none());
        assert!(!q.prepare(1));
    }
}
