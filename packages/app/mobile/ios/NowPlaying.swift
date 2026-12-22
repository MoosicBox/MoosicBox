import AVFoundation
import MediaPlayer
import UIKit

/// The lock screen's and Control Center's Now Playing: what the app plays,
/// and the controls that act on it.
///
/// The app (Rust) sends each playback state as JSON; an update only carries
/// what changed, so Now Playing keeps the state merged.
final class NowPlaying {
    static let shared = NowPlaying()

    private struct Track: Decodable {
        var id: String
        var title: String
        var album: String
        var albumCover: String?
        var artist: String
        var duration: Double
    }

    private struct Playlist: Decodable {
        var tracks: [Track]
    }

    private struct Update: Decodable {
        var playing: Bool?
        var position: Int?
        var seek: Double?
        var playlist: Playlist?
    }

    private var playing = false
    private var position = 0
    private var seek = 0.0
    private var tracks: [Track] = []
    private var artwork: (url: String, image: MPMediaItemArtwork)?

    /// Starts following the app's playback, with the controls on.
    func start() {
        // Playback goes on in the background and with the ringer off.
        try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .default)
        try? AVAudioSession.sharedInstance().setActive(true)

        let commands = MPRemoteCommandCenter.shared()
        commands.playCommand.addTarget { _ in
            moosicbox_media_event(1, false, false, .nan)
            return .success
        }
        commands.pauseCommand.addTarget { _ in
            moosicbox_media_event(0, false, false, .nan)
            return .success
        }
        commands.togglePlayPauseCommand.addTarget { [weak self] _ in
            moosicbox_media_event(self?.playing == true ? 0 : 1, false, false, .nan)
            return .success
        }
        commands.nextTrackCommand.addTarget { _ in
            moosicbox_media_event(-1, true, false, .nan)
            return .success
        }
        commands.previousTrackCommand.addTarget { _ in
            moosicbox_media_event(-1, false, true, .nan)
            return .success
        }
        commands.changePlaybackPositionCommand.addTarget { event in
            guard let event = event as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            moosicbox_media_event(-1, false, false, event.positionTime)
            return .success
        }

        moosicbox_media_attach { json in
            guard let json else { return }
            let data = Data(String(cString: json).utf8)
            DispatchQueue.main.async { NowPlaying.shared.apply(data) }
        }
    }

    private func apply(_ data: Data) {
        guard let update = try? JSONDecoder().decode(Update.self, from: data) else {
            NSLog("MoosicBox: bad playback state")
            return
        }
        if let value = update.playing { playing = value }
        if let value = update.position { position = value }
        if let value = update.seek { seek = value }
        if let value = update.playlist { tracks = value.tracks }
        show()
    }

    private func show() {
        let center = MPNowPlayingInfoCenter.default()
        guard tracks.indices.contains(position) else {
            center.nowPlayingInfo = nil
            center.playbackState = .stopped
            return
        }
        let track = tracks[position]
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: track.title,
            MPMediaItemPropertyArtist: track.artist,
            MPMediaItemPropertyAlbumTitle: track.album,
            MPMediaItemPropertyPlaybackDuration: track.duration,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: seek,
            MPNowPlayingInfoPropertyPlaybackRate: playing ? 1.0 : 0.0,
        ]
        if let artwork, artwork.url == track.albumCover {
            info[MPMediaItemPropertyArtwork] = artwork.image
        } else if let cover = track.albumCover {
            loadArtwork(cover)
        }
        center.nowPlayingInfo = info
        center.playbackState = playing ? .playing : .paused
    }

    private func loadArtwork(_ source: String) {
        guard let url = URL(string: source) else { return }
        URLSession.shared.dataTask(with: url) { data, _, _ in
            guard let image = data.flatMap(UIImage.init(data:)) else { return }
            DispatchQueue.main.async {
                self.artwork = (source, MPMediaItemArtwork(boundsSize: image.size) { _ in image })
                self.show()
            }
        }.resume()
    }
}
