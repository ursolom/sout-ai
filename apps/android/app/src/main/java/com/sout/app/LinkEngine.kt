package com.sout.app

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.PowerManager
import java.io.BufferedReader
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketTimeoutException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * The phone-to-PC link, owned by the foreground service, not the
 * screen. Advertising, approval and streaming must survive the
 * activity going away and the screen locking: dictation happens
 * while the owner looks at the PC, not at the phone. The activity
 * is only a window onto this state; closing it changes nothing.
 *
 * Recovery is part of the contract. A finished or dropped session
 * re-advertises with backoff, a wedged half-open client times out
 * instead of blocking the accept loop forever, and an approval
 * request raises a notification (see LinkService) instead of
 * dying silently behind a locked screen.
 */
object LinkEngine {
    enum class Screen { IDLE, ADVERTISING, APPROVAL, CONNECTED, LISTENING, ERROR }

    data class UiState(
        val screen: Screen = Screen.IDLE,
        val heading: String = "اكتب بصوتك",
        val sentence: String =
            "حوّل موبايلك لميكروفون لاسلكي للكمبيوتر، على نفس شبكة الواي فاي ومن غير أي سحابة.",
        val factLabel: String = "",
        val factValue: String = "",
        val code: String = "",
        val pcName: String = "",
        val streamStartedAt: Long = 0L,
        val approvalDeadline: Long = 0L,
    )

    @Volatile
    var state: UiState = UiState()
        private set

    // The activity renders state; the service renders the
    // notification. Both listen, neither owns the link.
    private val listeners =
        java.util.concurrent.CopyOnWriteArraySet<(UiState) -> Unit>()

    fun addListener(listener: (UiState) -> Unit) {
        listeners += listener
        listener(state)
    }

    fun removeListener(listener: (UiState) -> Unit) {
        listeners -= listener
    }

    @Volatile
    var approvalListener: ((UiState) -> Unit)? = null

    private val executor = Executors.newSingleThreadExecutor { task ->
        Thread(task, "sout-link").apply { isDaemon = true }
    }
    @Volatile private var alive = false
    @Volatile private var server: ServerSocket? = null
    @Volatile private var clientSocket: Socket? = null
    private var streamer: MicStreamer? = null
    private var nsdManager: NsdManager? = null
    private var registration: NsdManager.RegistrationListener? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var appContext: Context? = null

    // Approval decision plumbing: the network thread waits on the
    // latch, the screen or the notification counts it down.
    @Volatile private var approvalLatch: CountDownLatch? = null
    @Volatile private var approvalDecision = false

    val running: Boolean get() = alive

    private fun publish(next: UiState) {
        state = next
        listeners.forEach { it(next) }
    }

    private fun show(
        screen: Screen,
        heading: String,
        sentence: String,
        factLabel: String = "",
        factValue: String = "",
        code: String = "",
        pcName: String = "",
        streamStartedAt: Long = 0L,
        approvalDeadline: Long = 0L,
    ) = publish(
        UiState(
            screen, heading, sentence, factLabel, factValue,
            code, pcName, streamStartedAt, approvalDeadline,
        ),
    )

    /**
     * Starts advertising and accepting. Called by the foreground
     * service while the owner is looking at the app, which is
     * what Android 11 requires for microphone access to keep
     * working after the screen locks.
     */
    fun start(context: Context) {
        if (alive) return
        appContext = context.applicationContext
        alive = true
        acquireLocks(context.applicationContext)
        executor.execute {
            var backoffMs = 1_000L
            while (alive) {
                try {
                    val socket = ServerSocket(0)
                    server = socket
                    advertise(socket.localPort)
                    showAdvertising()
                    backoffMs = 1_000L
                    while (alive && server != null) {
                        runCatching { handleClient(socket.accept()) }
                        // A finished or dropped session must not
                        // make the phone vanish: re-register the
                        // same service before the next PC, with a
                        // pause so a flapping network cannot spin
                        // this loop and eat the battery.
                        if (alive && server != null) {
                            Thread.sleep(300)
                            readvertise(socket.localPort)
                        }
                    }
                } catch (error: Exception) {
                    if (!alive) break
                    // Server socket died (Wi-Fi reset, system
                    // reclaim): rebuild it after a growing pause
                    // instead of staying advertised-but-dead.
                    runCatching { server?.close() }
                    server = null
                    Thread.sleep(backoffMs)
                    backoffMs = (backoffMs * 2).coerceAtMost(30_000L)
                }
            }
        }
    }

