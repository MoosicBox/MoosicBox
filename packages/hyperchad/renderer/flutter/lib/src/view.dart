// A HyperChad app shown with Flutter widgets: the Flutter toolkit.

import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'protocol.dart' as hc;
import 'scene.dart';
import 'session.dart';
import 'text.dart';

/// Shows the app `session` runs: one widget per scene node, at the rect Rust
/// laid it out at, with Flutter text fields, checkboxes, menus and scrolling.
///
/// The view starts the session, sends it its size, and takes Android's back
/// gesture while the app has a page to go back to.
class HyperChadView extends StatefulWidget {
  const HyperChadView({super.key, required this.session, this.onTitle});

  final HyperChadSession session;

  /// Called when the page's title changes.
  final void Function(String? title)? onTitle;

  @override
  State<HyperChadView> createState() => _HyperChadViewState();
}

class _HyperChadViewState extends State<HyperChadView> {
  final Scene _scene = Scene();

  /// A text field the app asked to focus.
  final ValueNotifier<int?> _focusRequest = ValueNotifier(null);
  Size? _size;

  HyperChadSession get _session => widget.session;

  @override
  void initState() {
    super.initState();
    _session.onFrame = _apply;
    _session.start();
  }

  @override
  void dispose() {
    _session.onFrame = null;
    _session.stop();
    _focusRequest.dispose();
    super.dispose();
  }

  void _apply(hc.Frame frame) {
    final title = _scene.title;
    setState(() {
      try {
        _scene.apply(frame);
      } on SceneException catch (error) {
        debugPrint('HyperChad: $error: resetting');
        _session.send(const hc.ResetRequestedInput());
        return;
      }
      if (_scene.focus != null) _focusRequest.value = _scene.focus;
    });
    if (_scene.title != title) widget.onTitle?.call(_scene.title);
  }

  void _resize(Size size) {
    if (size == _size || size.width <= 0) return;
    _size = size;
    _session.send(hc.ResizeInput(size.width, size.height, MediaQuery.devicePixelRatioOf(context)));
  }

  @override
  Widget build(BuildContext context) {
    final background = _scene.background;
    final dark = background != null &&
        background.a >= 128 &&
        (0.2126 * background.r + 0.7152 * background.g + 0.0722 * background.b) / 255 <= 0.5;
    return ValueListenableBuilder<bool>(
      valueListenable: _session.canGoBack,
      builder: (context, canGoBack, child) => PopScope(
        canPop: !canGoBack,
        onPopInvokedWithResult: (didPop, _) {
          if (!didPop) _session.back();
        },
        child: child!,
      ),
      child: AnnotatedRegion<SystemUiOverlayStyle>(
        value: dark ? SystemUiOverlayStyle.light : SystemUiOverlayStyle.dark,
        child: ColoredBox(
          color: background == null ? Theme.of(context).colorScheme.surface : Color(background.argb),
          child: SafeArea(
            child: LayoutBuilder(builder: (context, constraints) {
              final size = constraints.biggest;
              WidgetsBinding.instance.addPostFrameCallback((_) {
                if (mounted) _resize(size);
              });
              return Material(
                type: MaterialType.transparency,
                child: Stack(
                  clipBehavior: Clip.none,
                  children: [for (final id in _scene.roots) _NodeBox(id: id, view: this)],
                ),
              );
            }),
          ),
        ),
      ),
    );
  }
}

bool _activatable(hc.NodeData data) => switch (data.content) {
      hc.ControlContent(control: hc.ButtonControl() || hc.LinkControl()) => true,
      hc.ControlContent() => false,
      _ => data.interactive,
    };

BorderRadius _radius(List<double> radii) => BorderRadius.only(
      topLeft: Radius.circular(radii[0]),
      topRight: Radius.circular(radii[1]),
      bottomRight: Radius.circular(radii[2]),
      bottomLeft: Radius.circular(radii[3]),
    );

/// One node: its box, its content and its children, at its rect.
class _NodeBox extends StatelessWidget {
  _NodeBox({required this.id, required this.view}) : super(key: ValueKey(id));

