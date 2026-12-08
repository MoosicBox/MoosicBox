# YouTube provider fixtures

Captured for spec/youtube Phase 0 on 2026-12-06 from a US residential IPv4
address, anonymously (no cookies, no OAuth). The `moosicbox_youtube` crate
(spec/youtube Phase 2) builds its parser, extractor, and playback tests on
them; until it exists, `packages/audio_decoder/tests/youtube_formats.rs` uses
the `media/` files.

* `innertube/`: WEB client InnerTube responses (`youtubei/v1/{search,browse,next,player,guide}`)
* `innertube/tv/`: TV client (`TVHTML5`) responses, captured on 2026-12-07
  for spec/youtube Phase 14 (what an OAuth sign-in's account requests fall
  back to)
* `ytdlp/`: `yt-dlp -J` output (or its error) per case, indexed by `ytdlp/cases.json`
* `media/`: unmodified googlevideo bytes of YouTube's audio-only formats

## Refreshing

`capture.sh` reproduces `innertube/` and `ytdlp/` end to end (subjects, request
bodies, scrubbing, and trimming are all in the script):

```sh
nix shell github:NixOS/nixpkgs/nixos-unstable#yt-dlp -c ./capture.sh all  # or: innertube | channel | tv | ytdlp
UPCOMING=<id of a scheduled stream or premiere> ./capture.sh innertube
```

It needs `curl`, `jq`, `python3`, and a **current** `yt-dlp`: version
2026.06.09 resolved URLs that googlevideo cut off with `403` after about a
minute of audio, and 2026.11.23 (used here) works (see the measurements in
`spec/youtube/plan.md`). Live and upcoming subjects come and go: the live one
is found by searching with the live filter, and the upcoming one must be
passed in (`player_upcoming.json` and `ytdlp/upcoming.stderr` keep the last
capture otherwise).

## Scrubbing and trimming

`scrub.py` (InnerTube) and `ytdlp_fixtures.py` (yt-dlp) do all of it:

* Every `visitorData` value, and the `visitor_data` tracking parameter, is the
  placeholder `CgtGSVhUVVJFLVZJU0lUT1Io3LHUrgYyCgoCVVMSBBoAIGc%3D`.
* The capturing machine's public IP (the `ip=` parameter and `/ip/` path
  segment of googlevideo URLs) is `203.0.113.7` (TEST-NET-3). The signed URLs
  are therefore invalid as well as expired.
* Ad payloads (`adSlotRenderer`) are `{"trimmed": true}`. The wrappers
  (`searchPyvRenderer`, `adSlotRenderer`) stay, so parsers still meet unknown
  renderers in the item lists. Each ad was 50-135 KB.
* Shorts shelves (`gridShelfViewModel` lists of `shortsLockupViewModel`) keep
  their first 4 items.
* Item lists are cut to their first N items plus the trailing continuation
  item, where the file says so below. Every renderer kind present in the full
  response is still present.
* `yt-dlp` output has `automatic_captions` emptied (hundreds of
  machine-translated caption tracks, ~0.5 MB per video). `subtitles` is kept.

No cookies, account names, or tokens tied to a person appear anywhere. The
anonymous session cookies the capture received (`VISITOR_INFO1_LIVE`, `YSC`)
are not stored.

## `innertube/`

WEB client `clientVersion` `2.20261203.03.00`, `hl=en`, `gl=US`, with the
visitorData from the watch page's `ytcfg` (`X-Goog-Visitor-Id` too). Compact
JSON, as served. Subjects: the Blender channel (`UCSMOQeBJ2RAnuFungnQOxLg`),
its playlists, and its Creative Commons open movies.

