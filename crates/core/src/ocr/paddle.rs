//! PaddleOCR (PP-OCRv6 small, ONNX) through ONNX Runtime. Unlike Windows.Media.Ocr it reads vertical
//! CJK text: on 32 Japanese YouTube thumbnails it recovers 97.3% of characters.
//!
//! A simplified port of RapidOCR's pipeline: DB text detection with axis-aligned connected
//! components instead of rotated contours (screen text is upright; rotated boxes gained 0.1 points),
//! then CTC recognition of each box, with tall boxes turned upright first.

use std::path::Path;

use image::{RgbaImage, imageops};
use ort::session::Session;
use ort::value::Tensor;

use super::TextLine;
use crate::capture::PhysicalRect;

pub const DET_FILE: &str = "PP-OCRv6_det_small.onnx";
pub const REC_FILE: &str = "PP-OCRv6_rec_small.onnx";
/// The ONNX Runtime library, loaded from the models' directory.
#[cfg(windows)]
pub const RUNTIME_FILE: &str = "onnxruntime.dll";
#[cfg(target_os = "macos")]
pub const RUNTIME_FILE: &str = "libonnxruntime.dylib";
#[cfg(not(any(windows, target_os = "macos")))]
pub const RUNTIME_FILE: &str = "libonnxruntime.so";

/// The detector's input: short side scaled up to this, both sides multiples of 32.
const DET_MIN_SIDE: f64 = 736.0;
/// Probability-map threshold, and the mean probability a region needs to count as text.
const DET_THRESH: f32 = 0.3;
const BOX_THRESH: f32 = 0.5;
/// How far a region's box grows: area * ratio / perimeter on every side.
const UNCLIP_RATIO: f64 = 1.6;
/// Boxes whose tops are this close (source px) form one row.
const ROW_PX: u32 = 10;
/// Recognizer input height and minimum width.
const REC_H: u32 = 48;
const REC_MIN_W: u32 = 320;
/// Lines recognized with a lower mean confidence are dropped.
const TEXT_SCORE: f32 = 0.5;

fn err(e: impl std::fmt::Display) -> String {
    format!("PaddleOCR failed: {e}")
}

pub struct Paddle {
    det: Session,
    rec: Session,
    /// CTC classes: "blank", the model's dictionary, then " ".
    chars: Vec<String>,
}

