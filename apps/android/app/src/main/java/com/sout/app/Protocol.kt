package com.sout.app

import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Mirror of `protocol/v1/`; keep in sync with sout-protocol. */
object Protocol {
    const val SERVICE_TYPE = "_sout._tcp"
    const val SAMPLE_RATE = 16_000
    const val FRAME_SAMPLES = 160 // 10 ms
    const val FRAME_BYTES = FRAME_SAMPLES * 2
    const val HEADER_BYTES = 20

    fun audioDatagram(sequence: Int, sentAtUs: Long, pcm: ByteArray): ByteArray {
        val buffer = ByteBuffer.allocate(HEADER_BYTES + FRAME_BYTES)
        buffer.put("SOT1".toByteArray(Charsets.US_ASCII))
        buffer.put(1) // version
        buffer.put(1) // audio
        buffer.order(ByteOrder.BIG_ENDIAN)
        buffer.putInt(sequence)
        buffer.putLong(sentAtUs)
        buffer.putShort(FRAME_BYTES.toShort())
        buffer.put(pcm, 0, FRAME_BYTES)
        return buffer.array()
    }
}

sealed interface Control {
    data class Hello(val pcName: String, val code: String) : Control
    data class Start(val udpPort: Int) : Control
    data object Stop : Control
    data class Ping(val sentAtUs: Long) : Control

    companion object {
        fun parse(line: String): Control? {
            val parts = line.trim().split('\t')
            return when (parts[0]) {
                "HELLO" -> if (parts.size == 3) Hello(parts[1], parts[2]) else null
                "START" -> parts.getOrNull(1)?.toIntOrNull()?.let { Start(it) }
                "STOP" -> Stop
                "PING" -> parts.getOrNull(1)?.toLongOrNull()?.let { Ping(it) }
                else -> null
            }
        }
    }
}
