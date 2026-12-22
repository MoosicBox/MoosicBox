// The HyperChad native protocol, mirroring the Rust crate
// `hyperchad_renderer_native_protocol` field for field. See that crate's
// `codec` module for the encoding; version 1 is the only one spoken here.
//
// Ids are the protocol's unsigned 64-bit integers held in Dart's 64-bit `int`:
// the largest wrap to negative numbers, as in the Kotlin toolkit.

import 'dart:convert';
import 'dart:typed_data';

/// The protocol version this toolkit speaks.
const int protocolVersion = 1;
const int _kindFrame = 1;
const int _kindInput = 2;
const List<int> _magic = [0x48, 0x43, 0x4e, 0x50]; // "HCNP"

/// A message that is not valid protocol.
class ProtocolException implements Exception {
  ProtocolException(this.message);

  final String message;

  @override
  String toString() => 'ProtocolException: $message';
}

/// A rectangle in logical pixels, relative to its parent.
class Rect {
  const Rect(this.x, this.y, this.width, this.height);

  final double x;
  final double y;
  final double width;
  final double height;

  Rect offset(double dx, double dy) => Rect(x + dx, y + dy, width, height);

  @override
  bool operator ==(Object other) =>
      other is Rect && other.x == x && other.y == y && other.width == width && other.height == height;

  @override
  int get hashCode => Object.hash(x, y, width, height);
}

/// Straight-alpha RGBA.
class Color {
  const Color(this.r, this.g, this.b, this.a);

  final int r;
  final int g;
  final int b;
  final int a;

  /// As Flutter's ARGB integer.
  int get argb => (a << 24) | (r << 16) | (g << 8) | b;

  @override
  bool operator ==(Object other) => other is Color && other.r == r && other.g == g && other.b == b && other.a == a;

  @override
  int get hashCode => Object.hash(r, g, b, a);
}

class BorderSide {
  const BorderSide(this.width, this.color);

  final double width;
  final Color color;

  @override
  bool operator ==(Object other) => other is BorderSide && other.width == width && other.color == color;

  @override
  int get hashCode => Object.hash(width, color);
}

bool _listEquals<T>(List<T> a, List<T> b) {
  if (a.length != b.length) return false;
  for (var i = 0; i < a.length; i++) {
    if (a[i] != b[i]) return false;
  }
  return true;
}

class Style {
  const Style({
    required this.background,
    required this.borders,
    required this.radii,
    required this.padding,
    required this.opacity,
    required this.visible,
    required this.clip,
  });

  final Color? background;

  /// Top, right, bottom, left.
  final List<BorderSide> borders;

  /// Top-left, top-right, bottom-right, bottom-left.
  final List<double> radii;

  /// Top, right, bottom, left.
  final List<double> padding;
  final double opacity;
  final bool visible;
  final bool clip;

  @override
  bool operator ==(Object other) =>
      other is Style &&
      other.background == background &&
      _listEquals(other.borders, borders) &&
      _listEquals(other.radii, radii) &&
      _listEquals(other.padding, padding) &&
      other.opacity == opacity &&
      other.visible == visible &&
      other.clip == clip;

  @override
  int get hashCode => Object.hash(background, Object.hashAll(borders), Object.hashAll(radii),
      Object.hashAll(padding), opacity, visible, clip);
}

class Scroll {
  const Scroll(this.x, this.y, this.contentWidth, this.contentHeight);

  final bool x;
  final bool y;
  final double contentWidth;
  final double contentHeight;

  @override
  bool operator ==(Object other) =>
      other is Scroll &&
      other.x == x &&
      other.y == y &&
      other.contentWidth == contentWidth &&
      other.contentHeight == contentHeight;

  @override
  int get hashCode => Object.hash(x, y, contentWidth, contentHeight);
}

enum TextAlign { start, center, end, justify }

enum TextWrap { wrap, noWrap, ellipsis }

class Text {
  const Text({
    required this.content,
    required this.families,
    required this.size,
    required this.weight,
    required this.italic,
    required this.color,
    required this.lineHeight,
    required this.align,
    required this.wrap,
    required this.underline,
    required this.strikethrough,
  });

