import Foundation

/// Pure-Foundation decoder for 48 kHz mono 16-bit PCM WAV call cues (Set C).
///
/// Kept free of UIKit/AVFAudio/CallKit imports so `CallAudioTests.swift` can exercise it
/// directly on macOS with `swiftc` alongside `OpusPlaybackQueue` and `PcmCaptureBuffer`.
public enum CueWavDecoder {
  public struct DecodedWav: Equatable {
    public let sampleRate: Double
    public let channels: UInt16
    public let samples: [Float]

    public init(sampleRate: Double, channels: UInt16, samples: [Float]) {
      self.sampleRate = sampleRate
      self.channels = channels
      self.samples = samples
    }
  }

  /// Parse a RIFF/WAVE 16-bit PCM buffer into normalized Float32 samples scaled by `gain`.
  /// Returns `nil` if the header is malformed, non-PCM, or empty.
  public static func decode(wavData: Data, gain: Float = 1.0) -> DecodedWav? {
    guard wavData.count >= 44 else { return nil }
    guard wavData[0] == 0x52, wavData[1] == 0x49, wavData[2] == 0x46, wavData[3] == 0x46, // "RIFF"
          wavData[8] == 0x57, wavData[9] == 0x41, wavData[10] == 0x56, wavData[11] == 0x45 // "WAVE"
    else {
      return nil
    }

    var audioFormat: UInt16 = 0
    var channels: UInt16 = 0
    var sampleRate: UInt32 = 0
    var bitsPerSample: UInt16 = 0
    var pcmRange: Range<Int>?

    var offset = 12
    while offset + 8 <= wavData.count {
      let id0 = wavData[offset]
      let id1 = wavData[offset + 1]
      let id2 = wavData[offset + 2]
      let id3 = wavData[offset + 3]
      let chunkSize = Int(readUInt32LE(wavData, at: offset + 4))
      let bodyStart = offset + 8
      let bodyEnd = bodyStart + chunkSize
      guard bodyEnd <= wavData.count else { break }

      if id0 == 0x66, id1 == 0x6D, id2 == 0x74, id3 == 0x20, chunkSize >= 16 { // "fmt "
        audioFormat = readUInt16LE(wavData, at: bodyStart)
        channels = readUInt16LE(wavData, at: bodyStart + 2)
        sampleRate = readUInt32LE(wavData, at: bodyStart + 4)
        bitsPerSample = readUInt16LE(wavData, at: bodyStart + 14)
      } else if id0 == 0x64, id1 == 0x61, id2 == 0x74, id3 == 0x61 { // "data"
        pcmRange = bodyStart..<bodyEnd
      }

      // RIFF chunks are word-aligned (padded to even byte count).
      offset = bodyEnd + (chunkSize & 1)
    }

    guard audioFormat == 1, // PCM
          channels == 1,
          sampleRate > 0,
          bitsPerSample == 16,
          let range = pcmRange,
          range.count >= 2
    else {
      return nil
    }

    let sampleCount = range.count / 2
    let clampedGain = gain.isFinite ? max(0.0, min(4.0, gain)) : 1.0
    var out = [Float](repeating: 0, count: sampleCount)
    let scale: Float = clampedGain / 32768.0
    wavData.withUnsafeBytes { raw in
      guard let base = raw.baseAddress else { return }
      for i in 0..<sampleCount {
        let byteIdx = range.lowerBound + i * 2
        let lo = UInt16(base.load(fromByteOffset: byteIdx, as: UInt8.self))
        let hi = UInt16(base.load(fromByteOffset: byteIdx + 1, as: UInt8.self))
        let s = Int16(bitPattern: lo | (hi << 8))
        let v = Float(s) * scale
        out[i] = max(-1.0, min(1.0, v))
      }
    }
    return DecodedWav(sampleRate: Double(sampleRate), channels: channels, samples: out)
  }

  private static func readUInt16LE(_ data: Data, at idx: Int) -> UInt16 {
    UInt16(data[idx]) | (UInt16(data[idx + 1]) << 8)
  }

  private static func readUInt32LE(_ data: Data, at idx: Int) -> UInt32 {
    UInt32(data[idx])
      | (UInt32(data[idx + 1]) << 8)
      | (UInt32(data[idx + 2]) << 16)
      | (UInt32(data[idx + 3]) << 24)
  }
}