| File | Request | Notes |
| --- | --- | --- |
| `search_all.json` | `search {query:"blender open movie"}` | Mixed: `videoRenderer`, `lockupViewModel` (playlists), `channelRenderer`, `gridShelfViewModel` (Shorts), `searchPyvRenderer`/`adSlotRenderer` (ads) |
| `search_videos.json` | same + `params: EgIQAQ%3D%3D` (type video) | `videoRenderer` only (plus ads) |
| `search_channels.json` | `{query:"blender", params: EgIQAg%3D%3D}` (type channel) | `channelRenderer` |
| `search_playlists.json` | `params: EgIQAw%3D%3D` (type playlist) | `lockupViewModel` with `contentType: LOCKUP_CONTENT_TYPE_PLAYLIST` (there is no `playlistRenderer` any more) |
| `search_live.json` | `{query:"lofi radio", params: EgJAAQ%3D%3D}` (live) | `videoRenderer` with the `LIVE` badge and no `lengthText` |
| `search_*_continuation.json` | `search {continuation}` with each first page's token | Items arrive in `onResponseReceivedCommands[].appendContinuationItemsAction.continuationItems` (browse continuations use `onResponseReceivedActions` instead) |
| `browse_channel_home.json` | `browse {browseId: UC…}` | Header is `pageHeaderRenderer`; tabs carry the `params` for the other tabs. Shelves (`shelfRenderer` → `horizontalListRenderer`) cut to 4 items each |
| `browse_channel_videos.json` | Videos tab `params` | `richGridRenderer` of `richItemRenderer` → `lockupViewModel`; cut to 10 items + continuation |
| `browse_channel_videos_continuation.json` | its continuation | cut to 10 + continuation |
| `browse_channel_playlists.json` | Playlists tab `params` | `gridRenderer` of `lockupViewModel` (playlists and a podcast); cut to 10 + continuation |
| `browse_channel_playlists_continuation.json` | its continuation | The **last page**: 7 items, no continuation |
| `browse_channel_shorts.json` | Shorts tab `params` (captured 2026-12-08, `clientVersion` `2.20261206.00.00`, like the channel files below; `./capture.sh channel`) | `richGridRenderer` of `richItemRenderer` → `shortsLockupViewModel` (id in `onTap…reelWatchEndpoint.videoId`, title and views in `overlayMetadata`), and the tab's sort chips (`chipBarViewModel` → `chipViewModel` "Latest"/"Popular"/"Oldest", each a continuation token). Cut to 10; Blender's Shorts are one page (no continuation) |
| `browse_channel_live.json` | Live tab `params` | `lockupViewModel`s of past streams ("Streamed 3 days ago"), the sort chips; cut to 10 + continuation |
| `browse_channel_podcasts.json` | Podcasts tab `params` | One `lockupViewModel` with `contentType: LOCKUP_CONTENT_TYPE_PODCAST`; no sort chips |
| `browse_channel_videos_popular.json` | `browse {continuation}` with the Videos tab's "Popular" chip token | `onResponseReceivedActions[].reloadContinuationItemsCommand`: the `RELOAD_CONTINUATION_SLOT_HEADER` chip bar (Popular selected) and the `RELOAD_CONTINUATION_SLOT_BODY` items; cut to 10 + continuation |
| `browse_channel_videos_popular_continuation.json` | its continuation | `appendContinuationItemsAction`; cut to 10 + continuation |
| `browse_channel_videos_oldest.json` | the "Oldest" chip's token | like `browse_channel_videos_popular.json`, Oldest selected |
| `browse_channel_search.json` | `browse {browseId, params: EgZzZWFyY2jyBgQKAloA, query: "geometry nodes"}` | The selected `expandableTabRenderer` (Search): `itemSectionRenderer`s of one `videoRenderer` each (30, not cut), then a continuation |
| `browse_channel_search_continuation.json` | its continuation | 29 `videoRenderer`s and a continuation |
| `browse_channel_about.json` | `browse {continuation}` with the token of the home header's description panel (`pageHeaderViewModel.description…showEngagementPanelEndpoint`) | `aboutChannelViewModel`: the whole description, `links` (`channelExternalLinkViewModel`, each a `/redirect?q=` link), `joinedDateText`, `viewCountText`, `videoCountText`, `subscriberCountText`, `canonicalChannelUrl`. There is no About tab any more: its `params` answer with the home tab |
| `browse_channel_home_few_tabs.json` | `browse {browseId: UCBa659QWEk1AI4Tg--mrJ2A}` (Tom Scott) | A channel without Shorts, Live, or Podcasts tabs (it has Shows, Posts, and Search, which aren't tabs here); shelves cut to 4 |
| `browse_playlist.json` | `browse {browseId: VLPLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB}` (320 videos) | Items are `lockupViewModel` (no `playlistVideoRenderer`); the continuation is a `continuationItemViewModel` whose token is at `continuationCommand.innertubeCommand.continuationCommand.token`. Cut to 10 + continuation |
| `browse_playlist_continuation.json` | its continuation | cut to 10 + continuation |
| `next.json` | `next {videoId: SkVqJ1SGeL0}` | Watch page: primary/secondary info, related `lockupViewModel`s (cut to 6), comments continuation |
| `next_playlist.json` | same + `playlistId: PL6B3937A5D230E335` | Adds the playlist panel |
| `next_chapters.json` | `next {videoId: LcQkk7NbOoY}` (captured 2026-12-07, `clientVersion` `2.20261206.00.00`) | A video with chapters: the `engagement-panel-macro-markers-description-chapters` panel's `macroMarkersListItemRenderer`s, the player bar's `DESCRIPTION_CHAPTERS` `chapterRenderer`s, and the same chapters as `00:00 Intro` lines in the description; the like button's exact count. Related cut to 6 |
| `player.json` | `player {videoId, contentCheckOk, racyCheckOk, playbackContext.contentPlaybackContext.signatureTimestamp}` | `OK`. `videoDetails` + `microformat` for metadata. `streamingData` has **no `url` and no `signatureCipher`** on any format, only `serverAbrStreamingUrl` (SABR): the WEB client can't be played without SABR, which is why streams come from yt-dlp |
| `player_reload_required.json` | `player {videoId}` without `signatureTimestamp` | `UNPLAYABLE` "The page needs to be reloaded.", but `videoDetails` is complete |
| `player_age_restricted.json` | `Tq92D6wQ1mg` | `LOGIN_REQUIRED` "Sign in to confirm your age" |
| `player_members_only.json` | `S6gAI-pMdaY` | `UNPLAYABLE` with the members-level reason |
| `player_region_locked.json` | `sJL6WA-aGkQ` | `UNPLAYABLE` "Video unavailable" with no subreason; `microformat.playerMicroformatRenderer.availableCountries` is `["JP"]` |
| `player_live.json` | first live search result | `OK`, `videoDetails.isLive`, `streamingData.hlsManifestUrl` |
| `player_upcoming.json` | `R0lFk6_7ucE` (scheduled stream) | `LIVE_STREAM_OFFLINE`, `videoDetails.isUpcoming`, `playabilityStatus.liveStreamability…offlineSlate` with the start time |
| `browse_library_anonymous.json` | `browse {browseId: FElibrary}` | Sign-in prompt (`backgroundPromoRenderer`) |
| `browse_subscriptions_anonymous.json` | `browse {browseId: FEchannels}` | No `contents` at all |
| `browse_liked_anonymous.json` | `browse {browseId: VLLL}` | `alerts`: "The playlist does not exist." |
| `browse_playlist_aggregation_anonymous.json` | `browse {browseId: FEplaylist_aggregation}` | HTTP **401** with a Google API `error` body (`UNAUTHENTICATED`) |
| `guide_anonymous.json` | `guide {}` | `guideSectionRenderer`s and a `guideSigninPromoRenderer` |
| `account_menu_anonymous.json` | `account/account_menu {}` (captured 2026-12-07) | `mainAppWebResponseContext.loggedOut: true`; a `multiPageMenuRenderer` of settings links without a `header` |
| `account_menu_signed_in.json` | **made by hand** from `account_menu_anonymous.json` | `loggedOut: false` (and `logged_in`/`yt_li` `1`) and a `header.activeAccountHeaderRenderer` (`accountName`, `channelHandle`, `accountPhoto.thumbnails`) for a made-up account, the shape yt-dlp and the web client read; replace it with a scrubbed capture once a signed-in run exists |

### Authenticated fixtures (to be captured)

No account cookies were available, so these are **not captured yet**. Capture
them by hand with a throwaway account's cookies (SAPISIDHASH `Authorization`
header plus the cookie jar), scrub the account's name, handle, avatar URLs,
channel id, and email, and add them here:

