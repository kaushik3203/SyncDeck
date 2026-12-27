import CoreMedia
import Foundation
import VideoToolbox

/// Hardware H.264 VideoToolbox encoder emitting Annex-B frames (`0x00000001` start codes)
/// with SPS/PPS prepended on keyframes for instant desktop recovery.
final class VideoToolboxH264Encoder {
    private var session: VTCompressionSession?
    private let encodeQueue = DispatchQueue(label: "com.syncdeck.vt.encode")
    private var forceNextKeyframe = true
    private let onEncodedFrame: (_ annexB: Data, _ ptsUs: UInt64, _ isKeyframe: Bool, _ hasConfig: Bool) -> Void

    private var currentWidth: Int32 = 0
    private var currentHeight: Int32 = 0

    init(onEncodedFrame: @escaping (_ annexB: Data, _ ptsUs: UInt64, _ isKeyframe: Bool, _ hasConfig: Bool) -> Void) {
        self.onEncodedFrame = onEncodedFrame
    }

    func requestKeyFrame() {
        encodeQueue.async {
            self.forceNextKeyframe = true
        }
    }

    func encode(sampleBuffer: CMSampleBuffer) {
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let width = Int32(CVPixelBufferGetWidth(pixelBuffer))
        let height = Int32(CVPixelBufferGetHeight(pixelBuffer))
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0.0, CMTimeGetSeconds(pts) * 1_000_000.0))

        encodeQueue.async {
            if self.session == nil || self.currentWidth != width || self.currentHeight != height {
                self.recreateSession(width: width, height: height)
            }
            guard let vt = self.session else { return }

            var frameProps: CFDictionary?
            if self.forceNextKeyframe {
                self.forceNextKeyframe = false
                frameProps = [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary
            }

            VTCompressionSessionEncodeFrame(
                vt,
                imageBuffer: pixelBuffer,
                presentationTimeStamp: pts,
                duration: .invalid,
                frameProperties: frameProps,
                sourceFrameRefcon: nil,
                infoFlagsOut: nil
            )
            let _ = ptsUs
        }
    }

    func invalidate() {
        encodeQueue.sync {
            if let vt = self.session {
                VTCompressionSessionCompleteFrames(vt, untilPresentationTimeStamp: .invalid)
                VTCompressionSessionInvalidate(vt)
                self.session = nil
            }
        }
    }

    private func recreateSession(width: Int32, height: Int32) {
        if let existing = session {
            VTCompressionSessionInvalidate(existing)
            session = nil
        }

        // Cap long edge at 1920 while preserving device aspect ratio.
        let (targetW, targetH) = Self.scaledDimensions(width: width, height: height, maxLongEdge: 1920)
        currentWidth = width
        currentHeight = height

        let callback: VTCompressionOutputCallback = { refcon, _, status, _, sampleBuffer in
            guard status == noErr,
                  let refcon,
                  let sampleBuffer else { return }
            let encoder = Unmanaged<VideoToolboxH264Encoder>.fromOpaque(refcon).takeUnretainedValue()
            encoder.handleEncodedSample(sampleBuffer)
        }

        var vtSession: VTCompressionSession?
        let selfPtr = Unmanaged.passUnretained(self).toOpaque()
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: targetW,
            height: targetH,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: callback,
            refcon: selfPtr,
            compressionSessionOut: &vtSession
        )
        guard status == noErr, let vt = vtSession else { return }

        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_High_AutoLevel)
        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: NSNumber(value: 60))
        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: NSNumber(value: 2.0))
        VTSessionSetProperty(vt, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: 12_000_000))
        VTCompressionSessionPrepareToEncodeFrames(vt)

        self.session = vt
        self.forceNextKeyframe = true
    }

    private func handleEncodedSample(_ sampleBuffer: CMSampleBuffer) {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]]
        let notSync = (attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        let isKeyframe = !notSync

        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0.0, CMTimeGetSeconds(pts) * 1_000_000.0))

        var annexB = Data()
        let startCode: [UInt8] = [0x00, 0x00, 0x00, 0x01]
        var hasConfig = false

        if isKeyframe, let formatDesc = CMSampleBufferGetFormatDescription(sampleBuffer) {
            for idx in 0..<2 {
                var paramPtr: UnsafePointer<UInt8>?
                var paramLen: Int = 0
                let res = CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    formatDesc,
                    parameterSetIndex: idx,
                    parameterSetPointerOut: &paramPtr,
                    parameterSetSizeOut: &paramLen,
                    parameterSetCountOut: nil,
                    nalUnitHeaderLengthOut: nil
                )
                if res == noErr, let ptr = paramPtr, paramLen > 0 {
                    annexB.append(contentsOf: startCode)
                    annexB.append(ptr, count: paramLen)
                    hasConfig = true
                }
            }
        }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        var totalLength: Int = 0
        var dataPtr: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: nil,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPtr
        ) == noErr, let base = dataPtr else { return }

        // Convert 4-byte AVCC NAL length prefixes to Annex-B start codes.
        var offset = 0
        while offset + 4 <= totalLength {
            var bigLen: UInt32 = 0
            memcpy(&bigLen, base.advanced(by: offset), 4)
            let nalLen = Int(CFSwapInt32BigToHost(bigLen))
            offset += 4
            guard nalLen > 0, offset + nalLen <= totalLength else { break }

            annexB.append(contentsOf: startCode)
            let u8Ptr = UnsafeRawPointer(base.advanced(by: offset)).assumingMemoryBound(to: UInt8.self)
            annexB.append(u8Ptr, count: nalLen)
            offset += nalLen
        }

        if !annexB.isEmpty {
            onEncodedFrame(annexB, ptsUs, isKeyframe, hasConfig)
        }
    }

    private static func scaledDimensions(width: Int32, height: Int32, maxLongEdge: Int32) -> (Int32, Int32) {
        let longEdge = max(width, height)
        if longEdge <= maxLongEdge || longEdge <= 0 {
            return (width & ~1, height & ~1)
        }
        let scale = Double(maxLongEdge) / Double(longEdge)
        let w = Int32((Double(width) * scale).rounded()) & ~1
        let h = Int32((Double(height) * scale).rounded()) & ~1
        return (max(w, 2), max(h, 2))
    }
}
