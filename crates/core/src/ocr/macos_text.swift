// Swift-only Vision API, called from macos.rs. Built by build.rs into a static library.
// RecognizeTextRequest (macOS 15+) reads vertical CJK text; VNRecognizeTextRequest, at the same
// revision, returns nothing for it.
import CoreGraphics
import Foundation
import Vision

/// Recognizes text in `width`x`height` RGBA pixels (non-premultiplied, rows packed). `langs` is a
/// comma-separated list of BCP-47 tags. Returns a malloc'd JSON array of
/// `{"text", "x", "y", "w", "h"}` (normalized, origin bottom-left), `{"error": ".."}` on failure, or
/// NULL when the API is unavailable (before macOS 15). Free with `st_free`.
@_cdecl("st_recognize_text")
public func st_recognize_text(
    _ rgba: UnsafePointer<UInt8>, _ width: Int, _ height: Int, _ langs: UnsafePointer<CChar>
) -> UnsafeMutablePointer<CChar>? {
    guard #available(macOS 15.0, *) else { return nil }
    let json: Any
    do {
        json = try recognize(rgba, width, height, String(cString: langs))
    } catch {
        json = ["error": error.localizedDescription]
    }
    guard let data = try? JSONSerialization.data(withJSONObject: json),
        let s = String(data: data, encoding: .utf8)
    else { return nil }
    return strdup(s)
}

@_cdecl("st_free")
public func st_free(_ p: UnsafeMutablePointer<CChar>?) {
    free(p)
}

@available(macOS 15.0, *)
private func recognize(_ rgba: UnsafePointer<UInt8>, _ width: Int, _ height: Int, _ langs: String) throws -> [[String: Any]] {
    let data = Data(bytes: rgba, count: width * height * 4)
    guard let provider = CGDataProvider(data: data as CFData),
        let image = CGImage(
            width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
            provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    else { throw NSError(domain: "st", code: 1, userInfo: [NSLocalizedDescriptionKey: "cannot create image"]) }

    var request = RecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = true
    request.automaticallyDetectsLanguage = true
    request.recognitionLanguages = langs.split(separator: ",").map { Locale.Language(identifier: String($0)) }

    // perform(on:) is async; the caller is a plain thread, so block it until the task finishes.
    let done = DispatchSemaphore(value: 0)
    nonisolated(unsafe) var result: Result<[RecognizedTextObservation], Error> = .success([])
    Task.detached {
        do { result = .success(try await request.perform(on: image)) } catch { result = .failure(error) }
        done.signal()
    }
    done.wait()

    return try result.get().compactMap { obs in
        guard let best = obs.topCandidates(1).first else { return nil }
        let b = obs.boundingBox.cgRect
        return ["text": best.string, "x": b.origin.x, "y": b.origin.y, "w": b.size.width, "h": b.size.height]
    }
}
