/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Short, optional controller feedback. The detector only reads changes the
//! game has already made. A button press, reload or weapon swap is not a shot.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Pulse {
    Shot,
    Damage,
}

impl Pulse {
    pub(crate) fn motors(self) -> (u16, u16, u32) {
        match self {
            Self::Shot => (4_000, 12_000, 45),
            Self::Damage => (15_000, 6_000, 90),
        }
    }
}

#[derive(Copy, Clone, Debug)]
struct Ammo {
    weapon: u32,
    index: u32,
    clip: u32,
}

#[derive(Copy, Clone, Debug)]
pub(crate) struct Sample {
    frame: u64,
    world: u32,
    actor: u32,
    health: f32,
    ammo: Option<Ammo>,
}

#[derive(Default)]
pub(crate) struct Detector {
    previous: Option<Sample>,
    quiet_until: u64,
    damage_until: u64,
}

impl Detector {
    pub(crate) fn interrupt(&mut self) {
        self.previous = None;
    }

    pub(crate) fn update(&mut self, current: Option<Sample>, ms: u64) -> Option<Pulse> {
        let previous = std::mem::replace(&mut self.previous, current)?;
        let now = current?;
        if (previous.world, previous.actor) != (now.world, now.actor)
            || previous.frame.checked_add(1) != Some(now.frame)
        {
            return None;
        }
        // Prioritize damage. Rapid-fire weapons and damage over time must
        // leave gaps rather than keep the motor continuously engaged.
        if now.health < previous.health && ms >= self.damage_until {
            self.damage_until = ms.saturating_add(250);
            self.quiet_until = ms.saturating_add(135);
            return Some(Pulse::Damage);
        }
        let a = previous.ammo?;
        let b = now.ammo?;
        if ms >= self.quiet_until && a.weapon == b.weapon && a.index == b.index && b.clip < a.clip {
            self.quiet_until = ms.saturating_add(95);
            return Some(Pulse::Shot);
        }
        None
    }
}

// These are exact 1.3.34 code words for the singleton, HUD, health and clip
// accessors. Unsupported layouts are silent. Never invoke guest code here.
pub(crate) fn supported(read: impl Fn(u32) -> Option<u32>) -> bool {
    [
        (0xb4a4, 0xe30d4bdc),
        (0xb678, 0xe5940018),
        (0x3b1c, 0xe3001624),
        (0x30474, 0xe92d4080),
        (0x30488, 0xe2800e25),
        (0x4199c, 0xed868a96),
        (0x7159c, 0xe5841168),
        (0x7224c, 0xe5900168),
    ]
    .into_iter()
    .all(|(address, expected)| read(address) == Some(expected))
}

