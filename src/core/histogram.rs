/// Fast 256-bin RGB + Rec.709 luminance histogram computed lazily only when the Info HUD is open.
#[derive(Debug, Clone)]
pub struct HistogramData {
    pub r: [u32; 256],
    pub g: [u32; 256],
    pub b: [u32; 256],
    pub luma: [u32; 256],
    #[cfg_attr(not(windows), allow(dead_code))]
    pub peak: u32,
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Computes an RGB + luminance histogram over BGRA8 pixels.
/// Uses strided sampling on images larger than ~512K pixels so even 60 MP images finish in < 0.3 ms.
pub fn compute_histogram(bgra: &[u8], width: u32, height: u32) -> HistogramData {
    let mut r = [0u32; 256];
    let mut g = [0u32; 256];
    let mut b = [0u32; 256];
    let mut luma = [0u32; 256];

    let pixel_count = (width as usize).saturating_mul(height as usize).min(bgra.len() / 4);
    if pixel_count == 0 {
        return HistogramData {
            r,
            g,
            b,
            luma,
            peak: 1,
        };
    }

    let mut step = if pixel_count > 512_000 {
        (pixel_count / 256_000).max(1)
    } else {
        1
    };
    // A step sharing a factor with the width would only ever sample some of the columns.
    while gcd(step, width as usize) != 1 {
        step += 1;
    }

    let mut i = 0usize;
    while i < pixel_count {
        let off = i * 4;
        i += step;
        // Pixels are premultiplied: skip invisible ones and undo the darkening of the rest.
        let alpha = usize::from(bgra[off + 3]);
        if alpha == 0 {
            continue;
        }
        let straight = |v: u8| ((usize::from(v) * 255 + alpha / 2) / alpha).min(255);
        let bv = straight(bgra[off]);
        let gv = straight(bgra[off + 1]);
        let rv = straight(bgra[off + 2]);
        let y = (54 * rv + 183 * gv + 19 * bv) >> 8;
        b[bv] += 1;
        g[gv] += 1;
        r[rv] += 1;
        luma[y.min(255)] += 1;
    }

    // Use inner bins (1..255) for peak scaling when possible so pure black/white clipping
    // doesn't flatten the rest of the tonal curve.
    let mut inner_max = 0u32;
    let mut all_max = 0u32;
    for bin in 0..256 {
        let m = r[bin].max(g[bin]).max(b[bin]).max(luma[bin]);
        if m > all_max {
            all_max = m;
        }
        if bin > 0 && bin < 255 && m > inner_max {
            inner_max = m;
        }
    }
    let peak = if inner_max > 0 {
        inner_max
    } else {
        all_max.max(1)
    };

    HistogramData {
        r,
        g,
        b,
        luma,
        peak,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_histogram_counts_bgra_channels_and_luma() {
        // 4 pixels: 2 pure red, 1 pure green, 1 pure blue (BGRA order)
        let bgra = vec![
            0, 0, 255, 255, // red
            0, 0, 255, 255, // red
            0, 255, 0, 255, // green
            255, 0, 0, 255, // blue
        ];
        let h = compute_histogram(&bgra, 2, 2);
        assert_eq!(h.r[255], 2);
        assert_eq!(h.r[0], 2);
        assert_eq!(h.g[255], 1);
        assert_eq!(h.b[255], 1);
        assert_eq!(h.luma[(54 * 255) >> 8], 2);
        assert_eq!(h.luma[(183 * 255) >> 8], 1);
        assert_eq!(h.luma[(19 * 255) >> 8], 1);
        assert!(h.peak >= 1);
    }

    #[test]
    fn histogram_ignores_transparent_pixels_and_samples_every_column() {
        // Transparent, and 50% white (premultiplied).
        let h = compute_histogram(&[0, 0, 0, 0, 128, 128, 128, 128], 2, 1);
        assert_eq!((h.r[0], h.r[255]), (0, 1));

        // Only every fourth column is black; a step of 4 over 1024 columns used to see just those.
        let bgra: Vec<u8> = (0..1024 * 1024)
            .flat_map(|i| if i % 4 == 0 { [0, 0, 0, 255] } else { [200, 200, 200, 255] })
            .collect();
        let h = compute_histogram(&bgra, 1024, 1024);
        assert!(h.r[200] > 2 * h.r[0], "{} vs {}", h.r[200], h.r[0]);
    }
}
