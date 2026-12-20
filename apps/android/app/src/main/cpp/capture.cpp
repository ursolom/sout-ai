// Native microphone capture: AAudio low-latency in, UDP frames out.
//
// Why native at all: AudioRecord buffers tens of milliseconds inside
// the framework before Java sees a sample. AAudio with low-latency
// mode, exclusive sharing, and a two-burst buffer can take the MMAP
// path and hand us samples almost as the DSP produces them.
//
// Threading rules, kept strict because the callback is real-time:
// - The AAudio callback only downsamples into a preallocated ring.
//   No allocation, no locks, no network I/O, no logging.
// - One sender thread owns the socket and builds datagrams.
// - Everything is allocated in start(), freed in stop().

#include <aaudio/AAudio.h>
#include <arpa/inet.h>
#include <atomic>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <jni.h>
#include <net/if.h>
#include <netinet/in.h>
#include <string>
#include <sys/socket.h>
#include <thread>
#include <time.h>
#include <unistd.h>
#include <android/log.h>

namespace {

// Wire format mirrors protocol/v1: 10 ms of 16 kHz mono PCM per frame.
constexpr int kOutRate = 16000;
constexpr int kFrameSamples = 160;
constexpr int kHeaderBytes = 20;
constexpr int kDatagramBytes = kHeaderBytes + kFrameSamples * 2;

// The ring holds 64 frames (640 ms). That is far more than the sender
// ever needs; it exists so a scheduling hiccup drops nothing, and if
// it ever fills we drop the newest frame rather than stall capture.
constexpr int kRingFrames = 64;

struct Frame {
    int16_t samples[kFrameSamples];
    int64_t capturedUs;  // Monotonic time the frame started filling.
};

int64_t nowUs() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return int64_t(ts.tv_sec) * 1'000'000 + ts.tv_nsec / 1000;
}

struct Capture {
    AAudioStream* stream = nullptr;
    std::thread sender;
    std::atomic<bool> running{false};

    // SPSC ring: callback produces, sender consumes. Indices only
    // move forward; masking keeps them inside the array.
    Frame ring[kRingFrames];
    std::atomic<uint32_t> head{0};  // Next slot to write.
    std::atomic<uint32_t> tail{0};  // Next slot to read.

    // Downsampler state, touched only by the callback.
    double phase = 0.0;        // Position in input samples.
    double step = 3.0;         // Input samples per output sample.
    int16_t previous = 0;      // Last input sample, for interpolation.
    Frame current{};           // Frame being filled.
    int filled = 0;            // Samples in `current` so far.

    sockaddr_storage address{};
    socklen_t addressLen = 0;
    int socketFd = -1;
    uint32_t sequence = 0;

    // Reported back to Kotlin so the PC can estimate capture delay.
    int sampleRate = 0;
    int burstFrames = 0;
    int bufferFrames = 0;
    bool exclusive = false;
    bool mmap = false;

    // Health counters Kotlin watches. Some devices open an AAudio
    // stream, report success, and then never call the data callback
    // (seen on the target Infinix after the AAudio switch). Without
    // these, that failure is silent: STREAMING is reported and no
    // frame ever leaves the phone. Kotlin polls framesSent and
    // falls back to AudioRecord when it does not move.
    std::atomic<uint64_t> framesSent{0};
    std::atomic<uint64_t> callbacks{0};
    std::atomic<int> errorCode{0};
};

Capture g;

void pushFrame(const Frame& frame) {
    const uint32_t head = g.head.load(std::memory_order_relaxed);
    const uint32_t tail = g.tail.load(std::memory_order_acquire);
    if (head - tail >= kRingFrames) return;  // Full: drop, never block.
    g.ring[head % kRingFrames] = frame;
    g.head.store(head + 1, std::memory_order_release);
}

// One output sample from the input stream, linearly interpolated.
// At the usual 48 kHz native rate the step is exactly 3, so this is
// plain decimation with a little smoothing between neighbours. A
// longer FIR filter would sound marginally cleaner but delays the
// signal by its group delay, which is the thing we are removing.
void emitSample(int16_t sample) {
    if (g.filled == 0) {
        // Stamp the frame when its first sample arrives, so the PC
        // can reason about age instead of completion time.
        g.current.capturedUs = nowUs();
    }
    g.current.samples[g.filled++] = sample;
    if (g.filled == kFrameSamples) {
        pushFrame(g.current);
        g.filled = 0;
    }
}

