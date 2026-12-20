package com.sout.app

import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Process
import android.util.Log
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Captures 16 kHz mono PCM and sends 10 ms UDP frames, each twice.
 * The duplicate costs nothing on a LAN and hides single packet loss;
 * the PC dedupes by sequence number.
 *
 * Two engines, same wire format. AAudio native capture is the fast
 * path; AudioRecord below is the fallback. The fast path is only
 * trusted once frames are proven to move: on the target Infinix,
 * AAudio could open, report success, and then never deliver a
 * callback, which looked exactly like a hung stream on the PC.
 * Every native call therefore runs under a timeout, the first
 * frames must arrive within a deadline, and a watchdog switches to
 * AudioRecord mid-session if the frame counter freezes. Silence is
 * never an acceptable state; [onStatus] and the log say what
 * happened instead.
 */
class MicStreamer(
    private val host: InetAddress,
    private val udpPort: Int,
    private val onStatus: (String) -> Unit = {},
) {
    private val running = AtomicBoolean(false)
    private var thread: Thread? = null
    private var watchdog: Thread? = null
    @Volatile private var native = false

    // Native calls run here so a wedged AAudio open/stop can time
    // out instead of hanging the control thread, which would also
    // block every later connection from the PC.
    private val nativeCalls = Executors.newSingleThreadExecutor { task ->
        Thread(task, "sout-native").apply { isDaemon = true }
    }

    fun start(): String {
        if (!running.compareAndSet(false, true)) return "already"
        val info = startNative()
        if (info != null) {
            native = true
            startWatchdog()
            return info
        }
        startFallback("AAudio unavailable")
        return fallbackInfo()
    }

    fun stop() {
        running.set(false)
        if (native) {
            native = false
            stopNative()
        }
        watchdog?.interrupt()
        watchdog = null
        thread?.join(500)
        thread = null
    }

    /**
     * Opens AAudio under a timeout and waits for proof of life:
     * at least a few frames on the wire. Returns the info line, or
     * null when the caller should fall back.
     */
    private fun startNative(): String? {
        val future = nativeCalls.submit(
            Callable { NativeCapture.start(host.hostAddress ?: "", udpPort) },
        )
        val info = try {
            future.get(OPEN_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        } catch (error: TimeoutException) {
            Log.e(TAG, "AAudio open timed out after ${OPEN_TIMEOUT_MS}ms")
            onStatus("AAudio did not open in time. Using AudioRecord.")
            return null
        } catch (error: Exception) {
            Log.e(TAG, "AAudio open failed", error)
            return null
        } ?: run {
            Log.w(TAG, "AAudio refused to open; falling back")
            return null
        }
        // Open is not alive. Give the callback a short deadline to
        // produce frames; a stream that never calls back is the
        // exact stall seen on the target phone.
        val deadline = System.currentTimeMillis() + FIRST_FRAME_TIMEOUT_MS
        while (System.currentTimeMillis() < deadline) {
            if (NativeCapture.framesSent() >= MIN_PROOF_FRAMES) {
                Log.i(TAG, "AAudio streaming: $info")
                return info
            }
            Thread.sleep(20)
        }
        Log.e(
            TAG,
            "AAudio opened but sent no frames in ${FIRST_FRAME_TIMEOUT_MS}ms " +
                "(error=${NativeCapture.error()}); falling back",
        )
        onStatus("AAudio sent no audio. Using AudioRecord.")
        stopNative()
        return null
    }

    /** Stops native capture, bounded so stop can never hang either. */
    private fun stopNative() {
        val future = nativeCalls.submit(Runnable { NativeCapture.stop() })
        runCatching { future.get(STOP_TIMEOUT_MS, TimeUnit.MILLISECONDS) }
            .onFailure { Log.e(TAG, "AAudio stop timed out; abandoning it") }
    }

    /**
     * Watches the native frame counter while streaming. AAudio
     * exclusive streams can be disconnected when another app takes
     * the mic; when frames freeze, switch engines instead of
     * leaving the PC listening to silence.
     */
    private fun startWatchdog() {
        watchdog = Thread({
            var lastFrames = NativeCapture.framesSent()
            var lastMoveAt = System.currentTimeMillis()
            while (running.get() && native) {
                try {
                    Thread.sleep(WATCHDOG_POLL_MS)
                } catch (_: InterruptedException) {
                    break
                }
                val frames = NativeCapture.framesSent()
                if (frames != lastFrames) {
                    lastFrames = frames
                    lastMoveAt = System.currentTimeMillis()
                } else if (System.currentTimeMillis() - lastMoveAt > STALL_TIMEOUT_MS) {
                    Log.e(
                        TAG,
                        "AAudio stalled at $frames frames " +
                            "(error=${NativeCapture.error()}); switching to AudioRecord",
                    )
                    onStatus("AAudio stalled. Switched to AudioRecord.")
                    native = false
                    stopNative()
                    if (running.get()) startFallback("AAudio stalled")
                    break
                }
            }
        }, "sout-watchdog").apply { isDaemon = true; start() }
    }

    private fun startFallback(reason: String) {
        Log.w(TAG, "Streaming with AudioRecord ($reason)")
        thread = Thread({ stream() }, "sout-mic").apply { start() }
    }

    // Rate and zero burst/buffer mark the fallback clearly in the
    // PC estimate instead of pretending to numbers we do not have.
    private fun fallbackInfo(): String =
        "audiorecord\t${Protocol.SAMPLE_RATE}\t0\t0\tshared\tlegacy"

    private fun stream() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val minBuffer = AudioRecord.getMinBufferSize(
            Protocol.SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
        )
        val recorder = AudioRecord(
            MediaRecorder.AudioSource.VOICE_RECOGNITION,
            Protocol.SAMPLE_RATE,
            AudioFormat.CHANNEL_IN_MONO,
            AudioFormat.ENCODING_PCM_16BIT,
            maxOf(minBuffer, Protocol.FRAME_BYTES * 2),
        )
        // A recorder that failed to initialise reads as silence
        // forever; say so on screen instead of streaming nothing.
        if (recorder.state != AudioRecord.STATE_INITIALIZED) {
            Log.e(TAG, "AudioRecord failed to initialise (state=${recorder.state})")
            onStatus("Microphone failed to start. Check mic permission.")
            recorder.release()
            return
        }
        val socket = DatagramSocket()
        // Buffers are allocated once, before the loop. At 100 frames a
        // second, per-frame allocation is garbage the GC collects while
        // the user is speaking, and that pause lands in the audio.
        val pcm = ByteArray(Protocol.FRAME_BYTES)
        val datagram = ByteArray(Protocol.HEADER_BYTES + Protocol.FRAME_BYTES)
        val packet = DatagramPacket(datagram, datagram.size, host, udpPort)
        var sequence = 0
        var readErrors = 0
        try {
            recorder.startRecording()
            if (recorder.recordingState != AudioRecord.RECORDSTATE_RECORDING) {
                Log.e(TAG, "AudioRecord did not enter recording state")
                onStatus("Microphone failed to start. Check mic permission.")
                return
            }
            while (running.get()) {
                var filled = 0
                while (filled < Protocol.FRAME_BYTES && running.get()) {
                    val read = recorder.read(pcm, filled, Protocol.FRAME_BYTES - filled)
                    if (read <= 0) break
                    filled += read
                }
                if (filled < Protocol.FRAME_BYTES) {
                    // Occasional short reads happen; a run of them
                    // means the mic is gone, so report and stop
                    // rather than spin silently.
                    if (++readErrors >= MAX_READ_ERRORS) {
                        Log.e(TAG, "AudioRecord read failed $readErrors times; stopping")
                        onStatus("Microphone stopped delivering audio.")
                        break
                    }
                    continue
                }
                readErrors = 0
                // Monotonic clock: only deltas matter, and wall-clock
                // jumps must never corrupt the latency measurement.
                Protocol.writeAudioDatagram(
                    datagram,
                    sequence++,
                    System.nanoTime() / 1_000,
                    pcm,
                )
                // Same packet twice, back to back. One lost datagram is
                // then invisible; the PC drops the duplicate by sequence.
                socket.send(packet)
                socket.send(packet)
            }
        } finally {
            runCatching { recorder.stop() }
            recorder.release()
            socket.close()
        }
    }

    private companion object {
        const val TAG = "SoutMic"
        const val OPEN_TIMEOUT_MS = 2_000L
        const val STOP_TIMEOUT_MS = 1_000L
        const val FIRST_FRAME_TIMEOUT_MS = 800L
        const val MIN_PROOF_FRAMES = 3L
        const val WATCHDOG_POLL_MS = 250L
        const val STALL_TIMEOUT_MS = 2_000L
        const val MAX_READ_ERRORS = 50
    }
}
