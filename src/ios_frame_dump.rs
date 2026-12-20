// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Explicit, bounded diagnostic of composed game pixels before swap.
//! Native overlays and system chrome are outside this framebuffer. Readback
//! and writes are synchronous: the recording is never a throughput sample.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use sdl2_sys::SDL_Window;
    extern "C" {
        fn touchhle_ios_frame_dump_enabled() -> bool;
        fn touchhle_ios_frame_dump_button(
            window: *mut SDL_Window,
            request: extern "C" fn(),
            left: i32,
        );
        fn touchhle_ios_frame_dump_read(
            window: *mut SDL_Window,
            x: u32,
            y: u32,
            w: u32,
            h: u32,
            pixels: *mut u8,
            len: usize,
        ) -> i32;
    }

    pub(crate) fn configure(documents: &Path) {
        if documents.is_absolute() && unsafe { touchhle_ios_frame_dump_enabled() } {
            let _ = ROOT.set(documents.join("FrameDumps"));
            eprintln!("[DSframeDump] tap Capture 32 in game to save under Documents/FrameDumps; exclude capture from timing");
        }
    }

    extern "C" fn trigger() {
        request();
    }

    pub(crate) fn button(window: *mut SDL_Window) {
        if ROOT.get().is_some() {
            unsafe { touchhle_ios_frame_dump_button(window, trigger, remaining()) };
        }
    }

    pub(crate) fn before_swap(window: *mut SDL_Window, frame: u64, view: View) {
        let (x, y, w, h) = view;
        present(frame, view, |pixels| {
            let rc = unsafe {
                touchhle_ios_frame_dump_read(window, x, y, w, h, pixels.as_mut_ptr(), pixels.len())
            };
            if rc == 0 {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "iOS framebuffer read failed ({rc})"
                )))
            }
        });
    }
}
#[cfg(target_os = "ios")]
pub(crate) use ios::{before_swap, button, configure};

static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub(crate) const FRAMES: i32 = 32;
const MAX_FRAME: usize = 32 * 1024 * 1024;
const BUDGET: usize = 1024 * 1024 * 1024;
const HEADER: usize = 54;
const ROW_ALLOWANCE: usize = 512;
type View = (u32, u32, u32, u32);

// The UI never takes the recorder lock or performs a readback.
static LEFT: AtomicI32 = AtomicI32::new(0);
static ACTIVE: Mutex<Option<Session>> = Mutex::new(None);

pub(crate) fn request() -> i32 {
    if ROOT.get().is_none() {
        return -1;
    }
    // A second tap while pending must not extend the capture.
    match LEFT.compare_exchange(0, FRAMES, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => FRAMES,
        Err(n) => n,
    }
}

pub(crate) fn remaining() -> i32 {
    LEFT.load(Ordering::Acquire)
}

#[derive(Default)]
struct Session {
    used: usize,
    sequence: u32,
    last: Option<u64>,
    burst: Option<Burst>,
}
struct Burst {
    path: PathBuf,
    manifest: File,
    begin: Instant,
    last: Option<u64>,
    buffer: Vec<u8>,
    count: i32,
}

fn bytes(w: u32, h: u32) -> io::Result<usize> {
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|n| (1..=MAX_FRAME).contains(n))
        .ok_or_else(|| io::Error::other("invalid viewport or frame exceeds 32 MiB"))
}

fn dimensions_fit(used: usize, size: usize, left: i32) -> bool {
    size.checked_add(HEADER + ROW_ALLOWANCE)
        .and_then(|n| n.checked_mul(left as usize))
        .and_then(|n| used.checked_add(n))
        .is_some_and(|total| total <= BUDGET)
}

