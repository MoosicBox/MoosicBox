// The C interface an app's static library exports with
// `hyperchad_renderer_ios::export_app!` (see that crate's documentation).
//
// Messages are the HyperChad native protocol (`hyperchad_renderer_native_protocol`):
// frames come out of `hyperchad_frame`, inputs go into `hyperchad_input`.

#ifndef HYPERCHAD_H
#define HYPERCHAD_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/// An app session.
typedef struct HyperChadHandle HyperChadHandle;

/// Bytes the library hands out; free them with `hyperchad_bytes_free`.
typedef struct HyperChadBytes {
    uint8_t *ptr;
    size_t len;
    size_t capacity;
} HyperChadBytes;

/// Measures text, on whatever thread runs frames. Writes each line's width and
/// height in points to `rows` as [width0, height0, width1, height1, ...], up to
/// `rows_capacity` floats, and returns how many floats the whole text needs.
/// `text` and `families` (comma-separated, possibly empty) are UTF-8 of the given
/// lengths; `wrap_width` is infinite when lines never wrap.
typedef size_t (*HyperChadMeasure)(void *context, const uint8_t *text, size_t text_len,
                                   const uint8_t *families, size_t families_len,
                                   uint16_t weight, float size, float wrap_width,
                                   bool preserve, float *rows, size_t rows_capacity);

/// Starts the app; null if it could not start. `data_dir` is the app's private
/// data directory.
HyperChadHandle *hyperchad_create(const char *data_dir, HyperChadMeasure measure,
                                  void *measure_context);

/// The descriptor that becomes readable when the session wants a frame.
int32_t hyperchad_wake_fd(const HyperChadHandle *handle);

/// One encoded input, from any thread; false if it is not a valid input.
bool hyperchad_input(const HyperChadHandle *handle, const uint8_t *bytes, size_t len);

/// Runs a frame at `now_ms` (a monotonic clock) and writes the encoded frame to
/// `out`; false, with `out` empty, when nothing changed.
bool hyperchad_frame(const HyperChadHandle *handle, uint64_t now_ms, HyperChadBytes *out);

/// When to run a frame unprompted, on the frame clock, or -1.
int64_t hyperchad_next_deadline(const HyperChadHandle *handle);

/// Newline-separated `open:<url>`, `action:<name>` and `back:<0|1>` effects.
void hyperchad_take_effects(const HyperChadHandle *handle, HyperChadBytes *out);

/// One of the app's own images (`source` is its UTF-8 path) as PNG or the file's
/// own encoding, drawn `width` by `height` pixels when it is a vector image,
/// written to `out`; false, with `out` empty, when the app has no such image.
/// From any thread, without waiting for frames.
bool hyperchad_image(const HyperChadHandle *handle, const uint8_t *source, size_t source_len,
                     uint32_t width, uint32_t height, HyperChadBytes *out);

/// Hands a platform plugin a message: plugin, method and JSON payload, each a
/// NUL-terminated string that lives only for the call. From any thread.
typedef void (*HyperChadPluginDispatch)(const char *plugin, const char *method,
                                        const char *payload);

/// Connects the app's platform plugins: its Rust's messages to them go to
/// `dispatch` from now on (see `hyperchad_platform`).
void hyperchad_plugins_attach(HyperChadPluginDispatch dispatch);

/// A platform plugin's event, for the app's Rust; `payload` is JSON.
void hyperchad_plugins_emit(const char *plugin, const char *event, const char *payload);

/// Frees bytes the library handed out.
void hyperchad_bytes_free(HyperChadBytes bytes);

/// Stops the app; the handle is invalid afterwards. No frame may be running.
void hyperchad_destroy(HyperChadHandle *handle);

#ifdef __cplusplus
}
#endif

#endif
