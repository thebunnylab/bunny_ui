use super::blit::Blitter;
use super::edge::{ACCURACY, Edge};
use super::fixed::{
    self, Fixed, MAX_S32, ONE, ceil_to_fixed, ceil_to_int, floor_to_fixed, floor_to_int,
    int_to_fixed, sat_add, sat_sub,
};
use crate::render::web::vector::raster::FillRule;

pub(crate) const HEAD: usize = 0;
pub(crate) const TAIL: usize = 1;

/// The longest row whose alphas a trapezoid row works out on the stack, plus one.
const SHORT_ROW: usize = 64;

const fn trapezoid_to_alpha(l1: Fixed, l2: Fixed) -> u8 {
    let area = (l1 + l2) / 2;
    (area >> 8) as u8
}

const fn partial_triangle_to_alpha(a: Fixed, b: Fixed) -> u8 {
    let area = (a >> 11).wrapping_mul(a >> 11).wrapping_mul(b >> 11);
    ((area >> 8) & 0xFF) as u8
}

const fn partial_alpha_by_height(alpha: u8, partial_height: Fixed) -> u8 {
    fixed::round_to_int((alpha as i32).wrapping_mul(partial_height)) as u8
}

const fn partial_alpha(alpha: u8, full_alpha: u8) -> u8 {
    ((alpha as i32 * full_alpha as i32) >> 8) as u8
}

const fn fixed_to_alpha(f: Fixed) -> u8 {
    partial_alpha_by_height(0xFF, f)
}

fn approximate_intersection(l1: Fixed, r1: Fixed, l2: Fixed, r2: Fixed) -> Fixed {
    let (l1, r1) = if l1 > r1 { (r1, l1) } else { (l1, r1) };
    let (l2, r2) = if l2 > r2 { (r2, l2) } else { (l2, r2) };
    (l1.max(l2) + r1.min(r2)) / 2
}

#[allow(
    clippy::cast_sign_loss,
    reason = "R is positive past the early returns"
)]
fn compute_alpha_above_line(alphas: &mut [u8], l: Fixed, r: Fixed, dy: Fixed, full_alpha: u8) {
    let big_r = ceil_to_int(r);
    if big_r == 0 {
        return;
    }
    if big_r == 1 {
        alphas[0] = partial_alpha((((big_r << 17) - l - r) >> 9) as u8, full_alpha);
        return;
    }
    let first = ONE - l;
    let last = r - ((big_r - 1) << 16);
    let first_h = fixed::mul(first, dy);
    alphas[0] = (fixed::mul(first, first_h) >> 9) as u8;
    let mut alpha16 = sat_add(first_h, dy >> 1);
    for alpha in &mut alphas[1..(big_r - 1) as usize] {
        *alpha = (alpha16 >> 8) as u8;
        alpha16 = sat_add(alpha16, dy);
    }
    alphas[(big_r - 1) as usize] = full_alpha.wrapping_sub(partial_triangle_to_alpha(last, dy));
}

#[allow(
    clippy::cast_sign_loss,
    reason = "R is positive past the early returns"
)]
fn compute_alpha_below_line(alphas: &mut [u8], l: Fixed, r: Fixed, dy: Fixed, full_alpha: u8) {
    let big_r = ceil_to_int(r);
    if big_r == 0 {
        return;
    }
    if big_r == 1 {
        alphas[0] = partial_alpha(trapezoid_to_alpha(l, r), full_alpha);
        return;
    }
    let first = ONE - l;
    let last = r - ((big_r - 1) << 16);
    let last_h = fixed::mul(last, dy);
    alphas[(big_r - 1) as usize] = (fixed::mul(last, last_h) >> 9) as u8;
    let mut alpha16 = sat_add(last_h, dy >> 1);
    let mut i = big_r - 2;
    while i > 0 {
        alphas[i as usize] = ((alpha16 >> 8) & 0xFF) as u8;
        alpha16 = sat_add(alpha16, dy);
        i -= 1;
    }
    alphas[0] = full_alpha.wrapping_sub(partial_triangle_to_alpha(first, dy));
}