pub(crate) fn sample(frame: u64, read: impl Fn(u32) -> Option<u32>) -> Option<Sample> {
    let pointer = |slot| read(slot).filter(|p| (0x1000..=0xffff_e000).contains(p) && p & 3 == 0);
    let app = pointer(0x00ae_90a8)?;
    if read(app)? != 0x00a7_a018 {
        return None;
    }
    let hud = pointer(app + 0x624)? + 0x250;
    let world = pointer(hud + 4)?;
    let actor = pointer(world + 0xe0)?;
    if read(hud + 0x234)? != 0 || read(actor)? != 0x00a7_a4f8 || pointer(actor + 0x10)? != world {
        return None;
    }
    let health = f32::from_bits(read(actor + 0x258)?);
    if !health.is_finite() || !(0.0..=1_000_000.0).contains(&health) {
        return None;
    }
    let ammo = (|| {
        // Raised weapon in a firing-capable state. Suppress reload (6),
        // kinesis (18), menu transitions, melee, empty or unrecognized slots.
        if !matches!(read(actor + 0x208)?, 0 | 3) || (read(actor + 0x1e0)? >> 8) & 0xff != 1 {
            return None;
        }
        let index = read(actor + 0x2ec)?;
        if index > 5 {
            return None;
        }
        let weapon = pointer(actor + 0x2d4 + index * 4)?;
        if !matches!(
            read(weapon)?,
            0xa7ace8 | 0xa7b9f8 | 0xa7c1c8 | 0xa7dea8 | 0xa8a498
        ) {
            return None;
        }
        let clip = read(weapon + 0x168)?;
        (clip <= 65535).then_some(Ammo {
            weapon,
            index,
            clip,
        })
    })();
    Some(Sample {
        frame,
        world,
        actor,
        health,
        ammo,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn initial(frame: u64, clip: u32) -> Sample {
        Sample {
            frame,
            world: 1,
            actor: 2,
            health: 95.0,
            ammo: Some(Ammo {
                weapon: 3,
                index: 0,
                clip,
            }),
        }
    }

    #[test]
    fn held_buttons_do_not_trigger_without_a_clip_change() {
        let mut d = Detector::default();
        for n in 0..100 {
            assert_eq!(d.update(Some(initial(n, 6)), n * 16), None);
        }
        assert_eq!(d.update(Some(initial(100, 5)), 1600), Some(Pulse::Shot));
        assert_eq!(d.update(Some(initial(101, 4)), 1645), None);
        assert_eq!(d.update(Some(initial(102, 3)), 1695), Some(Pulse::Shot));
        assert_eq!(d.update(Some(initial(103, 10)), 1810), None);
    }

    #[test]
    fn priority_and_steady_damage_are_bounded() {
        let mut d = Detector::default();
        d.update(Some(initial(0, 10)), 100);
        let hit = |n, health| {
            Some(Sample {
                health,
                ..initial(n, 10 - n as u32)
            })
        };
        assert_eq!(d.update(hit(1, 75.), 110), Some(Pulse::Damage));
        assert_eq!(d.update(hit(2, 65.), 210), None);
        assert_eq!(d.update(hit(3, 65.), 250), Some(Pulse::Shot));
        assert_eq!(d.update(hit(4, 55.), 360), Some(Pulse::Damage));
        assert_eq!(
            d.update(
                Some(Sample {
                    ammo: None,
                    ..initial(5, 0)
                }),
                650
            ),
            None
        );
        assert_eq!(
            d.update(
                Some(Sample {
                    ammo: None,
                    health: 15.,
                    ..initial(6, 0)
                }),
                670
            ),
            Some(Pulse::Damage)
        );
        for p in [Pulse::Shot, Pulse::Damage] {
            assert!((1..=100).contains(&p.motors().2));
        }
    }

    #[test]
    fn focus_reset_gaps_actor_weapon_and_map_changes_do_not_replay() {
        for next in [
            Sample {
                world: 4,
                ..initial(2, 0)
            },
            Sample {
                actor: 7,
                ..initial(2, 0)
            },
            initial(3, 0),
            Sample {
                ammo: None,
                ..initial(2, 0)
            },
            Sample {
                ammo: Some(Ammo {
                    weapon: 4,
                    index: 0,
                    clip: 0,
                }),
                ..initial(2, 0)
            },
            Sample {
                ammo: Some(Ammo {
                    weapon: 3,
                    index: 1,
                    clip: 0,
                }),
                ..initial(2, 0)
            },
        ] {
            let mut d = Detector::default();
            d.update(Some(initial(1, 4)), 0);
            assert_eq!(d.update(Some(next), 200), None);
            d.interrupt();
            assert_eq!(d.update(Some(initial(3, 0)), 550), None);
            assert_eq!(d.update(None, 600), None);
            assert_eq!(d.update(Some(initial(4, 0)), 700), None);
        }
    }

    fn fixture() -> HashMap<u32, u32> {
        HashMap::from([
            (0xae90a8, 0x1000),
            (0x1000, 0xa7a018),
            (0x1624, 0x2000),
            (0x2254, 0x3000),
            (0x2484, 0),
            (0x30e0, 0x4000),
            (0x4000, 0xa7a4f8),
            (0x4010, 0x3000),
            (0x4258, 42f32.to_bits()),
            (0x4208, 0),
            (0x41e0, 0x100),
            (0x42ec, 0),
            (0x42d4, 0x5000),
            (0x5000, 0xa7ace8),
            (0x5168, 9),
        ])
    }
    #[test]
    fn unknown_game_menu_bad_addresses_and_nan_health_fail_closed() {
        assert!(!supported(|_| None));
        assert!(!supported(|_| Some(0)));
        for (addr, value) in [
            (0xae90a8, 0),
            (0x1000, 0),
            (0x1624, 0xfffffffc),
            (0x2254, 5),
            (0x2484, 1),
            (0x4000, 0),
            (0x4010, 0x7000),
            (0x4258, f32::NAN.to_bits()),
            (0x4258, f32::INFINITY.to_bits()),
            (0x4258, (-0.1f32).to_bits()),
        ] {
            let mut f = fixture();
            f.insert(addr, value);
            assert!(sample(15, |a| f.get(&a).copied()).is_none());
        }
    }

    #[test]
    fn reload_melee_kinesis_holster_unknown_weapon_never_shoot() {
        let f = fixture();
        assert_eq!(
            sample(0, |a| f.get(&a).copied())
                .unwrap()
                .ammo
                .unwrap()
                .clip,
            9
        );
        for (addr, value) in [
            (0x4208, 6),
            (0x4208, 13),
            (0x4208, 14),
            (0x4208, 18),
            (0x41e0, 0),
            (0x42ec, u32::MAX),
            (0x42d4, u32::MAX),
            (0x5000, 0xdeadbeef),
            (0x5168, u32::MAX),
        ] {
            let mut f = fixture();
            f.insert(addr, value);
            assert!(sample(1, |a| f.get(&a).copied()).unwrap().ammo.is_none());
        }
    }
}
