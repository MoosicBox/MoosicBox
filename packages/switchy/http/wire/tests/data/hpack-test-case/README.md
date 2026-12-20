# hpack-test-case (subset)

Stories 00-19 from <https://github.com/http2jp/hpack-test-case> (MIT, see `LICENSE`):
the encoder output of `nghttp2`, `nghttp2-change-table-size`, `go-hpack`,
`python-hpack` and `haskell-http2-linear-huffman`, plus `raw-data` (header lists only,
used for encoder round trips). The JSON was compacted with `jq -c`; content is
unchanged.

To refresh: download the repository archive, copy `story_00.json` to `story_19.json`
of those directories here, and compact them (`jq -c . file`).
