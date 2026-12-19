package com.sout.app

import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaRecorder
import android.os.Process
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Captures 16 kHz mono PCM and sends 10 ms UDP frames, each twice.
 * The duplicate costs nothing on a LAN and hides single packet loss;
 * the PC dedupes by sequence number.
 *
 * AudioRecord with a minimal buffer for now. AAudio/Oboe is the next
 * step once we measure capture latency on the target phone.
 */
class MicStreamer(private val host: InetAddress, private val udpPort: Int) {
    private val running = AtomicBoolean(false)
    private var thread: Thread? = null

    fun start() {
        if (!running.compareAndSet(false, true)) return
        thread = Thread({ stream() }, "sout-mic").apply { start() }
    }

    fun stop() {
        running.set(false)
        thread?.join(500)
        thread = null
    }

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
        val socket = DatagramSocket()
        // Buffers are allocated once, before the loop. At 100 frames a
        // second, per-frame allocation is garbage the GC collects while
        // the user is speaking, and that pause lands in the audio.
        val pcm = ByteArray(Protocol.FRAME_BYTES)
        val datagram = ByteArray(Protocol.HEADER_BYTES + Protocol.FRAME_BYTES)
        val packet = DatagramPacket(datagram, datagram.size, host, udpPort)
        var sequence = 0
        try {
            recorder.startRecording()
            while (running.get()) {
                var filled = 0
                while (filled < Protocol.FRAME_BYTES && running.get()) {
                    val read = recorder.read(pcm, filled, Protocol.FRAME_BYTES - filled)
                    if (read <= 0) break
                    filled += read
                }
                if (filled < Protocol.FRAME_BYTES) continue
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
}
