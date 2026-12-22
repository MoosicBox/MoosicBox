// The Dart half of the protocol against what the Rust codec writes: the shared
// fixture (`every_patch_encodes_to_the_shared_fixture`) and the parity corpus,
// which the scene model must replay to the dump the Rust reference reaches.

import 'dart:io';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:hyperchad_flutter/hyperchad_flutter.dart';
import 'package:hyperchad_flutter/protocol.dart' as hc;

const fixtures = '../native/protocol/fixtures';

void main() {
  test('decodes every patch the Rust codec writes', () {
    final frame = hc.NativeProtocol.decodeFrame(File('$fixtures/frame-v1.bin').readAsBytesSync());
    expect(frame.base, 7);
    expect(frame.revision, 8);
    expect(frame.reset, isTrue);
    expect(frame.patches, hasLength(18));

    final root = frame.patches[0] as hc.InsertPatch;
    expect(root.id, 1);
    expect(root.parent, isNull);
    expect(root.rect, const hc.Rect(1, -2, 300.25, 0));
    expect(root.data.style.background, const hc.Color(10, 20, 30, 128));
    expect(root.data.style.radii, [1, 2, 3, 4]);
    expect(root.data.style.padding, [5, 6, 7, 8]);
    expect(root.data.style.opacity, 0.5);
    expect(root.data.scroll, const hc.Scroll(false, true, 100, 900));
    expect(root.data.interactive, isTrue);

    final text = ((frame.patches[1] as hc.InsertPatch).data.content as hc.TextContent).text;
    expect(text.content, 'héllo');
    expect(text.families, ['Inter', 'sans-serif']);
    expect(text.weight, 600);
    expect(text.align, hc.TextAlign.center);
    expect(text.wrap, hc.TextWrap.ellipsis);
    expect(text.lineHeight, 20);

    final select = ((frame.patches[7] as hc.InsertPatch).data.content as hc.ControlContent).control as hc.SelectControl;
    expect(select.options, ['a', 'b']);
    expect(select.selected, 1);
    expect(select.enabled, isTrue);

    expect((frame.patches[8] as hc.RemovePatch).id, -1); // u64::MAX
    expect((frame.patches[14] as hc.SetTitlePatch).title, 'Words');
    expect((frame.patches[15] as hc.FocusPatch).id, 6);

    expect(
      (frame.patches[16] as hc.InsertPatch).data.content,
      const hc.CanvasContent([
        hc.StrokeWidthOp(2.5),
        hc.StrokeColorOp(hc.Color(1, 2, 3, 4)),
        hc.LineOp(0, 1, 2, 3.5),
        hc.FillRectOp(4, 5, 6, 7),
        hc.ClearRectOp(8, 9, 10, 11),
      ]),
    );
    expect((frame.patches[17] as hc.InsertPatch).data.content, const hc.CanvasContent([]));
  });

  test('inputs encode as the Rust codec decodes', () {
    final bytes = hc.NativeProtocol.encodeInput(const hc.ResizeInput(411, 914, 2.625));
    expect(bytes.sublist(0, 4), 'HCNP'.codeUnits);
    expect(bytes[4], 1);
    expect(bytes[6], 2);
    expect(bytes[7], 0);
    expect(bytes, hasLength(8 + 12));
    final floats = ByteData.sublistView(bytes, 8);
    expect(floats.getFloat32(0, Endian.little), 411);
    expect(floats.getFloat32(4, Endian.little), 914);
    expect(floats.getFloat32(8, Endian.little), 2.625);
  });

  for (final name in ['navigation', 'forms', 'updates']) {
    test('replays the $name corpus to the reference scene', () {
      final frames = hc.NativeProtocol.decodeFrames(File('$fixtures/corpus/$name.frames').readAsBytesSync());
      final scene = Scene();
      for (final frame in frames) {
        scene.apply(frame);
      }
      expect(scene.dump(), File('$fixtures/corpus/$name.scene').readAsStringSync());
    });
  }
}
