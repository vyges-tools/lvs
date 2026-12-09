//! Rectilinear regions for deck-driven extraction: a layer is a set of disjoint tiles (the boolean kernel's
//! merged output), and its polygons are the tiles joined where they share an edge of positive length.
//!
//! Conventions (each pinned by a unit test below):
//! - Two shapes *overlap* when they share area; they *touch* when they share area or an edge segment of
//!   positive length. A common corner point is neither.
//! - A polygon is a maximal set of tiles joined by touching; polygons that meet only at a corner are two.
//! - Lengths and areas are in database units.

use vyges_layout::boolean::{boolean, Op};
use vyges_layout::geom::Rect;

pub type Tiles = Vec<Rect>;

/// Merge arbitrary (possibly overlapping) rectangles into disjoint tiles.
pub fn merge(r: &[Rect]) -> Tiles {
    if r.is_empty() {
        return Vec::new();
    }
    boolean(r, &[], Op::Or)
}

pub fn and(a: &[Rect], b: &[Rect]) -> Tiles {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    boolean(a, b, Op::And)
}

pub fn or(a: &[Rect], b: &[Rect]) -> Tiles {
    if a.is_empty() {
        return merge(b);
    }
    if b.is_empty() {
        return merge(a);
    }
    boolean(a, b, Op::Or)
}

pub fn not(a: &[Rect], b: &[Rect]) -> Tiles {
    if a.is_empty() {
        return Vec::new();
    }
    if b.is_empty() {
        return merge(a);
    }
    boolean(a, b, Op::Not)
}

pub fn xor(a: &[Rect], b: &[Rect]) -> Tiles {
    if a.is_empty() {
        return merge(b);
    }
    if b.is_empty() {
        return merge(a);
    }
    boolean(a, b, Op::Xor)
}

fn spans(a: &Rect, b: &Rect) -> (i64, i64) {
    let ox = a.x1.min(b.x1) as i64 - a.x0.max(b.x0) as i64;
    let oy = a.y1.min(b.y1) as i64 - a.y0.max(b.y0) as i64;
    (ox, oy)
}

/// Shared area.
pub fn rect_overlap(a: &Rect, b: &Rect) -> bool {
    let (ox, oy) = spans(a, b);
    ox > 0 && oy > 0
}

/// Shared area or a shared edge segment of positive length.
pub fn rect_touch(a: &Rect, b: &Rect) -> bool {
    let (ox, oy) = spans(a, b);
    (ox > 0 && oy >= 0) || (ox >= 0 && oy > 0)
}

pub fn bbox(t: &[Rect]) -> Option<Rect> {
    let mut it = t.iter();
    let mut b = *it.next()?;
    for r in it {
        b.x0 = b.x0.min(r.x0);
        b.y0 = b.y0.min(r.y0);
        b.x1 = b.x1.max(r.x1);
        b.y1 = b.y1.max(r.y1);
    }
    Some(b)
}

/// Rectangles sorted by left edge, for range queries.
pub struct Index<'a> {
    rects: Vec<(usize, &'a Rect)>,
    max_w: i64,
}