  final String content;
  final List<String> families;
  final double size;
  final int weight;
  final bool italic;
  final Color color;
  final double? lineHeight;
  final TextAlign align;
  final TextWrap wrap;
  final bool underline;
  final bool strikethrough;

  @override
  bool operator ==(Object other) =>
      other is Text &&
      other.content == content &&
      _listEquals(other.families, families) &&
      other.size == size &&
      other.weight == weight &&
      other.italic == italic &&
      other.color == color &&
      other.lineHeight == lineHeight &&
      other.align == align &&
      other.wrap == wrap &&
      other.underline == underline &&
      other.strikethrough == strikethrough;

  @override
  int get hashCode => Object.hash(content, Object.hashAll(families), size, weight, italic, color,
      lineHeight, align, wrap, underline, strikethrough);
}

enum ImageFit { fill, contain, cover, none }

enum TextFieldKind { text, password, email, number, tel, url, search, multiline }

sealed class Control {
  const Control();
}

class ButtonControl extends Control {
  const ButtonControl(this.enabled);

  final bool enabled;

  @override
  bool operator ==(Object other) => other is ButtonControl && other.enabled == enabled;

  @override
  int get hashCode => enabled.hashCode;
}

class LinkControl extends Control {
  const LinkControl(this.href);

  final String href;

  @override
  bool operator ==(Object other) => other is LinkControl && other.href == href;

  @override
  int get hashCode => href.hashCode;
}

class TextFieldControl extends Control {
  const TextFieldControl(this.kind, this.value, this.placeholder, this.enabled, this.text);

  final TextFieldKind kind;
  final String value;
  final String? placeholder;
  final bool enabled;
  final Text text;

  @override
  bool operator ==(Object other) =>
      other is TextFieldControl &&
      other.kind == kind &&
      other.value == value &&
      other.placeholder == placeholder &&
      other.enabled == enabled &&
      other.text == text;

  @override
  int get hashCode => Object.hash(kind, value, placeholder, enabled, text);
}

class CheckboxControl extends Control {
  const CheckboxControl(this.checked, this.enabled);

  final bool checked;
  final bool enabled;

  @override
  bool operator ==(Object other) => other is CheckboxControl && other.checked == checked && other.enabled == enabled;

  @override
  int get hashCode => Object.hash(checked, enabled);
}

class SelectControl extends Control {
  const SelectControl(this.options, this.selected, this.enabled, this.text);

  final List<String> options;
  final int? selected;
  final bool enabled;
  final Text text;

  @override
  bool operator ==(Object other) =>
      other is SelectControl &&
      _listEquals(other.options, options) &&
      other.selected == selected &&
      other.enabled == enabled &&
      other.text == text;

  @override
  int get hashCode => Object.hash(Object.hashAll(options), selected, enabled, text);
}

sealed class Content {
  const Content();
}

class NoContent extends Content {
  const NoContent();

  @override
  bool operator ==(Object other) => other is NoContent;

  @override
  int get hashCode => 0;
}

class TextContent extends Content {
  const TextContent(this.text);

  final Text text;

  @override
  bool operator ==(Object other) => other is TextContent && other.text == text;

  @override
  int get hashCode => text.hashCode;
}

class ImageContent extends Content {
  const ImageContent(this.source, this.fit, this.alt);

  final String source;
  final ImageFit fit;
  final String? alt;

  @override
  bool operator ==(Object other) =>
      other is ImageContent && other.source == source && other.fit == fit && other.alt == alt;

  @override
  int get hashCode => Object.hash(source, fit, alt);
}

class ControlContent extends Content {
  const ControlContent(this.control);

  final Control control;

  @override
  bool operator ==(Object other) => other is ControlContent && other.control == control;

  @override
  int get hashCode => control.hashCode;
}

/// One step of drawing on a canvas, in the canvas's own points from its
/// top-left corner; a canvas's steps are replayed in order onto a transparent
/// layer over its background.
sealed class CanvasOp {
  const CanvasOp();
}