fn blit_single_alpha(
    blitter: &mut Blitter,
    y: i32,
    x: i32,
    alpha: u8,
    full_alpha: u8,
    no_real: bool,
) {
    if blitter.is_mask() {
        if full_alpha == 0xFF && !no_real {
            blitter.mask_set(x, y, alpha);
        } else {
            blitter.mask_add(x, y, partial_alpha(alpha, full_alpha));
        }
    } else if full_alpha == 0xFF && !no_real {
        blitter.canvas.blit_v(x, y, 1, alpha);
    } else {
        blitter.add_pixel(x, y, partial_alpha(alpha, full_alpha));
    }
}

fn blit_two_alphas(
    blitter: &mut Blitter,
    y: i32,
    x: i32,
    a1: u8,
    a2: u8,
    full_alpha: u8,
    no_real: bool,
) {
    if blitter.is_mask() {
        blitter.mask_add(x, y, a1);
        blitter.mask_add(x + 1, y, a2);
    } else if full_alpha == 0xFF && !no_real {
        blitter.canvas.blit_anti_h2(x, y, a1, a2);
    } else {
        blitter.add_pixel(x, y, a1);
        blitter.add_pixel(x + 1, y, a2);
    }
}

fn blit_full_alpha(blitter: &mut Blitter, y: i32, x: i32, len: i32, full_alpha: u8, no_real: bool) {
    if blitter.is_mask() {
        blitter.mask_add_run(x, y, len, full_alpha);
    } else if full_alpha == 0xFF && !no_real {
        blitter.canvas.blit_h(x, y, len);
    } else {
        blitter.add_run(x, y, len, full_alpha);
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the row blitter it reproduces"
)]
#[allow(
    clippy::cast_sign_loss,
    reason = "rows are walked left to right from L"
)]
fn blit_aaa_trapezoid_row(
    blitter: &mut Blitter,
    y: i32,
    ul: Fixed,
    ur: Fixed,
    ll: Fixed,
    lr: Fixed,
    l_dy: Fixed,
    r_dy: Fixed,
    full_alpha: u8,
    no_real: bool,
) {
    let big_l = floor_to_int(ul);
    let big_r = ceil_to_int(lr);
    let len = big_r - big_l;
    if len == 1 {
        let alpha = trapezoid_to_alpha(ur - ul, lr - ll);
        blit_single_alpha(blitter, y, big_l, alpha, full_alpha, no_real);
        return;
    }
    let size = len.max(0) as usize;
    // short rows, the most, keep their alphas on the stack
    let (mut alphas_held, mut temp_held) = ([0_u8; SHORT_ROW], [0_u8; SHORT_ROW]);
    let (mut alphas_long, mut temp_long) = (Vec::new(), Vec::new());
    let (alphas, temp) = if size < SHORT_ROW {
        (&mut alphas_held[..=size], &mut temp_held[..=size])
    } else {
        alphas_long.resize(size + 1, 0);
        temp_long.resize(size + 1, 0);
        (&mut alphas_long[..], &mut temp_long[..])
    };
    alphas.fill(full_alpha);

    let u_l = floor_to_int(ul);
    let l_l = ceil_to_int(ll);
    if u_l + 2 == l_l {
        let first = int_to_fixed(u_l) + ONE - ul;
        let second = ll - ul - first;
        let a1 = full_alpha.wrapping_sub(partial_triangle_to_alpha(first, l_dy));
        let a2 = partial_triangle_to_alpha(second, l_dy);
        alphas[0] = alphas[0].saturating_sub(a1);
        alphas[1] = alphas[1].saturating_sub(a2);
    } else {
        let offset = (u_l - big_l) as usize;
        compute_alpha_below_line(
            &mut temp[offset..],
            ul - int_to_fixed(u_l),
            ll - int_to_fixed(u_l),
            l_dy,
            full_alpha,
        );
        for i in u_l..l_l {
            let index = (i - big_l) as usize;
            alphas[index] = alphas[index].saturating_sub(temp[index]);
        }
    }

    let u_r = floor_to_int(ur);
    let l_r = ceil_to_int(lr);
    if u_r + 2 == l_r {
        let first = int_to_fixed(u_r) + ONE - ur;
        let second = lr - ur - first;
        let a1 = partial_triangle_to_alpha(first, r_dy);
        let a2 = full_alpha.wrapping_sub(partial_triangle_to_alpha(second, r_dy));
        alphas[size - 2] = alphas[size - 2].saturating_sub(a1);
        alphas[size - 1] = alphas[size - 1].saturating_sub(a2);
    } else {
        let offset = (u_r - big_l) as usize;
        compute_alpha_above_line(
            &mut temp[offset..],
            ur - int_to_fixed(u_r),
            lr - int_to_fixed(u_r),
            r_dy,
            full_alpha,
        );
        for i in u_r..l_r {
            let index = (i - big_l) as usize;
            alphas[index] = alphas[index].saturating_sub(temp[index]);
        }
    }

    let alphas = &alphas[..size];
    if blitter.is_mask() {
        blitter.mask_add_alphas(big_l, y, alphas);
    } else if full_alpha == 0xFF && !no_real {
        blitter.canvas.blit_anti_h(big_l, y, alphas);
    } else {
        blitter.add_alphas(big_l, y, alphas);
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the row blitter it reproduces"
)]
fn blit_trapezoid_row(
    blitter: &mut Blitter,
    y: i32,
    ul: Fixed,
    ur: Fixed,
    ll: Fixed,
    lr: Fixed,
    l_dy: Fixed,
    r_dy: Fixed,
    full_alpha: u8,
    no_real: bool,
) {
    if ul > ur {
        return;
    }
    let (mut ll, mut lr) = (ll, lr);
    if ll > lr {
        ll = approximate_intersection(ul, ll, ur, lr);
        lr = ll;
    }
    if ul == ur && ll == lr {
        return;
    }
    let (ul, ll) = if ul > ll { (ll, ul) } else { (ul, ll) };
    let (ur, lr) = if ur > lr { (lr, ur) } else { (ur, lr) };

    let join_left = ceil_to_fixed(ll);
    let join_rite = floor_to_fixed(ur);
    if join_left <= join_rite {
        if ul < join_left {
            let len = ceil_to_int(join_left - ul);
            if len == 1 {
                let alpha = trapezoid_to_alpha(join_left - ul, join_left - ll);
                blit_single_alpha(blitter, y, ul >> 16, alpha, full_alpha, no_real);
            } else if len == 2 {
                let first = join_left - ONE - ul;
                let second = ll - ul - first;
                let a1 = partial_triangle_to_alpha(first, l_dy);
                let a2 = full_alpha.wrapping_sub(partial_triangle_to_alpha(second, l_dy));
                blit_two_alphas(blitter, y, ul >> 16, a1, a2, full_alpha, no_real);
            } else {
                blit_aaa_trapezoid_row(
                    blitter, y, ul, join_left, ll, join_left, l_dy, MAX_S32, full_alpha, no_real,
                );
            }
        }
        if join_left < join_rite {
            blit_full_alpha(
                blitter,
                y,
                floor_to_int(join_left),
                floor_to_int(join_rite - join_left),
                full_alpha,
                no_real,
            );
        }
        if lr > join_rite {
            let len = ceil_to_int(lr - join_rite);
            if len == 1 {
                let alpha = trapezoid_to_alpha(ur - join_rite, lr - join_rite);
                blit_single_alpha(blitter, y, join_rite >> 16, alpha, full_alpha, no_real);
            } else if len == 2 {
                let first = join_rite + ONE - ur;
                let second = lr - ur - first;
                let a1 = full_alpha.wrapping_sub(partial_triangle_to_alpha(first, r_dy));
                let a2 = partial_triangle_to_alpha(second, r_dy);
                blit_two_alphas(blitter, y, join_rite >> 16, a1, a2, full_alpha, no_real);
            } else {
                blit_aaa_trapezoid_row(
                    blitter, y, join_rite, ur, join_rite, lr, MAX_S32, r_dy, full_alpha, no_real,
                );
            }
        }
    } else {
        blit_aaa_trapezoid_row(blitter, y, ul, ur, ll, lr, l_dy, r_dy, full_alpha, no_real);
    }
}

