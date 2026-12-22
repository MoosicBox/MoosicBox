import AVFoundation
import MediaPlayer
import UIKit

/// Now Playing for a HyperChad app (`hyperchad_media_session`): the lock
/// screen's and Control Center's, showing what the app plays, with controls
/// whose commands go back to the app as events: `play`, `pause`, `next`,
/// `previous` and `seek` (seconds).
///
/// The app sends each state as JSON; an update only carries what changed, so
/// the plugin keeps the state merged.
final class MediaSessionPlugin: HyperChadPlugin {
    let name = "media_session"

    private struct Item: Decodable {
        var id: String
        var title: String
        var album: String?
        var artist: String?
        var artworkUrl: String?
        var duration: Double?
    }

    private struct Update: Decodable {
        var playing: Bool?
        var position: Int?
        var seek: Double?
        var queue: [Item]?
    }

    private var playing = false
    private var position = 0
    private var seek = 0.0
    private var queue: [Item] = []
    private var artwork: (url: String, image: MPMediaItemArtwork)?

    init() {}

    func attach() {
        // Playback goes on in the background and with the ringer off.
        try? AVAudioSession.sharedInstance().setCategory(.playback, mode: .default)
        try? AVAudioSession.sharedInstance().setActive(true)

        let commands = MPRemoteCommandCenter.shared()
        commands.playCommand.addTarget { [weak self] _ in self?.command("play") ?? .commandFailed }
        commands.pauseCommand.addTarget { [weak self] _ in self?.command("pause") ?? .commandFailed }
        commands.togglePlayPauseCommand.addTarget { [weak self] _ in
            guard let self else { return .commandFailed }
            return self.command(self.playing ? "pause" : "play")
        }
        commands.nextTrackCommand.addTarget { [weak self] _ in self?.command("next") ?? .commandFailed }
        commands.previousTrackCommand.addTarget { [weak self] _ in self?.command("previous") ?? .commandFailed }
        commands.changePlaybackPositionCommand.addTarget { [weak self] event in
            guard let self, let event = event as? MPChangePlaybackPositionCommandEvent else { return .commandFailed }
            return self.command("seek", String(event.positionTime))
        }
    }

    private func command(_ event: String, _ payload: String = "null") -> MPRemoteCommandHandlerStatus {
        HyperChadPlugins.shared.emit(name, event, payload)
        return .success
    }

    func onMessage(method: String, payload: String) {
        guard method == "update",
              let update = try? JSONDecoder().decode(Update.self, from: Data(payload.utf8))
        else {
            NSLog("MediaSessionPlugin: bad message %@", method)
            return
        }
        if let value = update.playing { playing = value }
        if let value = update.position { position = value }
        if let value = update.seek { seek = value }
        if let value = update.queue { queue = value }
        show()
    }

    private func show() {
        let center = MPNowPlayingInfoCenter.default()
        guard queue.indices.contains(position) else {
            center.nowPlayingInfo = nil
            center.playbackState = .stopped
            return
        }
        let item = queue[position]
        var info: [String: Any] = [
            MPMediaItemPropertyTitle: item.title,
            MPMediaItemPropertyArtist: item.artist ?? "",
            MPMediaItemPropertyAlbumTitle: item.album ?? "",
            MPMediaItemPropertyPlaybackDuration: item.duration ?? 0,
            MPNowPlayingInfoPropertyElapsedPlaybackTime: seek,
            MPNowPlayingInfoPropertyPlaybackRate: playing ? 1.0 : 0.0,
        ]
        if let artwork, artwork.url == item.artworkUrl {
            info[MPMediaItemPropertyArtwork] = artwork.image
        } else if let url = item.artworkUrl {
            loadArtwork(url)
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