fn bmp(file: &mut impl Write, w: u32, h: u32, rgba: &mut [u8]) -> io::Result<()> {
    // Both GL and positive-height BMP use bottom-up scan lines.
    let mut header = [0u8; HEADER];
    header[..2].copy_from_slice(b"BM");
    for (offset, value) in [
        (2, (HEADER + rgba.len()) as u32),
        (10, HEADER as u32),
        (14, 40),
        (18, w),
        (22, h),
        (34, rgba.len() as u32),
    ] {
        header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    header[26] = 1;
    header[28] = 32;
    for p in rgba.chunks_exact_mut(4) {
        p.swap(0, 2);
        p[3] = 255;
    }
    file.write_all(&header)?;
    file.write_all(rgba)
}

impl Session {
    fn tick(
        &mut self,
        base: &Path,
        frame: u64,
        view: View,
        now: Instant,
        read: impl FnOnce(&mut [u8]) -> io::Result<()>,
    ) -> io::Result<i32> {
        let left = self.burst.as_ref().map_or(FRAMES, |b| FRAMES - b.count);
        if frame == 0 || self.last.is_some_and(|old| frame <= old) {
            return Ok(left);
        }
        let (x, y, w, h) = view;
        let size = bytes(w, h)?;
        if !dimensions_fit(self.used, size, left) {
            return Err(io::Error::other("session capture budget exceeded"));
        }
        if self.burst.is_none() {
            let epoch = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            self.sequence += 1;
            let path = base.join(format!("burst-{epoch}-{}", self.sequence));
            fs::create_dir_all(base)?;
            fs::create_dir(&path)?;
            let mut manifest = File::create_new(path.join("frames.csv"))?;
            writeln!(
                manifest,
                "frame,elapsed_ns,x,y,width,height,gap,read_ns,write_ns,image"
            )?;
            self.burst = Some(Burst {
                path,
                manifest,
                begin: now,
                last: None,
                buffer: Vec::new(),
                count: 0,
            });
        }
        let b = self.burst.as_mut().unwrap();
        // Never retain a full sequence in RAM. Allocate an exact new backing
        // buffer on resize to avoid growth past the per-frame ceiling.
        if b.buffer.len() != size {
            b.buffer = Vec::new();
            b.buffer.try_reserve_exact(size).map_err(io::Error::other)?;
            b.buffer.resize(size, 0);
        } else {
            b.buffer.fill(0);
        }
        let before = Instant::now();
        read(&mut b.buffer)?;
        let after = Instant::now();
        let name = format!("frame-{frame:010}.bmp");
        let mut file = File::create_new(b.path.join(&name))?;
        bmp(&mut file, w, h, &mut b.buffer)?;
        file.flush()?;
        let write_ns = after.elapsed().as_nanos();
        let gap = b.last.map_or(0, |prev| frame as i128 - prev as i128 - 1);
        writeln!(
            b.manifest,
            "{frame},{},{x},{y},{w},{h},{gap},{},{write_ns},{name}",
            now.saturating_duration_since(b.begin).as_nanos(),
            after.duration_since(before).as_nanos()
        )?;
        self.used += size + HEADER + ROW_ALLOWANCE;
        self.last = Some(frame);
        b.last = Some(frame);
        b.count += 1;
        if b.count == FRAMES {
            b.manifest.flush()?;
            self.burst = None;
        }
        Ok(left - 1)
    }
}

#[inline]
pub(crate) fn present(frame: u64, view: View, read: impl FnOnce(&mut [u8]) -> io::Result<()>) {
    if remaining() <= 0 {
        return;
    }
    capture(frame, view, read);
}

#[cold]
fn capture(frame: u64, view: View, read: impl FnOnce(&mut [u8]) -> io::Result<()>) {
    let Ok(mut state) = ACTIVE.lock() else {
        LEFT.store(-1, Ordering::Release);
        return;
    };
    if remaining() <= 0 {
        return;
    }
    let session = state.get_or_insert_with(Session::default);
    let result = ROOT
        .get()
        .ok_or_else(|| io::Error::other("frame dumps disabled"))
        .and_then(|dir| session.tick(dir, frame, view, Instant::now(), read));
    let n = result.unwrap_or_else(|err| {
        session.burst = None;
        eprintln!("[DSframeDump] stopped for this run: {err}");
        -1
    });
    LEFT.store(n, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scratch(test: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "ds-frames-{test}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }
    fn remove_scratch(root: &Path) {
        let dir = root.canonicalize().unwrap();
        assert_eq!(
            dir.parent().unwrap(),
            std::env::temp_dir().canonicalize().unwrap()
        );
        assert!(dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("ds-frames-"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bounded_one_frame_buffer_with_exact_timestamps_and_gaps() {
        let root = scratch("sequence");
        let mut s = Session::default();
        let now = Instant::now();
        let view = (7, 2, 3, 2);
        assert_eq!(
            s.tick(&root, 0, view, now, |_| panic!("zero frame"))
                .unwrap(),
            32
        );
        let mut path = PathBuf::new();
        for i in 0..32u32 {
            let time = now + Duration::from_millis(i as u64);
            let frame = 100 + u64::from(i) + u64::from(i >= 8);
            let width = if i < 17 { 3 } else { 4 };
            let n = s
                .tick(&root, frame, (7, 2, width, 2), time, |buf| {
                    assert_eq!(buf.len(), width as usize * 8);
                    buf[0..4].copy_from_slice(&[1, 2, 3, 4]);
                    Ok(())
                })
                .unwrap();
            assert_eq!(n, 31 - i as i32);
            if i == 0 {
                path = s.burst.as_ref().unwrap().path.clone();
            }
            assert_eq!(
                s.tick(&root, frame, view, time, |_| panic!("duplicate"))
                    .unwrap(),
                if n == 0 { 32 } else { n }
            );
        }
        assert!(s.burst.is_none());
        let csv = fs::read_to_string(path.join("frames.csv")).unwrap();
        let rows: Vec<_> = csv.lines().collect();
        assert_eq!(rows.len(), 33);
        assert!(rows[9].starts_with("109,8000000,7,2,3,2,1,"));
        assert!(rows[32].starts_with("132,31000000,7,2,4,2,0,"));
        let first = fs::read(path.join("frame-0000000100.bmp")).unwrap();
        assert_eq!(first.len(), 54 + 3 * 2 * 4);
        assert_eq!(&first[..2], b"BM");
        assert_eq!(&first[54..58], &[3, 2, 1, 255]);
        for row in &rows[1..] {
            assert!(path.join(row.rsplit(',').next().unwrap()).is_file());
        }
        let next = s.tick(&root, 133, view, now, |_| Ok(())).unwrap();
        assert_eq!(next, 31);
        assert_ne!(s.burst.as_ref().unwrap().path, path);
        drop(s);
        remove_scratch(&root);
    }
    #[test]
    fn refuses_bad_sizes_and_exhaustion_before_readback() {
        let root = scratch("budget");
        let mut s = Session {
            used: BUDGET - 1024,
            ..Default::default()
        };
        for (w, h) in [(0, 7), (8, 0), (u32::MAX, u32::MAX), (8192, 4096), (1, 1)] {
            assert!(s
                .tick(&root, 1, (0, 0, w, h), Instant::now(), |_| panic!(
                    "over budget"
                ))
                .is_err());
        }
        assert!(!root.exists());
        assert!(dimensions_fit(0, bytes(2853, 2007).unwrap(), FRAMES));
    }
    #[test]
    fn collision_leaves_original_untouched() {
        let root = scratch("collision");
        let mut s = Session::default();
        let now = Instant::now();
        s.tick(&root, 1, (0, 0, 1, 1), now, |_| Ok(())).unwrap();
        let path = s.burst.as_ref().unwrap().path.join("frame-0000000002.bmp");
        fs::write(&path, b"original").unwrap();
        assert!(s.tick(&root, 2, (0, 0, 1, 1), now, |_| Ok(())).is_err());
        assert_eq!(fs::read(path).unwrap(), b"original");
        drop(s);
        remove_scratch(&root);
    }

    #[test]
    fn repeated_and_older_layers_do_not_advance_the_burst() {
        let root = scratch("out-of-order");
        let mut s = Session::default();
        let now = Instant::now();
        let view = (0, 0, 1, 1);
        assert_eq!(s.tick(&root, 7, view, now, |_| Ok(())).unwrap(), 31);
        for old in [7, 0, 3, 6] {
            assert_eq!(
                s.tick(&root, old, view, now, |_| panic!("stale")).unwrap(),
                31
            );
        }
        assert_eq!(s.tick(&root, 9, view, now, |_| Ok(())).unwrap(), 30);
        drop(s);
        remove_scratch(&root);
    }

    #[test]
    fn rejected_read_never_writes_an_image_or_advances_the_counter() {
        let root = scratch("failed-read");
        let mut s = Session::default();
        let failure = s.tick(&root, 1, (0, 0, 2, 1), Instant::now(), |_| {
            Err(io::Error::other("wrong framebuffer"))
        });
        assert!(failure.is_err());
        let burst = s.burst.as_ref().unwrap();
        assert_eq!(fs::read_dir(&burst.path).unwrap().count(), 1);
        assert_eq!(burst.count, 0);
        assert_eq!(s.last, None);
        drop(s);
        remove_scratch(&root);
    }
}
