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

pub(super) fn extent(base: (u32, u32), quarters: i32) -> (u32, u32) {
    let axis = |v: u32| ((v as u64 * quarters as u64 + 2) / 4).min(i32::MAX as u64) as u32;
    (axis(base.0), axis(base.1))
}

// Round the edges, not the length. Adjacent scissor boxes must meet even
// at a fractional scale. Negative origins are valid GL input.
pub(super) fn rect(x: i32, y: i32, w: i32, h: i32, q: i32) -> (i32, i32, i32, i32) {
    if q == BASE { return (x, y, w, h); }
    let edge = |v: i64| (v * q as i64 + 2).div_euclid(4);
    let clamp = |v: i64| v.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    let x = x as i64;
    let y = y as i64;
    (clamp(edge(x)), clamp(edge(y)), clamp(edge(x + w as i64) - edge(x)), clamp(edge(y + h as i64) - edge(y)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_legacy() {
        for s in [None, Some("100"), Some("0"), Some("250"), Some("1.25")] {
            assert_eq!(preference(s), BASE);
        }
        for (value, q) in [("125",5),("150",6),("175",7),("200",8)] {
            assert_eq!(preference(Some(value)), q);
        }
        for n in 0..=20 {
            for cap in -1..=16 {
                let actual = msaa(n, cap);
                assert!([1,2,4].contains(&actual) && actual <= cap.max(1));
            }
        }
        assert_eq!(msaa(8, 8), 4);
        assert_eq!(msaa(4, 3), 2);
        assert_eq!(msaa(3, 8), 1);
    }
    #[test]
    fn fractional_edges_and_viewport_agree() {
        for size in [(1334,750),(750,1334),(2556,1179),(747,320),(2853,2007),(1,1)] {
            for q in BASE..=8 {
                let (w,h) = extent(size,q);
                assert_eq!(rect(0,0,size.0 as i32,size.1 as i32,q),(0,0,w as i32,h as i32));
                for i in -19..=19 {
                    let (left,_,width,_) = rect(i,0,3,1,q);
                    assert_eq!(left+width,rect(i+3,0,7,1,q).0);
                }
            }
        }
        assert_eq!(extent((1334,750),5),(1668,938));
        assert_eq!(rect(-1,0,9,1,4),(-1,0,9,1));
    }
}