fn smooth_curve(edge: &Edge, next: &Edge) -> bool {
    if edge.curve_count < 0 {
        let c = &edge.cubic;
        let ddshift = u32::from(edge.curve_shift);
        return (c.cdx.wrapping_abs() >> 1) >= (c.cddx.wrapping_abs() >> ddshift)
            && (c.cdy.wrapping_abs() >> 1) >= (c.cddy.wrapping_abs() >> ddshift)
            && (c.cdy.wrapping_sub(c.cddy >> ddshift) >> c.to_fixed_shift) >= ONE;
    }
    if edge.curve_count > 0 {
        let q = &edge.quad;
        return (q.qdx.wrapping_abs() >> 1) >= q.qddx.wrapping_abs()
            && (q.qdy.wrapping_abs() >> 1) >= q.qddy.wrapping_abs()
            && (q.qdy.wrapping_sub(q.qddy) >> edge.curve_shift) >= ONE;
    }
    sat_sub(next.dx, edge.dx).wrapping_abs() <= ONE
        && next.lower_y.wrapping_sub(next.upper_y) >= ONE
}

fn smooth_enough(edges: &[Edge], left: usize, rite: usize, curr: usize, stop_y: i32) -> bool {
    if edges[curr].upper_y >= fixed::shl(stop_y, 16) {
        return false;
    }
    let (l, r) = (&edges[left], &edges[rite]);
    if l.lower_y.wrapping_add(ONE) < r.lower_y {
        return smooth_curve(l, &edges[curr]);
    } else if l.lower_y > r.lower_y.wrapping_add(ONE) {
        return smooth_curve(r, &edges[curr]);
    }
    let mut curr = curr;
    let mut next_curr = edges[curr].next;
    if edges[next_curr].upper_y >= stop_y << 16 {
        return false;
    }
    if edges[next_curr].upper_x < edges[curr].upper_x {
        std::mem::swap(&mut curr, &mut next_curr);
    }
    smooth_curve(l, &edges[curr]) && smooth_curve(r, &edges[next_curr])
}