| File | Request | Expected shape (from the anonymous and public responses; unverified) |
| --- | --- | --- |
| `browse_liked.json` (+ `_continuation`) | `browse {browseId: VLLL}` | Same as `browse_playlist.json`: `lockupViewModel` items and a `continuationItemViewModel` |
| `browse_watch_later.json` | `browse {browseId: VLWL}` | Same as `browse_playlist.json` |
| `browse_subscriptions.json` (+ `_continuation`) | `browse {browseId: FEchannels}` | `sectionListRenderer` → `itemSectionRenderer` → `shelfRenderer` with `expandedShelfContentsRenderer.items` of `channelRenderer` (as in `search_channels.json`), continuation as in search |
| `browse_playlist_aggregation.json` | `browse {browseId: FEplaylist_aggregation}` | `richGridRenderer` of `richItemRenderer` → `lockupViewModel` playlists (as in `browse_channel_videos.json` / `browse_channel_playlists.json`) |
| `browse_library.json` | `browse {browseId: FElibrary}` | `shelfRenderer`s (history, playlists, liked) of `lockupViewModel`s |
| `guide.json` | `guide {}` | Adds a `guideSubscriptionsSectionRenderer` of `guideEntryRenderer`s (one per subscribed channel, `navigationEndpoint.browseEndpoint.browseId` = `UC…`) |