impl<'a> Index<'a> {
    pub fn new(rects: &'a [Rect]) -> Index<'a> {
        let mut v: Vec<(usize, &Rect)> = rects.iter().enumerate().collect();
        v.sort_by_key(|(_, r)| (r.x0, r.y0));
        let max_w = rects.iter().map(|r| r.x1 as i64 - r.x0 as i64).max().unwrap_or(0);
        Index { rects: v, max_w }
    }

    /// Indices of the rectangles whose closed boxes meet `q`'s closed box.
    pub fn near(&self, q: &Rect, out: &mut Vec<usize>) {
        out.clear();
        let lo = q.x0 as i64 - self.max_w;
        let start = self.rects.partition_point(|(_, r)| (r.x0 as i64) < lo);
        for (i, r) in &self.rects[start..] {
            if r.x0 > q.x1 {
                break;
            }
            if r.x1 >= q.x0 && r.y0 <= q.y1 && r.y1 >= q.y0 {
                out.push(*i);
            }
        }
    }
}

struct Uf(Vec<usize>);
impl Uf {
    fn find(&mut self, x: usize) -> usize {
        let mut r = x;
        while self.0[r] != r {
            r = self.0[r];
        }
        let mut c = x;
        while self.0[c] != r {
            let n = self.0[c];
            self.0[c] = r;
            c = n;
        }
        r
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

/// The polygons of a region: tiles joined where they touch (an edge in common, not a corner), each polygon's
/// tiles in input order, polygons in order of their first tile.
pub fn polygons(t: &[Rect]) -> Vec<Tiles> {
    let ix = Index::new(t);
    let mut uf = Uf((0..t.len()).collect());
    let mut near = Vec::new();
    for (i, r) in t.iter().enumerate() {
        ix.near(r, &mut near);
        for &j in &near {
            if j > i && rect_touch(r, &t[j]) {
                uf.union(i, j);
            }
        }
    }
    let mut slot: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut out: Vec<Tiles> = Vec::new();
    for (i, r) in t.iter().enumerate() {
        let root = uf.find(i);
        let k = *slot.entry(root).or_insert_with(|| {
            out.push(Vec::new());
            out.len() - 1
        });
        out[k].push(*r);
    }
    out
}

/// Some tile of `a` touches some tile of `b`.
pub fn touches(a: &[Rect], b: &[Rect]) -> bool {
    match (bbox(a), bbox(b)) {
        (Some(x), Some(y)) if x.x0 <= y.x1 && y.x0 <= x.x1 && x.y0 <= y.y1 && y.y0 <= x.y1 => {
            a.iter().any(|r| b.iter().any(|s| rect_touch(r, s)))
        }
        _ => false,
    }
}

/// Some tile of `a` shares area with some tile of `b`.
pub fn overlaps(a: &[Rect], b: &[Rect]) -> bool {
    match (bbox(a), bbox(b)) {
        (Some(x), Some(y)) if x.x0 < y.x1 && y.x0 < x.x1 && x.y0 < y.y1 && y.y0 < x.y1 => {
            a.iter().any(|r| b.iter().any(|s| rect_overlap(r, s)))
        }
        _ => false,
    }
}

/// `a` lies wholly within `b` (`a` disjoint tiles, `b` any).
pub fn covered_by(a: &[Rect], b: &[Rect]) -> bool {
    !a.is_empty() && not(a, b).is_empty()
}

/// Area of disjoint tiles.
pub fn area(t: &[Rect]) -> i64 {
    t.iter().map(|r| (r.x1 as i64 - r.x0 as i64) * (r.y1 as i64 - r.y0 as i64)).sum()
}

/// The one-unit strips just outside the region along its boundary edges facing one direction
/// (0 left, 1 right, 2 bottom, 3 top). Their area is the length of those boundary edges.
fn outside_strips(t: &[Rect], dir: u8) -> Tiles {
    let strips: Vec<Rect> = t
        .iter()
        .map(|r| match dir {
            0 => Rect { x0: r.x0 - 1, y0: r.y0, x1: r.x0, y1: r.y1 },
            1 => Rect { x0: r.x1, y0: r.y0, x1: r.x1 + 1, y1: r.y1 },
            2 => Rect { x0: r.x0, y0: r.y0 - 1, x1: r.x1, y1: r.y0 },
            _ => Rect { x0: r.x0, y0: r.y1, x1: r.x1, y1: r.y1 + 1 },
        })
        .collect();
    not(&merge(&strips), t)
}

/// Perimeter of a region (every boundary edge, holes included).
pub fn perimeter(t: &[Rect]) -> i64 {
    (0..4).map(|d| area(&outside_strips(t, d))).sum()
}

/// Length of the boundary of `a` along which `b` lies just outside `a` (the edges of `a` that `b`
/// abuts from outside): Calibre's `PERIM_CO(a, b)` reading.
pub fn perim_coincident(a: &[Rect], b: &[Rect]) -> i64 {
    (0..4).map(|d| area(&and(&outside_strips(a, d), b))).sum()
}

/// A point on or inside the region.
pub fn holds_point(t: &[Rect], x: i32, y: i32) -> bool {
    t.iter().any(|r| r.x0 <= x && x <= r.x1 && r.y0 <= y && y <= r.y1)
}

/// The holes of one polygon: the parts of its bounding box outside it that do not reach the box's edge.
pub fn holes(poly: &[Rect]) -> Vec<Tiles> {
    let Some(b) = bbox(poly) else { return Vec::new() };
    let frame = Rect { x0: b.x0 - 1, y0: b.y0 - 1, x1: b.x1 + 1, y1: b.y1 + 1 };
    polygons(&not(&[frame], poly))
        .into_iter()
        .filter(|h| {
            let hb = bbox(h).unwrap_or(frame);
            hb.x0 > frame.x0 && hb.y0 > frame.y0 && hb.x1 < frame.x1 && hb.y1 < frame.y1
        })
        .collect()
}

/// Grow by `d` (> 0) or shrink (< 0), square corners.
pub fn sized(t: &[Rect], d: i32) -> Tiles {
    vyges_layout::sizing::sized(t, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x0: i32, y0: i32, x1: i32, y1: i32) -> Rect {
        Rect { x0, y0, x1, y1 }
    }

    #[test]
    fn touch_needs_an_edge_not_a_corner() {
        assert!(rect_touch(&r(0, 0, 10, 10), &r(10, 0, 20, 10)), "shared edge");
        assert!(!rect_touch(&r(0, 0, 10, 10), &r(10, 10, 20, 20)), "corner only");
        assert!(!rect_overlap(&r(0, 0, 10, 10), &r(10, 0, 20, 10)), "abutting shares no area");
        assert!(rect_overlap(&r(0, 0, 10, 10), &r(5, 5, 20, 20)));
    }

    #[test]
    fn polygons_join_on_edges_only() {
        let p = polygons(&[r(0, 0, 10, 10), r(10, 0, 20, 5), r(20, 5, 30, 15)]);
        assert_eq!(p.len(), 2, "the third tile meets the second at a corner only: {p:?}");
        assert_eq!(p[0].len(), 2);
    }

    #[test]
    fn perimeter_and_coincident_length() {
        // a 10x4 gate with diffusion abutting on its left and right sides
        let gate = vec![r(0, 0, 10, 4)];
        let sd = vec![r(-5, 0, 0, 4), r(10, 0, 15, 4)];
        assert_eq!(perimeter(&gate), 28);
        assert_eq!(perim_coincident(&gate, &sd), 8, "the two 4-long sides");
        // an L shape: perimeter counts every edge once
        let l = merge(&[r(0, 0, 10, 2), r(0, 2, 2, 10)]);
        assert_eq!(perimeter(&l), 40);
    }

    #[test]
    fn holes_of_a_ring() {
        let ring = merge(&[r(0, 0, 10, 2), r(0, 8, 10, 10), r(0, 2, 2, 8), r(8, 2, 10, 8)]);
        let h = holes(&ring);
        assert_eq!(h.len(), 1);
        assert_eq!(area(&h[0]), 36);
        assert!(holes(&[r(0, 0, 5, 5)]).is_empty());
    }
}
