import CoreMedia
import ReplayKit

/// ReplayKit Broadcast Upload Extension entry point (strictly Cast-Only; no control injection).
final class SampleHandler: RPBroadcastSampleHandler {

    private var transport: LanCastTransport?
    private var videoEncoder: VideoToolboxH264Encoder?

    override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        let target = SharedSessionConfig.loadTargetEndpoint()
            ?? (hostIp: "192.168.137.1", tcpPort: 55100 as UInt16)
        let tx = LanCastTransport(hostIp: target.hostIp, tcpPort: target.tcpPort)

        let encoder = VideoToolboxH264Encoder { [weak tx] annexB, ptsUs, isKey, hasConfig in
            tx?.sendVideoFrame(annexB: annexB, ptsUs: ptsUs, isKeyframe: isKey, hasConfig: hasConfig)
        }
        tx.onRequestKeyframe = { [weak encoder] in
            encoder?.requestKeyFrame()
        }

        transport = tx
        videoEncoder = encoder
        tx.start()
    }

    override func broadcastPaused() {
        // Keep session & heartbeat alive; do not terminate logical session_id.
    }

    override func broadcastResumed() {
        videoEncoder?.requestKeyFrame()
    }

    override func broadcastFinished() {
        videoEncoder?.invalidate()
        videoEncoder = nil
        transport?.stopExplicitly()
        transport = nil
    }

    override func processSampleBuffer(_ sampleBuffer: CMSampleBuffer, with sampleBufferType: RPSampleBufferType) {
        autoreleasepool {
            switch sampleBufferType {
            case .video:
                videoEncoder?.encode(sampleBuffer: sampleBuffer)
            case .audioApp:
                forwardAudio(sampleBuffer, kind: 1)
            case .audioMic:
                forwardAudio(sampleBuffer, kind: 2)
            @unknown default:
                break
            }
        }
    }

    private func forwardAudio(_ sampleBuffer: CMSampleBuffer, kind: UInt8) {
        guard let extracted = AudioSampleConverter.extractPcm16Chunks(from: sampleBuffer) else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
        let ptsUs = UInt64(max(0.0, CMTimeGetSeconds(pts) * 1_000_000.0))
        for chunk in extracted.chunks {
            transport?.sendAudioPcm(
                kind: kind,
                sampleRateHz: extracted.sampleRateHz,
                channels: extracted.channels,
                ptsUs: ptsUs,
                pcm16: chunk
            )
        }
    }
}
