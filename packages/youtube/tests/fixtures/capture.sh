#!/usr/bin/env bash
# Recaptures the anonymous InnerTube (WEB and TVHTML5 clients) and `yt-dlp -J`
# fixtures in this directory. See README.md for what each fixture is and how it
# was trimmed.
#
# usage: capture.sh [innertube|channel|tv|ytdlp|all] [OUT_DIR]
#
# Needs curl, jq, python3, and a current yt-dlp (2026.11.23 or newer; the flake
# devShell gains yt-dlp in spec/youtube Phase 5, until then use
# `nix shell github:NixOS/nixpkgs/nixos-unstable#yt-dlp`, not the older registry
# `nixpkgs#yt-dlp`). Anonymous only: nothing here sends cookies, so the
# authenticated fixtures listed in README.md are captured by hand.
#
# The subjects (videos, channel, playlists) are listed below; when one disappears,
# pick a replacement of the same kind and update README.md.
set -euo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
WHAT=${1:-all}
OUT=${2:-$HERE}
WORK=$(mktemp -d)
CAPTURE_IP=$(curl -sS https://api.ipify.org)
export CAPTURE_IP
trap 'rm -rf "$WORK"' EXIT

UA='Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0'

# Subjects
QUERY='blender open movie'
CHANNEL_QUERY='blender'
LIVE_QUERY='lofi radio'
CHANNEL=UCSMOQeBJ2RAnuFungnQOxLg              # Blender
FEW_TABS_CHANNEL=UCBa659QWEk1AI4Tg--mrJ2A      # Tom Scott: no Shorts, Live, or Podcasts tab
CHANNEL_SEARCH='geometry nodes'
LONG_PLAYLIST=PLa1F2ddGya_87HJ72v_IgKUTNLIXSMfvB # Blender Today LIVE (300+ videos)
SHORT_PLAYLIST=PL6B3937A5D230E335              # Official Blender Open Movies
VIDEO=SkVqJ1SGeL0                              # Caminandes 3: Llamigos (CC BY)
CHAPTERS_VIDEO=LcQkk7NbOoY                     # Blender 4.0 New Features (chapters)
AGE_RESTRICTED=Tq92D6wQ1mg
AGE_RESTRICTED_EMBEDDABLE=HtVdAasjOgU
MEMBERS_ONLY=S6gAI-pMdaY
REGION_LOCKED=sJL6WA-aGkQ                      # JP only
REMOVED=Cr381pDsSsA
SHORT_VIDEO=jNQXAC9IVRw
SINE_SWEEP=Kkju7BqYtws                         # media/sine_sweep_*
SMPTE_BARS=7nTGJ_F-BHs                         # media/smpte_bars_140.m4a
# Live and upcoming subjects come and go: LIVE is found by searching, UPCOMING must be
# given (a scheduled live stream or premiere that hasn't started).
UPCOMING=${UPCOMING:-}

# Search filter `params` (protobuf, base64): type = video / channel / playlist, and
# features = live.
FILTER_VIDEOS='EgIQAQ%3D%3D'
FILTER_CHANNELS='EgIQAg%3D%3D'
FILTER_PLAYLISTS='EgIQAw%3D%3D'
FILTER_LIVE='EgJAAQ%3D%3D'

# Fetches the watch page's client version and visitorData, and defines `it` (one
# WEB InnerTube request), `token`, `tab_params`, and `player`.
web_setup() {
    curl -sS -A "$UA" -H 'Accept-Language: en-US,en;q=0.9' \
        "https://www.youtube.com/watch?v=$VIDEO&hl=en&gl=US" -o "$WORK/watch.html"
    VER=$(grep -o '"INNERTUBE_CLIENT_VERSION":"[^"]*"' "$WORK/watch.html" | head -1 | cut -d'"' -f4)
    VD=$(grep -o '"VISITOR_DATA":"[^"]*"' "$WORK/watch.html" | head -1 | cut -d'"' -f4)
    STS=$(grep -o '"STS":[0-9]*' "$WORK/watch.html" | head -1 | cut -d: -f2)
    echo "WEB clientVersion=$VER signatureTimestamp=$STS" >&2

    # it <endpoint> <body json> <raw name>
    it() {
        local context
        context=$(jq -cn --arg ver "$VER" --arg vd "$VD" \
            '{client:{clientName:"WEB",clientVersion:$ver,hl:"en",gl:"US",visitorData:$vd}}')
        curl -sS -X POST "https://www.youtube.com/youtubei/v1/$1?prettyPrint=false" \
            -H 'Content-Type: application/json' \
            -H 'X-YouTube-Client-Name: 1' -H "X-YouTube-Client-Version: $VER" \
            -H "X-Goog-Visitor-Id: $VD" -H 'Origin: https://www.youtube.com' \
            -A "$UA" -o "$WORK/$3.json" -w "$3: %{http_code} %{time_total}s\n" \
            --data "$(jq -cn --argjson ctx "$context" --argjson body "$2" '$body + {context:$ctx}')" >&2
    }
    token() {
        jq -r '[.. | objects | .continuationCommand? | objects | .token? | strings][0]' "$WORK/$1.json"
    }
    tab_params() {
        jq -r --arg title "$2" '.contents.twoColumnBrowseResultsRenderer.tabs[]
            | (.tabRenderer // .expandableTabRenderer)
            | select(.title == $title) | .endpoint.browseEndpoint.params' "$WORK/$1.json"
    }
    player() {
        it player "{\"videoId\":\"$1\",\"contentCheckOk\":true,\"racyCheckOk\":true,\"playbackContext\":{\"contentPlaybackContext\":{\"signatureTimestamp\":$STS}}}" "$2"
    }
}

capture_innertube() {
    local out=$OUT/innertube
    mkdir -p "$out"
    web_setup

    it search "$(jq -cn --arg q "$QUERY" '{query:$q}')" search_all
    it search "$(jq -cn --arg q "$QUERY" --arg p "$FILTER_VIDEOS" '{query:$q,params:$p}')" search_videos
    it search "$(jq -cn --arg q "$CHANNEL_QUERY" --arg p "$FILTER_CHANNELS" '{query:$q,params:$p}')" search_channels
    it search "$(jq -cn --arg q "$QUERY" --arg p "$FILTER_PLAYLISTS" '{query:$q,params:$p}')" search_playlists
    it search "$(jq -cn --arg q "$LIVE_QUERY" --arg p "$FILTER_LIVE" '{query:$q,params:$p}')" search_live
    for kind in all videos channels playlists; do
        it search "{\"continuation\":\"$(token "search_$kind")\"}" "search_${kind}_continuation"
    done

    it browse "{\"browseId\":\"$CHANNEL\"}" browse_channel_home
    it browse "{\"browseId\":\"$CHANNEL\",\"params\":\"$(tab_params browse_channel_home Videos)\"}" browse_channel_videos
    it browse "{\"browseId\":\"$CHANNEL\",\"params\":\"$(tab_params browse_channel_home Playlists)\"}" browse_channel_playlists
    it browse "{\"continuation\":\"$(token browse_channel_videos)\"}" browse_channel_videos_continuation
    it browse "{\"continuation\":\"$(token browse_channel_playlists)\"}" browse_channel_playlists_continuation
    it browse "{\"browseId\":\"VL$LONG_PLAYLIST\"}" browse_playlist
    it browse "{\"continuation\":\"$(token browse_playlist)\"}" browse_playlist_continuation

    # Account feeds answered anonymously (sign-in prompts, a missing playlist, a 401).
    it browse '{"browseId":"FElibrary"}' browse_library_anonymous
    it browse '{"browseId":"FEchannels"}' browse_subscriptions_anonymous
    it browse '{"browseId":"VLLL"}' browse_liked_anonymous
    it browse '{"browseId":"FEplaylist_aggregation"}' browse_playlist_aggregation_anonymous
    it guide '{}' guide_anonymous
    it account/account_menu '{}' account_menu_anonymous

    it next "{\"videoId\":\"$VIDEO\"}" next
    it next "{\"videoId\":\"$VIDEO\",\"playlistId\":\"$SHORT_PLAYLIST\"}" next_playlist
    it next "{\"videoId\":\"$CHAPTERS_VIDEO\"}" next_chapters

    player "$VIDEO" player
    it player "{\"videoId\":\"$VIDEO\"}" player_reload_required
    player "$AGE_RESTRICTED" player_age_restricted
    player "$MEMBERS_ONLY" player_members_only
    player "$REGION_LOCKED" player_region_locked
    local live
    live=$(jq -r '[.. | objects | .videoRenderer? | objects | .videoId][0]' "$WORK/search_live.json")
    player "$live" player_live
    if [ -n "$UPCOMING" ]; then
        player "$UPCOMING" player_upcoming
    else
        echo "UPCOMING not set: player_upcoming.json not refreshed" >&2
    fi

    local keep
    for raw in "$WORK"/*.json; do
        name=$(basename "$raw" .json)
        case $name in
            browse_channel_home) keep=(--keep 4) ;;
            browse_channel_videos* | browse_channel_playlists* | browse_playlist | browse_playlist_continuation) keep=(--keep 10) ;;
            next*) keep=(--keep 6) ;;
            *) keep=() ;;
        esac
        python3 -I "$HERE/scrub.py" "$raw" "$out/$name.json" "${keep[@]}"
    done
}

# A channel's other tabs, sorts, search, and about (spec/youtube Phase 21), and a
# channel with fewer tabs. Captured on their own so the older fixtures stay as
# they are.
capture_channel() {
    local out=$OUT/innertube
    mkdir -p "$out"
    web_setup

    # chip <raw name> <label>: the token of a tab's sort chip
    chip() {
        jq -r --arg label "$2" '[.. | objects | .chipViewModel? | objects
            | select(.text == $label) | .tapCommand.innertubeCommand.continuationCommand.token][0]' "$WORK/$1.json"
    }
    # about <raw name>: the token of the header's "more" panel (the channel's about)
    about() {
        jq -r '.header.pageHeaderRenderer.content.pageHeaderViewModel.description
            .descriptionPreviewViewModel.rendererContext.commandContext.onTap.innertubeCommand
            | [.. | objects | .continuationCommand? | objects | .token][0]' "$WORK/$1.json"
    }
    # list_token <raw name>: the token of a list's next page (not the header's panel)
    list_token() {
        jq -r '[(.contents, .onResponseReceivedActions) | .. | objects
            | (.continuationItemRenderer // .continuationItemViewModel)? | objects
            | .. | objects | .continuationCommand? | objects | .token][0]' "$WORK/$1.json"
    }

    it browse "{\"browseId\":\"$CHANNEL\"}" channel_home_raw
    for tab in Shorts Live Podcasts; do
        local name
        name=browse_channel_$(echo "$tab" | tr '[:upper:]' '[:lower:]')
        it browse "{\"browseId\":\"$CHANNEL\",\"params\":\"$(tab_params channel_home_raw "$tab")\"}" "$name"
    done
    it browse "{\"browseId\":\"$CHANNEL\",\"params\":\"$(tab_params channel_home_raw Videos)\"}" channel_videos_raw
    it browse "{\"continuation\":\"$(chip channel_videos_raw Popular)\"}" browse_channel_videos_popular
    it browse "{\"continuation\":\"$(list_token browse_channel_videos_popular)\"}" browse_channel_videos_popular_continuation
    it browse "{\"continuation\":\"$(chip channel_videos_raw Oldest)\"}" browse_channel_videos_oldest
    it browse "$(jq -cn --arg id "$CHANNEL" --arg p "$(tab_params channel_home_raw Search)" --arg q "$CHANNEL_SEARCH" \
        '{browseId:$id,params:$p,query:$q}')" browse_channel_search
    it browse "{\"continuation\":\"$(list_token browse_channel_search)\"}" browse_channel_search_continuation
    it browse "{\"continuation\":\"$(about channel_home_raw)\"}" browse_channel_about
    it browse "{\"browseId\":\"$FEW_TABS_CHANNEL\"}" browse_channel_home_few_tabs

    local keep
    for name in browse_channel_{shorts,live,podcasts} \
        browse_channel_videos_{popular,popular_continuation,oldest} \
        browse_channel_{search,search_continuation,about,home_few_tabs}; do
        case $name in
            browse_channel_home_few_tabs) keep=(--keep 4) ;;
            *) keep=(--keep 10) ;;
        esac
        python3 -I "$HERE/scrub.py" "$WORK/$name.json" "$out/$name.json" "${keep[@]}"
    done
}

# The TV client (TVHTML5), which an OAuth sign-in's account requests fall back to
# when the web client rejects the token. Anonymous: account pages answer sign-in
# prompts and auth errors, and a made-up bearer token shows what a rejected
# token gets from each client.
capture_tv() {
    local out=$OUT/innertube/tv
    mkdir -p "$out" "$WORK/tv"
    local TV_VER=7.20260707.07.00 WEB_VER=2.20261203.03.00
    local TV_UA='Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)'
    # tv <web|tv> <endpoint> <body json> <raw name> [authorization]
    tv() {
        local name=TVHTML5 ver=$TV_VER id=7 ua=$TV_UA
        if [ "$1" = web ]; then name=WEB ver=$WEB_VER id=1 ua=$UA; fi
        local auth=()
        if [ -n "${5:-}" ]; then auth=(-H "Authorization: $5"); fi
        curl -sS -X POST "https://www.youtube.com/youtubei/v1/$2?prettyPrint=false" \
            -H 'Content-Type: application/json' \
            -H "X-YouTube-Client-Name: $id" -H "X-YouTube-Client-Version: $ver" \
            -H 'Origin: https://www.youtube.com' "${auth[@]}" \
            -A "$ua" -o "$WORK/tv/$4.json" -w "$4: %{http_code} %{time_total}s\n" \
            --data "$(jq -cn --arg n "$name" --arg v "$ver" --argjson body "$3" \
                '$body + {context:{client:{clientName:$n,clientVersion:$v,hl:"en",gl:"US"}}}')" >&2
    }
    tv tv browse "{\"browseId\":\"VL$LONG_PLAYLIST\"}" browse_playlist
    local token
    token=$(jq -r '[.. | objects | .nextContinuationData? | objects | .continuation][0]' "$WORK/tv/browse_playlist.json")
    tv tv browse "{\"continuation\":\"$token\"}" browse_playlist_continuation
    tv tv browse "{\"browseId\":\"$CHANNEL\"}" browse_channel_home
    tv tv search "$(jq -cn --arg q "$CHANNEL_QUERY" --arg p "$FILTER_CHANNELS" '{query:$q,params:$p}')" search_channels

    # Account pages answered anonymously
    tv tv browse '{"browseId":"FEsubscriptions"}' browse_subscriptions_anonymous
    tv tv browse '{"browseId":"FEchannels"}' browse_channels_anonymous
    tv tv browse '{"browseId":"FEmy_youtube"}' browse_library_anonymous
    tv tv browse '{"browseId":"VLLL"}' browse_liked_anonymous
    tv tv browse '{"browseId":"FEplaylist_aggregation"}' browse_playlist_aggregation_anonymous
    # A token neither client takes
    tv web browse '{"browseId":"VLLL"}' web_rejected_token 'Bearer ya29.not-a-token'
    tv tv browse '{"browseId":"VLLL"}' tv_rejected_token 'Bearer ya29.not-a-token'

    local keep
    for raw in "$WORK"/tv/*.json; do
        name=$(basename "$raw" .json)
        case $name in
            browse_channel_home | search_channels) keep=(--keep 4) ;;
            browse_playlist | browse_playlist_continuation) keep=(--keep 10) ;;
            *) keep=() ;;
        esac
        python3 -I "$HERE/scrub.py" "$raw" "$out/$name.json" "${keep[@]}"
    done
}

capture_ytdlp() {
    local out=$OUT/ytdlp raw=$WORK/ytdlp
    mkdir -p "$out" "$raw"
    yt-dlp --version >&2
    # ytdlp <name> <video id>: what the provider's runner does.
    ytdlp() {
        local code=0
        yt-dlp -J --no-playlist --no-warnings -- "$2" >"$raw/$1.json" 2>"$raw/$1.stderr" || code=$?
        echo "$code" >"$raw/$1.exit"
        echo "$1 ($2): exit $code" >&2
    }
    ytdlp normal "$VIDEO"
    ytdlp short "$SHORT_VIDEO"
    ytdlp age_restricted_embeddable "$AGE_RESTRICTED_EMBEDDABLE"
    ytdlp audio_only_hls "$SINE_SWEEP"
    ytdlp smpte_bars "$SMPTE_BARS"
    ytdlp age_restricted "$AGE_RESTRICTED"
    ytdlp members_only "$MEMBERS_ONLY"
    ytdlp region_locked "$REGION_LOCKED"
    ytdlp removed "$REMOVED"
    ytdlp not_found xxxxxxxxxxx
    local live
    live=$(yt-dlp --flat-playlist --playlist-items 1 --print id \
        "https://www.youtube.com/results?search_query=${LIVE_QUERY// /+}&sp=${FILTER_LIVE//%/%25}" 2>/dev/null)
    ytdlp live "$live"
    if [ -n "$UPCOMING" ]; then
        ytdlp upcoming "$UPCOMING"
    else
        echo "UPCOMING not set: upcoming.stderr not refreshed" >&2
    fi
    python3 -I "$HERE/ytdlp_fixtures.py" "$raw" "$out"
}

case $WHAT in
    innertube) capture_innertube ;;
    channel) capture_channel ;;
    tv) capture_tv ;;
    ytdlp) capture_ytdlp ;;
    all)
        capture_innertube
        capture_channel
        capture_tv
        capture_ytdlp
        ;;
    *)
        echo "usage: $0 [innertube|channel|tv|ytdlp|all] [OUT_DIR]" >&2
        exit 2
        ;;
esac