impl Paddle {
    /// Loads ONNX Runtime, the detector and the recognizer from `dir`. ONNX Runtime can be loaded
    /// once per process, so call this once.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let env = ort::init_from(dir.join(RUNTIME_FILE))
            .map_err(|e| format!("PaddleOCR cannot load {RUNTIME_FILE}: {e}"))?
            .build()
            .map_err(err)?;
        let open = |file: &str| {
            Session::builder(&env)
                .map_err(err)?
                .commit_from_file(dir.join(file))
                .map_err(|e| format!("PaddleOCR cannot load {file}: {e}"))
        };
        let det = open(DET_FILE)?;
        let rec = open(REC_FILE)?;
        let dict = rec
            .metadata()
            .map_err(err)?
            .custom("character")
            .ok_or_else(|| format!("{REC_FILE} has no character dictionary"))?;
        let chars = std::iter::once("blank".to_owned())
            .chain(dict.lines().map(str::to_owned))
            .chain(std::iter::once(" ".to_owned()))
            .collect();
        Ok(Self { det, rec, chars })
    }

    /// Text lines of `img` in reading order.
    pub fn recognize(&mut self, img: &RgbaImage) -> Result<Vec<TextLine>, String> {
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 {
            return Ok(Vec::new());
        }
        let (dw, dh) = det_size(w, h);
        let input = imageops::resize(img, dw, dh, imageops::FilterType::Triangle);
        let x =
            Tensor::from_array(([1, 3, dh as usize, dw as usize], bgr_chw(&input))).map_err(err)?;
        let outputs = self.det.run(ort::inputs!["x" => x]).map_err(err)?;
        let (shape, pred) = outputs[0].try_extract_tensor::<f32>().map_err(err)?;
        let (mh, mw) = (shape[2] as usize, shape[3] as usize);
        let boxes = find_boxes(pred, mw, mh, w, h);
        drop(outputs);

        let mut lines = Vec::new();
        for b in boxes {
            let (text, score) = self.read_box(img, b)?;
            if score >= TEXT_SCORE && !text.trim().is_empty() {
                lines.push(TextLine { text, bbox: b });
            }
        }
        Ok(lines)
    }

    fn read_box(&mut self, img: &RgbaImage, b: PhysicalRect) -> Result<(String, f32), String> {
        let mut crop = imageops::crop_imm(img, b.x, b.y, b.width, b.height).to_image();
        // Vertical text: turn the column 90° counter-clockwise so it reads left to right.
        if b.height as f64 >= b.width as f64 * 1.5 {
            crop = imageops::rotate270(&crop);
        }
        let ratio = crop.width() as f64 / crop.height() as f64;
        let width = REC_MIN_W.max((REC_H as f64 * ratio) as u32);
        let resized_w = ((REC_H as f64 * ratio).ceil() as u32).clamp(1, width);
        let resized = imageops::resize(&crop, resized_w, REC_H, imageops::FilterType::Triangle);
        // Zero (mid-grey after normalization) padding on the right.
        let mut data = vec![0.0f32; 3 * (REC_H * width) as usize];
        let plane = (REC_H * width) as usize;
        for (x, y, p) in resized.enumerate_pixels() {
            let i = (y * width + x) as usize;
            for (c, v) in [p[2], p[1], p[0]].into_iter().enumerate() {
                data[c * plane + i] = v as f32 / 127.5 - 1.0;
            }
        }
        let x = Tensor::from_array(([1, 3, REC_H as usize, width as usize], data)).map_err(err)?;
        let outputs = self.rec.run(ort::inputs!["x" => x]).map_err(err)?;
        let (shape, probs) = outputs[0].try_extract_tensor::<f32>().map_err(err)?;
        Ok(ctc_decode(
            probs,
            shape[1] as usize,
            shape[2] as usize,
            &self.chars,
        ))
    }
}

/// The detector input size for a `w`x`h` image: the short side scaled up to 736 (never down), each
/// side then rounded to a multiple of 32.
pub fn det_size(w: u32, h: u32) -> (u32, u32) {
    let short = w.min(h) as f64;
    let r = if short < DET_MIN_SIDE {
        DET_MIN_SIDE / short
    } else {
        1.0
    };
    let side = |v: u32| (((v as f64 * r).floor() / 32.0).round() as u32 * 32).max(32);
    (side(w), side(h))
}

/// Normalized planar BGR, the order the models were trained on.
fn bgr_chw(img: &RgbaImage) -> Vec<f32> {
    let plane = (img.width() * img.height()) as usize;
    let mut data = vec![0.0f32; 3 * plane];
    for (i, p) in img.pixels().enumerate() {
        for (c, v) in [p[2], p[1], p[0]].into_iter().enumerate() {
            data[c * plane + i] = v as f32 / 127.5 - 1.0;
        }
    }
    data
}

