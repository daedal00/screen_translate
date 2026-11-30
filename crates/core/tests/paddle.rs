//! PaddleOCR engine (feature `paddle-ocr`). The fixture tests need the model files: set
//! `ST_PADDLE_MODELS` to a directory holding them and the ONNX Runtime library (see
//! `ocr::paddle::DET_FILE`, `REC_FILE`, `RUNTIME_FILE`); they skip otherwise.
#![cfg(feature = "paddle-ocr")]

use screen_translate_core::capture::PhysicalRect;
use screen_translate_core::ocr::paddle::{self, Paddle};

#[test]
fn det_size_keeps_large_images_and_rounds_to_32() {
    assert_eq!(paddle::det_size(1440, 900), (1440, 896));
}

#[test]
fn det_size_scales_the_short_side_up_to_736() {
    assert_eq!(paddle::det_size(720, 405), (1312, 736));
}

/// A `w`x`h` probability map, zero except for the given (x0, y0, x1, y1, p) rects (inclusive).
fn map(w: usize, h: usize, rects: &[(usize, usize, usize, usize, f32)]) -> Vec<f32> {
    let mut m = vec![0.0; w * h];
    for &(x0, y0, x1, y1, p) in rects {
        for y in y0..=y1 {
            for x in x0..=x1 {
                m[y * w + x] = p;
            }
        }
    }
    m
}

#[test]
fn find_boxes_keeps_confident_regions_and_expands_them() {
    // Map and source are the same size, so boxes are in map pixels.
    let m = map(100, 50, &[(10, 10, 40, 20, 0.9)]);
    let boxes = paddle::find_boxes(&m, 100, 50, 100, 50);
    assert_eq!(boxes.len(), 1, "{boxes:?}");
    let b = boxes[0];
    // Dilation grows the region by one pixel right and down; unclip then pads every side.
    assert!(b.x < 10 && b.y < 10, "{b:?}");
    assert!(b.x + b.width > 41 && b.y + b.height > 21, "{b:?}");
}

#[test]
fn find_boxes_drops_weak_and_tiny_regions() {
    let m = map(
        100,
        50,
        &[
            // Above the 0.3 threshold but under the 0.5 box score.
            (10, 10, 40, 20, 0.4),
            // Too small.
            (60, 30, 61, 31, 0.9),
        ],
    );
    assert_eq!(
        paddle::find_boxes(&m, 100, 50, 100, 50),
        Vec::<PhysicalRect>::new()
    );
}

#[test]
fn find_boxes_scales_to_the_source_image() {
    let m = map(100, 50, &[(10, 10, 40, 20, 0.9)]);
    let small = paddle::find_boxes(&m, 100, 50, 100, 50)[0];
    let big = paddle::find_boxes(&m, 100, 50, 200, 100)[0];
    assert!(
        big.x.abs_diff(small.x * 2) <= 1 && big.width.abs_diff(small.width * 2) <= 2,
        "{small:?} {big:?}"
    );
}

#[test]
fn find_boxes_reads_rows_top_to_bottom_and_vertical_columns_right_to_left() {
    let m = map(
        200,
        200,
        &[
            // Two vertical columns, tops aligned: the right one reads first.
            (20, 10, 30, 90, 0.9),
            (50, 10, 60, 90, 0.9),
            // A horizontal line below them.
            (20, 150, 150, 160, 0.9),
        ],
    );
    let b = paddle::find_boxes(&m, 200, 200, 200, 200);
    assert_eq!(b.len(), 3, "{b:?}");
    assert!(b[0].x > b[1].x, "right column first: {b:?}");
    assert!(b[2].y > b[0].y, "{b:?}");
}

#[test]
fn ctc_decode_collapses_repeats_and_drops_blanks() {
    let chars: Vec<String> = ["blank", "a", "b", " "]
        .iter()
        .map(|s| s.to_string())
        .collect();
    // Steps (argmax): a, a, blank, a, b.
    let one_hot = |i: usize, p: f32| {
        let mut v = vec![0.0; 4];
        v[i] = p;
        v
    };
    let probs: Vec<f32> = [(1, 0.9), (1, 0.8), (0, 0.9), (1, 0.7), (2, 0.6)]
        .iter()
        .flat_map(|&(i, p)| one_hot(i, p))
        .collect();
    let (text, score) = paddle::ctc_decode(&probs, 5, 4, &chars);
    assert_eq!(text, "aab");
    assert!((score - (0.9 + 0.7 + 0.6) / 3.0).abs() < 1e-6, "{score}");
}

#[test]
fn ctc_decode_of_only_blanks_is_empty_with_zero_score() {
    let chars: Vec<String> = ["blank", "a"].iter().map(|s| s.to_string()).collect();
    assert_eq!(
        paddle::ctc_decode(&[0.9, 0.1, 0.8, 0.2], 2, 2, &chars),
        (String::new(), 0.0)
    );
}

fn engine() -> Option<Paddle> {
    let Ok(dir) = std::env::var("ST_PADDLE_MODELS") else {
        eprintln!("skipping: ST_PADDLE_MODELS not set");
        return None;
    };
    Some(Paddle::load(std::path::Path::new(&dir)).expect("load models"))
}

fn fixture(name: &str) -> image::RgbaImage {
    let path = format!("{}/tests/fixtures/{name}.png", env!("CARGO_MANIFEST_DIR"));
    image::open(path).unwrap().to_rgba8()
}

fn joined(lines: &[screen_translate_core::ocr::TextLine]) -> String {
    lines
        .iter()
        .flat_map(|l| l.text.chars())
        .filter(|c| !c.is_whitespace())
        .collect()
}

#[test]
fn reads_japanese_lines() {
    let Some(mut p) = engine() else { return };
    let lines = p.recognize(&fixture("ja")).unwrap();
    let text = joined(&lines);
    assert!(
        text.contains("こんにちは世界") && text.contains("今日は天気です"),
        "{lines:?}"
    );
}

#[test]
fn reads_vertical_japanese_right_to_left() {
    let Some(mut p) = engine() else { return };
    let img = fixture("ja_vertical");
    let lines = p.recognize(&img).unwrap();
    assert_eq!(joined(&lines), "今日の料理簡単です", "{lines:?}");
    let (w, h) = img.dimensions();
    for l in &lines {
        let b = l.bbox;
        assert!(b.height > b.width, "{l:?}");
        assert!(b.x + b.width <= w && b.y + b.height <= h, "{l:?}");
    }
}

#[test]
fn blank_image_has_no_lines() {
    let Some(mut p) = engine() else { return };
    let img = image::RgbaImage::from_pixel(200, 100, image::Rgba([255, 255, 255, 255]));
    assert_eq!(p.recognize(&img).unwrap(), vec![]);
}

/// A missing install must be an error (the caller falls back to the platform OCR), never a panic.
#[test]
fn load_from_an_empty_dir_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Paddle::load(dir.path()).is_err());
}
