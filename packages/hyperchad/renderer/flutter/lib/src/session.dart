// A running HyperChad app, through the C interface its library exports
// (`hyperchad_renderer_native::ffi`, `hyperchad.h`).

import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';

import 'protocol.dart';
import 'text.dart';

final class _Bytes extends Struct {
  external Pointer<Uint8> ptr;

  @Size()
  external int len;

  @Size()
  external int capacity;
}

typedef MeasureNative = Size Function(Pointer<Void> context, Pointer<Uint8> text, Size textLen,
    Pointer<Uint8> families, Size familiesLen, Uint16 weight, Float size, Float wrapWidth, Bool preserve,
    Pointer<Float> rows, Size rowsCapacity);

typedef _CreateNative = Pointer<Void> Function(
    Pointer<Utf8> dataDir, Pointer<NativeFunction<MeasureNative>> measure, Pointer<Void> context);
typedef _Create = Pointer<Void> Function(
    Pointer<Utf8> dataDir, Pointer<NativeFunction<MeasureNative>> measure, Pointer<Void> context);
typedef _HandleInt = Int32 Function(Pointer<Void> handle);
typedef _HandleIntDart = int Function(Pointer<Void> handle);
typedef _InputNative = Bool Function(Pointer<Void> handle, Pointer<Uint8> bytes, Size len);
typedef _Input = bool Function(Pointer<Void> handle, Pointer<Uint8> bytes, int len);
typedef _FrameNative = Bool Function(Pointer<Void> handle, Uint64 nowMs, Pointer<_Bytes> out);
typedef _FrameDart = bool Function(Pointer<Void> handle, int nowMs, Pointer<_Bytes> out);
typedef _DeadlineNative = Int64 Function(Pointer<Void> handle);
typedef _Deadline = int Function(Pointer<Void> handle);
typedef _EffectsNative = Void Function(Pointer<Void> handle, Pointer<_Bytes> out);
typedef _Effects = void Function(Pointer<Void> handle, Pointer<_Bytes> out);
typedef _FreeNative = Void Function(_Bytes bytes);
typedef _Free = void Function(_Bytes bytes);
typedef _ImageNative = Bool Function(
    Pointer<Void> handle, Pointer<Uint8> source, Size sourceLen, Uint32 width, Uint32 height, Pointer<_Bytes> out);
typedef _Image = bool Function(
    Pointer<Void> handle, Pointer<Uint8> source, int sourceLen, int width, int height, Pointer<_Bytes> out);
typedef _DestroyNative = Void Function(Pointer<Void> handle);
typedef _Destroy = void Function(Pointer<Void> handle);

/// The app library's C interface.
class _Library {
  _Library(DynamicLibrary library)
      : create = library.lookupFunction<_CreateNative, _Create>('hyperchad_create'),
        wakeFd = library.lookupFunction<_HandleInt, _HandleIntDart>('hyperchad_wake_fd'),
        input = library.lookupFunction<_InputNative, _Input>('hyperchad_input'),
        frame = library.lookupFunction<_FrameNative, _FrameDart>('hyperchad_frame'),
        nextDeadline = library.lookupFunction<_DeadlineNative, _Deadline>('hyperchad_next_deadline'),
        takeEffects = library.lookupFunction<_EffectsNative, _Effects>('hyperchad_take_effects'),
        image = library.lookupFunction<_ImageNative, _Image>('hyperchad_image'),
        bytesFree = library.lookupFunction<_FreeNative, _Free>('hyperchad_bytes_free'),
        destroy = library.lookupFunction<_DestroyNative, _Destroy>('hyperchad_destroy');

  final _Create create;
  final _HandleIntDart wakeFd;
  final _Input input;
  final _FrameDart frame;
  final _Deadline nextDeadline;
  final _Effects takeEffects;
  final _Image image;
  final _Free bytesFree;
  final _Destroy destroy;
}

/// The app's library: on Android its shared library (`lib<name>.so`), on iOS
/// the app executable its static library is linked into.
DynamicLibrary openAppLibrary(String name) =>
    Platform.isAndroid ? DynamicLibrary.open('lib$name.so') : DynamicLibrary.process();

