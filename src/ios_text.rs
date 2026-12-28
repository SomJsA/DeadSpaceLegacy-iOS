/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Display the verified native subtitle, objective and chapter events in UIKit.
use crate::{ds_chapter_overlay, ds_objective_overlay, ds_subtitle_overlay};
use serde_json::Value;
use std::{
    cell::RefCell,
    ffi::{c_char, CString},
    sync::OnceLock,
};

const SUBTITLE: u32 = 1;
const CHAPTER: u32 = 2;
const OBJECTIVE: u32 = 4;

extern "C" {
    fn touchhle_ios_text_preferences() -> u32;
    fn touchhle_ios_hd_language() -> u32;
    fn touchhle_ios_text_present(
        window: *mut sdl2_sys::SDL_Window,
        subtitle: *const c_char,
        chapter: *const c_char,
        objective: *const c_char,
        style_json: *const c_char,
        viewport: *const u32,
        width: u32,
        height: u32,
        revision: u64,
        native_rows: u32,
        opacity: f32,
    ) -> bool;
}

#[path = "ios_language.rs"]
mod language;

// Freeze the same choice for the native locale, existing settings.sb and
// the HD catalog when Play starts, even when the HD overlay is disabled.
static PLAY_LANGUAGE: OnceLock<(&'static str, &'static str)> = OnceLock::new();

fn selected_language() -> (&'static str, &'static str) {
    *PLAY_LANGUAGE.get_or_init(|| language::language(unsafe { touchhle_ios_hd_language() }))
}

pub(crate) fn play_bank() -> Option<&'static str> {
    PLAY_LANGUAGE.get().map(|language| language.0)
}

pub fn preferred_languages_argument() -> String {
    format!("--preferred-languages={}", selected_language().1)
}

struct TextCatalog {
    numbered: Vec<String>,
    chapters: [String; 12],
    objective_label: String,
}

impl TextCatalog {
    fn read(bank: &str) -> Option<Self> {
        let data: Value = serde_json::from_str(include_str!("ds_overlay_texts.json")).ok()?;
        let native: Value =
            serde_json::from_str(include_str!("ds_overlay_native_languages.json")).ok()?;
        let chinese = bank == "CHS_CN";
        let localized = &native["languages"][bank];
        let records = data["entries"].as_array()?;
        let ids: Vec<_> = include_str!("ds_subtitle_ids.txt").lines().collect();
        if ids.len() != records.len() {
            return None;
        }
        let mut numbered = Vec::with_capacity(records.len());
        for (record, id) in records.iter().zip(&ids) {
            if record["id"].as_str()? != *id {
                return None;
            }
            let english = record["english"].as_str()?;
            let text = if chinese {
                record["text"].as_str()?
            } else {
                localized[*id]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .unwrap_or(english)
            }
            .trim();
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
            if chinese {
                let english = records[title_index]["english"].as_str()?.trim();
                if !english.is_empty() {
                    chapter.push('\n');
                    chapter.push_str(english);
                }
            }
        }
        let objective_label = if chinese {
            "目标："
        } else {
            localized["CURRENT_OBJECTIVE"]
                .as_str()
                .unwrap_or("Current Objective:")
        }
        .to_owned();
        Some(Self {
            numbered,
            chapters,
            objective_label,
        })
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
    let (bank, locale) = selected_language();
    eprintln!("[IOSHost] game language={bank} preferred={locale} text_layers={flags}");
    if flags == 0 {
        return;
    }
    let Some(catalog) = TextCatalog::read(bank) else {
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
    let _ = TEXT.set(LaunchText { flags, catalog });
}

pub(crate) fn present(
    window: *mut sdl2_sys::SDL_Window,
    geometry: impl FnOnce() -> ((u32, u32, u32, u32), (u32, u32)),
) {
    let Some(settings) = TEXT.get() else {
        return;
    };
    let ((x, y, w, h), (width, height)) = geometry();
    let viewport = [x, y, w, h];
    let classic = crate::ds_native_dialogue::classic_requested();
    let caption = crate::ds_native_dialogue::caption_for_present();
    VISIBLE.with_borrow_mut(|visible| {
        let snapshots = [
            ds_subtitle_overlay::ios_snapshot(),
            ds_chapter_overlay::ios_snapshot(),
            ds_objective_overlay::ios_snapshot(),
        ];
        for (layer, snapshot) in snapshots.into_iter().enumerate() {
            if layer == 0 && classic {
                // The frame just drawn is authoritative. Do not replay the
                // catalog if the guest hides/pauses a subtitle mid-segment.
                let next = caption.as_ref().and_then(|s| CString::new(s.lines.join("\n")).ok());
                if next != visible.labels[0] {
                    visible.labels[0] = next;
                    visible.revision = visible.revision.wrapping_add(1);
                }
                continue;
            }
            if visible.snapshots[layer] != snapshot {
                visible.labels[layer] = settings.catalog.get(layer, snapshot).and_then(|text| {
                    if layer == 2 {
                        CString::new(format!("{}\n{}", settings.catalog.objective_label, text)).ok()
                    } else {
                        CString::new(text).ok()
                    }
                });
                visible.snapshots[layer] = snapshot;
                visible.revision = visible.revision.wrapping_add(1);
            }
        }
        let ptr = |index: usize| {
            visible.labels[index]
                .as_ref()
                .map_or(std::ptr::null(), |s| s.as_ptr())
        };
        let style = concat!(include_str!("ds_overlay_default.json"), "\0");
        let ready = unsafe {
            touchhle_ios_text_present(
                window,
                ptr(0),
                ptr(1),
                ptr(2),
                style.as_ptr().cast(),
                viewport.as_ptr(),
                width,
                height,
                visible.revision,
                caption.as_ref().map_or(0, |s| s.lines.len() as u32),
                caption.as_ref().map_or(1.0, |s| s.opacity),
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