  final int id;
  final _HyperChadViewState view;

  @override
  Widget build(BuildContext context) {
    final node = view._scene.nodes[id];
    if (node == null) return const SizedBox.shrink();
    final style = node.data.style;
    final rect = node.rect;
    // An image takes the box's rounded shape, under its borders.
    final image = node.data.content is hc.ImageContent;
    Widget box = CustomPaint(
      painter: _BoxPainter(style, borders: !image),
      foregroundPainter: image ? _BoxPainter(style, background: false) : null,
      child: Stack(
        clipBehavior: Clip.none,
        children: [
          Positioned.fill(
            child: image
                ? ClipRRect(borderRadius: _radius(style.radii), child: _content(context, node))
                : _content(context, node),
          ),
          if (node.data.scroll != null)
            Positioned.fill(child: _ScrollBox(id: id, node: node, view: view))
          else
            for (final child in node.children) _NodeBox(id: child, view: view),
        ],
      ),
    );
    if (style.clip) {
      box = ClipRRect(borderRadius: _radius(style.radii), child: box);
    }
    if (style.visible && _activatable(node.data)) {
      box = GestureDetector(
        behavior: HitTestBehavior.opaque,
        onTap: () => view._session.send(hc.ActivatedInput(id)),
        child: box,
      );
    }
    return Positioned(
      left: rect.x,
      top: rect.y,
      width: rect.width,
      height: rect.height,
      child: IgnorePointer(
        ignoring: !style.visible,
        child: Opacity(opacity: style.visible ? style.opacity.clamp(0, 1) : 0, child: box),
      ),
    );
  }

  Widget _content(BuildContext context, SceneNode node) {
    switch (node.data.content) {
      case hc.TextContent(:final text):
        return CustomPaint(painter: _TextRunPainter(text));
      case hc.ImageContent(:final source, :final fit):
        final boxFit = switch (fit) {
          hc.ImageFit.fill => BoxFit.fill,
          hc.ImageFit.contain => BoxFit.contain,
          hc.ImageFit.cover => BoxFit.cover,
          hc.ImageFit.none => BoxFit.none,
        };
        if (!source.startsWith('http')) {
          // One of the app's own images, drawn at the box's size in pixels.
          final ratio = MediaQuery.devicePixelRatioOf(context);
          final bytes = view._session.image(
            source,
            (node.rect.width * ratio).ceil(),
            (node.rect.height * ratio).ceil(),
          );
          if (bytes == null) return const SizedBox.shrink();
          return Image.memory(bytes, fit: boxFit, gaplessPlayback: true, errorBuilder: (_, _, _) => const SizedBox.shrink());
        }
        return Image.network(source, fit: boxFit, errorBuilder: (_, _, _) => const SizedBox.shrink());
      case hc.CanvasContent(:final ops):
        return ClipRect(child: CustomPaint(painter: _CanvasPainter(ops), size: Size.infinite));
      case hc.ControlContent(:final control):
        final style = node.data.style;
        return Padding(
          padding: EdgeInsets.fromLTRB(
            style.borders[3].width + style.padding[3],
            style.borders[0].width + style.padding[0],
            style.borders[1].width + style.padding[1],
            style.borders[2].width + style.padding[2],
          ),
          child: _control(control),
        );
      case hc.NoContent():
        return const SizedBox.shrink();
    }
  }

  Widget _control(hc.Control control) {
    switch (control) {
      case hc.TextFieldControl():
        return _FieldBox(id: id, control: control, view: view);
      case hc.CheckboxControl(:final checked, :final enabled):
        return _CheckBox(id: id, checked: checked, enabled: enabled, view: view);
      case hc.SelectControl(:final options, :final selected, :final enabled, :final text):
        return DropdownButtonHideUnderline(
          child: DropdownButton<int>(
            isExpanded: true,
            value: selected != null && selected < options.length ? selected : null,
            style: HyperChadText.runStyle(text),
            items: [
              for (var i = 0; i < options.length; i++) DropdownMenuItem(value: i, child: Text(options[i])),
            ],
            onChanged: enabled ? (index) => view._session.send(hc.SelectedInput(id, index!)) : null,
          ),
        );
      case hc.ButtonControl() || hc.LinkControl():
        return const SizedBox.shrink();
    }
  }
}