/// A running HyperChad app: the app's native session, its frames, input and
/// effects. The toolkit gets each frame ([onFrame]) and sends the user's input
/// with [send].
///
/// Frames are produced (routing, layout, diffing) on the UI isolate, so that
/// Rust's layout can measure text with Flutter's own text layout as it runs; a
/// helper isolate only watches the session's wake descriptor.
class HyperChadSession {
  HyperChadSession(DynamicLibrary library, {required this.dataDir}) : _lib = _Library(library);

  final _Library _lib;

  /// The app's private data directory, for state it keeps across launches.
  final String dataDir;

  Pointer<Void> _handle = nullptr;
  NativeCallable<MeasureNative>? _measure;
  Isolate? _waker;
  ReceivePort? _wakes;
  SendPort? _wakerAck;
  Timer? _deadline;
  bool _scheduled = false;
  bool _woken = false;
  final Stopwatch _clock = Stopwatch()..start();

  /// Called with each frame, to apply to the toolkit's tree.
  void Function(Frame frame)? onFrame;

  /// Called for a custom action the app's host handles.
  void Function(String action)? onAction;

  /// Called for a link to open outside the app (`open:<url>`).
  void Function(String url)? onOpenUrl;

  /// Whether the app has a page to go back to.
  final ValueNotifier<bool> canGoBack = ValueNotifier(false);

  bool get started => _handle != nullptr;

  /// Starts the app; its library must export the C interface.
  void start() {
    if (started) return;
    _measure = NativeCallable<MeasureNative>.isolateLocal(HyperChadText.measure, exceptionalReturn: 0);
    final dir = dataDir.toNativeUtf8();
    try {
      _handle = _lib.create(dir, _measure!.nativeFunction, nullptr);
    } finally {
      malloc.free(dir);
    }
    if (_handle == nullptr) {
      _measure?.close();
      _measure = null;
      throw StateError('the HyperChad app could not start');
    }
    final wakes = ReceivePort();
    _wakes = wakes;
    wakes.listen((message) {
      if (message is SendPort) {
        _wakerAck = message;
      } else {
        _woken = true;
        _runFrame();
      }
    });
    final errors = ReceivePort()..listen((error) => debugPrint('HyperChad: waker failed: $error'));
    Isolate.spawn(_watchWakes, (_lib.wakeFd(_handle), wakes.sendPort), onError: errors.sendPort).then((isolate) {
      if (started) {
        _waker = isolate;
      } else {
        isolate.kill(priority: Isolate.immediate);
      }
    });
    _schedule();
  }

  /// Stops the app and releases its session.
  void stop() {
    if (!started) return;
    _deadline?.cancel();
    _waker?.kill(priority: Isolate.immediate);
    _waker = null;
    _wakes?.close();
    _wakes = null;
    _lib.destroy(_handle);
    _handle = nullptr;
    _measure?.close();
    _measure = null;
  }

  /// The app's own images (built into it), encoded, by source and pixel size.
  final Map<String, Uint8List?> _images = {};

  /// One of the app's own images (built into it, as `source`), encoded as PNG
  /// or its file's own format and drawn `width` by `height` pixels when it is
  /// a vector image; null when the app has none.
  Uint8List? image(String source, int width, int height) {
    final key = '$source@${width}x$height';
    if (_images.containsKey(key)) return _images[key];
    if (_handle == nullptr) return null;
    final bytes = utf8.encode(source);
    final path = calloc<Uint8>(bytes.length);
    final out = calloc<_Bytes>();
    try {
      path.asTypedList(bytes.length).setAll(0, bytes);
      Uint8List? image;
      if (_lib.image(_handle, path, bytes.length, width, height, out) && out.ref.len > 0) {
        image = Uint8List.fromList(out.ref.ptr.asTypedList(out.ref.len));
      }
      _lib.bytesFree(out.ref);
      // A few hundred icons and covers at a time: start over past that.
      if (_images.length > 512) _images.clear();
      return _images[key] = image;
    } finally {
      calloc.free(path);
      calloc.free(out);
    }
  }

