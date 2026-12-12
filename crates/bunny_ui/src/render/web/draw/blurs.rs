//! Blurred shadow masks kept across tiles, frames and places. A tile still computes the
//! eight-bit coverage of its part of a shadow, but blurs it only when no kept mask holds those
//! very bytes at the same place in its shadow: a shadow that crosses tiles, stays put while its
//! tile is drawn again, or repeats down the page (a list of cards) is blurred once, and every
//! tile shows the bytes its own blur would have given, since a blur reads only bytes and where
//! they lie from one another.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crate::render::web::draw::shadow::{self, ByteMask};

/// A shadow's coverage before its blur and after, in the layer pixels of the shadow it was
/// blurred for, whose whole starts at `origin`.
#[derive(Debug)]
pub(crate) struct Blurred {
    coverage: ByteMask,
    pub(crate) mask: ByteMask,
    origin: (i64, i64),
}

/// A kept mask, and how far a shadow lies from the one it was blurred for.
pub(crate) type Placed = (Arc<Blurred>, (i64, i64));

/// What a shadow's coverage follows from, bit for bit, and where its canvas lies in its layer:
/// whoever asks with the same key computes the same bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Exact {
    pub(crate) words: [u64; 20],
    pub(crate) shift: (i64, i64),
}

/// A blur and the size of the pixels where a shadow's coverage may be other than nothing: the
/// masks that may hold a tile's bytes, wherever the shadow lies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Near {
    pub(crate) sigma: u64,
    pub(crate) inset: bool,
    pub(crate) size: (i64, i64),
}

/// Pixels `[left, top, right, bottom]`.
pub(crate) type Region = [i64; 4];

/// The most bytes of masks kept at once.
const KEPT_BYTES: usize = 48 << 20;
/// The masks kept for one size and blur at once.
const KEPT_NEAR: usize = 16;
/// Coverage at most this many pixels is blurred whole for the tiles to come, however little of
/// it a tile shows; larger, whole only when it is at most [`WHOLE_SHARE`] times the tile's part.
const SMALL_WHOLE: usize = 1 << 20;
const WHOLE_SHARE: usize = 8;
/// How long a tile waits for another to finish blurring a mask it wants.
const WAIT: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
struct Store {
    exact: HashMap<Exact, Placed>,
    near: HashMap<Near, Vec<Arc<Blurred>>>,
    blurring: HashSet<Near>,
    bytes: usize,
}

struct Shared {
    store: Mutex<Store>,
    done: Condvar,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared {
        store: Mutex::new(Store::default()),
        done: Condvar::new(),
    })
}

fn lock(shared: &Shared) -> MutexGuard<'_, Store> {
    shared.store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Marks a size and blur as being blurred until dropped.
struct Blurring<'a> {
    shared: &'a Shared,
    near: Near,
}

impl Drop for Blurring<'_> {
    fn drop(&mut self) {
        lock(self.shared).blurring.remove(&self.near);
        self.shared.done.notify_all();
    }
}

fn pixels([left, top, right, bottom]: Region) -> usize {
    usize::try_from((right - left).max(0)).unwrap_or(0)
        * usize::try_from((bottom - top).max(0)).unwrap_or(0)
}

fn moved(mask: ByteMask, (dx, dy): (i64, i64)) -> ByteMask {
    ByteMask {
        left: mask.left + dx,
        top: mask.top + dy,
        ..mask
    }
}

/// Whether `kept` holds coverage over all of `region`, `offset` pixels past where it lies.
fn covers(kept: &ByteMask, [left, top, right, bottom]: Region, (dx, dy): (i64, i64)) -> bool {
    let width = i64::try_from(kept.width).unwrap_or(i64::MAX);
    let height = i64::try_from(kept.height).unwrap_or(i64::MAX);
    left + dx >= kept.left
        && top + dy >= kept.top
        && right + dx <= kept.left + width
        && bottom + dy <= kept.top + height
}

/// Whether `kept` holds the bytes of `mine` wherever `mine` lies, `offset` pixels on.
fn holds(kept: &ByteMask, mine: &ByteMask, offset: (i64, i64)) -> bool {
    let width = i64::try_from(mine.width).unwrap_or(i64::MAX);
    let height = i64::try_from(mine.height).unwrap_or(i64::MAX);
    if !covers(
        kept,
        [mine.left, mine.top, mine.left + width, mine.top + height],
        offset,
    ) {
        return false;
    }
    let (Ok(dx), Ok(dy)) = (
        usize::try_from(mine.left + offset.0 - kept.left),
        usize::try_from(mine.top + offset.1 - kept.top),
    ) else {
        return false;
    };
    let rows = mine.alpha.chunks_exact(mine.width.max(1));
    (dy..).zip(rows).all(|(row, line)| {
        let start = row * kept.width + dx;
        kept.alpha.get(start..start + line.len()) == Some(line)
    })
}

/// The kept mask among `kept` that holds `mine` (layer pixels of a shadow whose whole starts at
/// `origin`), and how far it lies from it.
fn holding(kept: &[Arc<Blurred>], mine: &ByteMask, origin: (i64, i64)) -> Option<Placed> {
    kept.iter().rev().find_map(|kept| {
        let offset = (kept.origin.0 - origin.0, kept.origin.1 - origin.1);
        holds(&kept.coverage, mine, offset).then(|| (Arc::clone(kept), offset))
    })
}