/// Text boxes in a `mw`x`mh` probability map, scaled to a `src_w`x`src_h` image, in reading order.
/// Pixels over 0.3 (dilated by one pixel right and down) form 8-connected regions; a region counts
/// when its pixels average at least 0.5 and its box, grown by area * 1.6 / perimeter on every side,
/// is large enough.
pub fn find_boxes(pred: &[f32], mw: usize, mh: usize, src_w: u32, src_h: u32) -> Vec<PhysicalRect> {
    let on = |x: usize, y: usize| pred[y * mw + x] > DET_THRESH;
    // 2x2 dilation: a pixel is set when it or its left, upper or upper-left neighbour is.
    let mut mask = vec![false; mw * mh];
    for y in 0..mh {
        for x in 0..mw {
            mask[y * mw + x] = on(x, y)
                || (x > 0 && on(x - 1, y))
                || (y > 0 && on(x, y - 1))
                || (x > 0 && y > 0 && on(x - 1, y - 1));
        }
    }
    let (sx, sy) = (src_w as f64 / mw as f64, src_h as f64 / mh as f64);
    let mut seen = vec![false; mw * mh];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();
    for start in 0..mw * mh {
        if !mask[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        let (mut sum, mut n) = (0.0f64, 0usize);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % mw, i / mw);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            sum += pred[i] as f64;
            n += 1;
            for dy in -1i64..=1 {
                for dx in -1i64..=1 {
                    let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                    if nx < 0 || ny < 0 || nx >= mw as i64 || ny >= mh as i64 {
                        continue;
                    }
                    let j = ny as usize * mw + nx as usize;
                    if mask[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        let (bw, bh) = ((x1 - x0) as f64, (y1 - y0) as f64);
        if bw.min(bh) < 3.0 || sum / (n as f64) < BOX_THRESH as f64 {
            continue;
        }
        let d = bw * bh * UNCLIP_RATIO / (2.0 * (bw + bh));
        if (bw + 2.0 * d).min(bh + 2.0 * d) < 5.0 {
            continue;
        }
        let clamp = |v: f64, max: u32| v.round().clamp(0.0, max as f64) as u32;
        let (bx0, by0) = (
            clamp((x0 as f64 - d) * sx, src_w),
            clamp((y0 as f64 - d) * sy, src_h),
        );
        let (bx1, by1) = (
            clamp((x1 as f64 + d) * sx, src_w),
            clamp((y1 as f64 + d) * sy, src_h),
        );
        if bx1 - bx0 <= 3 || by1 - by0 <= 3 {
            continue;
        }
        boxes.push(PhysicalRect {
            x: bx0,
            y: by0,
            width: bx1 - bx0,
            height: by1 - by0,
        });
    }
    sort_reading_order(&mut boxes);
    boxes
}

/// Rows top to bottom (tops within 10 px share a row), then left to right within a row; vertical
/// columns in a row read right to left, before its horizontal boxes.
fn sort_reading_order(boxes: &mut [PhysicalRect]) {
    boxes.sort_by_key(|b| b.y);
    let mut row = 0u32;
    let mut keyed: Vec<(u32, bool, i64, PhysicalRect)> = Vec::with_capacity(boxes.len());
    for (i, b) in boxes.iter().enumerate() {
        if i > 0 && b.y - boxes[i - 1].y >= ROW_PX {
            row += 1;
        }
        let vertical = b.height as f64 >= b.width as f64 * 1.5;
        let x = if vertical { -(b.x as i64) } else { b.x as i64 };
        keyed.push((row, !vertical, x, *b));
    }
    keyed.sort_by_key(|&(row, horizontal, x, _)| (row, horizontal, x));
    for (slot, (_, _, _, b)) in boxes.iter_mut().zip(keyed) {
        *slot = b;
    }
}

/// Greedy CTC decoding of `steps` x `classes` probabilities: the best class per step, repeats
/// collapsed, blanks (class 0) dropped. The score is the mean probability of the kept steps.
pub fn ctc_decode(probs: &[f32], steps: usize, classes: usize, chars: &[String]) -> (String, f32) {
    let mut text = String::new();
    let (mut sum, mut n) = (0.0f32, 0usize);
    let mut prev = usize::MAX;
    for t in 0..steps {
        let row = &probs[t * classes..(t + 1) * classes];
        let (best, p) =
            row.iter().enumerate().fold(
                (0, f32::MIN),
                |acc, (i, &p)| if p > acc.1 { (i, p) } else { acc },
            );
        if best != 0 && best != prev {
            if let Some(c) = chars.get(best) {
                text.push_str(c);
            }
            sum += p;
            n += 1;
        }
        prev = best;
    }
    let score = if n == 0 { 0.0 } else { sum / n as f32 };
    (text, score)
}