/// Lines from now on are this wide.
class StrokeWidthOp extends CanvasOp {
  const StrokeWidthOp(this.width);

  final double width;

  @override
  bool operator ==(Object other) => other is StrokeWidthOp && other.width == width;

  @override
  int get hashCode => width.hashCode;
}

/// Lines and filled rectangles from now on are this color.
class StrokeColorOp extends CanvasOp {
  const StrokeColorOp(this.color);

  final Color color;

  @override
  bool operator ==(Object other) => other is StrokeColorOp && other.color == color;

  @override
  int get hashCode => color.hashCode;
}

/// A step between two points: a line, a filled rectangle or an erased one.
sealed class PointsOp extends CanvasOp {
  const PointsOp(this.x1, this.y1, this.x2, this.y2);

  final double x1;
  final double y1;
  final double x2;
  final double y2;

  @override
  bool operator ==(Object other) =>
      other is PointsOp &&
      other.runtimeType == runtimeType &&
      other.x1 == x1 &&
      other.y1 == y1 &&
      other.x2 == x2 &&
      other.y2 == y2;

  @override
  int get hashCode => Object.hash(runtimeType, x1, y1, x2, y2);
}

class LineOp extends PointsOp {
  const LineOp(super.x1, super.y1, super.x2, super.y2);
}

class FillRectOp extends PointsOp {
  const FillRectOp(super.x1, super.y1, super.x2, super.y2);
}

/// Erases to transparent.
class ClearRectOp extends PointsOp {
  const ClearRectOp(super.x1, super.y1, super.x2, super.y2);
}

/// What the app drew on a canvas.
class CanvasContent extends Content {
  const CanvasContent(this.ops);

  final List<CanvasOp> ops;

  @override
  bool operator ==(Object other) => other is CanvasContent && _listEquals(other.ops, ops);

  @override
  int get hashCode => Object.hashAll(ops);
}

class NodeData {
  const NodeData(this.style, this.content, this.scroll, this.interactive);

  final Style style;
  final Content content;
  final Scroll? scroll;
  final bool interactive;

  @override
  bool operator ==(Object other) =>
      other is NodeData &&
      other.style == style &&
      other.content == content &&
      other.scroll == scroll &&
      other.interactive == interactive;

  @override
  int get hashCode => Object.hash(style, content, scroll, interactive);
}

sealed class Patch {
  const Patch();
}

class InsertPatch extends Patch {
  const InsertPatch(this.id, this.parent, this.index, this.rect, this.data);

  final int id;
  final int? parent;
  final int index;
  final Rect rect;
  final NodeData data;
}

class RemovePatch extends Patch {
  const RemovePatch(this.id);

  final int id;
}

class MovePatch extends Patch {
  const MovePatch(this.id, this.parent, this.index);

  final int id;
  final int? parent;
  final int index;
}

class UpdatePatch extends Patch {
  const UpdatePatch(this.id, this.data);

  final int id;
  final NodeData data;
}

class SetRectPatch extends Patch {
  const SetRectPatch(this.id, this.rect);

  final int id;
  final Rect rect;
}

class SetScrollPatch extends Patch {
  const SetScrollPatch(this.id, this.x, this.y);

  final int id;
  final double x;
  final double y;
}

class SetBackgroundPatch extends Patch {
  const SetBackgroundPatch(this.color);

  final Color? color;
}

class SetTitlePatch extends Patch {
  const SetTitlePatch(this.title);

  final String? title;
}

class FocusPatch extends Patch {
  const FocusPatch(this.id);

  final int? id;
}

class Frame {
  const Frame(this.base, this.revision, this.reset, this.patches);

  final int base;
  final int revision;
  final bool reset;
  final List<Patch> patches;
}

class Modifiers {
  const Modifiers({this.alt = false, this.ctrl = false, this.shift = false, this.command = false});

  final bool alt;
  final bool ctrl;
  final bool shift;
  final bool command;
}

