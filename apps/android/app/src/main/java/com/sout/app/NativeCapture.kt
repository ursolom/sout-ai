package com.sout.app

/**
 * JNI door to the AAudio capture module (`cpp/capture.cpp`).
 *
 * Loading can fail on odd devices, so every call is guarded and the
 * caller falls back to AudioRecord. Dictation must never hard-fail
 * because the fast path is unavailable.
 */
object NativeCapture {
    private val loaded: Boolean = runCatching {
        System.loadLibrary("sout_capture")
    }.isSuccess

    /**
     * Starts native capture toward [host]:[port]. Returns an info
     * line for the control channel (`aaudio`, rate, burst, buffer,
     * sharing, path), or null when the caller should fall back.
     *
     * A non-null return only means the stream opened. Some devices
     * open AAudio successfully and then never deliver a callback,
     * so the caller must still prove frames move via [framesSent]
     * before trusting this engine.
     */
    fun start(host: String, port: Int): String? {
        if (!loaded) return null
        return runCatching { nativeStart(host, port) }.getOrNull()
    }

    fun stop() {
        if (loaded) runCatching { nativeStop() }
    }

    /** Frames the native sender has actually put on the wire. */
    fun framesSent(): Long =
        if (loaded) runCatching { nativeFramesSent() }.getOrDefault(0L) else 0L

    /** Last AAudio error code, or 0 when the stream died quietly. */
    fun error(): Int =
        if (loaded) runCatching { nativeError() }.getOrDefault(0) else 0

    private external fun nativeStart(host: String, port: Int): String?
    private external fun nativeStop()
    private external fun nativeFramesSent(): Long
    private external fun nativeError(): Int
}
