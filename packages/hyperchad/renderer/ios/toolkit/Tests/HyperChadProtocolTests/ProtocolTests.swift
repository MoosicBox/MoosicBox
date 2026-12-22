import Foundation
import XCTest

@testable import HyperChadProtocol

/// Decodes the frame the Rust codec encodes in
/// `hyperchad_renderer_native_protocol`'s `every_patch_encodes_to_the_shared_fixture`,
/// so the two codecs can never drift apart.
final class ProtocolTests: XCTestCase {
    private let fixture = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appendingPathComponent("../../../../native/protocol/fixtures/frame-v1.bin")

    func testDecodesEveryPatchTheRustCodecWrites() throws {
        let frame = try NativeProtocol.decodeFrame(Array(try Data(contentsOf: fixture)))
        XCTAssertEqual(frame.base, 7)
        XCTAssertEqual(frame.revision, 8)
        XCTAssertTrue(frame.reset)
        XCTAssertEqual(frame.patches.count, 18)

        guard case let .insert(id, parent, _, rect, data) = frame.patches[0] else {
            return XCTFail("first patch is not an insert")
        }
        XCTAssertEqual(id, 1)
        XCTAssertNil(parent)
        XCTAssertEqual(rect, Rect(x: 1, y: -2, width: 300.25, height: 0))
        XCTAssertEqual(data.style.background, Color(r: 10, g: 20, b: 30, a: 128))
        XCTAssertEqual(data.style.radii, [1, 2, 3, 4])
        XCTAssertEqual(data.style.padding, [5, 6, 7, 8])
        XCTAssertEqual(data.style.opacity, 0.5)
        XCTAssertEqual(data.scroll, Scroll(x: false, y: true, contentWidth: 100, contentHeight: 900))
        XCTAssertTrue(data.interactive)

        guard case let .insert(_, _, _, _, textData) = frame.patches[1], case let .text(text) = textData.content else {
            return XCTFail("second patch is not a text insert")
        }
        XCTAssertEqual(text.content, "héllo")
        XCTAssertEqual(text.families, ["Inter", "sans-serif"])
        XCTAssertEqual(text.weight, 600)
        XCTAssertEqual(text.align, .center)
        XCTAssertEqual(text.wrap, .ellipsis)
        XCTAssertEqual(text.lineHeight, 20)

        guard case let .insert(_, _, _, _, selectData) = frame.patches[7],
              case let .control(.select(options, selected, enabled, _)) = selectData.content
        else {
            return XCTFail("eighth patch is not a select")
        }
        XCTAssertEqual(options, ["a", "b"])
        XCTAssertEqual(selected, 1)
        XCTAssertTrue(enabled)

        XCTAssertEqual(frame.patches[8], .remove(id: UInt64.max))
        XCTAssertEqual(frame.patches[14], .setTitle("Words"))
        XCTAssertEqual(frame.patches[15], .focus(6))

        guard case let .insert(_, _, _, _, canvas) = frame.patches[16] else { return XCTFail("canvas") }
        XCTAssertEqual(canvas.content, .canvas([
            .strokeWidth(2.5),
            .strokeColor(Color(r: 1, g: 2, b: 3, a: 4)),
            .line(x1: 0, y1: 1, x2: 2, y2: 3.5),
            .fillRect(x1: 4, y1: 5, x2: 6, y2: 7),
            .clearRect(x1: 8, y1: 9, x2: 10, y2: 11),
        ]))
        guard case let .insert(_, _, _, _, empty) = frame.patches[17] else { return XCTFail("empty canvas") }
        XCTAssertEqual(empty.content, .canvas([]))
    }

    func testInputsEncodeAsTheRustCodecDecodes() {
        // Resize(411, 914, 2.625): tag 0 then three little-endian floats.
        let bytes = NativeProtocol.encodeInput(.resize(width: 411, height: 914, scale: 2.625))
        XCTAssertEqual(Array(bytes.prefix(4)), Array("HCNP".utf8))
        XCTAssertEqual(bytes[4], 1)
        XCTAssertEqual(bytes[6], 2)
        XCTAssertEqual(bytes[7], 0)
        XCTAssertEqual(bytes.count, 8 + 12)
    }
}
