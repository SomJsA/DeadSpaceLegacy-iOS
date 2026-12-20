/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `semaphore.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::libc::errno::set_errno;
use crate::libc::posix_io::stat::mode_t;
use crate::libc::posix_io::{O_CREAT, O_EXCL};
use crate::mem::{ConstPtr, MutPtr};
use crate::{Environment, ThreadId};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::errno::{EEXIST, EINVAL, ENOENT};

// SEM_FAILED is defined as -1 while having a type of sem_t *
pub const SEM_FAILED: MutPtr<sem_t> = MutPtr::from_bits(u32::MAX);

#[derive(Default)]
pub struct State {
    named_semaphores: HashMap<String, Rc<RefCell<SemaphoreHostObject>>>,
    exclusive_collisions: u64,
    pub open_semaphores: HashMap<MutPtr<sem_t>, Rc<RefCell<SemaphoreHostObject>>>,
}
impl State {
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.libc_state.semaphore
    }
}

#[allow(non_camel_case_types)]
pub type sem_t = i32;

pub struct SemaphoreHostObject {
    pub value: i32,
    pub waiting: HashSet<ThreadId>,
    guest_sem: Option<MutPtr<sem_t>>,
    named: bool,
    open_count: usize,
}

pub fn sem_init(env: &mut Environment, sem: MutPtr<sem_t>, pshared: i32, value: u32) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    assert!(pshared == 0);

    let state = State::get_mut(env);
    if state.open_semaphores.contains_key(&sem) {
        return 0;
    }
    let host_sem_rc = Rc::new(RefCell::new(SemaphoreHostObject {
        value: value as i32,
        waiting: HashSet::new(),
        guest_sem: Some(sem),
        named: false,
        open_count: 0,
    }));

    state.open_semaphores.insert(sem, host_sem_rc);
    0
}

pub fn sem_destroy(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    let state = State::get_mut(env);
    let sem = state.open_semaphores.remove(&sem);
    if let Some(sem) = sem {
        assert!(!sem.borrow().named);
        // Don't free, it's not our resposibility to.
        0
    } else {
        // No semaphores at that pointer.
        EINVAL
    }
}

impl State {
    fn open_named(
        &mut self,
        name: &str,
        oflag: i32,
        value: u32,
        allocate: impl FnOnce() -> MutPtr<sem_t>,
    ) -> Result<MutPtr<sem_t>, i32> {
        let create = oflag & O_CREAT != 0;
        let object = if let Some(existing) = self.named_semaphores.get(name) {
            // FMOD uses O_CREAT | O_EXCL to detect collisions and retry with
            // a different name. Sharing an exit signal here loses wakeups.
            if create && oflag & O_EXCL != 0 {
                self.exclusive_collisions = self.exclusive_collisions.saturating_add(1);
                return Err(EEXIST);
            }
            Rc::clone(existing)
        } else if create {
            let new = Rc::new(RefCell::new(SemaphoreHostObject {
                value: value as i32,
                waiting: HashSet::new(),
                guest_sem: None,
                named: true,
                open_count: 0,
            }));
            self.named_semaphores
                .insert(name.to_owned(), Rc::clone(&new));
            new
        } else {
            return Err(ENOENT);
        };

        let mut host = object.borrow_mut();
        host.open_count += 1;
        if let Some(sem) = host.guest_sem {
            return Ok(sem);
        }
        let sem = allocate();
        host.guest_sem = Some(sem);
        drop(host);
        self.open_semaphores.insert(sem, object);
        Ok(sem)
    }

    // Only the final close releases the guest address. The name and count
    // survive until sem_unlink, which can also precede the final close.
    fn close_named(&mut self, sem: MutPtr<sem_t>) -> Result<bool, i32> {
        let mut host = self.open_semaphores.get(&sem).ok_or(EINVAL)?.borrow_mut();
        if !host.named || host.open_count == 0 {
            return Err(EINVAL);
        }
        host.open_count -= 1;
        if host.open_count != 0 {
            return Ok(false);
        }
        host.guest_sem = None;
        drop(host);
        self.open_semaphores.remove(&sem);
        Ok(true)
    }
}

pub fn sem_open(
    env: &mut Environment,
    name: ConstPtr<u8>,
    oflag: i32,
    _mode: mode_t,
    value: u32,
) -> MutPtr<sem_t> {
    set_errno(env, 0);
    let name = env.mem.cstr_at_utf8(name).unwrap().to_owned();
    let state = &mut env.libc_state.semaphore;
    match state.open_named(&name, oflag, value, || env.mem.alloc_and_write(0)) {
        Ok(sem) => sem,
        Err(err) => {
            if err == EEXIST && state.exclusive_collisions.is_power_of_two() {
                log!(
                    "[DSsem] exclusive name collisions={}",
                    state.exclusive_collisions
                );
            }
            set_errno(env, err);
            SEM_FAILED
        }
    }
}

pub fn sem_post(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.sem_increment(sem);
    0 // success
}

pub fn sem_wait(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    env.sem_decrement(sem, true);
    0 // success
}

fn sem_trywait(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    // TODO: handle errno properly
    set_errno(env, 0);

    if env.sem_decrement(sem, false) {
        0 // success
    } else {
        -1
    }
}

pub fn sem_close(env: &mut Environment, sem: MutPtr<sem_t>) -> i32 {
    set_errno(env, 0);
    match State::get_mut(env).close_named(sem) {
        Ok(last) => {
            if last {
                env.mem.free(sem.cast());
            }
            0
        }
        Err(err) => {
            set_errno(env, err);
            -1
        }
    }
}

pub fn sem_unlink(env: &mut Environment, name: ConstPtr<u8>) -> i32 {
    set_errno(env, 0);
    let name = env.mem.cstr_at_utf8(name).unwrap();
    if env
        .libc_state
        .semaphore
        .named_semaphores
        .remove(name)
        .is_none()
    {
        set_errno(env, ENOENT);
        return -1;
    }
    0
}

/// Shortcut for host code to make an unnamed semaphore. Destroy with
/// host_destroy_semaphore, not sem_destroy
pub fn host_create_semaphore(env: &mut Environment, value: u32) -> MutPtr<sem_t> {
    let sem: MutPtr<sem_t> = env.mem.alloc_and_write(0);
    sem_init(env, sem, 0, value);
    sem
}
pub fn host_destroy_semaphore(env: &mut Environment, sem: MutPtr<sem_t>) {
    sem_destroy(env, sem);
    env.mem.free(sem.cast());
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(sem_init(_, _, _)),
    export_c_func!(sem_destroy(_)),
    export_c_func!(sem_open(_, _, _, _)),
    export_c_func!(sem_post(_)),
    export_c_func!(sem_wait(_)),
    export_c_func!(sem_trywait(_)),
    export_c_func!(sem_close(_)),
    export_c_func!(sem_unlink(_)),
];

#[cfg(test)]
mod named_semaphore_tests {
    use super::*;

    const EXCLUSIVE: i32 = O_CREAT | O_EXCL;

    #[test]
    fn collision_then_retry_keeps_two_independent_signals() {
        let mut state = State::default();
        let a = state
            .open_named("a", EXCLUSIVE, 0, || MutPtr::from_bits(4))
            .unwrap();
        assert_eq!(
            state.open_named("a", EXCLUSIVE, 1, || unreachable!()),
            Err(EEXIST)
        );
        let b = state
            .open_named("b", EXCLUSIVE, 0, || MutPtr::from_bits(8))
            .unwrap();
        state.open_semaphores[&b].borrow_mut().value += 1;
        assert_eq!(state.open_semaphores[&a].borrow().value, 0);
        assert_eq!(state.exclusive_collisions, 1);
        assert_eq!(state.close_named(a), Ok(true));
        assert_eq!(state.close_named(b), Ok(true));
    }

    #[test]
    fn ordinary_opens_share_until_last_close_and_retain_value() {
        let mut state = State::default();
        assert_eq!(state.open_named("a", 0, 0, || unreachable!()), Err(ENOENT));
        let a = state
            .open_named("a", O_CREAT, 3, || MutPtr::from_bits(4))
            .unwrap();
        assert_eq!(state.open_named("a", 0, 0, || unreachable!()), Ok(a));
        assert_eq!(state.open_named("a", O_CREAT, 7, || unreachable!()), Ok(a));
        assert_eq!(state.close_named(a), Ok(false));
        assert_eq!(state.close_named(a), Ok(false));
        assert_eq!(state.open_semaphores[&a].borrow().value, 3);
        assert_eq!(state.close_named(a), Ok(true));
        assert_eq!(state.close_named(a), Err(EINVAL));
        assert_eq!(
            state.open_named("a", EXCLUSIVE, 0, || unreachable!()),
            Err(EEXIST)
        );
        let b = state
            .open_named("a", 0, 0, || MutPtr::from_bits(8))
            .unwrap();
        assert_eq!(state.open_semaphores[&b].borrow().value, 3);
    }

    #[test]
    fn unlinked_live_handle_does_not_alias_recreated_name() {
        let mut state = State::default();
        let a = state
            .open_named("a", EXCLUSIVE, 1, || MutPtr::from_bits(4))
            .unwrap();
        state.named_semaphores.remove("a").unwrap();
        let b = state
            .open_named("a", EXCLUSIVE, 2, || MutPtr::from_bits(8))
            .unwrap();
        assert_eq!(state.open_semaphores[&a].borrow().value, 1);
        assert_eq!(state.close_named(a), Ok(true));
        assert_eq!(state.open_semaphores[&b].borrow().value, 2);
    }
}
