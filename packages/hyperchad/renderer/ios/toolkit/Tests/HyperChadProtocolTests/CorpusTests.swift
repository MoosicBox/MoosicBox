import Foundation
import XCTest

@testable import HyperChadProtocol

/// Replays the parity corpus (`hyperchad_renderer_native_protocol`'s
/// `fixtures/corpus`, which the Rust host records) and checks that this scene
/// model reaches the scene the Rust reference reaches, line for line.
final class CorpusTests: XCTestCase {
    private let corpus = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appendingPathComponent("../../../../native/protocol/fixtures/corpus")

    private func replay(_ name: String) throws {
        let frames = try NativeProtocol.decodeFrames(
            Array(try Data(contentsOf: corpus.appendingPathComponent("\(name).frames")))
        )
        XCTAssertFalse(frames.isEmpty)
        var scene = Scene()
        for frame in frames { try scene.apply(frame) }
        let expected = try String(contentsOf: corpus.appendingPathComponent("\(name).scene"), encoding: .utf8)
        XCTAssertEqual(scene.dump(), expected, name)
    }

    func testNavigation() throws { try replay("navigation") }
    func testForms() throws { try replay("forms") }
    func testUpdates() throws { try replay("updates") }

    func testAFrameForAnotherRevisionIsRefused() throws {
        let frames = try NativeProtocol.decodeFrames(
            Array(try Data(contentsOf: corpus.appendingPathComponent("updates.frames")))
        )
        var scene = Scene()
        try scene.apply(frames[0])
        XCTAssertThrowsError(try scene.apply(frames[2]))
    }
}
