//! YUV 4:2:0 to 0x00RRGGBB pixels (the window's format) for the decoded video.
//! openh264's own converter repeats each colour (chroma) sample over 2x2
//! pixels, which makes coloured edges and text look blocky; here chroma is
//! upsampled bilinearly (the standard 3:1 weights for 2x). The colour maths is
//! openh264's: limited-range BT.601, which our launch spec asks for
//! ("yuvCoefficient":"bt601").

/// A plane: its bytes, row stride, and distance between samples (1 for planar
/// I420 from openh264; 2 for the interleaved U/V of NV12 from Media Foundation).
pub type Plane<'a> = (&'a [u8], usize, usize);

/// Every chroma row upsampled 2x horizontally, values x4 (weights 3:1).
fn widen_rows((plane, stride, step): Plane, (cw, ch): (usize, usize), w: usize) -> Vec<u16> {
    let mut out = vec![0u16; ch * w];
    for r in 0..ch {
        let row = &plane[r * stride..];
        let at = |cx: usize| row[cx * step] as u16;
        let dst = &mut out[r * w..][..w];
        for cx in 0..cw {
            let c = 3 * at(cx);
            // Even pixels lean towards the left neighbour, odd ones to the right.
            dst[2 * cx] = c + at(cx.saturating_sub(1));
            if 2 * cx + 1 < w {
                dst[2 * cx + 1] = c + at((cx + 1).min(cw - 1));
            }
        }
    }
    out
}

/// `planes` are Y, U, V; `(w, h)` is the picture size.
/// Spreads the work over the CPU's cores: on one core 1080p took 6.5 ms, too
/// much next to a ~10 ms decode within a 16.7 ms frame.
pub fn yuv420_to_pixels(planes: [Plane; 3], (w, h): (usize, usize)) -> Vec<u32> {
    let chroma = (w.div_ceil(2), h.div_ceil(2));
    let (u, v) = std::thread::scope(|s| {
        let u = s.spawn(|| widen_rows(planes[1], chroma, w));
        let v = widen_rows(planes[2], chroma, w);
        (u.join().expect("widen thread"), v)
    });
    let mut out = vec![0u32; w * h];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let rows_per_thread = h.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (i, chunk) in out.chunks_mut(rows_per_thread * w).enumerate() {
            let (u, v) = (&u, &v);
            s.spawn(move || convert_rows(planes, w, chroma.1, (u, v), i * rows_per_thread, chunk));
        }
    });
    out
}

/// Converts the output rows starting at `first_row` into `out`.
fn convert_rows(planes: [Plane; 3], w: usize, ch: usize, (u, v): (&[u16], &[u16]), first_row: usize, out: &mut [u32]) {
    for (k, px) in out.chunks_exact_mut(w).enumerate() {
        let row = first_row + k;
        // Same 3:1 weighting vertically: even rows lean up, odd rows down.
        let near = row / 2;
        let far = if row % 2 == 0 { near.saturating_sub(1) } else { (near + 1).min(ch - 1) };
        let (un, uf) = (&u[near * w..][..w], &u[far * w..][..w]);
        let (vn, vf) = (&v[near * w..][..w], &v[far * w..][..w]);
        let ys = &planes[0].0[row * planes[0].1..][..w];
        for (i, o) in px.iter_mut().enumerate() {
            // Values are x16 now; round and remove the scale.
            let cu = ((3 * un[i] + uf[i] + 8) >> 4) as i32 - 128;
            let cv = ((3 * vn[i] + vf[i] + 8) >> 4) as i32 - 128;
            // Fixed-point BT.601 limited range: 255/219, 1.596, 0.392, 0.813, 2.017 (x256).
            let c = 298 * (ys[i] as i32 - 16) + 128;
            let r = ((c + 409 * cv) >> 8).clamp(0, 255) as u32;
            let g = ((c - 100 * cu - 208 * cv) >> 8).clamp(0, 255) as u32;
            let b = ((c + 516 * cu) >> 8).clamp(0, 255) as u32;
            *o = r << 16 | g << 8 | b;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_bt601_and_smooths_chroma() {
        // 4x2 picture, mid grey, with strides wider than the planes.
        let y = [126u8; 6 * 2];
        let grey = yuv420_to_pixels([(&y, 6, 1), (&[128, 128, 0], 3, 1), (&[128, 128, 0], 3, 1)], (4, 2));
        assert!(grey.iter().all(|&p| p == 0x808080), "openh264's formula also gives 128 here");

        // A hard colour edge between the two chroma samples comes out graded, not stepped.
        let red = yuv420_to_pixels([(&y, 6, 1), (&[128, 128, 0], 3, 1), (&[128, 160, 0], 3, 1)], (4, 2));
        let reds: Vec<u32> = red.iter().take(4).map(|p| p >> 16).collect();
        assert!(reds[0] < reds[1] && reds[1] < reds[2] && reds[2] < reds[3], "graded: {reds:?}");

        // The same edge as NV12 (U and V interleaved) gives the same picture.
        let uv = [128, 128, 128, 160, 0, 0];
        let nv12 = yuv420_to_pixels([(&y, 6, 1), (&uv, 6, 2), (&uv[1..], 6, 2)], (4, 2));
        assert_eq!(nv12, red);
    }

    #[test]
    fn converts_1080p_fast_enough_for_60_fps() {
        let (w, h) = (1920, 1080);
        let (y, c) = (vec![100u8; w * h], vec![140u8; w / 2 * h / 2]);
        let start = std::time::Instant::now();
        let pixels = yuv420_to_pixels([(&y, w, 1), (&c, w / 2, 1), (&c, w / 2, 1)], (w, h));
        let took = start.elapsed();
        assert_eq!(pixels.len(), w * h);
        // Only meaningful in an optimized build (cargo test --release).
        if !cfg!(debug_assertions) {
            assert!(took.as_millis() < 4, "1080p conversion took {took:?}");
        }
    }
}