aaudio_data_callback_result_t onAudio(
    AAudioStream*, void*, void* audioData, int32_t numFrames) {
    g.callbacks.fetch_add(1, std::memory_order_relaxed);
    const auto* input = static_cast<const int16_t*>(audioData);
    for (int32_t i = 0; i < numFrames; ++i) {
        // Walk the phase accumulator across this burst. Each time it
        // crosses an integer boundary we owe the output one sample,
        // interpolated between the previous and current input.
        g.phase += 1.0;
        while (g.phase >= g.step) {
            g.phase -= g.step;
            const double fraction = g.phase / g.step;
            const double value =
                g.previous + (input[i] - g.previous) * (1.0 - fraction);
            emitSample(static_cast<int16_t>(value));
        }
        g.previous = input[i];
    }
    return AAUDIO_CALLBACK_RESULT_CONTINUE;
}

void onError(AAudioStream*, void*, aaudio_result_t error) {
    // Exclusive streams get disconnected when another app takes the
    // mic. Record why and stop; Kotlin's watchdog sees framesSent
    // freeze and switches to AudioRecord instead of going silent.
    g.errorCode.store(int(error));
    g.running.store(false);
}

void putU32(uint8_t* out, uint32_t value) {
    out[0] = uint8_t(value >> 24);
    out[1] = uint8_t(value >> 16);
    out[2] = uint8_t(value >> 8);
    out[3] = uint8_t(value);
}

void putU64(uint8_t* out, uint64_t value) {
    putU32(out, uint32_t(value >> 32));
    putU32(out + 4, uint32_t(value));
}

// Builds one datagram in a caller-owned buffer. Same layout the
// Kotlin path writes; the PC cannot tell the two engines apart.
void buildDatagram(uint8_t* out, const Frame& frame, uint32_t sequence) {
    std::memcpy(out, "SOT1", 4);
    out[4] = 1;  // Protocol version.
    out[5] = 1;  // Audio.
    putU32(out + 6, sequence);
    putU64(out + 10, uint64_t(frame.capturedUs));
    out[18] = uint8_t((kFrameSamples * 2) >> 8);
    out[19] = uint8_t(kFrameSamples * 2);
    // PCM goes on the wire little-endian, matching the WAV the PC
    // writes and what the speech engine will consume.
    for (int i = 0; i < kFrameSamples; ++i) {
        const uint16_t sample = uint16_t(frame.samples[i]);
        out[kHeaderBytes + i * 2] = uint8_t(sample);
        out[kHeaderBytes + i * 2 + 1] = uint8_t(sample >> 8);
    }
}

void sendLoop() {
    uint8_t datagram[kDatagramBytes];
    while (g.running.load(std::memory_order_relaxed)) {
        const uint32_t tail = g.tail.load(std::memory_order_relaxed);
        const uint32_t head = g.head.load(std::memory_order_acquire);
        if (tail == head) {
            // Nothing to send. Sleep briefly instead of spinning a
            // core for the whole dictation; 1 ms is well inside the
            // 10 ms frame cadence.
            usleep(1000);
            continue;
        }
        const Frame frame = g.ring[tail % kRingFrames];
        g.tail.store(tail + 1, std::memory_order_release);
        buildDatagram(datagram, frame, g.sequence++);
        // Twice, back to back: one lost datagram stays invisible and
        // the PC dedupes by sequence. Costs nothing on a LAN.
        sendto(g.socketFd, datagram, kDatagramBytes, 0,
               reinterpret_cast<sockaddr*>(&g.address), g.addressLen);
        sendto(g.socketFd, datagram, kDatagramBytes, 0,
               reinterpret_cast<sockaddr*>(&g.address), g.addressLen);
        g.framesSent.fetch_add(1, std::memory_order_relaxed);
    }
}