#[allow(
    clippy::too_many_lines,
    reason = "one walker, kept whole to follow Skia line by line"
)]
pub(crate) fn walk_convex(
    edges: &mut [Edge],
    blitter: &mut Blitter,
    stop_y: i32,
    left_bound: Fixed,
    rite_bound: Fixed,
) {
    let mut left_e = edges[HEAD].next;
    let mut rite_e = edges[left_e].next;
    let mut curr_e = edges[rite_e].next;
    let mut y = edges[left_e].upper_y.max(edges[rite_e].upper_y);

    loop {
        while edges[left_e].lower_y <= y {
            if !edges[left_e].update() {
                if floor_to_int(edges[curr_e].upper_y) >= stop_y {
                    return;
                }
                left_e = curr_e;
                curr_e = edges[curr_e].next;
            }
        }
        while edges[rite_e].lower_y <= y {
            if !edges[rite_e].update() {
                if floor_to_int(edges[curr_e].upper_y) >= stop_y {
                    return;
                }
                rite_e = curr_e;
                curr_e = edges[curr_e].next;
            }
        }
        if floor_to_int(y) >= stop_y {
            return;
        }
        edges[left_e].go_y(y);
        edges[rite_e].go_y(y);
        {
            let (l, r) = (&edges[left_e], &edges[rite_e]);
            if l.x > r.x || (l.x == r.x && l.dx > r.dx) {
                std::mem::swap(&mut left_e, &mut rite_e);
            }
        }

        let mut local_bot = edges[left_e].lower_y.min(edges[rite_e].lower_y);
        if smooth_enough(edges, left_e, rite_e, curr_e, stop_y) {
            local_bot = ceil_to_fixed(local_bot);
        }
        local_bot = local_bot.min(int_to_fixed(stop_y));

        let mut left = left_bound.max(edges[left_e].x);
        let d_left = edges[left_e].dx;
        let mut rite = rite_bound.min(edges[rite_e].x);
        let d_rite = edges[rite_e].dx;
        if (d_left | d_rite) == 0 {
            walk_rect(blitter, y, local_bot, left, rite);
        } else {
            const SNAP_DIGIT: Fixed = ONE >> 4;
            const SNAP_HALF: Fixed = SNAP_DIGIT >> 1;
            const SNAP_MASK: Fixed = -1 ^ (SNAP_DIGIT - 1);
            left += SNAP_HALF;
            rite += SNAP_HALF;
            let l_dy = edges[left_e].dy;
            let r_dy = edges[rite_e].dy;

            let mut count = ceil_to_int(local_bot) - floor_to_int(y);
            if count > 1 {
                if (y & -0x1_0000) != y {
                    count -= 1;
                    let next_y = ceil_to_fixed(y + 1);
                    let dy = next_y - y;
                    let next_left = left + fixed::mul(d_left, dy);
                    let next_rite = rite + fixed::mul(d_rite, dy);
                    blit_trapezoid_row(
                        blitter,
                        y >> 16,
                        left & SNAP_MASK,
                        rite & SNAP_MASK,
                        next_left & SNAP_MASK,
                        next_rite & SNAP_MASK,
                        l_dy,
                        r_dy,
                        partial_alpha_by_height(0xFF, dy),
                        false,
                    );
                    blitter.flush_if_y_changed(y, next_y);
                    left = next_left;
                    rite = next_rite;
                    y = next_y;
                }
                while count > 1 {
                    count -= 1;
                    let next_y = y + ONE;
                    let next_left = left + d_left;
                    let next_rite = rite + d_rite;
                    blit_trapezoid_row(
                        blitter,
                        y >> 16,
                        left & SNAP_MASK,
                        rite & SNAP_MASK,
                        next_left & SNAP_MASK,
                        next_rite & SNAP_MASK,
                        l_dy,
                        r_dy,
                        0xFF,
                        false,
                    );
                    blitter.flush_if_y_changed(y, next_y);
                    left = next_left;
                    rite = next_rite;
                    y = next_y;
                }
            }
            let dy = local_bot - y;
            let next_left = (left + fixed::mul(d_left, dy)).max(left_bound + SNAP_HALF);
            let next_rite = (rite + fixed::mul(d_rite, dy)).min(rite_bound + SNAP_HALF);
            blit_trapezoid_row(
                blitter,
                y >> 16,
                left & SNAP_MASK,
                rite & SNAP_MASK,
                next_left & SNAP_MASK,
                next_rite & SNAP_MASK,
                l_dy,
                r_dy,
                partial_alpha_by_height(0xFF, dy),
                false,
            );
            blitter.flush_if_y_changed(y, local_bot);
            left = next_left - SNAP_HALF;
            rite = next_rite - SNAP_HALF;
        }
        y = local_bot;
        edges[left_e].x = left;
        edges[rite_e].x = rite;
        edges[left_e].y = y;
        edges[rite_e].y = y;
    }
}

