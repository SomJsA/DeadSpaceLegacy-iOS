/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

use std::ffi::c_void;
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Once;

extern "C" {
    fn touchhle_ios_surface_create(width: u32, height: u32) -> *mut c_void;
    fn touchhle_ios_surface_release(surface: *mut c_void);
    fn touchhle_ios_surface_texture(surface: *mut c_void, producer: bool, status: *mut i32) -> u32;
    fn touchhle_ios_surface_sync_support(
        producer: bool,
        advertised: *mut bool,
        fence_sync: *mut bool,
        client_wait_sync: *mut bool,
        delete_sync: *mut bool,
    ) -> bool;
}

/// Reports native capability once per role, with the expected context current.
pub(crate) fn log_sync_support_once(producer: bool) {
    static PRODUCER: Once = Once::new();
    static CONSUMER: Once = Once::new();
    let (once, role, api) = if producer {
        (&PRODUCER, "producer", "GLES2")
    } else {
        (&CONSUMER, "consumer", "GLES1")
    };
    once.call_once(|| {
        let [mut advertised, mut fence_sync, mut client_wait_sync, mut delete_sync] = [false; 4];
        let context_matches_api = unsafe {
            touchhle_ios_surface_sync_support(
                producer,
                &mut advertised,
                &mut fence_sync,
                &mut client_wait_sync,
                &mut delete_sync,
            )
        };
        log!(
            "[IOSPerf] IOSurface sync support role={role} api={api} \
             context_matches_api={context_matches_api} GL_APPLE_sync={advertised} \
             glFenceSyncAPPLE={fence_sync} glClientWaitSyncAPPLE={client_wait_sync} \
             glDeleteSyncAPPLE={delete_sync}"
        );
    });
}

pub(crate) struct Surface(NonNull<c_void>);

impl Surface {
    pub(crate) fn new(dimensions: (u32, u32)) -> Option<Rc<Self>> {
        NonNull::new(unsafe { touchhle_ios_surface_create(dimensions.0, dimensions.1) })
            .map(|surface| Rc::new(Self(surface)))
    }

    /// The requested GLES context must be current.
    pub(crate) fn texture(&self, producer: bool) -> Result<NonZeroU32, i32> {
        let mut status = 0;
        let name = unsafe { touchhle_ios_surface_texture(self.0.as_ptr(), producer, &mut status) };
        NonZeroU32::new(name).ok_or(status)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { touchhle_ios_surface_release(self.0.as_ptr()) };
    }
}

#[derive(Clone)]
pub(crate) struct Frame {
    pub(crate) surface: Rc<Surface>,
    pub(crate) dimensions: (u32, u32),
    pub(crate) texture: NonZeroU32,
}
