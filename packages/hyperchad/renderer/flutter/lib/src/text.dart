// Text measurement and layout shared by Rust's layout and the widgets that
// draw: both lay out with the same `TextPainter` settings, so the lines Rust
// measured are the lines Flutter draws.

import 'dart:convert';
import 'dart:ffi';
import 'dart:math' as math;

import 'package:flutter/painting.dart' as painting;
import 'package:flutter/widgets.dart' show TextDirection;

import 'protocol.dart' as hc;

/// Text measurement for the session and text styles for the widgets.
abstract final class HyperChadText {
  static final Map<String, painting.TextStyle> _styles = {};

  /// The style for `families` (comma-separated CSS families, possibly empty)
  /// at `weight` (CSS 100-900) and `size` logical pixels.
  static painting.TextStyle style(String families, int weight, double size, {bool italic = false}) {
    final key = '$families|$weight|$size|$italic';
    return _styles[key] ??= painting.TextStyle(
      fontFamily: _family(families),
      fontWeight: painting.FontWeight.values[((weight / 100).round() - 1).clamp(0, 8)],
      fontStyle: italic ? painting.FontStyle.italic : painting.FontStyle.normal,
      fontSize: size,
      // Lines as tall as the font asks, as the platform toolkits draw them.
      height: null,
    );
  }

  /// The family Flutter draws: the first authored one, or the platform's own
  /// (Roboto, San Francisco) for generic and unknown sans-serif families.
  static String? _family(String families) {
    final first = families
        .split(',')
        .map((name) => name.trim().replaceAll(RegExp('^["\']|["\']\$'), ''))
        .firstWhere((name) => name.isNotEmpty, orElse: () => '');
    return switch (first.toLowerCase()) {
      '' || 'sans-serif' || 'system-ui' || '-apple-system' || 'inter' || 'roboto' || 'helvetica' || 'arial' => null,
      'serif' => 'serif',
      'monospace' || 'ui-monospace' => 'monospace',
      _ => first,
    };
  }

  /// A protocol text run's style, colored and decorated.
  static painting.TextStyle runStyle(hc.Text text) => style(text.families.join(','), text.weight, text.size,
          italic: text.italic)
      .copyWith(
        color: painting.Color(text.color.argb),
        decoration: painting.TextDecoration.combine([
          if (text.underline) painting.TextDecoration.underline,
          if (text.strikethrough) painting.TextDecoration.lineThrough,
        ]),
      );

  /// Each line's width and height when `text` is broken into lines at most
  /// `width` wide (infinite: never), at authored line breaks when `preserve`.
  static List<(double, double)> lines(String text, painting.TextStyle style, double width, {required bool preserve}) {
    final content = preserve ? text : text.replaceAll('\n', ' ');
    final lines = <(double, double)>[];
    for (final paragraph in content.split('\n')) {
      final painter = painting.TextPainter(
        text: painting.TextSpan(text: paragraph, style: style),
        textDirection: TextDirection.ltr,
      )..layout(maxWidth: width.isFinite ? width : double.infinity);
      if (paragraph.isEmpty) {
        lines.add((0, painter.preferredLineHeight));
        painter.dispose();
        continue;
      }
      final metrics = painter.computeLineMetrics();
      for (var i = 0; i < metrics.length; i++) {
        var lineWidth = metrics[i].width;
        // Spaces where a line wraps take no room; at the end of the text they
        // do, as the run may continue inline ("Hey " + "alice").
        if (i == metrics.length - 1) {
          final end = painter.getOffsetForCaret(
            painting.TextPosition(offset: paragraph.length),
            painting.Rect.zero,
          );
          lineWidth = math.max(lineWidth, end.dx - metrics[i].left);
        }
        lines.add((lineWidth, metrics[i].height));
      }
      painter.dispose();
    }
    return lines;
  }

  /// The measuring function Rust calls (`HyperChadMeasure` in `hyperchad.h`),
  /// on the UI isolate while it runs a frame.
  static int measure(
    Pointer<Void> context,
    Pointer<Uint8> text,
    int textLen,
    Pointer<Uint8> families,
    int familiesLen,
    int weight,
    double size,
    double wrapWidth,
    bool preserve,
    Pointer<Float> rows,
    int rowsCapacity,
  ) {
    final string = textLen == 0 ? '' : utf8.decode(text.asTypedList(textLen), allowMalformed: true);
    final names = familiesLen == 0 ? '' : utf8.decode(families.asTypedList(familiesLen), allowMalformed: true);
    final width = wrapWidth.isFinite && wrapWidth < 1000000 ? wrapWidth : double.infinity;
    final measured = lines(string, style(names, weight, size), width, preserve: preserve);
    if (measured.length * 2 <= rowsCapacity) {
      final out = rows.asTypedList(rowsCapacity);
      for (var i = 0; i < measured.length; i++) {
        out[i * 2] = measured[i].$1;
        out[i * 2 + 1] = measured[i].$2;
      }
    }
    return measured.length * 2;
  }
}