fn walk_rect(blitter: &mut Blitter, y: Fixed, local_bot: Fixed, left: Fixed, rite: Fixed) {
    let full_left = ceil_to_int(left);
    let full_rite = floor_to_int(rite);
    let partial_left = int_to_fixed(full_left) - left;
    let partial_rite = rite - int_to_fixed(full_rite);
    let full_top = ceil_to_int(y);
    let full_bot = floor_to_int(local_bot);
    let mut partial_top = int_to_fixed(full_top) - y;
    let mut partial_bot = local_bot - int_to_fixed(full_bot);
    if full_top > full_bot {
        partial_top -= ONE - partial_bot;
        partial_bot = 0;
    }
    if full_rite >= full_left {
        if partial_top > 0 {
            if partial_left > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_top, partial_left));
                blitter.add_pixel(full_left - 1, full_top - 1, alpha);
            }
            blitter.add_run(
                full_left,
                full_top - 1,
                full_rite - full_left,
                fixed_to_alpha(partial_top),
            );
            if partial_rite > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_top, partial_rite));
                blitter.add_pixel(full_rite, full_top - 1, alpha);
            }
            blitter.flush_if_y_changed(y, y + partial_top);
        }
        if full_bot > full_top
            && (full_rite > full_left
                || fixed_to_alpha(partial_left) > 0
                || fixed_to_alpha(partial_rite) > 0)
        {
            blitter.real_anti_rect(
                full_left - 1,
                full_top,
                full_rite - full_left,
                full_bot - full_top,
                fixed_to_alpha(partial_left),
                fixed_to_alpha(partial_rite),
            );
        }
        if partial_bot > 0 {
            if partial_left > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_bot, partial_left));
                blitter.add_pixel(full_left - 1, full_bot, alpha);
            }
            blitter.add_run(
                full_left,
                full_bot,
                full_rite - full_left,
                fixed_to_alpha(partial_bot),
            );
            if partial_rite > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_bot, partial_rite));
                blitter.add_pixel(full_rite, full_bot, alpha);
            }
        }
    } else {
        let width = rite - left;
        if width > 0 {
            if partial_top > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_top, width));
                blitter.add_run(full_left - 1, full_top - 1, 1, alpha);
                blitter.flush_if_y_changed(y, y + partial_top);
            }
            if full_bot > full_top {
                blitter.real_v(
                    full_left - 1,
                    full_top,
                    full_bot - full_top,
                    fixed_to_alpha(width),
                );
            }
            if partial_bot > 0 {
                let alpha = fixed_to_alpha(fixed::mul(partial_bot, width));
                blitter.add_run(full_left - 1, full_bot, 1, alpha);
            }
        }
    }
}

