// The HyperChad mobile example (`packages/hyperchad/examples/mobile`) shown
// with the Flutter toolkit. Its Rust library exports the app's C interface:
// built into the APK on Android, linked into the app on iOS.

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:hyperchad_flutter/hyperchad_flutter.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const ExampleApp());
}

/// The app's private data directory, without a plugin: next to its cache
/// directory on Android, Application Support on iOS.
String dataDir() {
  final container = Directory.systemTemp.parent.path;
  final dir = Directory(Platform.isIOS ? '$container/Library/Application Support' : '$container/files');
  dir.createSync(recursive: true);
  return dir.path;
}

class ExampleApp extends StatefulWidget {
  const ExampleApp({super.key});

  @override
  State<ExampleApp> createState() => _ExampleAppState();
}

class _ExampleAppState extends State<ExampleApp> {
  final session = HyperChadSession(openAppLibrary('hyperchad_mobile_example'), dataDir: dataDir());
  String title = 'HyperChad';

  @override
  Widget build(BuildContext context) => MaterialApp(
        title: title,
        debugShowCheckedModeBanner: false,
        home: HyperChadView(
          session: session,
          onTitle: (next) => setState(() => title = next ?? 'HyperChad'),
        ),
      );
}
