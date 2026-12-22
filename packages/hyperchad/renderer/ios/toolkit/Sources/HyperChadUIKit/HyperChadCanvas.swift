#if canImport(UIKit)
import UIKit

#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// Draws what the app drew on a canvas, for the UIKit and SwiftUI toolkits.
public enum HyperChadCanvas {
    /// Replays `ops` in `context`, within `bounds`, on a transparent layer so
    /// erasing leaves what's behind the canvas.
    public static func draw(_ ops: [CanvasOp], in context: CGContext, bounds: CGRect) {
        guard !ops.isEmpty else { return }
        context.saveGState()
        context.clip(to: bounds)
        context.beginTransparencyLayer(in: bounds, auxiliaryInfo: nil)
        context.setLineWidth(1)
        context.setStrokeColor(UIColor.black.cgColor)
        context.setFillColor(UIColor.black.cgColor)
        func rect(_ x1: Float, _ y1: Float, _ x2: Float, _ y2: Float) -> CGRect {
            CGRect(
                x: CGFloat(min(x1, x2)), y: CGFloat(min(y1, y2)),
                width: CGFloat(abs(x2 - x1)), height: CGFloat(abs(y2 - y1))
            ).offsetBy(dx: bounds.minX, dy: bounds.minY)
        }
        for op in ops {
            switch op {
            case let .strokeWidth(width):
                context.setLineWidth(CGFloat(width))
            case let .strokeColor(color):
                context.setStrokeColor(color.uiColor.cgColor)
                context.setFillColor(color.uiColor.cgColor)
            case let .line(x1, y1, x2, y2):
                context.move(to: CGPoint(x: bounds.minX + CGFloat(x1), y: bounds.minY + CGFloat(y1)))
                context.addLine(to: CGPoint(x: bounds.minX + CGFloat(x2), y: bounds.minY + CGFloat(y2)))
                context.strokePath()
            case let .fillRect(x1, y1, x2, y2):
                context.fill(rect(x1, y1, x2, y2))
            case let .clearRect(x1, y1, x2, y2):
                context.clear(rect(x1, y1, x2, y2))
            }
        }
        context.endTransparencyLayer()
        context.restoreGState()
    }
}
#endif
