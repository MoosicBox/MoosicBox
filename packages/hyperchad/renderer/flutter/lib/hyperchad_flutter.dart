/// HyperChad's Flutter toolkit: an app's routes, layout and actions run in
/// Rust (`hyperchad_renderer_native::ffi`); these widgets mirror the result.
///
/// The protocol's own types (`Text`, `Color`, ...) share names with Flutter's:
/// import `package:hyperchad_flutter/protocol.dart` with a prefix to use them.
library;

export 'src/scene.dart' show Scene, SceneException, SceneNode;
export 'src/session.dart' show HyperChadSession, openAppLibrary;
export 'src/text.dart' show HyperChadText;
export 'src/view.dart' show HyperChadView;
