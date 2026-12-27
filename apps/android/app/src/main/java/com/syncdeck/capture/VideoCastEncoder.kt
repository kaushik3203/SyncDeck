package com.syncdeck.capture

import android.content.Context
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.util.DisplayMetrics
import android.view.Display
import android.view.Surface
import android.view.WindowManager
import java.io.BufferedOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

/**
 * Universal Android 10–17+ hardware MediaCodec H.264 encoder fed by MediaProjection VirtualDisplay.
 * Supports 1080p60 capture, portrait/landscape auto-sizing, 16px macroblock alignment, and a
 * dedicated framed TCP media stream (`SDMEDIA1`) with zero P-frame loss plus UDP fallback.
 */
class VideoCastEncoder(
    private val context: Context,
    private val mediaProjection: MediaProjection,
    private val hostIp: String,
    private val mediaUdpPort: Int,
    private val targetFps: Int = 60,
    private val initialBitrateBps: Int = 6_500_000,
    private val signalingPort: Int = 55100
) {
    companion object {
        private const val MIME_AVC = MediaFormat.MIMETYPE_VIDEO_AVC
        private const val HEADER_LEN = 20
        private const val MAX_CHUNK_PAYLOAD = 1200
        private const val PACKET_KIND_VIDEO: Byte = 0
        private const val MAX_LONG_EDGE = 1920
        private const val TCP_MEDIA_MAGIC = "SDMEDIA1\n"
        private const val MIN_ADAPTIVE_BPS = 4_000_000
        private const val MAX_ADAPTIVE_BPS = 8_500_000
    }

    private data class CaptureGeometry(val width: Int, val height: Int, val densityDpi: Int)
    private data class EncodedFramePacket(
        val payload: ByteArray,
        val ptsUs: Long,
        val isKeyframe: Boolean,
        val hasCodecConfig: Boolean
    )

    private val running = AtomicBoolean(false)
    private val frameCounter = AtomicInteger(1)
    private val tcpQueue = ArrayBlockingQueue<EncodedFramePacket>(8)
    @Volatile
    private var dropUntilNextKeyframe = false
    @Volatile
    private var currentBitrateBps = initialBitrateBps
    private var lastBitrateAdjustMs = 0L
    private var lowQueueStreak = 0

    private var codec: MediaCodec? = null
    private var inputSurface: Surface? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var socket: DatagramSocket? = null
    private var targetAddress: InetAddress? = null
    @Volatile
    private var tcpSocket: Socket? = null
    private var tcpSenderThread: Thread? = null

    private var encoderThread: HandlerThread? = null
    private var encoderHandler: Handler? = null
    private var cachedSpsPps: ByteArray? = null
    private var activeGeometry: CaptureGeometry? = null
    private var lastRotation: Int = -1

    private val displayManager =
        context.applicationContext.getSystemService(Context.DISPLAY_SERVICE) as DisplayManager

    private val projectionCallback = object : MediaProjection.Callback() {
        override fun onStop() {
            stop()
        }
    }

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(displayId: Int) = Unit
        override fun onDisplayRemoved(displayId: Int) = Unit
        override fun onDisplayChanged(displayId: Int) {
            if (displayId != Display.DEFAULT_DISPLAY || !running.get()) return
            checkRotationAndReconfigure()
        }
    }

    private val rotationPoller = object : Runnable {
        override fun run() {
            if (!running.get()) return
            checkRotationAndReconfigure()
            encoderHandler?.postDelayed(this, 250L)
        }
    }

    private fun checkRotationAndReconfigure() {
        val next = computeGeometry()
        val cur = activeGeometry
        if (cur != null && (cur.width != next.width || cur.height != next.height)) {
            encoderHandler?.post {
                if (running.get()) {
                    reconfigurePipeline(next)
                }
            }
        }
    }

    fun start() {
        if (!running.compareAndSet(false, true)) return

        val thread = HandlerThread("SyncDeckVideoCast", Process.THREAD_PRIORITY_URGENT_DISPLAY).apply {
            start()
        }
        encoderThread = thread
        val handler = Handler(thread.looper)
        encoderHandler = handler

        mediaProjection.registerCallback(projectionCallback, handler)
        displayManager.registerDisplayListener(displayListener, handler)

        handler.post {
            runCatching {
                targetAddress = InetAddress.getByName(hostIp)
                socket = DatagramSocket().apply {
                    sendBufferSize = 1024 * 1024
                }
                if (signalingPort > 0) {
                    startTcpSenderThread()
                }
                val geom = computeGeometry()
                reconfigurePipeline(geom)
                handler.postDelayed(rotationPoller, 250L)
            }.onFailure {
                stop()
            }
        }
    }

    fun requestSyncFrame() {
        val mc = codec ?: return
        val params = Bundle().apply {
            putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0)
        }
        runCatching { mc.setParameters(params) }
    }

    fun adjustBitrate(bitrateBps: Int) {
        val mc = codec ?: return
        val clamped = bitrateBps.coerceIn(2_000_000, 25_000_000)
        val params = Bundle().apply {
            putInt(MediaCodec.PARAMETER_KEY_VIDEO_BITRATE, clamped)
        }
        runCatching { mc.setParameters(params) }
    }

    fun stop() {
        if (!running.compareAndSet(true, false)) return
        encoderHandler?.removeCallbacks(rotationPoller)
        runCatching { displayManager.unregisterDisplayListener(displayListener) }
        runCatching { mediaProjection.unregisterCallback(projectionCallback) }
        releaseCodecAndDisplay()
        runCatching { tcpSocket?.close() }
        tcpSocket = null
        tcpSenderThread?.interrupt()
        tcpSenderThread = null
        tcpQueue.clear()
        runCatching { socket?.close() }
        socket = null
        encoderThread?.quitSafely()
        encoderThread = null
        encoderHandler = null
    }

    private fun releaseCodecAndSurfaceOnly() {
        runCatching { codec?.stop() }
        runCatching { codec?.release() }
        runCatching { inputSurface?.release() }
        codec = null
        inputSurface = null
    }

    private fun releaseCodecAndDisplay() {
        runCatching { virtualDisplay?.release() }
        virtualDisplay = null
        releaseCodecAndSurfaceOnly()
    }

    private fun reconfigurePipeline(geom: CaptureGeometry) {
        val handler = encoderHandler ?: return
        // Detach surface before stopping old codec so VirtualDisplay stays alive across rotations.
        runCatching { virtualDisplay?.surface = null }
        releaseCodecAndSurfaceOnly()
        cachedSpsPps = null
        activeGeometry = geom

        val mc = createAndConfigureCodec(geom.width, geom.height, handler)
        val surface = mc.createInputSurface()
        mc.start()

        codec = mc
        inputSurface = surface

        val existingVd = virtualDisplay
        if (existingVd != null) {
            existingVd.resize(geom.width, geom.height, geom.densityDpi)
            existingVd.surface = surface
        } else {
            virtualDisplay = mediaProjection.createVirtualDisplay(
                "SyncDeckCastDisplay",
                geom.width,
                geom.height,
                geom.densityDpi,
                DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                surface,
                null,
                handler
            )
        }
    }

    private fun createAndConfigureCodec(
        width: Int,
        height: Int,
        handler: Handler
    ): MediaCodec {
        val attempts = listOf(
            // Tier 1: Low-latency 60fps VBR (crisp 1080p60 motion with low Wi-Fi congestion)
            buildFormat(width, height, fps = targetFps, bitrate = currentBitrateBps, lowLatency = true, cbr = false),
            // Tier 2: Standard 60fps VBR fallback
            buildFormat(width, height, fps = targetFps, bitrate = currentBitrateBps, lowLatency = false, cbr = false),
            // Tier 3: Universal 30fps baseline fallback for older Android 10/11 chipsets
            buildFormat(width, height, fps = 30, bitrate = 6_000_000, lowLatency = false, cbr = false)
        )

        var lastError: Throwable? = null
        for (format in attempts) {
            var candidate: MediaCodec? = null
            try {
                candidate = MediaCodec.createEncoderByType(MIME_AVC)
                candidate.setCallback(codecCallback, handler)
                candidate.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                return candidate
            } catch (err: Throwable) {
                lastError = err
                runCatching { candidate?.release() }
            }
        }
        throw IllegalStateException("No compatible H.264 hardware encoder found", lastError)
    }

    private fun buildFormat(
        width: Int,
        height: Int,
        fps: Int,
        bitrate: Int,
        lowLatency: Boolean,
        cbr: Boolean
    ): MediaFormat {
        return MediaFormat.createVideoFormat(MIME_AVC, width, height).apply {
            setInteger(
                MediaFormat.KEY_COLOR_FORMAT,
                MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface
            )
            setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 2)
            setInteger(MediaFormat.KEY_MAX_B_FRAMES, 0)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            if (lowLatency) {
                setInteger(MediaFormat.KEY_OPERATING_RATE, fps)
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                    setInteger(MediaFormat.KEY_LOW_LATENCY, 1)
                }
            }
            val mode = if (cbr) {
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR
            } else {
                MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_VBR
            }
            setInteger(MediaFormat.KEY_BITRATE_MODE, mode)
        }
    }

    private fun computeGeometry(): CaptureGeometry {
        val display = displayManager.getDisplay(Display.DEFAULT_DISPLAY)
        val rotation = display?.rotation ?: Surface.ROTATION_0
        lastRotation = rotation

        val rawW: Int
        val rawH: Int
        val dpi = context.resources.displayMetrics.densityDpi.coerceAtLeast(160)

        if (display != null) {
            @Suppress("DEPRECATION")
            val dm = DisplayMetrics().also { display.getRealMetrics(it) }
            rawW = dm.widthPixels.coerceAtLeast(320)
            rawH = dm.heightPixels.coerceAtLeast(320)
        } else {
            val wm = context.applicationContext.getSystemService(Context.WINDOW_SERVICE) as WindowManager
            @Suppress("DEPRECATION")
            val dm = DisplayMetrics().also { wm.defaultDisplay.getRealMetrics(it) }
            rawW = dm.widthPixels.coerceAtLeast(320)
            rawH = dm.heightPixels.coerceAtLeast(320)
        }

        // Enforce orientation from live Display.rotation (handles Samsung/Android 15-17 fullscreen rotation).
        val isLandscape = rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270
        val orientedW = if (isLandscape) maxOf(rawW, rawH) else minOf(rawW, rawH)
        val orientedH = if (isLandscape) minOf(rawW, rawH) else maxOf(rawW, rawH)

        val longEdge = maxOf(orientedW, orientedH)
        val scale = if (longEdge > MAX_LONG_EDGE) MAX_LONG_EDGE.toFloat() / longEdge.toFloat() else 1f
        // Align to 16px macroblocks for universal H.264 encoder compatibility (Android 10-17).
        val alignedW = ((orientedW * scale).toInt() and 15.inv()).coerceAtLeast(320)
        val alignedH = ((orientedH * scale).toInt() and 15.inv()).coerceAtLeast(320)
        return CaptureGeometry(alignedW, alignedH, dpi)
    }

    private val codecCallback = object : MediaCodec.Callback() {
        override fun onInputBufferAvailable(mc: MediaCodec, index: Int) = Unit

        override fun onOutputBufferAvailable(
            mc: MediaCodec,
            index: Int,
            info: MediaCodec.BufferInfo
        ) {
            if (!running.get()) return
            runCatching {
                val buf = mc.getOutputBuffer(index) ?: return@runCatching
                if (info.size > 0) {
                    buf.position(info.offset)
                    buf.limit(info.offset + info.size)
                    val raw = ByteArray(info.size)
                    buf.get(raw)

                    val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                    val isKey = (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0

                    if (isConfig) {
                        cachedSpsPps = raw
                    } else {
                        val payload = if (isKey && cachedSpsPps != null) {
                            val cfg = cachedSpsPps!!
                            ByteArray(cfg.size + raw.size).also { combined ->
                                System.arraycopy(cfg, 0, combined, 0, cfg.size)
                                System.arraycopy(raw, 0, combined, cfg.size, raw.size)
                            }
                        } else {
                            raw
                        }
                        if (signalingPort > 0) {
                            enqueueTcpFrame(
                                payload = payload,
                                ptsUs = info.presentationTimeUs,
                                isKeyframe = isKey,
                                hasCodecConfig = isKey && cachedSpsPps != null
                            )
                        } else {
                            sendChunkedFrame(
                                payload = payload,
                                ptsUs = info.presentationTimeUs,
                                isKeyframe = isKey,
                                hasCodecConfig = isKey && cachedSpsPps != null
                            )
                        }
                    }
                }
            }
            runCatching { mc.releaseOutputBuffer(index, false) }
        }

        override fun onError(mc: MediaCodec, e: MediaCodec.CodecException) {
            stop()
        }

        override fun onOutputFormatChanged(mc: MediaCodec, format: MediaFormat) = Unit
    }

    private fun enqueueTcpFrame(
        payload: ByteArray,
        ptsUs: Long,
        isKeyframe: Boolean,
        hasCodecConfig: Boolean
    ) {
        if (dropUntilNextKeyframe) {
            if (!isKeyframe) {
                return
            }
            dropUntilNextKeyframe = false
        }

        val queued = tcpQueue.size
        val nowMs = System.currentTimeMillis()
        if (queued >= 4) {
            lowQueueStreak = 0
            if (nowMs - lastBitrateAdjustMs > 500L && currentBitrateBps > MIN_ADAPTIVE_BPS) {
                val reduced = (currentBitrateBps - 1_500_000).coerceAtLeast(MIN_ADAPTIVE_BPS)
                currentBitrateBps = reduced
                lastBitrateAdjustMs = nowMs
                adjustBitrate(reduced)
            }
        } else if (queued <= 1) {
            lowQueueStreak += 1
            if (lowQueueStreak >= 180 && nowMs - lastBitrateAdjustMs > 2_000L && currentBitrateBps < MAX_ADAPTIVE_BPS) {
                val raised = (currentBitrateBps + 1_000_000).coerceAtMost(MAX_ADAPTIVE_BPS)
                currentBitrateBps = raised
                lastBitrateAdjustMs = nowMs
                lowQueueStreak = 0
                adjustBitrate(raised)
            }
        }

        val pkt = EncodedFramePacket(payload, ptsUs, isKeyframe, hasCodecConfig)
        if (tcpQueue.offer(pkt)) {
            return
        }

        // TCP backpressure hit (>8 frames buffered): flush cleanly and request fresh IDR.
        tcpQueue.clear()
        if (isKeyframe) {
            dropUntilNextKeyframe = false
            tcpQueue.offer(pkt)
        } else {
            dropUntilNextKeyframe = true
            requestSyncFrame()
        }
    }

    private fun startTcpSenderThread() {
        tcpSenderThread = Thread({
            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_DISPLAY)
            val hdrBuf = ByteBuffer.allocate(13)
            while (running.get() && !Thread.currentThread().isInterrupted) {
                var sock: Socket? = null
                try {
                    sock = Socket().apply {
                        tcpNoDelay = true
                        sendBufferSize = 2 * 1024 * 1024
                        connect(InetSocketAddress(hostIp, signalingPort), 3_000)
                    }
                    tcpSocket = sock
                    val out = BufferedOutputStream(sock.getOutputStream(), 256 * 1024)
                    out.write(TCP_MEDIA_MAGIC.toByteArray(Charsets.US_ASCII))
                    out.flush()
                    dropUntilNextKeyframe = false
                    requestSyncFrame()

                    while (running.get() && !Thread.currentThread().isInterrupted) {
                        val pkt = tcpQueue.poll(250, TimeUnit.MILLISECONDS) ?: continue
                        var flags = 0
                        if (pkt.isKeyframe) flags = flags or 0b001
                        if (pkt.hasCodecConfig) flags = flags or 0b100

                        hdrBuf.clear()
                        hdrBuf.putInt(pkt.payload.size)
                        hdrBuf.put(flags.toByte())
                        hdrBuf.putLong(pkt.ptsUs)
                        out.write(hdrBuf.array(), 0, 13)
                        out.write(pkt.payload)
                        out.flush()
                    }
                } catch (_: Throwable) {
                    if (running.get()) {
                        tcpQueue.clear()
                        dropUntilNextKeyframe = true
                        runCatching { Thread.sleep(150L) }
                    }
                } finally {
                    runCatching { sock?.close() }
                    if (tcpSocket === sock) {
                        tcpSocket = null
                    }
                }
            }
        }, "SyncDeckVideoTcpSender").apply { start() }
    }

    private fun sendChunkedFrame(
        payload: ByteArray,
        ptsUs: Long,
        isKeyframe: Boolean,
        hasCodecConfig: Boolean
    ) {
        val sock = socket ?: return
        val addr = targetAddress ?: return
        val frameId = frameCounter.getAndIncrement()

        val totalChunks = ((payload.size + MAX_CHUNK_PAYLOAD - 1) / MAX_CHUNK_PAYLOAD).coerceAtLeast(1)
        var flags = 0
        if (isKeyframe) flags = flags or 0b001
        if (hasCodecConfig) flags = flags or 0b100

        for (idx in 0 until totalChunks) {
            val start = idx * MAX_CHUNK_PAYLOAD
            val end = minOf(start + MAX_CHUNK_PAYLOAD, payload.size)
            val chunkLen = end - start
            val packetBytes = ByteArray(HEADER_LEN + chunkLen)
            val header = ByteBuffer.wrap(packetBytes)
            header.put('S'.code.toByte())
            header.put('D'.code.toByte())
            header.put(flags.toByte())
            header.put(PACKET_KIND_VIDEO)
            header.putInt(frameId)
            header.putShort(idx.toShort())
            header.putShort(totalChunks.toShort())
            header.putLong(ptsUs)
            System.arraycopy(payload, start, packetBytes, HEADER_LEN, chunkLen)

            sock.send(DatagramPacket(packetBytes, packetBytes.size, addr, mediaUdpPort))
        }
    }
}
