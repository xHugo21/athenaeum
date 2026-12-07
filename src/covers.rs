use std::collections::HashMap;
use std::path::Path;

pub fn spine_colors(path: &Path) -> (String, String) {
    let Ok(image) = image::open(path) else {
        return (String::new(), String::new());
    };
    let thumb = image.thumbnail(64, 96).to_rgb8();

    let mut buckets: HashMap<u32, (u64, [u64; 3])> = HashMap::new();
    for pixel in thumb.pixels() {
        let [r, g, b] = pixel.0;
        let key = ((r as u32 >> 3) << 10) | ((g as u32 >> 3) << 5) | (b as u32 >> 3);
        let entry = buckets.entry(key).or_insert((0, [0, 0, 0]));
        entry.0 += 1;
        entry.1[0] += r as u64;
        entry.1[1] += g as u64;
        entry.1[2] += b as u64;
    }

    let mut clusters: Vec<(u64, [i64; 3])> = buckets
        .values()
        .map(|(count, sums)| {
            (
                *count,
                [
                    (sums[0] / count) as i64,
                    (sums[1] / count) as i64,
                    (sums[2] / count) as i64,
                ],
            )
        })
        .collect();
    clusters.sort_by(|a, b| b.0.cmp(&a.0));
    clusters.truncate(8);

    let mut best = [0i64; 3];
    let mut best_score = -1.0;
    for (count, [r, g, b]) in clusters {
        let (rf, gf, bf) = (r as f64, g as f64, b as f64);
        let luma = (0.299 * rf + 0.587 * gf + 0.114 * bf) / 255.0;
        let saturation = (rf.max(gf).max(bf) - rf.min(gf).min(bf)) / 255.0;
        let score = count as f64 * (saturation + 0.25) * (1.0 - (luma - 0.42).abs());
        if score > best_score {
            best_score = score;
            best = [r, g, b];
        }
    }

    let [r, g, b] = best;
    let fg = if 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64 > 158.0 {
        "#1c1c1e"
    } else {
        "#f4f2ed"
    };
    (format!("#{r:02x}{g:02x}{b:02x}"), fg.to_string())
}