enum PointerPhase { down, move, up, cancel }

enum PointerButton { primary, secondary, middle }

/// What the user did, for the app.
sealed class Input {
  const Input();
}

class ResizeInput extends Input {
  const ResizeInput(this.width, this.height, this.scale);

  final double width;
  final double height;
  final double scale;
}

class PointerInput extends Input {
  const PointerInput(this.gesture, this.phase, this.x, this.y,
      {this.button = PointerButton.primary, this.touch = true, this.modifiers = const Modifiers()});

  final int gesture;
  final PointerPhase phase;
  final double x;
  final double y;
  final PointerButton button;
  final bool touch;
  final Modifiers modifiers;
}

class ScrollToInput extends Input {
  const ScrollToInput(this.id, this.x, this.y);

  final int id;
  final double x;
  final double y;
}

class KeyInput extends Input {
  const KeyInput(this.key, this.code, {required this.pressed, required this.repeating, this.modifiers = const Modifiers()});

  final String key;
  final String? code;
  final bool pressed;
  final bool repeating;
  final Modifiers modifiers;
}

class TextChangedInput extends Input {
  const TextChangedInput(this.id, this.value);

  final int id;
  final String value;
}

class TextCommittedInput extends Input {
  const TextCommittedInput(this.id);

  final int id;
}

class ToggledInput extends Input {
  const ToggledInput(this.id, this.checked);

  final int id;
  final bool checked;
}

class SelectedInput extends Input {
  const SelectedInput(this.id, this.index);

  final int id;
  final int index;
}

class ActivatedInput extends Input {
  const ActivatedInput(this.id);

  final int id;
}

class FocusedInput extends Input {
  const FocusedInput(this.id);

  final int? id;
}

class BackInput extends Input {
  const BackInput();
}

class LifecycleInput extends Input {
  const LifecycleInput({required this.resumed});

  final bool resumed;
}

class ResetRequestedInput extends Input {
  const ResetRequestedInput();
}

/// The keyboard's return (Go, Done) key in a text field: submits its form.
class SubmitInput extends Input {
  const SubmitInput(this.id);

  final int id;
}

/// Go to [url], one of the app's pages: the platform handed the app a link to it.
class OpenInput extends Input {
  const OpenInput(this.url);

  final String url;
}

/// Decodes and encodes protocol messages.
abstract final class NativeProtocol {
  static Frame decodeFrame(Uint8List bytes) {
    final reader = _Reader(bytes)..header(_kindFrame);
    final base = reader.varint();
    final revision = reader.varint();
    final reset = reader.boolean();
    final count = reader.len();
    final patches = <Patch>[for (var i = 0; i < count; i++) reader.patch()];
    reader.finish();
    return Frame(base, revision, reset, patches);
  }

  static Uint8List encodeInput(Input input) {
    final writer = _Writer()
      ..header(_kindInput)
      ..input(input);
    return writer.takeBytes();
  }

  /// The frames of a parity corpus file: each a little-endian `u32` length and
  /// its bytes.
  static List<Frame> decodeFrames(Uint8List bytes) {
    final frames = <Frame>[];
    var at = 0;
    final data = ByteData.sublistView(bytes);
    while (at < bytes.length) {
      if (at + 4 > bytes.length) throw ProtocolException('corpus ended early');
      final len = data.getUint32(at, Endian.little);
      at += 4;
      if (at + len > bytes.length) throw ProtocolException('corpus ended early');
      frames.add(decodeFrame(Uint8List.sublistView(bytes, at, at + len)));
      at += len;
    }
    return frames;
  }
}

T _enumValue<T>(List<T> values, int index, String name) {
  if (index >= values.length) throw ProtocolException('invalid $name');
  return values[index];
}

class _Reader {
  _Reader(this.bytes) : _data = ByteData.sublistView(bytes);

  final Uint8List bytes;
  final ByteData _data;
  int at = 0;