// Parses an IPv4 or IPv6 literal from Kotlin. Link-local IPv6 may
// carry a zone ("fe80::1%wlan0"); the scope id is what sendto needs.
bool parseAddress(const char* host, int port) {
    std::string text(host);
    std::string zone;
    if (const size_t split = text.find('%'); split != std::string::npos) {
        zone = text.substr(split + 1);
        text = text.substr(0, split);
    }
    auto* v4 = reinterpret_cast<sockaddr_in*>(&g.address);
    if (inet_pton(AF_INET, text.c_str(), &v4->sin_addr) == 1) {
        v4->sin_family = AF_INET;
        v4->sin_port = htons(uint16_t(port));
        g.addressLen = sizeof(sockaddr_in);
        return true;
    }
    auto* v6 = reinterpret_cast<sockaddr_in6*>(&g.address);
    if (inet_pton(AF_INET6, text.c_str(), &v6->sin6_addr) == 1) {
        v6->sin6_family = AF_INET6;
        v6->sin6_port = htons(uint16_t(port));
        if (!zone.empty()) {
            v6->sin6_scope_id = if_nametoindex(zone.c_str());
        }
        g.addressLen = sizeof(sockaddr_in6);
        return true;
    }
    return false;
}

void closeStream() {
    if (g.stream != nullptr) {
        AAudioStream_requestStop(g.stream);
        AAudioStream_close(g.stream);
        g.stream = nullptr;
    }
}

// Opens the stream with the requested sharing mode. Returns false so
// the caller can retry shared, then fall back to AudioRecord.
bool openStream(aaudio_sharing_mode_t sharing, aaudio_input_preset_t preset) {
    AAudioStreamBuilder* builder = nullptr;
    if (AAudio_createStreamBuilder(&builder) != AAUDIO_OK) return false;
    AAudioStreamBuilder_setDirection(builder, AAUDIO_DIRECTION_INPUT);
    AAudioStreamBuilder_setPerformanceMode(
        builder, AAUDIO_PERFORMANCE_MODE_LOW_LATENCY);
    AAudioStreamBuilder_setSharingMode(builder, sharing);
    AAudioStreamBuilder_setFormat(builder, AAUDIO_FORMAT_PCM_I16);
    AAudioStreamBuilder_setChannelCount(builder, 1);
    // No sample rate on purpose: the device opens at its native rate
    // (usually 48 kHz) and stays on the fast path. Forcing 16 kHz
    // here makes the framework resample on a much slower path, which
    // is exactly the delay this module exists to remove. We do the
    // downsampling ourselves in the callback instead.
    AAudioStreamBuilder_setInputPreset(builder, preset);
    // Capacity is not latency for input: the framework keeps the
    // buffer as empty as it can. But a legacy-path stream only gets
    // the FAST track when capacity is at least 4096 frames, so ask
    // for exactly that instead of accepting a larger default.
    AAudioStreamBuilder_setBufferCapacityInFrames(builder, 4096);
    // Small, frequent callbacks: 240 frames is 5 ms at 48 kHz, so
    // samples reach us in thin slices instead of one deep lump.
    AAudioStreamBuilder_setFramesPerDataCallback(builder, 240);
    AAudioStreamBuilder_setDataCallback(builder, onAudio, nullptr);
    AAudioStreamBuilder_setErrorCallback(builder, onError, nullptr);
    const aaudio_result_t result =
        AAudioStreamBuilder_openStream(builder, &g.stream);
    AAudioStreamBuilder_delete(builder);
    if (result != AAUDIO_OK || g.stream == nullptr) {
        // Log why, so a refused exclusive stream is a fact in
        // logcat instead of a mystery on the PC screen.
        __android_log_print(ANDROID_LOG_WARN, "SoutMic",
                            "aaudio open failed sharing=%d preset=%d result=%d",
                            int(sharing), int(preset), int(result));
        g.stream = nullptr;
        return false;
    }
    __android_log_print(
        ANDROID_LOG_INFO, "SoutMic",
        "aaudio open sharing=%d preset=%d rate=%d burst=%d buffer=%d",
        int(sharing), int(preset), AAudioStream_getSampleRate(g.stream),
        AAudioStream_getFramesPerBurst(g.stream),
        AAudioStream_getBufferSizeInFrames(g.stream));
    // The callback assumes mono PCM16. A device that grants
    // something else would produce garbage frames, so refuse it
    // and let Kotlin fall back instead of streaming noise.
    if (AAudioStream_getChannelCount(g.stream) != 1 ||
        AAudioStream_getFormat(g.stream) != AAUDIO_FORMAT_PCM_I16) {
        closeStream();
        return false;
    }
    g.sampleRate = AAudioStream_getSampleRate(g.stream);
    g.burstFrames = AAudioStream_getFramesPerBurst(g.stream);
    g.exclusive =
        AAudioStream_getSharingMode(g.stream) == AAUDIO_SHARING_MODE_EXCLUSIVE;
    // AAudio has no public "is MMAP" query. Exclusive sharing with
    // the low-latency performance mode granted is the MMAP path in
    // practice, so report that combination and nothing stronger.
    g.mmap = g.exclusive &&
             AAudioStream_getPerformanceMode(g.stream) ==
                 AAUDIO_PERFORMANCE_MODE_LOW_LATENCY;
    // Ask for a two-burst buffer and keep whatever is granted.
    // Note: setBufferSizeInFrames is documented as output-only and
    // input streams ignore it, which is why the granted size can
    // stay at the 4096-frame capacity. That number is headroom,
    // not delay: input is drained as fast as callbacks run, so
    // real capture delay tracks the burst, not the capacity.
    g.bufferFrames = AAudioStream_getBufferSizeInFrames(g.stream);
    g.step = double(g.sampleRate) / kOutRate;
    return g.sampleRate >= kOutRate;
}

