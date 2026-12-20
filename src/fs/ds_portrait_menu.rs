/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Reflow the iPhone chapter carousel and narrow portrait menus before guest startup.

use super::ds_resource_overlay::{read_member, readonly_member};
use super::{EmbeddedFile, FileLocation, FsNode};
use crate::ds_chapter_paging::{self, Page};
use crate::ios_display_policy::PlayOrientation;
use crate::ios_save_editor::checksum;
use sha2::{Digest, Sha256};

const MEMBER: &str = "published/layoutdata/layouts.xml.sb";
const ORIGINAL_SHA: &str = "11a7e8d5f82071a0132baf0675fffcf113d0711c52fb0a45aa8eeddef9a0b0b9";
const DATA: std::ops::Range<usize> = 0x2a18..0x26944;
const CHECKSUM: std::ops::Range<usize> = DATA.start - 4..DATA.start;

// UI_MAIN sublayout vertices are (x, y, anchorX, anchorY), in logical
// points relative to the screen anchors. Draw and hit-testing use the
// same vertices. Keep Play and Options nearest the bottom and place the
// other two above, retaining the stock button sizes and labels.
const MAIN_VERTICES: [(usize, [f32; 8]); 4] = [
    (0x3a18, [-146., -100., 1., 1., -18., -60., 1., 1.]), // BTN_INFO
    (0x3a40, [10., -100., 0., 1., 128., -60., 0., 1.]),   // BTN_EXTRAS
    (0x3a68, [-125., -52., 1., 1., -18., -12., 1., 1.]),  // BTN_OPTIONS
    (0x3ae0, [6., -180., 0., 1., 245., -112., 0., 1.]),   // BANNER
];

// UI_PROFILE displays 154-point art inside each slot. Keep two above
// the third and give the shared frame the width of the actual canvas.
const PROFILE_VERTICES: [(usize, [f32; 8]); 8] = [
    (0x55c0, [-1., -205., 0., 0.5, 1., 185., 1., 0.5]), // BG_LINES
    (0x5610, [-73., -57., 0.5, 1., 84., -15., 0.5, 1.]), // BTN_DELETE
    (0x5638, [-152., -165., 0.5, 0.5, -52., -125., 0.5, 0.5]), // BTN_PROFILE1
    (0x5660, [8., -165., 0.5, 0.5, 108., -125., 0.5, 0.5]), // BTN_PROFILE2
    (0x5688, [-76., 10., 0.5, 0.5, 24., 50., 0.5, 0.5]), // BTN_PROFILE3
    (0x56b0, [29., -49., 0., 1., 104., -13., 0., 1.]),  // BTN_BACK
    (0x56d8, [-90., -49., 1., 1., -15., -13., 1., 1.]), // BTN_OK
    (0x5700, [8., -205., 0., 0.5, -8., 185., 1., 0.5]), // HEADER_MAIN
];

// The chapter carousel is anchored to the top of the canvas. Anchor its frame
// to the same edge so the title stays above the cards on a tall screen.
// Leave the carousel, scroll window, arrow buttons and touch regions intact.
const CHAPTER_FRAME_VERTICES: [(usize, [f32; 8]); 2] = [
    (0x2432c, [8., 50., 0., 0., -8., 250., 1., 0.]), // HEADER_MAIN
    (0x244f8, [-1., 50., 0., 0., 1., 250., 1., 0.]), // BG_LINES
];

// 1.3.34's front-end and pause Options screens each have two layouts.
// Their header and footer already track the screen. The three pages inside
// VSCROLLER use local, 480-point slots. Move only the parent, preserving the
// clip's local origin and the same native coordinates for drawing and touches.
const OPTIONS_PANES: [usize; 4] = [0x1d350, 0x1d454, 0x1dd28, 0x1de2c];

fn options_pane(width: u32, height: u32) -> Option<[f32; 8]> {
    if !(480..=8192).contains(&width) || !(320..=8192).contains(&height)
        || (width, height) == (480, 320)
    {
        return None;
    }
    // Match the header's half-pixel rounding for odd canvas sizes.
    let dx = (width - 480).div_ceil(2) as f32;
    let dy = (height - 320).div_ceil(2) as f32;
    Some([1. + dx, 55. + dy, 0., 0., 481. + dx, 241. + dy, 0., 0.])
}

fn center_options(bytes: &mut [u8], width: u32, height: u32) {
    if let Some(rect) = options_pane(width, height) {
        write_vertices(bytes, &OPTIONS_PANES.map(|offset| (offset, rect)));
    }
}

#[cfg(test)]
mod options_tests {
    use super::*;

    #[test]
    fn original_and_unsupported_canvases_remain_untouched() {
        for (w, h) in [(480, 320), (375, 667), (0, 0), (960, 319), (u32::MAX, 720)] {
            assert_eq!(options_pane(w, h), None);
        }
    }