fn remove_edge(edges: &mut [Edge], edge: usize) {
    let (prev, next) = (edges[edge].prev, edges[edge].next);
    edges[prev].next = next;
    edges[next].prev = prev;
}

fn insert_edge_after(edges: &mut [Edge], edge: usize, after: usize) {
    let next = edges[after].next;
    edges[edge].prev = after;
    edges[edge].next = next;
    edges[next].prev = edge;
    edges[after].next = edge;
}

fn backward_insert_edge_based_on_x(edges: &mut [Edge], edge: usize) {
    let x = edges[edge].x;
    let mut prev = edges[edge].prev;
    while edges[prev].prev != usize::MAX && edges[prev].x > x {
        prev = edges[prev].prev;
    }
    if edges[prev].next != edge {
        remove_edge(edges, edge);
        insert_edge_after(edges, edge, prev);
    }
}

fn backward_insert_start(edges: &[Edge], prev: usize, x: Fixed) -> usize {
    let mut prev = prev;
    while edges[prev].prev != usize::MAX && edges[prev].x > x {
        prev = edges[prev].prev;
    }
    prev
}

fn update_next_next_y(y: Fixed, next_y: Fixed, next_next_y: &mut Fixed) {
    if y > next_y && y < *next_next_y {
        *next_next_y = y;
    }
}

fn check_intersection(edges: &[Edge], edge: usize, next_y: Fixed, next_next_y: &mut Fixed) {
    let prev = edges[edge].prev;
    if edges[prev].prev != usize::MAX
        && edges[prev].x.wrapping_add(edges[prev].dx) > edges[edge].x.wrapping_add(edges[edge].dx)
    {
        *next_next_y = next_y + (ONE >> ACCURACY);
    }
}