The parsers treat these as the shapes above and tolerate unknown renderers,
so a mismatch degrades to fewer items, never an error.

## `innertube/tv/`

The TV client as yt-dlp 2026.11.23's `tv` client calls it: `clientName`
`TVHTML5`, `clientVersion` `7.20260707.07.00`, `X-YouTube-Client-Name: 7`,
the Cobalt `User-Agent`, `hl=en`, `gl=US`, anonymous unless noted.
Scrubbed by `scrub.py` like the rest (`tileRenderer` lists are cut too); the
tiles' `initplayback` URLs carried the capturing machine's IP.

| File | Request | Notes |
| --- | --- | --- |
| `browse_playlist.json` | `browse {browseId: VLPLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB}` | `tvBrowseRenderer` → `tvSurfaceContentRenderer` → `twoColumnRenderer`: the left column's `entityMetadataRenderer` (title, bylines with "320 videos", no thumbnail), the right column's `playlistVideoListRenderer` of `tileRenderer`s (`TILE_CONTENT_TYPE_VIDEO`: duration overlay, lines "Blender", play icon, "19K", "13d ago"; the channel only in the long-press menu's browse endpoint and `Name • @handle` subtitle) and `continuations[].nextContinuationData`. Cut to 10 |
| `browse_playlist_continuation.json` | its continuation | `continuationContents.playlistVideoListContinuation`. Cut to 10 |
| `browse_channel_home.json` | `browse {browseId: UCSMOQeBJ2RAnuFungnQOxLg}` | `sectionListRenderer` of `shelfRenderer` → `horizontalListRenderer` of tiles: videos, Shorts, playlists (`onSelectCommand.browseEndpoint.browseId` `VL…`), channels (`TILE_STYLE_YTLR_ROUND`, handle and subscriber lines) and the channel's tab shortcuts (channel tiles whose endpoint has `params`). Shelves cut to 4 |
| `search_channels.json` | `search {query: "blender", params: EgIQAg%3D%3D}` | `lockupViewModel`s with `LOCKUP_CONTENT_TYPE_CHANNEL` (handle and subscriber rows). Cut to 4 |
| `browse_subscriptions_anonymous.json` | `browse {browseId: FEsubscriptions}` | `genericPromoRenderer` whose button is a `signInEndpoint`; `logged_in` `0` |
| `browse_library_anonymous.json` | `browse {browseId: FEmy_youtube}` | The same sign-in prompt |
| `browse_channels_anonymous.json` | `browse {browseId: FEchannels}` | No `contents` |
| `browse_liked_anonymous.json` | `browse {browseId: VLLL}` | HTTP **404** `NOT_FOUND` |
| `browse_playlist_aggregation_anonymous.json` | `browse {browseId: FEplaylist_aggregation}` | HTTP **401** `UNAUTHENTICATED` |
| `web_rejected_token.json`, `tv_rejected_token.json` | `browse {browseId: VLLL}` with `Authorization: Bearer ya29.not-a-token`, as WEB and as TV | Both HTTP **401** "Request had invalid authentication credentials" |

The signed-in TV pages (Liked videos, `FEsubscriptions`'
`tvSecondaryNavRenderer` of channel tabs, `FEplaylist_aggregation`) need an
approved device code: the ignored
`tests/auth_live.rs::live_device_flow_sign_in_syncs_the_account` walks it.
Capture them from that run (scrub the account's name, handle, avatar URLs,
and channel id) once one exists.

## `ytdlp/`

`yt-dlp 2026.11.23 -J --no-playlist --no-warnings -- <id>`, the provider's
invocation. `cases.json` maps each case to its video id, exit code, and
`stdout` (`<case>.json`) or `stderr` (`<case>.stderr`) file.

| Case | Video | Outcome |
| --- | --- | --- |
| `normal` | `SkVqJ1SGeL0` Caminandes 3 (Blender Foundation, CC BY) | exit 0. Audio-only 139 (HE-AAC), 140 (AAC-LC), 249/250/251 (Opus), video-only DASH (H.264, VP9, AV1), muxed 18, storyboards. Formats carry `url`, `http_headers`, `filesize`, `downloader_options.http_chunk_size` (10 MiB); URLs are `c=TVHTML5` with `expire` 6 h out |
| `short` | `jNQXAC9IVRw` Me at the zoo | exit 0, 19 s |
| `age_restricted_embeddable` | `HtVdAasjOgU` | exit 0 anonymously: `age_limit` 18, `availability` `needs_auth` |
| `audio_only_hls` | `Kkju7BqYtws` Sine Sweep | exit 0. Itags 233/234 are HLS audio with `acodec` null; source of `media/sine_sweep_*` |
| `smpte_bars` | `7nTGJ_F-BHs` SMPTE bars and tone | exit 0. No 251 at all (139/140 only); source of `media/smpte_bars_140.m4a` |
| `live` | `rFZHOHl-L8A` | exit 0. `live_status` `is_live`, only `m3u8_native` formats, no `duration` |
| `age_restricted` | `Tq92D6wQ1mg` | exit 1, "Sign in to confirm your age. This video may be inappropriate for some users. Use --cookies-from-browser or --cookies …" |
| `upcoming` | `R0lFk6_7ucE` | exit 1, "This live event will begin in 38 minutes." |
| `members_only` | `S6gAI-pMdaY` | exit 1, "This video is available to this channel's members on level: …" |
| `region_locked` | `sJL6WA-aGkQ` | exit 1, three lines: "The uploader has not made this video available in your country", "This video is available in Japan.", and the VPN hint |
| `removed` | `Cr381pDsSsA` | exit 1, "This video has been removed for violating YouTube's Terms of Service" |
| `not_found` | `xxxxxxxxxxx` | exit 1, "This video is unavailable" |
| `bot_check` | (any) | **Synthesized**, not captured: YouTube didn't bot-check the capturing IP. It is `age_restricted.stderr` with the reason replaced by YouTube's "Sign in to confirm you’re not a bot." (curly apostrophe). yt-dlp builds both messages the same way (`_video.py`: the playability reason, with "This helps protect our community. Learn more" removed, then `_youtube_login_hint`) |

## `media/`

Unmodified googlevideo bytes, downloaded with
`yt-dlp -f <itag> --fixup never --no-part` (yt-dlp's default `FixupM4a` would
remux the DASH `.m4a`). Both videos are Creative Commons Attribution
(reuse allowed).

| File | Source | Format | SHA-256 |
| --- | --- | --- | --- |
| `sine_sweep_251.webm` | "Sine Sweep" by Musical Acoustics, `Kkju7BqYtws`, uploaded 2014-09-25 | itag 251: Opus in WebM, 48 kHz stereo, 7.70 s, 121 422 bytes | `7826a020a34662602391f09624e6ec96fcd1132eb11241951eefd1ccbb50e41a` |
| `sine_sweep_140.m4a` | same | itag 140: AAC-LC in fragmented MP4 (`ftyp moov sidx moof mdat`, one fragment), 44.1 kHz stereo, 7.73 s, 125 918 bytes | `e1d9905ba9266d7a938b359da620a7c870103c7293d2792a1c7d8f41e9200d8c` |
| `smpte_bars_140.m4a` | "SMPTE bars and tone" by skylarmt, `7nTGJ_F-BHs`, uploaded 2012-08-29 | itag 140: three fragments (`moof` at bytes 791, 162 461, 324 085), 44.1 kHz stereo, 25.80 s, 418 314 bytes | `b8d2bd43512ed28c71c3a93379afcbdfdd34026dc89083d17812591727658563` |

FFmpeg 9.0.2 decodes 340 992 frames from `sine_sweep_140.m4a`, 368 919 from
`sine_sweep_251.webm` (pre-skip and end trimming applied), and 1 137 664 from
`smpte_bars_140.m4a`.