    #[test]
    fn options_shift_as_one_parent_not_three_independent_pages() {
        for (w, h, x, y) in [
            (747, 320, 134., 0.), (569, 320, 45., 0.), (640, 360, 80., 20.),
            (1138, 320, 329., 0.), (951, 669, 236., 175.),
        ] {
            let r = options_pane(w, h).unwrap();
            assert_eq!((r[0], r[1]), (x + 1., y + 55.));
            assert_eq!((r[4] - r[0], r[5] - r[1]), (480., 186.));
        }
    }

    #[test]
    fn no_edits_to_adjacent_local_clips_or_page_content() {
        let mut bytes = vec![0xa5; DATA.end];
        center_options(&mut bytes, 747, 320);
        for &at in &OPTIONS_PANES {
            assert_eq!(bytes[at..at + 4], 135f32.to_le_bytes());
            bytes[at..at + 32].fill(0xa5);
        }
        assert!(bytes.iter().all(|&x| x == 0xa5));
    }
}

fn write_chapter_page(bytes: &mut [u8], width: u32, page: Page) {
    let left = page.left as f32;
    let right = left + page.stride() as f32;
    let top = page.top as f32;
    let title_left = (left - 52.).max(8.);
    let title_right = (right + 52.).min(width as f32 - 8.);
    // SCROLL_WINDOW is read while Init constructs the input receiver. Draw and
    // OnEvent both use GetWindowRect, so they must see this same rectangle.
    write_vertices(bytes, &[
        (0x2437c, [left, top, 0., 0., right, top + 157., 0., 0.]),
        (0x2432c, [title_left, top - 38., 0., 0., title_right, top + 184., 0., 0.]),
        (0x244f8, [-1., top - 85., 0., 0., 1., top + 237., 1., 0.]),
        (0x245e8, [17., top + 38., 0., 0., 52., top + 63., 0., 0.]),
        (0x24610, [-52., top + 38., 1., 0., -17., top + 63., 1., 0.]),
    ]);
}

fn write_vertices(bytes: &mut [u8], replacements: &[(usize, [f32; 8])]) {
    for (offset, vertices) in replacements {
        for (index, coordinate) in vertices.iter().enumerate() {
            let at = offset + index * 4;
            bytes[at..at + 4].copy_from_slice(&coordinate.to_le_bytes());
        }
    }
}

pub(crate) fn prime(env: &mut crate::Environment) {
    if env.bundle.bundle_identifier() != "com.ea.deadspace.bv" {
        return;
    }
    let Some(render) = crate::ios_display::render_source() else {
        return;
    };
    // At 488 points the original left and right buttons have an 8-point gap.
    // The two-column layout itself needs at least 282 points for that gap.
    let (width, height) = render.window_points;
    let narrow = (282..488).contains(&width)
        && crate::ios_display::source_geometry().and_then(|source| source.play_orientation())
            == Some(PlayOrientation::Portrait);
    let page = ds_chapter_paging::verified_page(env, render.window_points);
    if !narrow && page.is_none() {
        return;
    }
    // Wait for both the executable and the layout to be available so a
    // different game revision can never get just one half of the paging fix.
    let Some((FsNode::Directory { children, .. }, name)) =
        env.fs.lookup_parent_node(env.bundle.bundle_path()) else { return };
    let Some(bundle) = children.get_mut(&name) else { return };
    let Some(location) = readonly_member(bundle, MEMBER) else {
        return;
    };
    let Ok(mut bytes) = read_member(location) else {
        return;
    };
    if format!("{:x}", Sha256::digest(&bytes)) != ORIGINAL_SHA {
        log!("[DSportrait-menu] unsupported layout fingerprint; preserving the original");
        return;
    }
    let tall_enough = height >= 480;
    let profiles = narrow && (320..474).contains(&width) && tall_enough;
    if narrow {
        write_vertices(&mut bytes, &MAIN_VERTICES);
    }
    if profiles {
        write_vertices(&mut bytes, &PROFILE_VERTICES);
    }
    if let Some(page) = page {
        write_chapter_page(&mut bytes, width, page);
        center_options(&mut bytes, width, height);
    } else if narrow && tall_enough {
        write_vertices(&mut bytes, &CHAPTER_FRAME_VERTICES);
    }
    let data_checksum = checksum(&bytes[DATA]);
    bytes[CHECKSUM].copy_from_slice(&data_checksum.to_le_bytes());
    *location = FileLocation::EmbeddedFile(EmbeddedFile::Owned(bytes.into()));
    if let Some(page) = page {
        ds_chapter_paging::arm(env, page);
    }
    if narrow {
        log!("[DSportrait-menu] reflowed main menu points={width}x{height} stacked_profiles={profiles} chapter_frame={tall_enough}");
    }
}
