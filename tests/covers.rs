use std::fs;
use std::sync::Mutex;

use athenaeum::{config, covers};

static ENV: Mutex<()> = Mutex::new(());

fn png(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([((x * 7 + y * 13) % 256) as u8, ((x * 31 + y * 17) % 256) as u8, ((x ^ y) % 256) as u8])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

fn jpeg(width: u32, height: u32) -> Vec<u8> {
    let image = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x % 200) as u8, (y % 200) as u8, 90])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

/// Puts an Exif APP1 segment right after the SOI marker, the way a camera writes the orientation.
fn with_orientation(jpeg: &[u8], tag: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II\x2a\x00");
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&(tag as u32).to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    let mut app1 = Vec::from(*b"Exif\x00\x00");
    app1.extend_from_slice(&tiff);
    let mut out = Vec::from(&jpeg[..2]);
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

#[test]
fn the_startup_pass_shrinks_what_is_too_big_and_survives_a_missing_folder() {
    let _env = ENV.lock().unwrap_or_else(|poison| poison.into_inner());
    let holder = tempfile::tempdir().unwrap();
    std::env::set_var("ATHENAEUM_DB", holder.path().join("athenaeum.db"));
    let shelf = config::covers_dir();
    fs::create_dir_all(&shelf).unwrap();

    let big = png(1800, 2400);
    fs::write(shelf.join("1.jpg"), &big).unwrap();
    let small = jpeg(300, 450);
    fs::write(shelf.join("2.jpg"), &small).unwrap();
    let junk = b"\xff\xd8\xff\xe0not a real jpeg".to_vec();
    fs::write(shelf.join("3.jpg"), &junk).unwrap();

    covers::shrink_all();

    let shrunk = fs::read(shelf.join("1.jpg")).unwrap();
    assert_eq!(&shrunk[..3], b"\xff\xd8\xff", "a phone photo comes out as a JPEG");
    let (width, height) = image::image_dimensions(shelf.join("1.jpg")).unwrap();
    assert!(width <= 1200 && height <= 1800, "{width}x{height}");
    assert!(shrunk.len() * 4 < big.len(), "{} bytes down from {}", shrunk.len(), big.len());

    assert_eq!(fs::read(shelf.join("2.jpg")).unwrap(), small, "already light and small: untouched");
    assert_eq!(fs::read(shelf.join("3.jpg")).unwrap(), junk, "undecodable: left exactly as it came");

    std::env::set_var("ATHENAEUM_DB", holder.path().join("elsewhere/athenaeum.db"));
    covers::shrink_all();
}

#[test]
fn a_photo_taken_sideways_comes_out_upright() {
    let _env = ENV.lock().unwrap_or_else(|poison| poison.into_inner());
    let holder = tempfile::tempdir().unwrap();
    std::env::set_var("ATHENAEUM_DB", holder.path().join("athenaeum.db"));
    let shelf = config::covers_dir();
    fs::create_dir_all(&shelf).unwrap();

    let sideways = with_orientation(&jpeg(2400, 1200), 6);
    fs::write(shelf.join("5.jpg"), &sideways).unwrap();

    covers::shrink_all();

    let (width, height) = image::image_dimensions(shelf.join("5.jpg")).unwrap();
    assert!(height > width, "orientation 6 turns a landscape frame upright: {width}x{height}");
}