  /// Queues `input`; the session wakes to apply it.
  void send(Input input) {
    if (!started) return;
    final bytes = NativeProtocol.encodeInput(input);
    final buffer = malloc<Uint8>(bytes.length);
    try {
      buffer.asTypedList(bytes.length).setAll(0, bytes);
      _lib.input(_handle, buffer, bytes.length);
    } finally {
      malloc.free(buffer);
    }
    // Input comes from this isolate: apply it without waiting for the waker.
    _schedule();
  }

  /// Goes back a page and returns true, or returns false on the first page.
  bool back() {
    if (!canGoBack.value) return false;
    send(const BackInput());
    return true;
  }

  /// Runs a frame soon, once however often it is asked.
  void _schedule() {
    if (_scheduled) return;
    _scheduled = true;
    scheduleMicrotask(_runFrame);
  }

  void _runFrame() {
    _scheduled = false;
    if (!started) return;
    _deadline?.cancel();
    _deadline = null;
    final now = _clock.elapsedMilliseconds;
    final out = calloc<_Bytes>();
    Frame? frame;
    try {
      if (_lib.frame(_handle, now, out)) {
        final bytes = Uint8List.fromList(out.ref.ptr.asTypedList(out.ref.len));
        try {
          frame = NativeProtocol.decodeFrame(bytes);
        } on ProtocolException catch (error) {
          debugPrint('HyperChad: bad frame: $error');
          send(const ResetRequestedInput());
        }
      }
      _lib.bytesFree(out.ref);
      _lib.takeEffects(_handle, out);
      final effects = out.ref.len == 0 ? '' : utf8.decode(out.ref.ptr.asTypedList(out.ref.len));
      _lib.bytesFree(out.ref);
      if (frame != null) onFrame?.call(frame);
      _effects(effects);
    } finally {
      calloc.free(out);
      // The waker waits for the frame it asked for, which drains the wake
      // pipe, before watching it again.
      if (_woken) {
        _woken = false;
        _wakerAck?.send(null);
      }
    }
    final next = _lib.nextDeadline(_handle);
    if (next >= 0) {
      _deadline = Timer(Duration(milliseconds: (next - now).clamp(0, 1 << 31).toInt()), _runFrame);
    }
  }

  void _effects(String effects) {
    if (effects.isEmpty) return;
    for (final effect in effects.split('\n')) {
      if (effect.startsWith('open:')) {
        final url = effect.substring(5);
        if (onOpenUrl != null) {
          onOpenUrl!(url);
        } else {
          debugPrint('HyperChad: nothing opens $url');
        }
      } else if (effect.startsWith('action:')) {
        onAction?.call(effect.substring(7));
      } else if (effect.startsWith('back:')) {
        canGoBack.value = effect == 'back:1';
      }
    }
  }
}

final class _PollFd extends Struct {
  @Int32()
  external int fd;

  @Int16()
  external int events;

  @Int16()
  external int revents;
}

typedef _PollNative = Int32 Function(Pointer<_PollFd> fds, UnsignedLong count, Int32 timeout);
typedef _Poll = int Function(Pointer<_PollFd> fds, int count, int timeout);

const int _pollIn = 0x1;

/// On the waker isolate: tells the UI isolate each time the session's wake
/// descriptor becomes readable, then waits for the frame that drains it.
Future<void> _watchWakes((int, SendPort) args) async {
  final (fd, wakes) = args;
  final poll = DynamicLibrary.process().lookupFunction<_PollNative, _Poll>('poll');
  final acks = ReceivePort();
  wakes.send(acks.sendPort);
  final ack = StreamIterator(acks);
  final fds = calloc<_PollFd>()
    ..ref.fd = fd
    ..ref.events = _pollIn;
  while (true) {
    fds.ref.revents = 0;
    // A timeout now and then lets the isolate be killed when the app stops.
    final ready = poll(fds, 1, 250);
    if (ready > 0 && fds.ref.revents & _pollIn != 0) {
      wakes.send(null);
      if (!await ack.moveNext()) break;
    } else {
      await Future<void>.delayed(Duration.zero);
    }
  }
  calloc.free(fds);
}
