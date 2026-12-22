// The C functions `moosicbox_app_mobile` exports for Now Playing (its `media`
// module): the app's playback state comes out as JSON, the controls' commands
// go in.

#pragma once

#include <stdbool.h>
#include <stdint.h>

/// Called with each playback state, as NUL-terminated JSON, from any thread.
typedef void (*MoosicBoxMediaState)(const char *json);

/// Hands the app's playback state to `callback` from now on.
void moosicbox_media_attach(MoosicBoxMediaState callback);

/// A command from the controls: `play` is 1 to play, 0 to pause and -1 for
/// neither; `seek` is the position in seconds to seek to, or NaN.
void moosicbox_media_event(int32_t play, bool next_track, bool prev_track, double seek);