/// A box's background and borders, shaped as a browser shapes them. The
/// borders fill the band between the box's rounded outline and its inner edge,
/// whose corners shrink by the borders' widths; each side reaches the lines
/// joining the outer corners to the inner ones. So a round button's thick
/// bottom border is a crescent, and a thin border on a circle is a ring.
class _BoxPainter extends CustomPainter {
  _BoxPainter(this.style, {this.background = true, this.borders = true});

  final hc.Style style;
  final bool background;
  final bool borders;

  @override
  void paint(Canvas canvas, Size size) {
    final (w, h) = (size.width, size.height);
    if (w <= 0 || h <= 0) return;
    final r = _scaledRadii(style.radii, size);
    final outer = RRect.fromLTRBAndCorners(
      0,
      0,
      w,
      h,
      topLeft: Radius.circular(r[0]),
      topRight: Radius.circular(r[1]),
      bottomRight: Radius.circular(r[2]),
      bottomLeft: Radius.circular(r[3]),
    );
    if (background && style.background != null) {
      canvas.drawRRect(outer, Paint()..color = Color(style.background!.argb));
    }
    if (!borders) return;
    final widths = [for (final side in style.borders) math.max(0.0, side.width)];
    final sides = [for (var i = 0; i < 4; i++) if (widths[i] > 0) i];
    if (sides.isEmpty) return;
    final (t, rt, b, l) = (widths[0], widths[1], widths[2], widths[3]);
    final ring = Path()
      ..fillType = PathFillType.evenOdd
      ..addRRect(outer);
    if (w - l - rt > 0 && h - t - b > 0) {
      ring.addRRect(RRect.fromLTRBAndCorners(
        l,
        t,
        w - rt,
        h - b,
        topLeft: Radius.elliptical(math.max(0, r[0] - l), math.max(0, r[0] - t)),
        topRight: Radius.elliptical(math.max(0, r[1] - rt), math.max(0, r[1] - t)),
        bottomRight: Radius.elliptical(math.max(0, r[2] - rt), math.max(0, r[2] - b)),
        bottomLeft: Radius.elliptical(math.max(0, r[3] - l), math.max(0, r[3] - b)),
      ));
    }
    final colors = {for (final side in sides) style.borders[side].color.argb};
    if (colors.length == 1) {
      canvas.drawPath(ring, Paint()..color = Color(colors.first));
      return;
    }
    for (final side in sides) {
      final wedge = switch (side) {
        0 => _wedge(w, h, t, l, rt, (x, y) => Offset(x, y)),
        1 => _wedge(h, w, rt, t, b, (x, y) => Offset(w - y, x)),
        2 => _wedge(w, h, b, l, rt, (x, y) => Offset(x, h - y)),
        _ => _wedge(h, w, l, t, b, (x, y) => Offset(y, x)),
      };
      canvas.save();
      canvas.clipPath(wedge);
      canvas.drawPath(ring, Paint()..color = Color(style.borders[side].color.argb));
      canvas.restore();
    }
  }

  @override
  bool shouldRepaint(_BoxPainter oldDelegate) =>
      oldDelegate.style != style ||
      oldDelegate.background != background ||
      oldDelegate.borders != borders;
}

/// The corners' radii, scaled down together where they'd overlap.
List<double> _scaledRadii(List<double> radii, Size size) {
  final r = [for (final radius in radii) math.max(0.0, radius)];
  var scale = 1.0;
  for (final (sum, side) in [
    (r[0] + r[1], size.width),
    (r[3] + r[2], size.width),
    (r[0] + r[3], size.height),
    (r[1] + r[2], size.height),
  ]) {
    if (sum > side) scale = math.min(scale, side / sum);
  }
  return [for (final radius in r) radius * scale];
}

