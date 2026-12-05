/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */

//! Analyze the exact 1.3.34 GLES2 linear fog call used by PC R5.1.

#[path = "../../gles/ds_opening_fog.rs"]
mod transition;

use crate::{cpu::Cpu, mem::ConstVoidPtr, window::DeviceFamily, Environment};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::HashMap, rc::Rc, sync::atomic::Ordering};
use transition::OpeningFog;

const RETURN_PC: u32 = 0x0056_8af4;
#[cfg(feature = "cpu-aot-strict")]
pub(super) const EXECUTABLE_SHA256: [u8; 32] = [
    0x47, 0x32, 0xdb, 0x25, 0x74, 0x30, 0x0a, 0x54, 0x07, 0xb7, 0x83, 0xc7, 0x2e, 0x0c, 0xaa, 0x60,
    0x02, 0xe9, 0x61, 0x44, 0x13, 0x79, 0xcb, 0xb8, 0x6e, 0xf5, 0x78, 0x0f, 0xa0, 0x6d, 0x36, 0xf0,
];

// Same symbol addresses and byte ranges as the iPhone guards in PC R5.1.
const GUARDS: &[(&str, u32, u32, &str)] = &[
    (
        "__ZN3m3g17ShaderRendererAPI25BindFixedFunctionUniformsEPNS_13ShaderBindingERKN2im4gles17ShaderDescriptionERKNS4_16ShaderParametersE",
        0x568a00, 340, "94dbf32873b9253a73ca7dcee59f1d6b8ca8cf004ed327ed731487eb9a6d9b24",
    ),
    (
        "__ZN3m3g17ShaderRendererAPI6SetFogEPKNS_3FogE",
        0x567c58, 156, "74f7e4ffa3d518d4c60df64f23c78cf8bf6b853e597e82b8a99fe00214d6d886",
    ),
    (
        "__ZN3m3g17ShaderRendererAPI13SetProjectionERKN10Vectormath3Aos7Matrix4E",
        0x5675e0, 140, "25c2cdba1f367c9d35d3d2886fa9e3ee82dcc11c7459b259cd99ab6d4478b553",
    ),
    ("__ZNK3m3g3Fog14GetFarDistanceEv", 0x509de4, 8,
     "a6857e4a4726555222ec3dd39dd62b12a175e99c3b9ca62c326f55842f3fb966"),
    ("__ZNK3m3g3Fog15GetNearDistanceEv", 0x509e10, 8,
     "c5bd4fdc6db8744b456f25d436159584f99ed90c62ea2ec69e7c87cb41db8a17"),
    ("__ZNK3m3g3Fog7GetModeEv", 0x509e08, 8,
     "d040e1e5a3964670b7c019ded7013888ccffabfb024782c77271cbb80aafe937"),
    ("__ZNK3m3g3Fog8GetColorEv", 0x509db8, 8,
     "0351c869d4f0a02e9e720bc24d05eb8e138dd1aae901f2808f4fa81b1cab75c6"),
    ("__ZN2im4gles9Uniform2fEiff", 0x465bec, 4,
     "3367e0a2b459a2e58d1b9e9cfb7b00ce5a7d9f912c6a72c1613333074be9fff1"),
];

#[derive(Clone, Copy)]
struct Mode {
    fix: bool,
    trace: bool,
}

#[derive(Default)]
pub(super) struct State(Option<Mode>);

pub(crate) fn prime(env: &mut Environment) {
    let mode = Mode {
        fix: std::env::var("TOUCHHLE_DS_ES2_OPENING_FOG_FIX").as_deref() == Ok("1"),
        trace: std::env::var("TOUCHHLE_DS_ES2_OPENING_FOG_TRACE").as_deref() == Ok("1"),
    };
    if (!mode.fix && !mode.trace)
        || env.bundle.bundle_identifier() != "com.ea.deadspace.bv"
        || env.bundle.bundle_version() != "1.3.34"
        || !matches!(env.options.device_family, Some(DeviceFamily::iPhone4s))
    {
        return;
    }
    let main = &env.bins[0];
    #[cfg(feature = "cpu-aot-strict")]
    if main.selected_slice_sha256 != EXECUTABLE_SHA256 {
        log!("[DSes2-opening-fog] original iPhone executable digest did not match");
        return;
    }
    if !GUARDS.iter().all(|&(symbol, address, size, digest)| {
        main.exported_symbols.get(symbol) == Some(&address)
            && env
                .mem
                .get_bytes_fallible(ConstVoidPtr::from_bits(address), size)
                .is_some_and(|bytes| format!("{:x}", Sha256::digest(bytes)) == digest)
    }) {
        log!("[DSes2-opening-fog] original iPhone code did not match");
        return;
    }
    env.framework_state.opengles.ds_es2_opening_fog.0 = Some(mode);
    log!(
        "[DSes2-opening-fog] verified original iPhone shader call fix={} trace={}",
        mode.fix,
        mode.trace
    );
}

