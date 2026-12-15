import Foundation

/// Accumulates captured mono `Int16` PCM into fixed 100 ms chunks (1,600 samples = 3,200 bytes
/// at 16 kHz) for `talk_audio`. When muted or held, zeroes the emitted PCM bytes without
/// stopping `AVAudioEngine`, keeping iOS's background audio assertion alive.
public final class PcmCaptureBuffer {
  /// Default capture sample rate: 16 kHz mono (exact match for Silero VAD & Nemotron STT).
  public static let defaultSampleRate: Int = 16_000
  /// 100 ms per chunk at 16 kHz.
  public static let defaultChunkSamples: Int = 1_600

  private let lock = NSLock()
  private let chunkSamples: Int
  private var pending: [Int16] = []

  public init(chunkSamples: Int = PcmCaptureBuffer.defaultChunkSamples) {
    self.chunkSamples = max(1, chunkSamples)
    self.pending.reserveCapacity(self.chunkSamples * 2)
  }

  /// Append captured `Int16` samples and return zero or more complete little-endian byte chunks.
  /// When `silenced` is `true` (system mute or CallKit hold), emitted chunks are all-zero PCM
  /// so no microphone audio leaks while continuous streaming keeps the link and audio session alive.
  public func append(samples: [Int16], silenced: Bool) -> [Data] {
    return samples.withUnsafeBufferPointer { buf in
      append(samples: buf, silenced: silenced)
    }
  }

  /// Pointer-based fast path for the `AVAudioEngine` input tap.
  public func append(samples: UnsafeBufferPointer<Int16>, silenced: Bool) -> [Data] {
    guard !samples.isEmpty else { return [] }
    lock.lock()
    defer { lock.unlock() }

    if silenced {
      pending.append(contentsOf: repeatElement(Int16(0), count: samples.count))
    } else {
      pending.append(contentsOf: samples)
    }

    var chunks: [Data] = []
    while pending.count >= chunkSamples {
      var data = Data(count: chunkSamples * MemoryLayout<Int16>.size)
      if !silenced {
        data.withUnsafeMutableBytes { rawOut in
          let out = rawOut.bindMemory(to: UInt8.self)
          for i in 0..<chunkSamples {
            let le = pending[i].littleEndian
            out[i * 2] = UInt8(truncatingIfNeeded: le)
            out[i * 2 + 1] = UInt8(truncatingIfNeeded: le >> 8)
          }
        }
      }
      pending.removeFirst(chunkSamples)
      chunks.append(data)
    }
    return chunks
  }

  public func reset() {
    lock.lock()
    pending.removeAll(keepingCapacity: true)
    lock.unlock()
  }
}
