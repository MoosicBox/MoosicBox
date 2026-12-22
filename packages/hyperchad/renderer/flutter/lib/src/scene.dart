// The tree a toolkit shows, kept up to date by frames: the Dart twin of the
// Rust reference `hyperchad_renderer_native_protocol::scene::Scene`. The
// Flutter toolkit renders from it; the parity corpus checks that it reaches
// the same `dump` as the reference for the same frames.

import 'dart:typed_data';

import 'protocol.dart';

/// A node as the toolkit holds it: where it is, what it shows, its children.
class SceneNode {
  SceneNode(this.parent, this.children, this.rect, this.data, this.scrollX, this.scrollY);

  int? parent;
  List<int> children;
  Rect rect;
  NodeData data;

  /// The content offset the app last scrolled it to.
  double scrollX;
  double scrollY;

  SceneNode copy() => SceneNode(parent, List.of(children), rect, data, scrollX, scrollY);
}

/// Why a frame could not be applied.
class SceneException implements Exception {
  SceneException(this.message);

  final String message;

  @override
  String toString() => 'SceneException: $message';
}

class Scene {
  int revision = 0;
  List<int> roots = [];
  Map<int, SceneNode> nodes = {};
  Color? background;
  String? title;
  int? focus;

  Scene copy() => Scene()
    ..revision = revision
    ..roots = List.of(roots)
    ..nodes = {for (final entry in nodes.entries) entry.key: entry.value.copy()}
    ..background = background
    ..title = title
    ..focus = focus;

  /// Applies `frame`, all of it or none of it.
  void apply(Frame frame) {
    if (!frame.reset && frame.base != revision) {
      throw SceneException('frame for revision ${frame.base}, scene at $revision');
    }
    final next = frame.reset ? Scene() : copy();
    for (final patch in frame.patches) {
      next._patch(patch);
    }
    revision = frame.revision;
    roots = next.roots;
    nodes = next.nodes;
    background = next.background;
    title = next.title;
    focus = next.focus;
  }

  List<int> _siblings(int? parent) {
    if (parent == null) return roots;
    final node = nodes[parent];
    if (node == null) throw SceneException('unknown node ${_u64(parent)}');
    return node.children;
  }

  void _place(int id, int? parent, int index) {
    final siblings = _siblings(parent);
    if (index < 0 || index > siblings.length) throw SceneException('index $index for ${_u64(id)}');
    siblings.insert(index, id);
  }

  void _detach(int id) {
    final node = nodes[id];
    if (node == null) throw SceneException('unknown node ${_u64(id)}');
    _siblings(node.parent).remove(id);
  }

  void _removeSubtree(int id) {
    final node = nodes.remove(id);
    if (node == null) return;
    if (focus == id) focus = null;
    for (final child in node.children) {
      _removeSubtree(child);
    }
  }

  SceneNode _node(int id) => nodes[id] ?? (throw SceneException('unknown node ${_u64(id)}'));

  void _patch(Patch patch) {
    switch (patch) {
      case InsertPatch(:final id, :final parent, :final index, :final rect, :final data):
        if (nodes.containsKey(id)) throw SceneException('duplicate node ${_u64(id)}');
        _place(id, parent, index);
        nodes[id] = SceneNode(parent, [], rect, data, 0, 0);
      case RemovePatch(:final id):
        _detach(id);
        _removeSubtree(id);
      case MovePatch(:final id, :final parent, :final index):
        final node = _node(id);
        var ancestor = parent;
        while (ancestor != null) {
          if (ancestor == id) throw SceneException('moving ${_u64(id)} into itself');
          ancestor = _node(ancestor).parent;
        }
        _detach(id);
        _place(id, parent, index);
        node.parent = parent;
      case UpdatePatch(:final id, :final data):
        _node(id).data = data;
      case SetRectPatch(:final id, :final rect):
        _node(id).rect = rect;
      case SetScrollPatch(:final id, :final x, :final y):
        _node(id)
          ..scrollX = x
          ..scrollY = y;
      case SetBackgroundPatch(:final color):
        background = color;
      case SetTitlePatch(:final title):
        this.title = title;
      case FocusPatch(:final id):
        if (id != null && !nodes.containsKey(id)) throw SceneException('unknown node ${_u64(id)}');
        focus = id;
    }
  }