#[derive(Debug)]
struct Input {
    renderer: u32,
    start: f32,
    end: f32,
    enabled: bool,
}

fn original_input(
    regs: &[u32; 16],
    location: i32,
    x: f32,
    y: f32,
    mut read: impl FnMut(u32) -> Option<u32>,
) -> Result<Input, &'static str> {
    if regs[Cpu::LR] != RETURN_PC {
        return Err("caller");
    }
    let (binding, renderer) = (regs[4], regs[5]);
    let mut field = |base: u32, offset| base.checked_add(offset).and_then(&mut read);
    if field(binding, 0x50) != Some(location as u32) {
        return Err("binding");
    }
    let fog = field(renderer, 0x3a8)
        .filter(|value| *value != 0)
        .ok_or("fog-pointer")?;
    if field(fog, 0x40) != Some(0x51) {
        return Err("mode");
    }
    if field(fog, 0x50).ok_or("color")? & 0x00ff_ffff != 0 {
        return Err("color");
    }
    let p11 = f32::from_bits(field(renderer, 0x1cc).ok_or("projection")?);
    let p14 = f32::from_bits(field(renderer, 0x1d8).ok_or("projection")?);
    let p15 = f32::from_bits(field(renderer, 0x1dc).ok_or("projection")?);
    if ![p11, p14, p15].iter().all(|value| value.is_finite())
        || (p11 + 1.0).abs() > 0.001
        || p15.abs() > 0.001
        || !(-0.105..=-0.095).contains(&p14)
    {
        return Err("projection");
    }
    let start = f32::from_bits(field(fog, 0x48).ok_or("range")?);
    let end = f32::from_bits(field(fog, 0x4c).ok_or("range")?);
    if !start.is_finite()
        || !end.is_finite()
        || start < 0.0
        || end < 0.0
        || y.to_bits() != end.to_bits()
    {
        return Err("range");
    }
    let expected = 1.0 / (end - start);
    if x.to_bits() != expected.to_bits()
        && !(x.is_finite()
            && expected.is_finite()
            && (x - expected).abs() <= expected.abs().max(1.0) * 0.000001)
    {
        return Err("payload");
    }
    let flags = field(renderer, 0x350).ok_or("flags")?;
    let enabled = flags & 0xd000 == 0x5000 && field(renderer, 0x394).ok_or("flags")? & 255 == 0;
    Ok(Input {
        renderer,
        start,
        end,
        enabled,
    })
}

#[derive(Default)]
pub(super) struct ContextState {
    renderers: HashMap<u32, OpeningFog>,
    logged: u32,
    previous: Option<(u32, u32, u32, bool)>,
    previous_error: Option<&'static str>,
    corrected_once: bool,
}

pub(super) struct Call {
    mode: Mode,
    context: u32,
    frame: u64,
    input: Result<Input, &'static str>,
    state: Rc<RefCell<ContextState>>,
}

pub(super) fn capture(env: &mut Environment, location: i32, x: f32, y: f32) -> Option<Call> {
    let mode = env.framework_state.opengles.ds_es2_opening_fog.0?;
    let regs = env.cpu.regs();
    if regs[Cpu::LR] != RETURN_PC {
        return None;
    }

    let state = &mut env.framework_state.opengles;
    let context =
        (*state.current_ctx_for_thread(env.current_thread)).or(*state.current_ctx_for_thread(0))?;
    let input = original_input(regs, location, x, y, |address| {
        let bytes = env
            .mem
            .get_bytes_fallible(ConstVoidPtr::from_bits(address), 4)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    });
    let host = env
        .objc
        .borrow_mut::<super::eagl::EAGLContextHostObject>(context);
    if host.api != 2 {
        return None;
    }
    Some(Call {
        mode,
        context: context.to_bits(),
        frame: crate::window::DS_FRAME_COUNTER.load(Ordering::Relaxed),
        input,
        state: host
            .ds_es2_opening_fog
            .get_or_insert_with(Default::default)
            .clone(),
    })
}

impl Call {
    /// The guest wrapper calls this only with its native GLES2 context current.
    pub(super) fn parameters(self, location: i32, original: (f32, f32)) -> (f32, f32) {
        self.state.borrow_mut().parameters(
            self.mode,
            self.context,
            self.frame,
            self.input,
            location,
            original,
        )
    }
}