    /** Stops everything and releases every lock. Idempotent. */
    fun stop() {
        alive = false
        approvalLatch?.countDown()
        streamer?.stop()
        streamer = null
        runCatching { clientSocket?.close() }
        clientSocket = null
        runCatching { server?.close() }
        server = null
        nsdManager?.let { manager ->
            registration?.let { runCatching { manager.unregisterService(it) } }
        }
        registration = null
        multicastLock?.takeIf { it.isHeld }?.release()
        wifiLock?.takeIf { it.isHeld }?.release()
        wakeLock?.takeIf { it.isHeld }?.release()
        show(
            Screen.IDLE, "اكتب بصوتك",
            "الإعلان واقف. ابدأ الإعلان عشان الكمبيوتر يشوف الموبايل.",
        )
    }

    fun approve() {
        approvalDecision = true
        approvalLatch?.countDown()
    }

    fun reject() {
        approvalDecision = false
        approvalLatch?.countDown()
    }

    /** Ends the PC session; advertising resumes on its own. */
    fun disconnect() {
        runCatching { clientSocket?.close() }
    }

    /** Closes the mic locally; the PC stays connected. */
    fun stopMic() {
        streamer?.stop()
        streamer = null
        show(
            Screen.CONNECTED, "الميكروفون مقفول",
            "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر لما تكون جاهز.",
            factLabel = "الكمبيوتر المتصل",
            factValue = state.pcName,
            pcName = state.pcName,
        )
    }