  /// A node's rect in window coordinates: its own rect offset by its
  /// ancestors' positions and scroll offsets.
  Rect? windowRect(int id) {
    final node = nodes[id];
    if (node == null) return null;
    var rect = node.rect;
    var parent = node.parent;
    while (parent != null) {
      final ancestor = nodes[parent];
      if (ancestor == null) break;
      rect = rect.offset(ancestor.rect.x - ancestor.scrollX, ancestor.rect.y - ancestor.scrollY);
      parent = ancestor.parent;
    }
    return rect;
  }

  /// The canonical text form the Rust reference scene's `dump` writes, line
  /// for line (see its documentation).
  String dump() {
    final out = StringBuffer()
      ..writeln('revision ${_u64(revision)}')
      ..writeln('background ${background == null ? '-' : _color(background!)}')
      ..writeln('title ${title == null ? '-' : _quote(title!)}')
      ..writeln('focus ${focus == null ? '-' : _u64(focus!)}');
    for (final root in roots) {
      _dumpNode(root, 0, out);
    }
    return out.toString();
  }

  void _dumpNode(int id, int depth, StringBuffer out) {
    final node = nodes[id];
    if (node == null) return;
    final style = node.data.style;
    final rect = node.rect;
    out
      ..write('  ' * depth)
      ..write('node ${_u64(id)} rect ${_float(rect.x)} ${_float(rect.y)} ${_float(rect.width)} ${_float(rect.height)}')
      ..write(' scroll ${_float(node.scrollX)} ${_float(node.scrollY)}');
    if (style.background != null) out.write(' bg ${_color(style.background!)}');
    if ((style.opacity - 1).abs() > _f32Epsilon) out.write(' opacity ${_float(style.opacity)}');
    if (!style.visible) out.write(' hidden');
    if (style.clip) out.write(' clip');
    if (node.data.interactive) out.write(' interactive');
    final scroll = node.data.scroll;
    if (scroll != null) {
      final axes = switch ((scroll.x, scroll.y)) {
        (true, true) => 'xy',
        (true, false) => 'x',
        (false, true) => 'y',
        (false, false) => '-',
      };
      out.write(' scrolls $axes ${_float(scroll.contentWidth)} ${_float(scroll.contentHeight)}');
    }
    out.writeln(' ${_content(node.data.content)}');
    for (final child in node.children) {
      _dumpNode(child, depth + 1, out);
    }
  }
}

/// `f32::EPSILON`.
const double _f32Epsilon = 1.1920929e-7;

final ByteData _bits = ByteData(4);

String _u64(int value) => BigInt.from(value).toUnsigned(64).toString();

String _float(double value) {
  _bits.setFloat32(0, value);
  return _bits.getUint32(0).toRadixString(16).padLeft(8, '0');
}

String _color(Color color) =>
    [color.r, color.g, color.b, color.a].map((byte) => byte.toRadixString(16).padLeft(2, '0')).join();

String _quote(String text) {
  final quoted = StringBuffer('"');
  for (final rune in text.runes) {
    switch (rune) {
      case 0x5c:
        quoted.write(r'\\');
      case 0x22:
        quoted.write(r'\"');
      case 0x0a:
        quoted.write(r'\n');
      default:
        quoted.writeCharCode(rune);
    }
  }
  quoted.write('"');
  return quoted.toString();
}

String _content(Content content) => switch (content) {
      NoContent() => 'none',
      TextContent(:final text) =>
        'text ${_quote(text.content)} ${_float(text.size)} ${text.weight} ${_color(text.color)}',
      ImageContent(:final source) => 'image ${_quote(source)}',
      CanvasContent(:final ops) => 'canvas ${ops.length}',
      ControlContent(control: ButtonControl(:final enabled)) => 'button $enabled',
      ControlContent(control: LinkControl(:final href)) => 'link ${_quote(href)}',
      ControlContent(control: TextFieldControl(:final kind, :final value)) => 'field ${kind.index} ${_quote(value)}',
      ControlContent(control: CheckboxControl(:final checked)) => 'checkbox $checked',
      ControlContent(control: SelectControl(:final options, :final selected)) =>
        ['select ${selected ?? '-'}', ...options.map(_quote)].join(' '),
    };