void stopCapture() {
    g.running.store(false);
    closeStream();
    if (g.sender.joinable()) g.sender.join();
    if (g.socketFd >= 0) {
        close(g.socketFd);
        g.socketFd = -1;
    }
}

}  // namespace

extern "C" {

// Starts capture toward host:port. Returns a short info string for
// the control channel, or null so Kotlin falls back to AudioRecord.
JNIEXPORT jstring JNICALL
Java_com_sout_app_NativeCapture_nativeStart(
    JNIEnv* env, jobject, jstring host, jint port) {
    stopCapture();
    const char* hostText = env->GetStringUTFChars(host, nullptr);
    const bool parsed = hostText != nullptr && parseAddress(hostText, port);
    if (hostText != nullptr) env->ReleaseStringUTFChars(host, hostText);
    if (!parsed) return nullptr;

    g.socketFd = socket(g.address.ss_family, SOCK_DGRAM, 0);
    if (g.socketFd < 0) return nullptr;

    // Exclusive first for the MMAP path. VoicePerformance is the
    // preset built for low-latency capture; some devices only grant
    // exclusive/MMAP with it, others refuse it, so try it first and
    // walk down to VoiceRecognition, then shared as last AAudio
    // choice before Kotlin falls back to AudioRecord.
    if (!openStream(AAUDIO_SHARING_MODE_EXCLUSIVE,
                    AAUDIO_INPUT_PRESET_VOICE_PERFORMANCE) &&
        !openStream(AAUDIO_SHARING_MODE_EXCLUSIVE,
                    AAUDIO_INPUT_PRESET_VOICE_RECOGNITION) &&
        !openStream(AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_INPUT_PRESET_VOICE_PERFORMANCE) &&
        !openStream(AAUDIO_SHARING_MODE_SHARED,
                    AAUDIO_INPUT_PRESET_VOICE_RECOGNITION)) {
        stopCapture();
        return nullptr;
    }
    g.head.store(0);
    g.tail.store(0);
    g.framesSent.store(0);
    g.callbacks.store(0);
    g.errorCode.store(0);
    g.sequence = 0;
    g.phase = 0.0;
    g.filled = 0;
    g.running.store(true);
    g.sender = std::thread(sendLoop);
    if (AAudioStream_requestStart(g.stream) != AAUDIO_OK) {
        stopCapture();
        return nullptr;
    }
    char info[128];
    std::snprintf(info, sizeof(info), "aaudio\t%d\t%d\t%d\t%s\t%s",
                  g.sampleRate, g.burstFrames, g.bufferFrames,
                  g.exclusive ? "exclusive" : "shared",
                  g.mmap ? "mmap" : "legacy");
    return env->NewStringUTF(info);
}

JNIEXPORT void JNICALL
Java_com_sout_app_NativeCapture_nativeStop(JNIEnv*, jobject) {
    stopCapture();
}

// Frames actually sent. Kotlin compares successive reads to prove
// the stream is alive; a frozen counter means fallback time.
JNIEXPORT jlong JNICALL
Java_com_sout_app_NativeCapture_nativeFramesSent(JNIEnv*, jobject) {
    return jlong(g.framesSent.load(std::memory_order_relaxed));
}

JNIEXPORT jint JNICALL
Java_com_sout_app_NativeCapture_nativeError(JNIEnv*, jobject) {
    return jint(g.errorCode.load());
}

}  // extern "C"