fn check_intersection_fwd(edges: &[Edge], edge: usize, next_y: Fixed, next_next_y: &mut Fixed) {
    let next = edges[edge].next;
    if edges[next].next != usize::MAX
        && edges[edge].x.wrapping_add(edges[edge].dx) > edges[next].x.wrapping_add(edges[next].dx)
    {
        *next_next_y = next_y + (ONE >> ACCURACY);
    }
}

fn insert_new_edges(edges: &mut [Edge], new_edge: usize, y: Fixed, next_next_y: &mut Fixed) {
    let mut new_edge = new_edge;
    if edges[new_edge].upper_y > y {
        update_next_next_y(edges[new_edge].upper_y, y, next_next_y);
        return;
    }
    let prev = edges[new_edge].prev;
    if edges[prev].x <= edges[new_edge].x {
        while edges[new_edge].upper_y <= y {
            check_intersection(edges, new_edge, y, next_next_y);
            update_next_next_y(edges[new_edge].lower_y, y, next_next_y);
            new_edge = edges[new_edge].next;
        }
        update_next_next_y(edges[new_edge].upper_y, y, next_next_y);
        return;
    }
    let mut start = backward_insert_start(edges, prev, edges[new_edge].x);
    loop {
        let next = edges[new_edge].next;
        let mut already = false;
        loop {
            if edges[start].next == new_edge {
                already = true;
                break;
            }
            let after = edges[start].next;
            if edges[after].x >= edges[new_edge].x {
                break;
            }
            start = after;
        }
        if !already {
            remove_edge(edges, new_edge);
            insert_edge_after(edges, new_edge, start);
        }
        check_intersection(edges, new_edge, y, next_next_y);
        check_intersection_fwd(edges, new_edge, y, next_next_y);
        update_next_next_y(edges[new_edge].lower_y, y, next_next_y);
        start = new_edge;
        new_edge = next;
        if edges[new_edge].upper_y > y {
            break;
        }
    }
    update_next_next_y(edges[new_edge].upper_y, y, next_next_y);
}

fn edges_too_close(edges: &[Edge], prev: usize, next: usize, lower_y: Fixed) -> bool {
    prev != usize::MAX
        && next != usize::MAX
        && edges[next].upper_y < lower_y
        && edges[prev].x.wrapping_add(ONE)
            >= edges[next].x.wrapping_sub(edges[next].dx.wrapping_abs())
}

const fn rite_too_close(prev_rite: i32, ul: Fixed, ll: Fixed) -> bool {
    prev_rite > floor_to_int(ul) || prev_rite > floor_to_int(ll)
}