impl ContextState {
    fn parameters(
        &mut self,
        mode: Mode,
        context: u32,
        frame: u64,
        input: Result<Input, &'static str>,
        location: i32,
        original: (f32, f32),
    ) -> (f32, f32) {
        let input = match input {
            Ok(input) => input,
            Err(reason) => {
                if mode.trace && self.previous_error != Some(reason) && self.logged < 128 {
                    self.logged += 1;
                    log!("[DSes2-opening-fog] frame={frame} ctx=0x{context:x} skip={reason}");
                }
                self.previous_error = Some(reason);
                return original;
            }
        };
        if self.renderers.len() >= 16 && !self.renderers.contains_key(&input.renderer) {
            return original;
        }
        let range =
            self.renderers
                .entry(input.renderer)
                .or_default()
                .range(frame, input.start, input.end);
        let would_correct = input.enabled && location >= 0 && range.is_some();
        let effective = if let Some((start, end)) = range.filter(|_| mode.fix && would_correct) {
            if !self.corrected_once {
                self.corrected_once = true;
                log!("[DSes2-opening-fog] preserving verified opening range {start}..{end} ctx=0x{context:x}");
            }
            (1.0 / (end - start), end)
        } else {
            original
        };
        let trace_key = (
            input.renderer,
            input.start.to_bits(),
            input.end.to_bits(),
            would_correct,
        );
        if mode.trace && self.previous != Some(trace_key) && self.logged < 128 {
            self.logged += 1;
            log!(
                "[DSes2-opening-fog] frame={frame} ctx=0x{context:x} renderer=0x{:x} location={location} \
                 range={}..{} enabled={} would_correct={would_correct} applied={} original={original:?} effective={effective:?}",
                input.renderer, input.start, input.end, input.enabled, mode.fix && would_correct,
            );
        }
        self.previous = Some(trace_key);
        self.previous_error = None;
        effective
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fog_input(renderer: u32, start: f32, end: f32) -> Input {
        Input {
            renderer,
            start,
            end,
            enabled: true,
        }
    }

    fn update(state: &mut ContextState, mode: Mode, frame: u64, input: Input) -> (f32, f32) {
        let original = (1.0 / (input.end - input.start), input.end);
        state.parameters(mode, 7, frame, Ok(input), 3, original)
    }

    #[test]
    fn original_input_validates_caller_uniform_projection_and_payload() {
        let mut regs = [0; 16];
        regs[4] = 0x2000;
        regs[5] = 0x1000;
        regs[Cpu::LR] = RETURN_PC;
        let start = 0.04f32;
        let end = 0.1f32;
        let scale = 1.0 / (end - start);
        let base = HashMap::from([
            (0x2050, 3),
            (0x13a8, 0x3000),
            (0x3040, 0x51),
            (0x3050, 0xff00_0000),
            (0x11cc, (-1.0f32).to_bits()),
            (0x11d8, (-0.1f32).to_bits()),
            (0x11dc, 0),
            (0x3048, start.to_bits()),
            (0x304c, end.to_bits()),
            (0x1350, 0x5000),
            (0x1394, 0),
        ]);
        let input =
            original_input(&regs, 3, scale, end, |address| base.get(&address).copied()).unwrap();
        assert_eq!(
            (input.renderer, input.start, input.end, input.enabled),
            (0x1000, start, end, true)
        );
        for (address, bad) in [(0x2050, 4), (0x3040, 0x50), (0x3050, 1), (0x11d8, 0)] {
            let mut mem = base.clone();
            mem.insert(address, bad);
            assert!(original_input(&regs, 3, scale, end, |a| mem.get(&a).copied()).is_err());
        }
        assert!(original_input(&regs, 3, scale + 1.0, end, |a| base.get(&a).copied()).is_err());
        regs[Cpu::LR] += 4;
        assert!(original_input(&regs, 3, scale, end, |a| base.get(&a).copied()).is_err());
    }

    #[test]
    fn trace_and_fix_share_range_logic_without_crossing_context_or_renderer() {
        let trace = Mode {
            trace: true,
            fix: false,
        };
        let fix = Mode {
            trace: false,
            fix: true,
        };
        let mut one = ContextState::default();
        let mut two = ContextState::default();
        for state_mode in [trace, fix] {
            let mut context = ContextState::default();
            update(&mut context, state_mode, 1, fog_input(8, 10.0, 25.0));
            update(&mut context, state_mode, 2, fog_input(8, 0.0, 0.0));
            let small = fog_input(8, 0.04, 0.1);
            let expected = if state_mode.fix {
                (1.0 / 15.0, 25.0)
            } else {
                (1.0 / (small.end - small.start), small.end)
            };
            assert_eq!(update(&mut context, state_mode, 3, small), expected);
        }

        update(&mut one, fix, 1, fog_input(8, 10.0, 25.0));
        update(&mut one, fix, 2, fog_input(8, 0.0, 0.0));
        assert_eq!(update(&mut one, fix, 3, fog_input(9, 0.04, 0.1)).1, 0.1);
        assert_eq!(update(&mut two, fix, 3, fog_input(8, 0.04, 0.1)).1, 0.1);
        assert_eq!(update(&mut one, fix, 3, fog_input(8, 0.04, 0.1)).1, 25.0);
        assert_eq!(update(&mut one, fix, 244, fog_input(8, 2.0, 5.0)).1, 5.0);
    }
}