/// One side's part of the box: along a side `length` long, of width `own`,
/// toward the box's middle (`depth` away is the far side), bounded by the lines
/// from its outer corners through the inner ones (where the neighboring sides
/// are `start` and `end` wide). `at` maps the side's own coordinates (along it,
/// into the box) to the box's.
Path _wedge(
  double length,
  double depth,
  double own,
  double start,
  double end,
  Offset Function(double, double) at,
) {
  final middle = depth / 2;
  final first = start * middle / own;
  final last = length - end * middle / own;
  final List<(double, double)> points;
  if (first <= last) {
    points = [(0, 0), (length, 0), (last, middle), (first, middle)];
  } else {
    // The joins meet before the middle.
    final reach = length / (start + end);
    points = [(0, 0), (length, 0), (start * reach, own * reach)];
  }
  return Path()..addPolygon([for (final (x, y) in points) at(x, y)], true);
}

/// A text node's lines: those Rust measured at this width, with an ellipsis
/// when the node asks.
/// Replays what the app drew on a canvas, onto a layer so erasing leaves
/// what's behind it.
class _CanvasPainter extends CustomPainter {
  _CanvasPainter(this.ops);

  final List<hc.CanvasOp> ops;

  @override
  void paint(Canvas canvas, Size size) {
    if (ops.isEmpty) return;
    canvas.saveLayer(Offset.zero & size, Paint());
    final paint = Paint()
      ..color = const Color(0xff000000)
      ..strokeWidth = 1;
    final clear = Paint()..blendMode = BlendMode.clear;
    Rect rect(hc.PointsOp op) => Rect.fromPoints(Offset(op.x1, op.y1), Offset(op.x2, op.y2));
    for (final op in ops) {
      switch (op) {
        case hc.StrokeWidthOp(:final width):
          paint.strokeWidth = width;
        case hc.StrokeColorOp(:final color):
          paint.color = Color(color.argb);
        case hc.LineOp():
          canvas.drawLine(Offset(op.x1, op.y1), Offset(op.x2, op.y2), paint..style = PaintingStyle.stroke);
        case hc.FillRectOp():
          canvas.drawRect(rect(op), paint..style = PaintingStyle.fill);
        case hc.ClearRectOp():
          canvas.drawRect(rect(op), clear);
      }
    }
    canvas.restore();
  }

  @override
  bool shouldRepaint(_CanvasPainter old) => old.ops != ops;
}

class _TextRunPainter extends CustomPainter {
  _TextRunPainter(this.text);

  final hc.Text text;

  @override
  void paint(Canvas canvas, Size size) {
    final painter = TextPainter(
      text: TextSpan(text: text.content, style: HyperChadText.runStyle(text)),
      textDirection: TextDirection.ltr,
      textAlign: switch (text.align) {
        hc.TextAlign.start => TextAlign.left,
        hc.TextAlign.center => TextAlign.center,
        hc.TextAlign.end => TextAlign.right,
        hc.TextAlign.justify => TextAlign.justify,
      },
      maxLines: text.wrap == hc.TextWrap.wrap ? null : 1,
      ellipsis: text.wrap == hc.TextWrap.ellipsis ? '…' : null,
    );
    // Rust measured these lines at this width; a hair of slack keeps a line
    // that exactly fits from breaking on rounding.
    painter.layout(
      minWidth: text.align == hc.TextAlign.start ? 0 : size.width,
      maxWidth: switch (text.wrap) {
        hc.TextWrap.wrap => size.width + 0.5,
        hc.TextWrap.noWrap => double.infinity,
        hc.TextWrap.ellipsis => size.width,
      },
    );
    if (text.wrap != hc.TextWrap.wrap) {
      canvas.save();
      canvas.clipRect(Offset.zero & size);
    }
    painter.paint(canvas, Offset.zero);
    if (text.wrap != hc.TextWrap.wrap) canvas.restore();
    painter.dispose();
  }

  @override
  bool shouldRepaint(_TextRunPainter oldDelegate) => oldDelegate.text != text;
}

/// A scroll container's scrolled content.
class _ScrollBox extends StatefulWidget {
  const _ScrollBox({required this.id, required this.node, required this.view});

