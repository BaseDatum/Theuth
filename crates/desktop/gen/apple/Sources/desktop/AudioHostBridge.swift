import AVFAudio
import Foundation

/// Objective-C visible audio playback bridge compiled into `desktop_iOS` and invoked from
/// `crates/desktop/src/ios_audio.rs` via `AnyClass::get(c"TheuthAudioBridge")`.
///
/// Used by the "Read aloud" notification action (`theuth.read_aloud`) so spoken assistant
/// replies play through `AVAudioSession` `.playback` (audible even when the hardware silent
/// switch is on and continuing if the user locks the screen).
@objc(TheuthAudioBridge)
public final class TheuthAudioBridge: NSObject, AVAudioPlayerDelegate {
    private static let shared = TheuthAudioBridge()
    private let lock = NSLock()
    private var player: AVAudioPlayer?

    @objc public static func playData(_ audioData: NSData) -> Bool {
        shared.play(data: audioData as Data)
    }

    @objc public static func stopPlayback() {
        shared.stop()
    }

    @objc public static func isPlaying() -> Bool {
        shared.currentlyPlaying()
    }

    private func play(data: Data) -> Bool {
        guard !data.isEmpty else { return false }
        lock.lock()
        defer { lock.unlock() }

        player?.stop()
        player = nil

        do {
            let session = AVAudioSession.sharedInstance()
            try session.setCategory(
                .playback,
                mode: .spokenAudio,
                options: [.duckOthers]
            )
            try session.setActive(true)

            let next = try AVAudioPlayer(data: data)
            next.delegate = self
            next.prepareToPlay()
            guard next.play() else {
                try? session.setActive(false, options: [.notifyOthersOnDeactivation])
                return false
            }
            player = next
            TheuthLiveActivityBridge.set(.nativeSpeak, LiveAudioClaim(mode: .speak))
            return true
        } catch {
            NSLog("TheuthAudioBridge: failed to play audio: %@", error.localizedDescription)
            return false
        }
    }

    private func stop() {
        lock.lock()
        let active = player
        player = nil
        lock.unlock()

        active?.stop()
        TheuthLiveActivityBridge.set(.nativeSpeak, nil)
        try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])
    }

    private func currentlyPlaying() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return player?.isPlaying == true
    }

    public func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        lock.lock()
        let current = self.player === player
        if current {
            self.player = nil
        }
        lock.unlock()
        // A player replaced by a newer clip finishing late must not end the newer clip's activity.
        if current {
            TheuthLiveActivityBridge.set(.nativeSpeak, nil)
        }
        try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])
    }

    public func audioPlayerDecodeErrorDidOccur(_ player: AVAudioPlayer, error: Error?) {
        lock.lock()
        let current = self.player === player
        if current {
            self.player = nil
        }
        lock.unlock()
        // A player replaced by a newer clip finishing late must not end the newer clip's activity.
        if current {
            TheuthLiveActivityBridge.set(.nativeSpeak, nil)
        }
        try? AVAudioSession.sharedInstance().setActive(false, options: [.notifyOthersOnDeactivation])
    }
}