#[allow(
    clippy::too_many_lines,
    reason = "one walker, kept whole to follow Skia line by line"
)]
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the walker it reproduces"
)]
pub(crate) fn walk_edges(
    edges: &mut [Edge],
    rule: FillRule,
    blitter: &mut Blitter,
    start_y: i32,
    stop_y: i32,
    left_clip: Fixed,
    right_clip: Fixed,
    (skip_intersect, force_rle): (bool, bool),
) {
    edges[HEAD].x = left_clip;
    edges[HEAD].upper_x = left_clip;
    edges[TAIL].x = right_clip;
    edges[TAIL].upper_x = right_clip;
    let mut y = edges[edges[HEAD].next].upper_y.max(int_to_fixed(start_y));
    let mut next_next_y = MAX_S32;
    {
        let mut edge = edges[HEAD].next;
        while edges[edge].upper_y <= y {
            edges[edge].go_y(y);
            update_next_next_y(edges[edge].lower_y, y, &mut next_next_y);
            edge = edges[edge].next;
        }
        update_next_next_y(edges[edge].upper_y, y, &mut next_next_y);
    }
    let winding_mask = if rule == FillRule::EvenOdd { 1 } else { -1 };

    loop {
        let mut w: i32 = 0;
        let mut in_interval = false;
        let mut prev_x = edges[HEAD].x;
        let mut next_y = next_next_y.min(ceil_to_fixed(y + 1));
        let mut curr_e = edges[HEAD].next;
        let mut left_e = HEAD;
        let mut left = left_clip;
        let mut left_dy = 0;
        let mut prev_rite = floor_to_int(left_clip);
        next_next_y = MAX_S32;

        let mut y_shift = 0;
        if (next_y - y) & (ONE >> 2) != 0 {
            y_shift = 2;
            next_y = y + (ONE >> 2);
        } else if (next_y - y) & (ONE >> 1) != 0 {
            y_shift = 1;
        }
        let full_alpha = fixed_to_alpha(next_y - y);
        // Under `SkAAClip` every alpha goes through the additive blitter, scaled by the row's
        // full alpha, even a full row's.
        let no_real = force_rle;

        while edges[curr_e].upper_y <= y {
            w += i32::from(edges[curr_e].winding);
            let prev_in_interval = in_interval;
            in_interval = (w & winding_mask) != 0;
            let is_left = in_interval && !prev_in_interval;
            let is_rite = !in_interval && prev_in_interval;

            if is_rite {
                let rite = edges[curr_e].x;
                edges[curr_e].go_y_shift(next_y, y_shift);
                let next_left = left_clip.max(edges[left_e].x);
                let rite = right_clip.min(rite);
                let next_rite = right_clip.min(edges[curr_e].x);
                let close = no_real
                    || (full_alpha == 0xFF
                        && (rite_too_close(prev_rite, left, edges[left_e].x)
                            || edges_too_close(edges, curr_e, edges[curr_e].next, next_y)));
                blit_trapezoid_row(
                    blitter,
                    y >> 16,
                    left,
                    rite,
                    next_left,
                    next_rite,
                    left_dy,
                    edges[curr_e].dy,
                    full_alpha,
                    close,
                );
                prev_rite = ceil_to_int(rite.max(edges[curr_e].x));
            } else {
                if is_left {
                    left = edges[curr_e].x.max(left_clip);
                    left_dy = edges[curr_e].dy;
                    left_e = curr_e;
                }
                edges[curr_e].go_y_shift(next_y, y_shift);
            }

            let next = edges[curr_e].next;
            while edges[curr_e].lower_y <= next_y {
                let edge = &mut edges[curr_e];
                let more = match edge.curve_count.cmp(&0) {
                    std::cmp::Ordering::Less => {
                        edge.keep_continuous_cubic();
                        edge.update_cubic()
                    }
                    std::cmp::Ordering::Greater => {
                        edge.keep_continuous_quad();
                        edge.update_quadratic()
                    }
                    std::cmp::Ordering::Equal => false,
                };
                if !more {
                    break;
                }
            }

            if edges[curr_e].lower_y <= next_y {
                remove_edge(edges, curr_e);
            } else {
                update_next_next_y(edges[curr_e].lower_y, next_y, &mut next_next_y);
                let new_x = edges[curr_e].x;
                if new_x < prev_x {
                    backward_insert_edge_based_on_x(edges, curr_e);
                } else {
                    prev_x = new_x;
                }
                if !skip_intersect {
                    check_intersection(edges, curr_e, next_y, &mut next_next_y);
                }
            }
            curr_e = next;
        }

        if in_interval {
            let close = no_real
                || (full_alpha == 0xFF
                    && edges_too_close(edges, edges[left_e].prev, left_e, next_y));
            blit_trapezoid_row(
                blitter,
                y >> 16,
                left,
                right_clip,
                left_clip.max(edges[left_e].x),
                right_clip,
                left_dy,
                0,
                full_alpha,
                close,
            );
        }

        if force_rle {
            blitter.flush_if_y_changed(y, next_y);
        }

        y = next_y;
        if y >= int_to_fixed(stop_y) {
            break;
        }
        insert_new_edges(edges, curr_e, y, &mut next_next_y);
    }
}