  final int id;
  final SceneNode node;
  final _HyperChadViewState view;

  @override
  State<_ScrollBox> createState() => _ScrollBoxState();
}

class _ScrollBoxState extends State<_ScrollBox> {
  final ScrollController _controller = ScrollController();

  /// Where a scroller that scrolls both ways is panned to.
  final TransformationController _pan = TransformationController();
  Size _viewport = Size.zero;
  late (double, double) _appScroll = (widget.node.scrollX, widget.node.scrollY);

  bool get _horizontal {
    final scroll = widget.node.data.scroll!;
    return scroll.x && !scroll.y;
  }

  bool get _both {
    final scroll = widget.node.data.scroll!;
    return scroll.x && scroll.y;
  }

  @override
  void initState() {
    super.initState();
    _controller.addListener(_scrolled);
    _pan.addListener(_panned);
    WidgetsBinding.instance.addPostFrameCallback((_) => _follow());
  }

  @override
  void didUpdateWidget(_ScrollBox oldWidget) {
    super.didUpdateWidget(oldWidget);
    final scroll = (widget.node.scrollX, widget.node.scrollY);
    if (scroll != _appScroll) {
      // The app scrolled it (say, into view).
      _appScroll = scroll;
      WidgetsBinding.instance.addPostFrameCallback((_) => _follow());
    }
  }

  void _follow() {
    if (_both) {
      final scroll = widget.node.data.scroll!;
      final x = _appScroll.$1.clamp(0.0, math.max(0.0, scroll.contentWidth - _viewport.width)).toDouble();
      final y = _appScroll.$2.clamp(0.0, math.max(0.0, scroll.contentHeight - _viewport.height)).toDouble();
      final current = _pan.value.getTranslation();
      if ((current.x + x).abs() > 0.5 || (current.y + y).abs() > 0.5) {
        _pan.value = Matrix4.translationValues(-x, -y, 0);
      }
      return;
    }
    if (!_controller.hasClients) return;
    final target = _horizontal ? _appScroll.$1 : _appScroll.$2;
    final position = _controller.position;
    final offset = target.clamp(position.minScrollExtent, position.maxScrollExtent);
    if ((position.pixels - offset).abs() > 0.5) _controller.jumpTo(offset);
  }

  /// The user panned it.
  void _panned() {
    final translation = _pan.value.getTranslation();
    widget.view._session.send(hc.ScrollToInput(widget.id, -translation.x, -translation.y));
  }

  /// The user scrolled it.
  void _scrolled() {
    final offset = _controller.offset;
    widget.view._session.send(hc.ScrollToInput(widget.id, _horizontal ? offset : 0, _horizontal ? 0 : offset));
  }

  @override
  void dispose() {
    _controller.dispose();
    _pan.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scroll = widget.node.data.scroll!;
    final content = SizedBox(
      width: scroll.contentWidth,
      height: scroll.contentHeight,
      child: Stack(
        clipBehavior: Clip.none,
        children: [for (final child in widget.node.children) _NodeBox(id: child, view: widget.view)],
      ),
    );
    if (_both) {
      // Both ways at once, as a browser pans: a scroll view takes a drag
      // along its own axis only.
      return LayoutBuilder(builder: (context, constraints) {
        _viewport = constraints.biggest;
        return InteractiveViewer(
          transformationController: _pan,
          constrained: false,
          scaleEnabled: false,
          boundaryMargin: EdgeInsets.zero,
          child: content,
        );
      });
    }
    return SingleChildScrollView(
      controller: _controller,
      scrollDirection: _horizontal ? Axis.horizontal : Axis.vertical,
      child: content,
    );
  }
}

/// A checkbox: the user's toggles stand until the app itself changes it.
class _CheckBox extends StatefulWidget {
  const _CheckBox({required this.id, required this.checked, required this.enabled, required this.view});

  final int id;
  final bool checked;
  final bool enabled;
  final _HyperChadViewState view;

  @override
  State<_CheckBox> createState() => _CheckBoxState();
}