  void header(int kind) {
    for (final byte in _magic) {
      if (u8() != byte) throw ProtocolException('not a HyperChad native protocol message');
    }
    final version = u8() | (u8() << 8);
    if (version != protocolVersion) throw ProtocolException('unsupported protocol version $version');
    final found = u8();
    if (found != kind) throw ProtocolException('unexpected message kind $found');
  }

  void finish() {
    if (at != bytes.length) throw ProtocolException('message continues after its end');
  }

  int u8() {
    if (at >= bytes.length) throw ProtocolException('message ended early');
    return bytes[at++];
  }

  bool boolean() => switch (u8()) {
        0 => false,
        1 => true,
        _ => throw ProtocolException('invalid boolean'),
      };

  int varint() {
    var value = 0;
    for (var shift = 0; shift < 64; shift += 7) {
      final byte = u8();
      value |= (byte & 0x7f) << shift;
      if (byte & 0x80 == 0) return value;
    }
    throw ProtocolException('invalid varint');
  }

  int len() {
    final len = varint();
    if (len < 0 || len > bytes.length - at) throw ProtocolException('message ended early');
    return len;
  }

  double f32() {
    if (at + 4 > bytes.length) throw ProtocolException('message ended early');
    final value = _data.getFloat32(at, Endian.little);
    at += 4;
    return value;
  }

  String str() {
    final len = this.len();
    final value = utf8.decode(Uint8List.sublistView(bytes, at, at + len), allowMalformed: true);
    at += len;
    return value;
  }

  T? option<T>(T Function() read) => switch (u8()) {
        0 => null,
        1 => read(),
        _ => throw ProtocolException('invalid option'),
      };

  Rect rect() => Rect(f32(), f32(), f32(), f32());

  Color color() => Color(u8(), u8(), u8(), u8());

  Style style() {
    final background = option(color);
    final borders = [for (var i = 0; i < 4; i++) BorderSide(f32(), color())];
    final radii = [for (var i = 0; i < 4; i++) f32()];
    final padding = [for (var i = 0; i < 4; i++) f32()];
    return Style(
      background: background,
      borders: borders,
      radii: radii,
      padding: padding,
      opacity: f32(),
      visible: boolean(),
      clip: boolean(),
    );
  }

  Text text() {
    final content = str();
    final count = len();
    final families = [for (var i = 0; i < count; i++) str()];
    return Text(
      content: content,
      families: families,
      size: f32(),
      weight: varint(),
      italic: boolean(),
      color: color(),
      lineHeight: option(f32),
      align: _enumValue(TextAlign.values, u8(), 'text align'),
      wrap: _enumValue(TextWrap.values, u8(), 'text wrap'),
      underline: boolean(),
      strikethrough: boolean(),
    );
  }

  Control control() {
    switch (u8()) {
      case 0:
        return ButtonControl(boolean());
      case 1:
        return LinkControl(str());
      case 2:
        return TextFieldControl(
          _enumValue(TextFieldKind.values, u8(), 'text field kind'),
          str(),
          option(str),
          boolean(),
          text(),
        );
      case 3:
        return CheckboxControl(boolean(), boolean());
      case 4:
        final count = len();
        final options = [for (var i = 0; i < count; i++) str()];
        return SelectControl(options, option(varint), boolean(), text());
      default:
        throw ProtocolException('invalid control');
    }
  }

  CanvasOp canvasOp() {
    final tag = u8();
    switch (tag) {
      case 0:
        return StrokeWidthOp(f32());
      case 1:
        return StrokeColorOp(color());
      case 2 || 3 || 4:
        final (x1, y1, x2, y2) = (f32(), f32(), f32(), f32());
        return switch (tag) {
          2 => LineOp(x1, y1, x2, y2),
          3 => FillRectOp(x1, y1, x2, y2),
          _ => ClearRectOp(x1, y1, x2, y2),
        };
      default:
        throw ProtocolException('invalid canvas op');
    }
  }

