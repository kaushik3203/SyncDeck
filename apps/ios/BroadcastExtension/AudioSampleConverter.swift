import CoreMedia
import Foundation

/// Converts ReplayKit `CMSampleBuffer` audio (Float32 or Int16) into MTU-safe PCM16 LE chunks.
enum AudioSampleConverter {
    static let maxPcmChunkBytes = 960 // 5ms stereo 48kHz PCM16 or 10ms mono 48kHz PCM16

    static func extractPcm16Chunks(from sampleBuffer: CMSampleBuffer) -> (sampleRateHz: UInt32, channels: UInt8, chunks: [Data])? {
        guard let fmtDesc = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPtr = CMAudioFormatDescriptionGetStreamBasicDescription(fmtDesc) else {
            return nil
        }
        let asbd = asbdPtr.pointee
        let sampleRate = UInt32(asbd.mSampleRate.rounded())
        let channels = UInt8(clamping: max(1, Int(asbd.mChannelsPerFrame)))
        let isFloat = (asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return nil }
        var totalLength: Int = 0
        var dataPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: nil,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPtr
        ) == noErr, let base = dataPtr, totalLength > 0 else {
            return nil
        }

        let pcmData: Data
        if isFloat {
            let sampleCount = totalLength / MemoryLayout<Float32>.size
            var out = Data(count: sampleCount * MemoryLayout<Int16>.size)
            out.withUnsafeMutableBytes { dstRaw in
                let dst = dstRaw.bindMemory(to: Int16.self)
                let src = UnsafeRawPointer(base).bindMemory(to: Float32.self, capacity: sampleCount)
                for i in 0..<sampleCount {
                    let clamped = max(-1.0, min(1.0, src[i]))
                    dst[i] = Int16(clamped * Float32(Int16.max))
                }
            }
            pcmData = out
        } else {
            pcmData = Data(bytes: base, count: totalLength)
        }

        var chunks: [Data] = []
        var offset = 0
        while offset < pcmData.count {
            let end = min(offset + maxPcmChunkBytes, pcmData.count)
            chunks.append(pcmData.subdata(in: offset..<end))
            offset = end
        }
        return (sampleRate, channels, chunks)
    }
}
