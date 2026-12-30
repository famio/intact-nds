//! Cutting polygons to the view volume.

use intact_state::snapshot;

use crate::geometry::CORNERS;

/// A corner of a polygon before it is on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Corner {
    /// x, y, z and w, in the volume while the first three are within -w and w.
    pub at: [i32; 4],
    pub color: [i32; 3],
    pub texture: [i32; 2],
}
snapshot!(Corner {
    at: [i32; 4],
    color: [i32; 3],
    texture: [i32; 2],
});

pub struct Clipped {
    corners: [Corner; CORNERS],
    count: usize,
    /// Whether nothing was cut off.
    pub whole: bool,
}

impl Clipped {
    pub fn corners(&self) -> &[Corner] {
        &self.corners[..self.count]
    }
}

/// How far within the plane `axis` = `sign` x w the corner is, below 0 past it.
fn inside(corner: &Corner, axis: usize, sign: i64) -> i64 {
    corner.at[3] as i64 - sign * corner.at[axis] as i64
}

/// The part of a polygon of three or four corners in the view volume, `None` when there is none
/// or when it goes past the far plane and may not.
pub fn clip(polygon: &[Corner], past_far: bool) -> Option<Clipped> {
    let mut out = Clipped { corners: [Corner::default(); CORNERS], count: polygon.len(), whole: true };
    out.corners[..polygon.len()].copy_from_slice(polygon);
    // The far plane first, then the near one.
    for (axis, sign) in [(2, 1), (2, -1), (1, 1), (1, -1), (0, 1), (0, -1)] {
        let past = out.corners().iter().filter(|corner| inside(corner, axis, sign) < 0).count();
        if past == 0 {
            continue;
        }
        if past == out.count || (axis, sign) == (2, 1) && !past_far {
            return None;
        }
        out.whole = false;
        cut(&mut out, axis, sign);
        if out.count < 3 {
            return None;
        }
    }
    // The one point all planes go through.
    let seen = out.corners().iter().all(|corner| corner.at[3] > 0);
    seen.then_some(out)
}

/// Cuts off what is past a plane.
fn cut(polygon: &mut Clipped, axis: usize, sign: i64) {
    let from = polygon.corners;
    let count = polygon.count;
    let mut kept = 0;
    let mut keep = |corner: Corner| {
        // A shape with crossed sides can come to more.
        if kept < CORNERS {
            polygon.corners[kept] = corner;
            kept += 1;
        }
    };
    for n in 0..count {
        let (corner, next) = (&from[n], &from[(n + 1) % count]);
        let depths = [inside(corner, axis, sign), inside(next, axis, sign)];
        if depths[0] >= 0 {
            keep(*corner);
        }
        // The side is cut from within, whichever way it goes, so that two polygons that share
        // it get the same corner.
        match depths.map(|depth| depth >= 0) {
            [true, false] => keep(crossing(corner, next, depths[0], depths[1], axis, sign)),
            [false, true] => keep(crossing(next, corner, depths[1], depths[0], axis, sign)),
            _ => {}
        }
    }
    polygon.count = kept;
}

/// Where the side from a corner within the plane to one past it goes through.
fn crossing(from: &Corner, to: &Corner, within: i64, past: i64, axis: usize, sign: i64) -> Corner {
    let whole = within - past;
    // For the products to fit.
    let shift = (64 - whole.leading_zeros()).saturating_sub(29);
    let (part, whole) = (within >> shift, (whole >> shift).max(1));
    let between = |a: i32, b: i32| (a as i64 + (b as i64 - a as i64) * part / whole) as i32;
    let mut corner = Corner {
        at: std::array::from_fn(|n| between(from.at[n], to.at[n])),
        color: std::array::from_fn(|n| between(from.color[n], to.color[n])),
        texture: std::array::from_fn(|n| between(from.texture[n], to.texture[n])),
    };
    corner.at[axis] = (sign * corner.at[3] as i64) as i32;
    corner
}