  NodeData data() {
    final style = this.style();
    final Content content = switch (u8()) {
      0 => const NoContent(),
      1 => TextContent(text()),
      2 => ImageContent(str(), _enumValue(ImageFit.values, u8(), 'image fit'), option(str)),
      3 => ControlContent(control()),
      4 => CanvasContent([for (var i = len(); i > 0; i--) canvasOp()]),
      _ => throw ProtocolException('invalid content'),
    };
    final scroll = option(() => Scroll(boolean(), boolean(), f32(), f32()));
    return NodeData(style, content, scroll, boolean());
  }

  Patch patch() => switch (u8()) {
        0 => InsertPatch(varint(), option(varint), varint(), rect(), data()),
        1 => RemovePatch(varint()),
        2 => MovePatch(varint(), option(varint), varint()),
        3 => UpdatePatch(varint(), data()),
        4 => SetRectPatch(varint(), rect()),
        5 => SetScrollPatch(varint(), f32(), f32()),
        6 => SetBackgroundPatch(option(color)),
        7 => SetTitlePatch(option(str)),
        8 => FocusPatch(option(varint)),
        _ => throw ProtocolException('invalid patch'),
      };
}

class _Writer {
  final BytesBuilder _bytes = BytesBuilder(copy: false);
  final ByteData _scratch = ByteData(4);

  Uint8List takeBytes() => _bytes.takeBytes();

  void header(int kind) {
    _bytes.add(_magic);
    u8(protocolVersion & 0xff);
    u8(protocolVersion >> 8);
    u8(kind);
  }

  void u8(int value) => _bytes.addByte(value);

  void boolean(bool value) => u8(value ? 1 : 0);

  void varint(int value) {
    var rest = value;
    while (true) {
      final byte = rest & 0x7f;
      rest = rest >>> 7;
      if (rest == 0) {
        u8(byte);
        return;
      }
      u8(byte | 0x80);
    }
  }

  void f32(double value) {
    _scratch.setFloat32(0, value, Endian.little);
    // A copy: the builder keeps the lists it is given.
    _bytes.add(Uint8List.fromList(_scratch.buffer.asUint8List(0, 4)));
  }

  void str(String value) {
    final encoded = utf8.encode(value);
    varint(encoded.length);
    _bytes.add(encoded);
  }

  void modifiers(Modifiers m) =>
      u8((m.alt ? 1 : 0) | (m.ctrl ? 2 : 0) | (m.shift ? 4 : 0) | (m.command ? 8 : 0));

  void input(Input input) {
    switch (input) {
      case ResizeInput(:final width, :final height, :final scale):
        u8(0);
        f32(width);
        f32(height);
        f32(scale);
      case PointerInput():
        u8(1);
        varint(input.gesture);
        u8(input.phase.index);
        f32(input.x);
        f32(input.y);
        u8(input.button.index);
        boolean(input.touch);
        modifiers(input.modifiers);
      case ScrollToInput(:final id, :final x, :final y):
        u8(2);
        varint(id);
        f32(x);
        f32(y);
      case KeyInput():
        u8(3);
        str(input.key);
        final code = input.code;
        if (code != null) {
          u8(1);
          str(code);
        } else {
          u8(0);
        }
        boolean(input.pressed);
        boolean(input.repeating);
        modifiers(input.modifiers);
      case TextChangedInput(:final id, :final value):
        u8(4);
        varint(id);
        str(value);
      case TextCommittedInput(:final id):
        u8(5);
        varint(id);
      case ToggledInput(:final id, :final checked):
        u8(6);
        varint(id);
        boolean(checked);
      case SelectedInput(:final id, :final index):
        u8(7);
        varint(id);
        varint(index);
      case ActivatedInput(:final id):
        u8(8);
        varint(id);
      case FocusedInput(:final id):
        u8(9);
        if (id != null) {
          u8(1);
          varint(id);
        } else {
          u8(0);
        }
      case BackInput():
        u8(10);
      case LifecycleInput(:final resumed):
        u8(11);
        u8(resumed ? 0 : 1);
      case ResetRequestedInput():
        u8(12);
      case SubmitInput(:final id):
        u8(13);
        varint(id);
      case OpenInput(:final url):
        u8(14);
        str(url);
    }
  }
}
