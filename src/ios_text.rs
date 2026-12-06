/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Display the verified native subtitle, objective and chapter events in UIKit.
use crate::{ds_chapter_overlay, ds_objective_overlay, ds_subtitle_overlay};
use serde_json::Value;
use std::{cell::RefCell, ffi::{c_char, CString}, sync::OnceLock};

const SUBTITLE: u32 = 1;
const CHAPTER: u32 = 2;
const OBJECTIVE: u32 = 4;

extern "C" {
    fn touchhle_ios_text_preferences() -> u32;
    fn touchhle_ios_text_is_chinese() -> bool;
    fn touchhle_ios_text_present(
        window: *mut sdl2_sys::SDL_Window,
        subtitle: *const c_char,
        chapter: *const c_char,
        objective: *const c_char,
        style_json: *const c_char,
        stretch: bool,
        revision: u64,
    ) -> bool;
}

struct TextCatalog {
    numbered: Vec<String>,
    chapters: [String; 12],
}

impl TextCatalog {
    fn read(chinese: bool) -> Option<Self> {
        let data: Value = serde_json::from_str(include_str!("ds_overlay_texts.json")).ok()?;
        let records = data["entries"].as_array()?;
        let ids: Vec<_> = include_str!("ds_subtitle_ids.txt").lines().collect();
        if ids.len() != records.len() {
            return None;
        }
        let mut numbered = Vec::with_capacity(records.len());
        let preferred = if chinese { "text" } else { "english" };
        for (record, id) in records.iter().zip(&ids) {
            if record["id"].as_str()? != *id {
                return None;
            }
            let text = record[preferred].as_str()?.trim();
            if text.is_empty() || text.contains('\0') {
                return None;
            }
            numbered.push(text.to_owned());
        }
        let mut chapters = std::array::from_fn(|_| String::new());
        for (index, chapter) in chapters.iter_mut().enumerate() {
            let number = format!("CHAPTER_{:02}", index + 1);
            let title = format!("{number}_GAME_TITLE");
            let number_index = ids.iter().position(|id| *id == number)?;
            let title_index = ids.iter().position(|id| *id == title)?;
            *chapter = format!("{}\n{}", numbered[number_index], numbered[title_index]);
        }
        Some(Self { numbered, chapters })
    }

    fn get(&self, layer: usize, snapshot: u64) -> Option<&str> {
        let low = snapshot as u32;
        let number = match layer {
            0 => low,
            1 => low & 0xff,
            _ => low & 0xffff,
        };
        let index = number.checked_sub(1)? as usize;
        let text = if layer == 1 {
            self.chapters.get(index)
        } else {
            self.numbered.get(index)
        }?;
        Some(text)
    }
}

struct LaunchText {
    flags: u32,
    catalog: TextCatalog,
    stretch: bool,
}

static TEXT: OnceLock<LaunchText> = OnceLock::new();

#[derive(Default)]
struct Visible {
    snapshots: [u64; 3],
    labels: [Option<CString>; 3],
    was_ready: bool,
    revision: u64,
}

thread_local! {
    static VISIBLE: RefCell<Visible> = RefCell::default();
}

/// Called on the native app thread immediately before loading the guest.
pub fn configure() {
    let flags = unsafe { touchhle_ios_text_preferences() } & (SUBTITLE | CHAPTER | OBJECTIVE);
    if flags == 0 {
        return;
    }
    let Some(catalog) = TextCatalog::read(unsafe { touchhle_ios_text_is_chinese() }) else {
        eprintln!("[IOSHost] HD text table validation failed; keeping the original text");
        return;
    };
    for (bit, key) in [
        (SUBTITLE, "TOUCHHLE_DS_SUBTITLE_OVERLAY"),
        (CHAPTER, "TOUCHHLE_DS_CHAPTER_OVERLAY"),
        (OBJECTIVE, "TOUCHHLE_DS_OBJECTIVE_OVERLAY"),
    ] {
        if flags & bit != 0 {
            std::env::set_var(key, "1");
        }
    }
    let stretch = std::env::var("TOUCHHLE_DS_VIEWPORT_STRETCH").as_deref() == Ok("1");
    let _ = TEXT.set(LaunchText { flags, catalog, stretch });
}

pub(crate) fn present(window: *mut sdl2_sys::SDL_Window) {
    let Some(settings) = TEXT.get() else { return; };
    VISIBLE.with_borrow_mut(|visible| {
        let snapshots = [
            ds_subtitle_overlay::ios_snapshot(),
            ds_chapter_overlay::ios_snapshot(),
            ds_objective_overlay::ios_snapshot(),
        ];
        for (layer, snapshot) in snapshots.into_iter().enumerate() {
            if visible.snapshots[layer] != snapshot {
                visible.labels[layer] = settings.catalog.get(layer, snapshot)
                    .and_then(|text| CString::new(text).ok());
                visible.snapshots[layer] = snapshot;
                visible.revision = visible.revision.wrapping_add(1);
            }
        }
        let ptr = |index: usize| visible.labels[index].as_ref().map_or(std::ptr::null(), |s| s.as_ptr());
        let style = concat!(include_str!("ds_overlay_default.json"), "\0");
        let ready = unsafe {
            touchhle_ios_text_present(
                window, ptr(0), ptr(1), ptr(2), style.as_ptr().cast(),
                settings.stretch, visible.revision,
            )
        };
        if ready != visible.was_ready {
            ds_subtitle_overlay::ios_set_ready(ready && settings.flags & SUBTITLE != 0);
            ds_chapter_overlay::ios_set_ready(ready && settings.flags & CHAPTER != 0);
            ds_objective_overlay::ios_set_ready(ready && settings.flags & OBJECTIVE != 0);
            visible.was_ready = ready;
            eprintln!("[IOSHost] UIKit HD text attached: {ready}");
        }
    });
}
