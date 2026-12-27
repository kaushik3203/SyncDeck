package com.syncdeck.capture

import android.annotation.SuppressLint
import android.media.AudioAttributes
import android.media.AudioFormat
import android.media.AudioPlaybackCaptureConfiguration
import android.media.AudioRecord
import android.media.MediaRecorder
import android.media.projection.MediaProjection
import android.os.Process
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread

/**
 * Universal Android 10–17+ audio capture: separated `Game` track (`AudioPlaybackCapture`)
 * and `Mic` track (`VOICE_COMMUNICATION` with automatic `MIC` fallback), handling partial HAL reads.
 */
class AudioCastCapture(
    private val mediaProjection: MediaProjection,
    private val hostIp: String,
    private val mediaUdpPort: Int
) {
    companion object {
        private const val SAMPLE_RATE_HZ = 48_000
        private const val HEADER_LEN = 20
        private const val AUDIO_META_LEN = 4
        private const val PACKET_KIND_GAME: Byte = 1
        private const val PACKET_KIND_MIC: Byte = 2
        private const val GAME_PCM_BYTES = 960
        private const val MIC_PCM_BYTES = 960
    }

    private val running = AtomicBoolean(false)
    private val micEnabled = AtomicBoolean(true)
    private val gameSeq = AtomicInteger(1)
    private val micSeq = AtomicInteger(1)

    private var socket: DatagramSocket? = null
    private var gameRecord: AudioRecord? = null
    private var micRecord: AudioRecord? = null

    fun setMicEnabled(enabled: Boolean) {
        micEnabled.set(enabled)
    }

    @SuppressLint("MissingPermission")
    fun start() {
        if (!running.compareAndSet(false, true)) return

        val targetAddr = InetAddress.getByName(hostIp)
        val sock = DatagramSocket()
        socket = sock

        // Game track: internal app/game audio excluding SyncDeck's own UID.
        runCatching {
            val config = AudioPlaybackCaptureConfiguration.Builder(mediaProjection)
                .addMatchingUsage(AudioAttributes.USAGE_GAME)
                .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                .excludeUid(Process.myUid())
                .build()

            val gameFormat = AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                .setSampleRate(SAMPLE_RATE_HZ)
                .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                .build()

            val minBuf = AudioRecord.getMinBufferSize(
                SAMPLE_RATE_HZ,
                AudioFormat.CHANNEL_IN_STEREO,
                AudioFormat.ENCODING_PCM_16BIT
            ).coerceAtLeast(GAME_PCM_BYTES * 4)

            val rec = AudioRecord.Builder()
                .setAudioFormat(gameFormat)
                .setBufferSizeInBytes(minBuf)
                .setAudioPlaybackCaptureConfig(config)
                .build()
            if (rec.state != AudioRecord.STATE_INITIALIZED) {
                rec.release()
                return@runCatching
            }
            gameRecord = rec
            rec.startRecording()

            thread(name = "SyncDeckGameAudio") {
                val pcm = ByteArray(GAME_PCM_BYTES)
                while (running.get()) {
                    val read = readFullFrame(rec, pcm)
                    if (read == pcm.size) {
                        sendAudioDatagram(
                            sock,
                            targetAddr,
                            PACKET_KIND_GAME,
                            channels = 2,
                            seq = gameSeq.getAndIncrement(),
                            pcm = pcm
                        )
                    }
                }
            }
        }

        // Mic track: try VOICE_COMMUNICATION (AEC), fall back to standard MIC on older/OEM devices.
        runCatching {
            val rec = openMicWithFallback() ?: return@runCatching
            micRecord = rec
            rec.startRecording()

            thread(name = "SyncDeckMicAudio") {
                val pcm = ByteArray(MIC_PCM_BYTES)
                while (running.get()) {
                    val read = readFullFrame(rec, pcm)
                    if (read == pcm.size && micEnabled.get()) {
                        sendAudioDatagram(
                            sock,
                            targetAddr,
                            PACKET_KIND_MIC,
                            channels = 1,
                            seq = micSeq.getAndIncrement(),
                            pcm = pcm
                        )
                    }
                }
            }
        }
    }

    @SuppressLint("MissingPermission")
    private fun openMicWithFallback(): AudioRecord? {
        val micBuf = AudioRecord.getMinBufferSize(
            SAMPLE_RATE_HZ,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT
        ).coerceAtLeast(MIC_PCM_BYTES * 4)

        for (source in listOf(
            MediaRecorder.AudioSource.VOICE_COMMUNICATION,
            MediaRecorder.AudioSource.MIC
        )) {
            val candidate = runCatching {
                AudioRecord(
                    source,
                    SAMPLE_RATE_HZ,
                    AudioFormat.CHANNEL_IN_MONO,
                    AudioFormat.ENCODING_PCM_16BIT,
                    micBuf
                )
            }.getOrNull()
            if (candidate != null && candidate.state == AudioRecord.STATE_INITIALIZED) {
                return candidate
            }
            runCatching { candidate?.release() }
        }
        return null
    }

    private fun readFullFrame(rec: AudioRecord, dst: ByteArray): Int {
        var offset = 0
        while (running.get() && offset < dst.size) {
            val n = rec.read(dst, offset, dst.size - offset)
            if (n <= 0) return n
            offset += n
        }
        return offset
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        runCatching { gameRecord?.stop() }
        runCatching { gameRecord?.release() }
        runCatching { micRecord?.stop() }
        runCatching { micRecord?.release() }
        runCatching { socket?.close() }
        gameRecord = null
        micRecord = null
        socket = null
    }

    private fun sendAudioDatagram(
        sock: DatagramSocket,
        addr: InetAddress,
        kind: Byte,
        channels: Int,
        seq: Int,
        pcm: ByteArray
    ) {
        val pkt = ByteArray(HEADER_LEN + AUDIO_META_LEN + pcm.size)
        val buf = ByteBuffer.wrap(pkt)
        buf.put('S'.code.toByte())
        buf.put('D'.code.toByte())
        buf.put(0.toByte())
        buf.put(kind)
        buf.putInt(seq)
        buf.putShort(0.toShort())
        buf.putShort(1.toShort())
        buf.putLong(System.nanoTime() / 1_000L)
        buf.put((SAMPLE_RATE_HZ / 1_000).toByte())
        buf.put(channels.toByte())
        buf.putShort(0.toShort())
        System.arraycopy(pcm, 0, pkt, HEADER_LEN + AUDIO_META_LEN, pcm.size)
        sock.send(DatagramPacket(pkt, pkt.size, addr, mediaUdpPort))
    }
}
