/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
//! Align the original chapter carousel's clip, hit area and page step.
//! The Play canvas is fixed for the lifetime of the guest, including on Duo.

const SLOT: u32 = 154; // UI_CHAPTER_MAIN / BTN_REGION in the verified phone layout.
                       // The arrow artwork ends at 52pt, but its button extends to 62pt.
                       // Allow for the panel's -1pt origin and a gap before the first card.
const MARGIN: u32 = 64;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Page {
    pub(crate) columns: u32,
    pub(crate) left: u32,
    pub(crate) top: u32,
}

impl Page {
    pub(crate) fn for_canvas(width: u32, height: u32) -> Option<Self> {
        if !(SLOT + 2 * MARGIN..=8192).contains(&width) || !(320..=8192).contains(&height) {
            return None;
        }
        let columns = ((width - 2 * MARGIN) / SLOT).min(17);
        let left = (width - columns * SLOT) / 2;
        // Match the iPhone vertical reference. Keep the tall portrait menu near the top.
        let top = if height > width {
            84
        } else {
            84 + (height - 320) / 2
        };
        Some(Self { columns, left, top })
    }

    pub(crate) fn stride(self) -> u32 {
        self.columns * SLOT
    }

    fn native_paging(self, count: u32, original: [u32; 3]) -> Option<[u32; 3]> {
        if !(1..=64).contains(&count) || original != [2 * SLOT, 0, count.div_ceil(2)] {
            return None;
        }
        Some([self.stride(), 0, count.div_ceil(self.columns)])
    }
}

#[cfg(target_os = "ios")]
mod ios {
    use super::*;
    use crate::cpu::Cpu;
    use crate::ds_chapter_overlay::{patch, word};
    use crate::mem::ConstVoidPtr;
    use crate::Environment;
    use sha2::{Digest, Sha256};

    const ENTRY: u32 = 0x001e_40c8;
    const SITE: u32 = 0x001e_48e4;
    const SYMBOL: &str = "__ZN19ChapterSelectWindow4InitEffff";
    const SHA: &str = "a59b20f69580d17279f850d02a999b7a00007f14917c7392725d561bf93ca210";

    pub(crate) fn verified_page(env: &Environment, points: (u32, u32)) -> Option<Page> {
        let page = Page::for_canvas(points.0, points.1)?;
        if env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
            || env.bundle.bundle_version() != "1.3.34"
            || env.bins[0].exported_symbols.get(SYMBOL).copied() != Some(ENTRY)
            || word(env, SITE) != Some(0xf220_0110)
            || !env
                .mem
                .get_bytes_fallible(ConstVoidPtr::from_bits(ENTRY), 0x954)
                .is_some_and(|b| format!("{:x}", Sha256::digest(b)) == SHA)
        {
            return None;
        }
        Some(page)
    }

    pub(crate) fn arm(env: &mut Environment, page: Page) {
        env.framework_state.opengles.ds_chapter_page = Some(page);
        patch(env, SITE, 0xe120_0070);
        log!(
            "[DSchapter-page] armed columns={} left={} top={} stride={}",
            page.columns,
            page.left,
            page.top,
            page.stride()
        );
    }

    fn adjust(env: &mut Environment, page: Page, window: u32, count: u32) -> Option<u32> {
        // r10 = ChapterSelectWindow, r4 = number of entries, including interludes.
        // Check the live panel and exact vector length before touching page fields.
        if window & 3 != 0 || word(env, window)? != 0x00a8_49c8 {
            return None;
        }
        let panel = word(env, window.checked_add(0x70)?)?;
        if word(env, panel)? != 0x00a8_46a8 {
            return None;
        }
        let begin = word(env, panel.checked_add(0x60)?)?;
        let end = word(env, panel.checked_add(0x64)?)?;
        if end.checked_sub(begin)? != count.checked_mul(8)? {
            return None;
        }
        let original = [
            word(env, window.checked_add(0xa4)?)?,
            word(env, window.checked_add(0xa8)?)?,
            word(env, window.checked_add(0xac)?)?,
        ];
        let [stride, _, pages] = page.native_paging(count, original)?;
        let fields = env
            .mem
            .get_bytes_fallible_mut(ConstVoidPtr::from_bits(window + 0xa4), 12)?;
        fields[..4].copy_from_slice(&stride.to_le_bytes());
        fields[8..].copy_from_slice(&pages.to_le_bytes());
        Some(pages)
    }

    pub(crate) fn handle_breakpoint(env: &mut Environment) -> bool {
        let Some(page) = env.framework_state.opengles.ds_chapter_page else {
            return false;
        };
        let regs = env.cpu.regs();
        if regs[Cpu::PC] != SITE {
            return false;
        }
        let (window, count) = (regs[10], regs[4]);
        // VORR d0,d0,d0 is an identity. Preserve all registers and the flags
        // from CMP r8,#0, still live at the conditional branch at SITE+4.
        env.cpu.regs_mut()[Cpu::PC] = SITE + 4;
        if let Some(pages) = adjust(env, page, window, count) {
            log!(
                "[DSchapter-page] items={count} columns={} stride={} pages={pages}",
                page.columns,
                page.stride()
            );
        } else {
            let fields = [0xa4, 0xa8, 0xac]
                .map(|offset| window.checked_add(offset).and_then(|addr| word(env, addr)));
            log!("[DSchapter-page] unexpected live window {window:#x} count={count} stride/index/pages={fields:?}, original paging retained");
        }
        true
    }
}

#[cfg(target_os = "ios")]
pub(crate) use ios::{arm, handle_breakpoint, verified_page};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_cards_and_the_native_page_step_use_the_same_width() {
        for (width, height, n) in [
            (320, 480, 1),
            (375, 667, 1),
            (480, 320, 2),
            (568, 320, 2),
            (667, 375, 3),
            (678, 466, 3),
            (747, 320, 4),
            (951, 669, 5),
        ] {
            let plan = Page::for_canvas(width, height).unwrap();
            assert_eq!(plan.columns, n);
            assert!(plan.left >= MARGIN && plan.top + 157 < height - 35);
            assert!((width - 2 * plan.left - plan.stride()) <= 1);
            let [step, index, pages] = plan.native_paging(17, [308, 0, 9]).unwrap();
            assert_eq!((step, index), (n * SLOT, 0));
            let visits: Vec<_> = (0..pages)
                .flat_map(|page| {
                    let first = page * step / SLOT;
                    first..(first + n).min(17)
                })
                .collect();
            assert_eq!(visits, (0..17).collect::<Vec<_>>());
        }
    }

    #[test]
    fn preserve_arrow_hit_regions_even_at_column_thresholds() {
        for width in 282..=3000 {
            let plan = Page::for_canvas(width, 375).unwrap();
            assert!(plan.left - 1 > 62);
            assert!(plan.left + plan.stride() < width - 62);
            assert!(plan.columns == 17 || width < 2 * MARGIN + plan.stride() + SLOT);
        }
    }

    #[test]
    fn preserve_unknown_or_already_scrolled_windows() {
        assert!(Page::for_canvas(240, 480).is_none());
        let plan = Page::for_canvas(667, 375).unwrap();
        for original in [[300, 0, 9], [308, 1, 9], [308, 0, 8]] {
            assert_eq!(plan.native_paging(17, original), None);
        }
        assert_eq!(plan.native_paging(0, [308, 0, 0]), None);
        assert_eq!(plan.native_paging(6, [308, 0, 3]), Some([462, 0, 2]));
    }
}