/// The blur by `sigma` of a shadow's coverage over the canvas pixels `region` of the shadow's
/// `whole` (where it may be other than nothing), `coverage` drawing it over any region: kept
/// across tiles, frames and places, in the layer pixels of the shadow it was blurred for, with
/// how far that one lies past this one (the canvas lies `exact.shift` into the layer).
pub(crate) fn blurred(
    (exact, inset): (Exact, bool),
    (region, whole): (Region, Region),
    sigma: f64,
    coverage: impl Fn(Region) -> ByteMask,
) -> Placed {
    let shift = exact.shift;
    let layer = |[left, top, right, bottom]: Region| {
        [
            left + shift.0,
            top + shift.1,
            right + shift.0,
            bottom + shift.1,
        ]
    };
    let origin = (whole[0] + shift.0, whole[1] + shift.1);
    let near = Near {
        sigma: sigma.to_bits(),
        inset,
        size: (whole[2] - whole[0], whole[3] - whole[1]),
    };
    let shared = shared();
    if let Some((kept, offset)) = lock(shared)
        .exact
        .get(&exact)
        .filter(|(kept, offset)| covers(&kept.coverage, layer(region), *offset))
    {
        return (Arc::clone(kept), *offset);
    }
    let mine = moved(coverage(region), shift);
    let mut store = lock(shared);
    let mut waited = false;
    let marked = loop {
        let found = store
            .near
            .get(&near)
            .and_then(|kept| holding(kept, &mine, origin));
        if let Some(found) = found {
            store.exact.insert(exact, (Arc::clone(&found.0), found.1));
            return found;
        }
        if waited || !store.blurring.contains(&near) {
            break store.blurring.insert(near);
        }
        store = shared
            .done
            .wait_timeout(store, WAIT)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        waited = true;
    };
    drop(store);
    let _blurring = marked.then_some(Blurring { shared, near });
    let small = pixels(whole) <= SMALL_WHOLE.max(WHOLE_SHARE * pixels(region));
    let input = if small {
        Some(moved(coverage(whole), shift)).filter(|input| holds(input, &mine, (0, 0)))
    } else {
        None
    };
    let input = input.unwrap_or(mine);
    let blurred = shadow::blur(&input, sigma);
    let bytes = input.alpha.len() + blurred.alpha.len();
    let made = Arc::new(Blurred {
        coverage: input,
        mask: blurred,
        origin,
    });
    let mut store = lock(shared);
    if store.bytes + bytes > KEPT_BYTES {
        store.exact.clear();
        store.near.clear();
        store.bytes = 0;
    }
    if bytes <= KEPT_BYTES {
        let kept = store.near.entry(near).or_default();
        if kept.len() >= KEPT_NEAR {
            kept.remove(0);
        }
        kept.push(Arc::clone(&made));
        store.exact.insert(exact, (Arc::clone(&made), (0, 0)));
        store.bytes += bytes;
    }
    drop(store);
    (made, (0, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(left: i64, top: i64, size: usize) -> ByteMask {
        ByteMask {
            left,
            top,
            width: size,
            height: size,
            alpha: vec![255; size * size],
        }
    }

    #[test]
    fn a_kept_mask_holds_a_part_only_where_every_byte_agrees() {
        let whole = square(0, 0, 8);
        assert!(holds(&whole, &square(2, 3, 4), (0, 0)));
        assert!(!holds(&whole, &square(6, 6, 4), (0, 0)), "past its edge");
        assert!(
            holds(&whole, &square(16, 13, 4), (-14, -10)),
            "moved inside it"
        );
        let mut part = square(1, 1, 2);
        part.alpha[3] = 254;
        assert!(!holds(&whole, &part, (0, 0)));
    }

    fn rows([left, top, right, bottom]: Region) -> ByteMask {
        let width = usize::try_from(right - left).unwrap_or(0);
        let height = usize::try_from(bottom - top).unwrap_or(0);
        let alpha = (0..height)
            .flat_map(|row| {
                let value =
                    u8::try_from(((top + i64::try_from(row).unwrap_or(0)) * 7).rem_euclid(256));
                std::iter::repeat_n(value.unwrap_or(0), width)
            })
            .collect();
        ByteMask {
            left,
            top,
            width,
            height,
            alpha,
        }
    }

    #[test]
    fn tiles_of_one_shadow_share_its_blur() {
        let exact = |shift| Exact {
            words: [7; 20],
            shift,
        };
        let first = blurred(
            (exact((1000, 0)), false),
            ([0, 0, 20, 40], [0, 0, 40, 40]),
            3.5,
            rows,
        );
        let second = blurred(
            (exact((1020, 0)), false),
            ([0, 0, 20, 40], [-20, 0, 20, 40]),
            3.5,
            rows,
        );
        assert!(Arc::ptr_eq(&first.0, &second.0));
        assert_eq!(first.1, second.1);
        let alone = shadow::blur(
            &ByteMask {
                left: 1000,
                ..rows([0, 0, 40, 40])
            },
            3.5,
        );
        assert_eq!(first.0.mask, alone);
    }

    #[test]
    fn shadows_with_the_same_bytes_elsewhere_share_one_blur_moved() {
        let exact = |words, shift| Exact {
            words: [words; 20],
            shift,
        };
        let coverage = |[left, top, right, bottom]: Region| {
            let mut mask = rows([0, 0, right - left, bottom - top]);
            mask.left = left;
            mask.top = top;
            mask
        };
        let region = [5000, 100, 5040, 160];
        let first = blurred((exact(1, (0, 0)), false), (region, region), 4.5, coverage);
        let moved = [5000, 900, 5040, 960];
        let second = blurred((exact(2, (0, 0)), false), (moved, moved), 4.5, coverage);
        assert!(Arc::ptr_eq(&first.0, &second.0));
        assert_eq!(second.1, (0, -800));
        let alone = shadow::blur(&coverage(moved), 4.5);
        let kept = &second.0.mask;
        assert_eq!(
            (kept.left - second.1.0, kept.top - second.1.1),
            (alone.left, alone.top)
        );
        assert_eq!(kept.alpha, alone.alpha);
    }
}