    // Locks sized to the job: multicast so mDNS is heard, low
    // latency Wi-Fi while dictating, and a partial wake lock so
    // the CPU keeps the link alive with the screen off. All are
    // released in stop(); none outlives the service.
    private fun acquireLocks(context: Context) {
        val wifi = context.getSystemService(Context.WIFI_SERVICE) as WifiManager
        multicastLock = wifi.createMulticastLock("sout-mdns").apply {
            setReferenceCounted(false)
            acquire()
        }
        val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        } else {
            @Suppress("DEPRECATION") WifiManager.WIFI_MODE_FULL_HIGH_PERF
        }
        wifiLock = wifi.createWifiLock(mode, "sout-audio").apply {
            setReferenceCounted(false)
            acquire()
        }
        val power = context.getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = power.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK, "sout:link",
        ).apply {
            setReferenceCounted(false)
            acquire()
        }
    }

    private fun deviceName(): String = Build.MODEL ?: "Android phone"

    private fun showAdvertising() {
        show(
            Screen.ADVERTISING, "الموبايل ظاهر للكمبيوتر",
            "افتح صوت على الكمبيوتر واختر موبايلك من القائمة عشان نبدأ. تقدر تقفل الشاشة، الإعلان والبث هيكملوا.",
            factLabel = "ظاهر على الشبكة باسم",
            factValue = deviceName(),
        )
    }

    private fun readvertise(port: Int) {
        val manager = nsdManager ?: return
        registration?.let { runCatching { manager.unregisterService(it) } }
        registration = null
        advertise(port)
        if (alive) showAdvertising()
    }

    private fun advertise(port: Int) {
        val context = appContext ?: return
        val info = NsdServiceInfo().apply {
            serviceName = deviceName()
            serviceType = Protocol.SERVICE_TYPE
            setPort(port)
        }
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {}
            override fun onRegistrationFailed(info: NsdServiceInfo, error: Int) {
                if (!alive) return
                // Registration collisions after a re-advertise are
                // transient; retry with a pause instead of
                // declaring an error the owner must fix by hand.
                executor.execute {
                    Thread.sleep(2_000)
                    if (alive && server != null) advertise(port)
                }
            }
            override fun onServiceUnregistered(info: NsdServiceInfo) {}
            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) {}
        }
        registration = listener
        nsdManager = context.getSystemService(Context.NSD_SERVICE) as NsdManager
        nsdManager?.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
    }

    private fun handleClient(client: Socket) {
        clientSocket = client
        // A client that connects but never says Hello must not
        // wedge the accept loop: that half-open state is how a
        // pairing request used to vanish without a trace. Ten
        // seconds to speak, then the next PC gets its turn.
        client.soTimeout = 10_000
        client.keepAlive = true
        val reader = BufferedReader(InputStreamReader(client.getInputStream()))
        val writer = OutputStreamWriter(client.getOutputStream())
        fun reply(line: String) {
            writer.write(line + "\n")
            writer.flush()
        }
        var approved = false
        var pcName = ""
        try {
            while (alive) {
                val line = try {
                    reader.readLine()
                } catch (timeout: SocketTimeoutException) {
                    break
                } ?: break
                when (val message = Control.parse(line)) {
                    is Control.Hello -> {
                        pcName = message.pcName
                        // Acknowledge before asking: the desktop
                        // may only say "the request arrived" once
                        // this line lands, and the code is about
                        // to be on screen and in the notification.
                        reply("HELLO_ACK\t2")
                        approved = askAllow(message)
                        reply(if (approved) "ACCEPT" else "REJECT")
                        if (!approved) break
                        // Approved sessions idle between dictations,
                        // but not forever: the desktop pings every
                        // 5 s, so 20 s of silence means the PC is
                        // gone and this socket is half-open. Ending
                        // it here is what lets the accept loop take
                        // the next connection instead of wedging
                        // until a force-stop.
                        client.soTimeout = 20_000
                        show(
                            Screen.CONNECTED, "متصل بالكمبيوتر",
                            "الميكروفون مقفول لحد ما الإملاء يبدأ من الكمبيوتر.",
                            factLabel = "الكمبيوتر المتصل",
                            factValue = pcName,
                            pcName = pcName,
                        )
                    }
                    is Control.Start -> if (approved) {
                        streamer?.stop()
                        val mic = MicStreamer(
                            client.inetAddress, message.udpPort,
                        ) { note ->
                            publish(state.copy(sentence = engineNote(note)))
                        }
                        streamer = mic
                        val info = mic.start()
                        reply("STREAMING\t$info")
                        show(
                            Screen.LISTENING, "جارٍ الاستماع",
                            "تحدث بوضوح (${engineName(info)}). صوتك بيتبعت للكمبيوتر دلوقتي، حتى لو قفلت الشاشة.",
                            factLabel = "مدة البث",
                            factValue = "00:00",
                            pcName = pcName,
                            streamStartedAt = System.currentTimeMillis(),
                        )
                    }
                    Control.Stop -> {
                        streamer?.stop()
                        streamer = null
                        show(
                            Screen.CONNECTED, "الميكروفون مقفول",
                            "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر لما تكون جاهز.",
                            factLabel = "الكمبيوتر المتصل",
                            factValue = pcName,
                            pcName = pcName,
                        )
                    }
                    is Control.Ping -> reply("PONG\t${message.sentAtUs}")
                    null -> Unit
                }
            }
        } finally {
            streamer?.stop()
            streamer = null
            runCatching { client.close() }
            if (clientSocket === client) clientSocket = null
        }
    }

    /**
     * Approval with a deadline matching the desktop's one minute.
     * The request is published to the screen and, through
     * [approvalListener], to a notification with Allow/Reject
     * actions and a full-screen intent, so a locked phone still
     * shows the code instead of swallowing the request.
     */
    private fun askAllow(hello: Control.Hello): Boolean {
        val latch = CountDownLatch(1)
        approvalLatch = latch
        approvalDecision = false
        val deadline = System.currentTimeMillis() + APPROVAL_TIMEOUT_MS
        show(
            Screen.APPROVAL, "تأكيد الاتصال",
            "الكمبيوتر ده بيطلب الاتصال بموبايلك. قارن رمز التأكيد باللي ظاهر على شاشته، ووافق بس لو متطابق.",
            factLabel = "اسم الكمبيوتر",
            factValue = hello.pcName,
            code = formatCode(hello.code),
            pcName = hello.pcName,
            approvalDeadline = deadline,
        )
        approvalListener?.invoke(state)
        latch.await(APPROVAL_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        approvalLatch = null
        return approvalDecision
    }

    private fun formatCode(code: String): String =
        if (code.length == 6) "${code.substring(0, 3)} ${code.substring(3)}"
        else code

    private fun engineName(info: String): String =
        if (info.startsWith("aaudio")) "وضع السرعة القصوى" else "الوضع الاحتياطي"

    private fun engineNote(note: String): String = when {
        note.contains("stalled") ->
            "محرك السرعة القصوى وقف، واتنقلنا للوضع الاحتياطي. كمل كلام عادي."
        note.contains("no audio") || note.contains("did not open") ->
            "محرك السرعة القصوى ما اشتغلش، فشغالين بالوضع الاحتياطي."
        note.contains("permission") ->
            "الميكروفون ما بدأش. تأكد إن إذن الميكروفون مفعّل لصوت."
        note.contains("stopped delivering") ->
            "الميكروفون وقف عن إرسال الصوت. أوقف من الكمبيوتر وحاول من جديد."
        else -> note
    }

    private const val APPROVAL_TIMEOUT_MS = 60_000L
}
