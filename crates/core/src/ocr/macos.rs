use image::RgbaImage;
use objc2::{
    AnyThread,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequestTextRecognitionLevel};

use super::TextLine;
use crate::capture::PhysicalRect;

/// Languages Vision is asked to recognize (a subset of `supported_languages`).
const LANGUAGES: [&str; 13] = [
    "en-US", "de-DE", "fr-FR", "es-ES", "ja-JP", "zh-Hans", "zh-Hant", "ko-KR", "ru-RU", "uk-UA",
    "th-TH", "vi-VT", "ar-SA",
];

pub fn languages() -> &'static [&'static str] {
    &LANGUAGES
}

/// The languages this macOS's Vision can recognize at the Accurate level.
pub fn supported_languages() -> Vec<String> {
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        unsafe { request.supportedRecognitionLanguagesAndReturnError() }
            .map(|a| a.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default()
    })
}

unsafe extern "C" {
    fn st_recognize_text(
        rgba: *const u8,
        width: isize,
        height: isize,
        langs: *const std::ffi::c_char,
    ) -> *mut std::ffi::c_char;
    fn st_free(p: *mut std::ffi::c_char);
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum BridgeResult {
    Lines(Vec<BridgeLine>),
    Error { error: String },
}

#[derive(serde::Deserialize)]
struct BridgeLine {
    text: String,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

pub fn recognize(img: &RgbaImage) -> Result<Vec<TextLine>, String> {
    if let Some(result) = recognize_swift(img) {
        return result;
    }
    // Worker threads have no autorelease pool; without one Vision's autoreleased objects leak.
    autoreleasepool(|_| recognize_inner(img))
}

/// The Swift `RecognizeTextRequest` (macos_text.swift), which also reads vertical CJK text.
/// `None` before macOS 15, where only `VNRecognizeTextRequest` exists.
fn recognize_swift(img: &RgbaImage) -> Option<Result<Vec<TextLine>, String>> {
    let (w, h) = img.dimensions();
    let langs = std::ffi::CString::new(LANGUAGES.join(",")).expect("no NUL in tags");
    let raw = unsafe {
        st_recognize_text(
            img.as_raw().as_ptr(),
            w as isize,
            h as isize,
            langs.as_ptr(),
        )
    };
    if raw.is_null() {
        return None;
    }
    let json = unsafe { std::ffi::CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned();
    unsafe { st_free(raw) };
    Some(match serde_json::from_str::<BridgeResult>(&json) {
        Ok(BridgeResult::Lines(ls)) => Ok(ls
            .into_iter()
            .filter_map(|l| to_line(l.text, (l.x, l.y, l.w, l.h), w, h))
            .collect()),
        Ok(BridgeResult::Error { error }) => Err(format!("Vision OCR failed: {error}")),
        Err(e) => Err(format!("Vision OCR returned bad data: {e}")),
    })
}

/// `bbox` is Vision's normalized (x, y, w, h) with the origin bottom-left; the line gets top-left
/// pixels, clamped to the image. `None` when the box is empty after clamping.
fn to_line(
    text: String,
    (bx, by, bw, bh): (f64, f64, f64, f64),
    w: u32,
    h: u32,
) -> Option<TextLine> {
    let (fw, fh) = (w as f64, h as f64);
    let x0 = (bx * fw).floor().clamp(0.0, fw);
    let x1 = ((bx + bw) * fw).ceil().clamp(0.0, fw);
    let y0 = ((1.0 - by - bh) * fh).floor().clamp(0.0, fh);
    let y1 = ((1.0 - by) * fh).ceil().clamp(0.0, fh);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(TextLine {
        text,
        bbox: PhysicalRect {
            x: x0 as u32,
            y: y0 as u32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        },
    })
}

fn recognize_inner(img: &RgbaImage) -> Result<Vec<TextLine>, String> {
    let (w, h) = img.dimensions();
    let mut png = Vec::new();
    img.write_with_encoder(image::codecs::png::PngEncoder::new(&mut png))
        .map_err(|e| e.to_string())?;
    let data = NSData::with_bytes(&png);

    let request = VNRecognizeTextRequest::new();
    request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
    request.setUsesLanguageCorrection(true);
    request.setAutomaticallyDetectsLanguage(true);
    let languages: Vec<Retained<NSString>> =
        LANGUAGES.iter().map(|l| NSString::from_str(l)).collect();
    request.setRecognitionLanguages(&NSArray::from_retained_slice(&languages));

    let options = NSDictionary::<NSString, AnyObject>::new();
    let handler = VNImageRequestHandler::initWithData_options(
        VNImageRequestHandler::alloc(),
        &data,
        &options,
    );
    let requests = NSArray::from_retained_slice(&[Retained::into_super(Retained::into_super(
        request.clone(),
    ))]);
    handler
        .performRequests_error(&requests)
        .map_err(|e| format!("Vision OCR failed: {}", e.localizedDescription()))?;

    let mut lines = Vec::new();
    for obs in request.results().into_iter().flat_map(|r| r.to_vec()) {
        let Some(best) = obs.topCandidates(1).firstObject() else {
            continue;
        };
        let b = unsafe { obs.boundingBox() };
        let bbox = (b.origin.x, b.origin.y, b.size.width, b.size.height);
        lines.extend(to_line(best.string().to_string(), bbox, w, h));
    }
    Ok(lines)
}