class _CheckBoxState extends State<_CheckBox> {
  late bool _on = widget.checked;

  @override
  void didUpdateWidget(_CheckBox oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.checked != oldWidget.checked) _on = widget.checked;
  }

  @override
  Widget build(BuildContext context) => FittedBox(
        fit: BoxFit.contain,
        alignment: Alignment.centerLeft,
        child: Checkbox(
          value: _on,
          materialTapTargetSize: MaterialTapTargetSize.shrinkWrap,
          visualDensity: VisualDensity.compact,
          onChanged: widget.enabled
              ? (now) {
                  setState(() => _on = now ?? false);
                  widget.view._session.send(hc.ToggledInput(widget.id, _on));
                }
              : null,
        ),
      );
}

/// A text field: the user's edits stand until the app itself changes the value.
class _FieldBox extends StatefulWidget {
  const _FieldBox({required this.id, required this.control, required this.view});

  final int id;
  final hc.TextFieldControl control;
  final _HyperChadViewState view;

  @override
  State<_FieldBox> createState() => _FieldBoxState();
}

class _FieldBoxState extends State<_FieldBox> {
  late final TextEditingController _controller = TextEditingController(text: widget.control.value);
  final FocusNode _focus = FocusNode();

  HyperChadSession get _session => widget.view._session;

  @override
  void initState() {
    super.initState();
    _focus.addListener(_focusChanged);
    widget.view._focusRequest.addListener(_focusRequested);
    _focusRequested();
  }

  @override
  void didUpdateWidget(_FieldBox oldWidget) {
    super.didUpdateWidget(oldWidget);
    final value = widget.control.value;
    if (value != oldWidget.control.value && value != _controller.text) {
      _controller.value = TextEditingValue(text: value, selection: TextSelection.collapsed(offset: value.length));
    }
  }

  void _focusRequested() {
    if (widget.view._focusRequest.value == widget.id) {
      widget.view._focusRequest.value = null;
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted) _focus.requestFocus();
      });
    }
  }

  void _focusChanged() {
    if (_focus.hasFocus) {
      _session.send(hc.FocusedInput(widget.id));
    } else {
      _session
        ..send(const hc.FocusedInput(null))
        ..send(hc.TextCommittedInput(widget.id));
    }
  }

  @override
  void dispose() {
    widget.view._focusRequest.removeListener(_focusRequested);
    _focus.dispose();
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final control = widget.control;
    final kind = control.kind;
    final style = HyperChadText.runStyle(control.text);
    final multiline = kind == hc.TextFieldKind.multiline;
    return Align(
      alignment: multiline ? Alignment.topLeft : Alignment.centerLeft,
      child: TextField(
        controller: _controller,
        focusNode: _focus,
        enabled: control.enabled,
        style: style,
        obscureText: kind == hc.TextFieldKind.password,
        maxLines: multiline ? null : 1,
        keyboardType: switch (kind) {
          hc.TextFieldKind.email => TextInputType.emailAddress,
          hc.TextFieldKind.number => const TextInputType.numberWithOptions(decimal: true),
          hc.TextFieldKind.tel => TextInputType.phone,
          hc.TextFieldKind.url => TextInputType.url,
          hc.TextFieldKind.multiline => TextInputType.multiline,
          _ => TextInputType.text,
        },
        autocorrect: !const [hc.TextFieldKind.email, hc.TextFieldKind.url, hc.TextFieldKind.password].contains(kind),
        textInputAction: multiline
            ? TextInputAction.newline
            : (kind == hc.TextFieldKind.search ? TextInputAction.search : TextInputAction.go),
        decoration: InputDecoration.collapsed(
          hintText: control.placeholder,
          hintStyle: style.copyWith(color: style.color?.withValues(alpha: 0.45)),
        ),
        onChanged: (value) => _session.send(hc.TextChangedInput(widget.id, value)),
        // Return submits the field's form, as Enter does in a browser.
        onSubmitted: (_) => _session
          ..send(hc.TextCommittedInput(widget.id))
          ..send(hc.SubmitInput(widget.id)),
      ),
    );
  }
}
