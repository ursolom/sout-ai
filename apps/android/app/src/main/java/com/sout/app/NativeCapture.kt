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
     */
    fun start(host: String, port: Int): String? {
        if (!loaded) return null
        return runCatching { nativeStart(host, port) }.getOrNull()
    }

    fun stop() {
        if (loaded) runCatching { nativeStop() }
    }

    private external fun nativeStart(host: String, port: Int): String?
    private external fun nativeStop()
}
