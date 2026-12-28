// Render at a rational multiple of the chosen backing size. Never change
// the guest point grid, the OS window, or render-to-texture allocations.
pub(super) const BASE: i32 = 4;

pub(super) fn preference(raw: Option<&str>) -> i32 {
    match raw.map(str::trim) {
        Some("125") => 5,
        Some("150") => 6,
        Some("175") => 7,
        Some("200") => 8,
        _ => BASE,
    }
}

pub(super) fn msaa(request: u32, maximum: i32) -> i32 {
    let wanted = match request {
        8 => 4, // old profiles
        2 | 4 => request as i32,
        _ => 1,
    };
    match wanted.min(maximum) {
        4 => 4,
        2 | 3 => 2,
        _ => 1,
    }
}

// A short-edge target replaces supersampling. The backing aspect, including
// the portrait GL surface used for landscape play, is kept exactly.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Scale {
    n: i64,
    d: i64,
}

impl Default for Scale {
    fn default() -> Self { Self::ONE }
}

impl Scale {
    pub const ONE: Self = Self { n: 1, d: 1 };

    pub fn from_quarters(q: i32) -> Self {
        if q == BASE {
            Self::ONE
        } else {
            Self {
                n: i64::from(q),
                d: 4,
            }
        }
    }

    pub fn fixed(base: (u32, u32), edge: u32) -> Option<Self> {
        let min = base.0.min(base.1);
        if min == 0 || !EDGES.contains(&edge) {
            return None;
        }
        Some(Self {
            n: i64::from(edge),
            d: i64::from(min),
        })
    }

    pub fn with_base(self, integer: u32) -> Self {
        Self {
            n: self.n.saturating_mul(i64::from(integer)),
            ..self
        }
    }

    pub fn is_one(self) -> bool {
        self.n == self.d
    }

    pub fn percent(self) -> i64 {
        (self.n * 100 + self.d / 2) / self.d
    }

    fn edge(self, v: i64) -> i64 {
        (v.saturating_mul(self.n).saturating_add(self.d / 2)).div_euclid(self.d)
    }

    pub fn size(self, base: (u32, u32)) -> (u32, u32) {
        let axis = |v: u32| self.edge(i64::from(v)).clamp(1, i64::from(i32::MAX)) as u32;
        (axis(base.0), axis(base.1))
    }

    pub fn rect(self, x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
        if self.is_one() {
            return (x, y, w, h);
        }
        let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        let edge = |a: i32, b: i32| self.edge(i64::from(a) + i64::from(b));
        let (l, t) = (edge(x, 0), edge(y, 0));
        (
            clamp(l),
            clamp(t),
            clamp(edge(x, w).saturating_sub(l)),
            clamp(edge(y, h).saturating_sub(t)),
        )
    }
}

const EDGES: [u32; 6] = [480, 540, 720, 900, 1080, 1440];

pub(super) fn fixed_edge(raw: Option<&str>) -> u32 {
    raw.and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|v| EDGES.contains(v))
        .unwrap_or(0)
}

// Fail towards a smaller supported image on drivers with a tight texture
// limit. A final attempt at the normal drawable keeps the old RGBA4 path.
pub(super) fn next_edge(edge: u32) -> u32 {
    EDGES.iter().rev().copied().find(|v| *v < edge).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_legacy() {
        for s in [None, Some("100"), Some("0"), Some("250"), Some("1.25")] {
            assert_eq!(preference(s), BASE);
        }
        for (value, q) in [("125", 5), ("150", 6), ("175", 7), ("200", 8)] {
            assert_eq!(preference(Some(value)), q);
        }
        for n in 0..=20 {
            for cap in -1..=16 {
                let actual = msaa(n, cap);
                assert!([1, 2, 4].contains(&actual) && actual <= cap.max(1));
            }
        }
        assert_eq!(msaa(8, 8), 4);
        assert_eq!(msaa(4, 3), 2);
        assert_eq!(msaa(3, 8), 1);
    }
    #[test]
    fn fractional_edges_and_viewport_agree() {
        for size in [
            (1334, 750),
            (750, 1334),
            (2556, 1179),
            (747, 320),
            (2853, 2007),
            (1, 1),
        ] {
            for q in BASE..=8 {
                let (w, h) = Scale::from_quarters(q).size(size);
                assert_eq!(
                    Scale::from_quarters(q).rect(0, 0, size.0 as i32, size.1 as i32),
                    (0, 0, w as i32, h as i32)
                );
                for i in -19..=19 {
                    let (left, _, width, _) = Scale::from_quarters(q).rect(i, 0, 3, 1);
                    assert_eq!(left + width, Scale::from_quarters(q).rect(i + 3, 0, 7, 1).0);
                }
            }
        }
        assert_eq!(Scale::from_quarters(5).size((1334, 750)), (1668, 938));
        assert_eq!(Scale::ONE.rect(-1, 0, 9, 1), (-1, 0, 9, 1));
    }

    #[test]
    fn fixed_edges_landscape_portrait_and_clipping() {
        for invalid in [None, Some("-720"), Some("0"), Some("721"), Some("65535")] {
            assert_eq!(fixed_edge(invalid), 0);
        }
        assert!(Scale::fixed((0, 960), 480).is_none());
        for b in [
            (2668, 1500),
            (640, 960),
            (1179, 2556),
            (1919, 1079),
            (2560, 1440),
            (375, 667),
        ] {
            for p in EDGES {
                let s = Scale::fixed(b, p).unwrap();
                let res = s.size(b);
                assert_eq!(res.0.min(res.1), p);
                assert_eq!(
                    s.rect(0, 0, b.0 as i32, b.1 as i32),
                    (0, 0, res.0 as i32, res.1 as i32)
                );
                assert_eq!(
                    Scale::fixed((b.0 * 3, b.1 * 3), p)
                        .unwrap()
                        .with_base(3)
                        .size(b),
                    res
                );
                for x in -100..100 {
                    let (x1, _, w, _) = s.rect(x, 0, 7, 1);
                    assert_eq!(x1 + w, s.rect(x + 7, 0, 1, 4).0);
                }
                assert!(next_edge(p) < p);
            }
        }
        assert_eq!(next_edge(480), 0);
        assert_eq!(
            Scale::fixed((1920, 1080), 720).unwrap().size((1920, 1080)),
            (1280, 720)
        );
    }
}
