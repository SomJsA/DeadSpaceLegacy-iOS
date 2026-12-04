/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

/// One pending producer copy and one retired frame, never the layer's front.
pub(crate) struct SurfaceQueue<Key, Fence, Frame> {
    key: Option<Key>,
    pending: Option<(Fence, Frame)>,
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

    pub(crate) fn take_spare(&mut self) -> Option<Frame> {
        debug_assert!(!self.is_pending());
        self.spare.take()
    }

    pub(crate) fn retire(&mut self, frame: Frame) {
        debug_assert!(!self.is_pending() && self.spare.is_none());
        self.spare = Some(frame);
    }

    pub(crate) fn submit(&mut self, fence: Fence, frame: Frame) {
        debug_assert!(!self.is_pending() && self.spare.is_none());
        self.pending = Some((fence, frame));
    }

    pub(crate) fn poll(
        &mut self,
        poll_fence: impl FnOnce(&mut Fence) -> Result<bool, ()>,
    ) -> Result<Option<Frame>, ()> {
        let Some((fence, _)) = self.pending.as_mut() else {
            return Ok(None);
        };
        if !poll_fence(fence)? {
            return Ok(None);
        }
        Ok(self.pending.take().map(|(_, frame)| frame))
    }
}

#[cfg(test)]
mod tests {
    use super::SurfaceQueue;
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
        q.submit(10, "new");
        assert!(q.is_pending());
        assert_eq!(q.poll(|_| Ok(false)), Ok(None));
        assert!(q.is_pending());
        assert_eq!(q.poll(|_| Ok(true)), Ok(Some("new")));
        assert!(!q.is_pending());
        q.retire("old");
        assert_eq!(q.take_spare(), Some("old"));
    }

    #[test]
    fn producer_wait_failure_can_disable_without_releasing_pixels_first() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let mut q = SurfaceQueue::default();
        q.prepare(1);
        q.submit(
            Resource("fence", events.clone()),
            Resource("pixels", events.clone()),
        );
        assert!(q.poll(|_| Err(())).is_err());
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
        q.prepare((1, 960, 1440));
        q.submit(
            Resource("fence", events.clone()),
            Resource("pixels", events.clone()),
        );
        assert!(!q.prepare((1, 1440, 960)));
        assert_eq!(&*events.borrow(), &["fence", "pixels"]);
        assert!(!q.is_pending());
        assert!(q.prepare((1, 1440, 960)));
    }
}
