use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use axum::extract::{Multipart, Path as PathParam, Query};
use axum::http::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};

use crate::api;
use crate::config;
use crate::db;

const WIDTH: u32 = 1200;
const HEIGHT: u32 = 1800;
const QUALITY: u8 = 82;
const LIGHT: usize = 400_000;

fn fits(data: &[u8]) -> bool {
    image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()
        .and_then(|reader| reader.into_dimensions().ok())
        .is_some_and(|(width, height)| width <= WIDTH && height <= HEIGHT)
}

fn shrink(data: &[u8]) -> Option<Vec<u8>> {
    let reader = image::ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = image::ImageDecoder::orientation(&mut decoder)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let image = if image.width() > WIDTH || image.height() > HEIGHT {
        image.thumbnail(WIDTH, HEIGHT)
    } else {
        image
    };
    let mut out = Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, QUALITY)
        .encode_image(&image)
        .ok()?;
    Some(out.into_inner())
}

fn normalized(data: &[u8]) -> Option<Vec<u8>> {
    if data.starts_with(b"\xff\xd8\xff") && data.len() <= LIGHT && fits(data) {
        return None;
    }
    shrink(data)
}

fn store(book_id: i64, data: &[u8]) -> PathBuf {
    let path = config::cover_path(book_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let bytes = normalized(data).unwrap_or_else(|| data.to_vec());
    std::fs::write(&path, bytes).ok();
    path
}

pub fn shrink_all() {
    let Ok(entries) = std::fs::read_dir(config::covers_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(data) = std::fs::read(&path) else { continue };
        if let Some(smaller) = normalized(&data) {
            if smaller.len() < data.len() {
                std::fs::write(&path, smaller).ok();
            }
        }
    }
}

// ponytail: approximates an adaptive palette, so a spine shade can land a few units off what
// the old Pillow code picked. Ceiling: exactness needs median cut plus Floyd-Steinberg mapping.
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

pub async fn serve(PathParam(file): PathParam<String>, Query(params): Query<HashMap<String, String>>) -> Response {
    let Some(stem) = file.strip_suffix(".jpg") else {
        return (StatusCode::NOT_FOUND, "").into_response();
    };
    let Ok(book_id) = stem.parse::<i64>() else {
        return (StatusCode::NOT_FOUND, "").into_response();
    };
    let path = config::cover_path(book_id);
    if let Ok(data) = std::fs::read(&path) {
        let mut response = data.into_response();
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
        let cache = if params.contains_key("v") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static(cache));
        return response;
    }

    let pending = db::open()
        .ok()
        .and_then(|con| {
            con.query_row(
                "SELECT isbn, cover_failed, cover_custom FROM books WHERE id=?",
                [book_id],
                |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                    ))
                },
            )
            .ok()
        });
    if let Some((Some(isbn), 0, 0)) = pending {
        fetch_cover(book_id, &isbn).await;
    }

    let mut response = Response::new(axum::body::Body::empty());
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("public, max-age=300"));
    response
}

pub async fn fetch_cover(book_id: i64, isbn: &str) -> Option<std::path::PathBuf> {
    let path = config::cover_path(book_id);
    if path.exists() {
        return Some(path);
    }
    if isbn.is_empty() {
        return None;
    }
    let data = api::get_bytes(&format!(
        "https://covers.openlibrary.org/b/isbn/{isbn}-L.jpg"
    ))
    .await
    .filter(|bytes| bytes.len() > 1000);
    match data {
        Some(bytes) => Some(write_fetched_cover(book_id, &bytes)),
        None => {
            if let Ok(con) = db::open() {
                con.execute("UPDATE books SET cover_failed=1 WHERE id=?", [book_id])
                    .ok();
            }
            None
        }
    }
}

fn write_fetched_cover(book_id: i64, data: &[u8]) -> std::path::PathBuf {
    let path = store(book_id, data);
    let (background, foreground) = spine_colors(&path);
    if let Ok(con) = db::open() {
        con.execute(
            "UPDATE books SET cover_custom=0, spine_bg=?, spine_fg=? WHERE id=?",
            (background, foreground, book_id),
        )
        .ok();
    }
    path
}

const IMAGE_MAGIC: [&[u8]; 5] = [b"\xff\xd8\xff", b"\x89PNG", b"GIF8", b"RIFF", b"WEBP"];

pub async fn upload(PathParam(book_id): PathParam<i64>, mut multipart: Multipart) -> Response {
    let redirect = |query: &str| Redirect::to(&format!("/books/{book_id}{query}")).into_response();
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.name() != Some("cover") {
            continue;
        }
        let content_type = field.content_type().unwrap_or("").to_string();
        let Ok(data) = field.bytes().await else {
            break;
        };
        if !content_type.is_empty() && !content_type.starts_with("image/") {
            return redirect("?error=Not+an+image");
        }
        if data.len() > 5_000_000 || !IMAGE_MAGIC.iter().any(|magic| data.starts_with(magic)) {
            return redirect("?error=Invalid+image");
        }
        let path = store(book_id, &data);
        let (background, foreground) = spine_colors(&path);
        if let Ok(con) = db::open() {
            con.execute(
                "UPDATE books SET cover_custom=1, cover_failed=0, spine_bg=?, spine_fg=? WHERE id=?",
                (background, foreground, book_id),
            )
            .ok();
        }
        return redirect("");
    }
    redirect("")
}

pub async fn remove(PathParam(book_id): PathParam<i64>) -> Response {
    let path = config::cover_path(book_id);
    if path.exists() {
        std::fs::remove_file(&path).ok();
    }
    if let Ok(con) = db::open() {
        con.execute(
            "UPDATE books SET cover_failed=0, cover_custom=0, spine_bg=NULL, spine_fg=NULL WHERE id=?",
            [book_id],
        )
        .ok();
    }
    Redirect::to(&format!("/books/{book_id}")).into_response()
}
