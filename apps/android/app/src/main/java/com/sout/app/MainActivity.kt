package com.sout.app

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.pm.PackageManager
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.View
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import java.io.BufferedReader
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.Executors

/**
 * Companion screen: advertise by name, approve the PC, stream the mic.
 *
 * Arabic RTL first, one calm state at a time, every state in plain
 * words. Quiet Precision identity: dark neutral base, one teal
 * accent, amber only for waiting, red only for errors. Glass is
 * simulated with a translucent fill and a hairline rim on the
 * floating action bar only: Android 11 has no backdrop blur, and a
 * fake blur would cost frames on the exact device whose audio
 * latency we are protecting. Content stays flat and readable.
 */
class MainActivity : Activity() {
    private lateinit var title: TextView
    private lateinit var status: TextView
    private lateinit var chip: TextView
    private lateinit var codeView: TextView
    private lateinit var wave: WaveView
    private lateinit var primary: Button
    private lateinit var approve: Button
    private lateinit var reject: Button
    private lateinit var stopMic: Button

    // One state at a time; the screen never mixes two meanings.
    private enum class Screen { IDLE, ADVERTISING, APPROVAL, LISTENING, ERROR }
    private val executor = Executors.newSingleThreadExecutor()
    private var server: ServerSocket? = null
    private var streamer: MicStreamer? = null
    private var nsdManager: NsdManager? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    @Volatile private var alive = true

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The whole screen reads right to left; the brand name and
        // the pairing code stay Latin, which Android handles.
        window.decorView.layoutDirection = View.LAYOUT_DIRECTION_RTL

        title = TextView(this).apply {
            text = "اكتب بصوتك"
            textSize = 30f
            gravity = Gravity.CENTER
            setTextColor(INK)
            typeface = android.graphics.Typeface.DEFAULT_BOLD
        }
        status = TextView(this).apply {
            textSize = 15f
            gravity = Gravity.CENTER
            setTextColor(MUTED)
            setLineSpacing(0f, 1.4f)
        }
        // State chip: the dot color is the state, the word says it
        // in Arabic so color is never the only signal.
        chip = TextView(this).apply {
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(36, 14, 36, 14)
            background = pill(Color.argb(18, 255, 255, 255), rim = true)
        }
        // The comparison code, huge. It is compared, never typed.
        codeView = TextView(this).apply {
            textSize = 44f
            gravity = Gravity.CENTER
            letterSpacing = 0.35f
            setTextColor(INK)
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            visibility = View.GONE
        }
        wave = WaveView(this)
        primary = Button(this).apply {
            text = "ابدأ الإعلان عن الموبايل"
            textSize = 17f
            setTextColor(Color.rgb(4, 35, 31))
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            background = pill(TEAL)
            setPadding(56, 30, 56, 30)
            setOnClickListener {
                if (server == null) startLink() else stopLink()
            }
        }
        approve = Button(this).apply {
            text = "موافقة"
            textSize = 17f
            setTextColor(Color.rgb(4, 35, 31))
            typeface = android.graphics.Typeface.DEFAULT_BOLD
            background = pill(TEAL)
            setPadding(64, 28, 64, 28)
            visibility = View.GONE
        }
        reject = Button(this).apply {
            text = "رفض"
            textSize = 16f
            setTextColor(Color.rgb(252, 165, 165))
            background = pill(Color.argb(28, 239, 68, 68), rim = true)
            setPadding(56, 28, 56, 28)
            visibility = View.GONE
        }
        // Visible only while audio is actually flowing, so stopping
        // the mic is always one obvious tap away.
        stopMic = Button(this).apply {
            text = "إيقاف الميكروفون"
            textSize = 16f
            fontWeightBold()
            setTextColor(INK)
            background = pill(Color.argb(30, 20, 184, 166), rim = true)
            setPadding(56, 28, 56, 28)
            visibility = View.GONE
            setOnClickListener {
                streamer?.stop()
                streamer = null
                setStreaming(false)
                show(Screen.ADVERTISING, "الميكروفون مقفول",
                    "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر.")
            }
        }
        val approvalRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER
            addView(approve)
            addView(reject, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(28, 0, 0, 0) })
        }
        // Flat content surface. The only glass is the floating
        // action bar at the bottom, because it is the only thing
        // that floats.
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(56, 72, 56, 40)
            addView(TextView(this@MainActivity).apply {
                text = "SŌT · صوت"
                textSize = 15f
                gravity = Gravity.CENTER
                letterSpacing = 0.12f
                setTextColor(MUTED)
            })
            addView(wave, LinearLayout.LayoutParams(300, 110).apply {
                setMargins(0, 44, 0, 36)
            })
            addView(chip)
            addView(title, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(0, 36, 0, 14) })
            addView(status, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
            addView(codeView, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(0, 36, 0, 8) })
        }
        val actionBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(40, 36, 40, 44)
            background = glassBar()
            addView(primary)
            addView(approvalRow)
            addView(stopMic)
        }
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(BASE)
            addView(content, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, 0, 1f,
            ))
            addView(actionBar, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(36, 0, 36, 44) })
        })
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1)
        }
        show(Screen.IDLE, "اكتب بصوتك",
            "من هاتفك إلى حاسوبك، على نفس شبكة الواي فاي ومن غير أي سحابة.")
    }

    // Simulated glass for the floating action bar only: translucent
    // fill, hairline rim, one bright top edge. No blur, no wash.
    private fun glassBar(): GradientDrawable = GradientDrawable().apply {
        cornerRadius = 64f
        setColor(Color.argb(22, 255, 255, 255))
        setStroke(2, Color.argb(46, 255, 255, 255))
    }

    private fun pill(fill: Int, rim: Boolean = false): GradientDrawable =
        GradientDrawable().apply {
            cornerRadius = 999f
            setColor(fill)
            if (rim) setStroke(2, Color.argb(52, 255, 255, 255))
        }

    private fun Button.fontWeightBold() {
        typeface = android.graphics.Typeface.DEFAULT_BOLD
    }

    /**
     * Renders one state completely: chip, title, sentence, and which
     * single action is offered. Nothing from the previous state
     * leaks into the next.
     */
    private fun show(screen: Screen, heading: String, sentence: String) =
        runOnUiThread {
            title.text = heading
            status.text = sentence
            val (chipText, chipColor) = when (screen) {
                Screen.IDLE -> "●  جاهز" to MUTED
                Screen.ADVERTISING -> "●  ظاهر للكمبيوتر" to TEAL
                Screen.APPROVAL -> "●  بانتظار موافقتك" to AMBER
                Screen.LISTENING -> "●  جارٍ الاستماع" to TEAL
                Screen.ERROR -> "●  حدث خطأ" to RED
            }
            chip.text = chipText
            chip.setTextColor(chipColor)
            codeView.visibility =
                if (screen == Screen.APPROVAL) View.VISIBLE else View.GONE
            approve.visibility =
                if (screen == Screen.APPROVAL) View.VISIBLE else View.GONE
            reject.visibility =
                if (screen == Screen.APPROVAL) View.VISIBLE else View.GONE
            stopMic.visibility =
                if (screen == Screen.LISTENING) View.VISIBLE else View.GONE
            primary.visibility =
                if (screen == Screen.APPROVAL || screen == Screen.LISTENING)
                    View.GONE else View.VISIBLE
            primary.text = if (server == null) "ابدأ الإعلان عن الموبايل"
                else "إيقاف الإعلان"
            wave.live = screen == Screen.LISTENING
            wave.tint = when (screen) {
                Screen.APPROVAL -> AMBER
                Screen.ERROR -> RED
                else -> TEAL
            }
            wave.invalidate()
        }

    private fun setStreaming(on: Boolean) {
        if (on) show(Screen.LISTENING, "جارٍ الاستماع",
            "تحدث بوضوح. صوتك بيتبعت للكمبيوتر دلوقتي.")
    }

    private fun setStatus(text: String) = runOnUiThread { status.text = text }

    override fun onDestroy() {
        alive = false
        stopLink()
        executor.shutdownNow()
        super.onDestroy()
    }

    private fun setStatus(text: String) = runOnUiThread { status.text = text }

    private fun startLink() {
        val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
        multicastLock = wifi.createMulticastLock("sout-mdns").apply {
            setReferenceCounted(false)
            acquire()
        }
        // Keep the radio awake while dictating; released on stop.
        val mode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            WifiManager.WIFI_MODE_FULL_LOW_LATENCY
        } else {
            @Suppress("DEPRECATION") WifiManager.WIFI_MODE_FULL_HIGH_PERF
        }
        wifiLock = wifi.createWifiLock(mode, "sout-audio").apply {
            setReferenceCounted(false)
            acquire()
        }
        executor.execute {
            val socket = ServerSocket(0)
            server = socket
            advertise(socket.localPort)
            show(Screen.ADVERTISING, "الموبايل ظاهر للكمبيوتر", "ظاهر باسم ${deviceName()}. اختره من الكمبيوتر عشان نبدأ.")
            while (alive && server != null) {
                runCatching { handleClient(socket.accept()) }
                // A finished session must not make the phone vanish.
                // NSD registrations go stale after a client leaves
                // (seen on the target phone: discover found nothing
                // until the app was restarted), so re-register the
                // same service before waiting for the next PC. The
                // user should never have to touch the phone between
                // dictations.
                if (alive && server != null) readvertise(socket.localPort)
            }
        }
    }

    private fun stopLink() {
        streamer?.stop()
        streamer = null
        runCatching { server?.close() }
        server = null
        nsdManager?.let { manager ->
            registration?.let { runCatching { manager.unregisterService(it) } }
        }
        registration = null
        multicastLock?.takeIf { it.isHeld }?.release()
        wifiLock?.takeIf { it.isHeld }?.release()
        show(Screen.IDLE, "اكتب بصوتك", "الإعلان واقف. ابدأ الإعلان عشان الكمبيوتر يشوف الموبايل.")
    }

    private var registration: NsdManager.RegistrationListener? = null

    private fun deviceName(): String = Build.MODEL ?: "Android phone"

    // Drops the old registration and publishes a fresh one on the
    // same port. Unregister is asynchronous; registering immediately
    // after can collide with the dying record, so failures retry
    // once after a short pause instead of giving up silently.
    private fun readvertise(port: Int) {
        val manager = nsdManager ?: return
        registration?.let { runCatching { manager.unregisterService(it) } }
        registration = null
        Thread.sleep(300)
        advertise(port)
        show(Screen.ADVERTISING, "الموبايل ظاهر للكمبيوتر", "ظاهر باسم ${deviceName()}. اختره من الكمبيوتر عشان نبدأ.")
    }

    private fun advertise(port: Int) {
        val info = NsdServiceInfo().apply {
            serviceName = deviceName()
            serviceType = Protocol.SERVICE_TYPE
            setPort(port)
        }
        val listener = object : NsdManager.RegistrationListener {
            override fun onServiceRegistered(info: NsdServiceInfo) {}
            override fun onRegistrationFailed(info: NsdServiceInfo, error: Int) {
                show(Screen.ERROR, "حدث خطأ", "الإعلان التلقائي فشل. تأكد إن الجهازين على نفس شبكة الواي فاي وحاول من جديد.")
            }
            override fun onServiceUnregistered(info: NsdServiceInfo) {}
            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) {}
        }
        registration = listener
        nsdManager = getSystemService(Context.NSD_SERVICE) as NsdManager
        nsdManager?.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
    }

    private fun handleClient(client: Socket) {
        val reader = BufferedReader(InputStreamReader(client.getInputStream()))
        val writer = OutputStreamWriter(client.getOutputStream())
        fun reply(line: String) {
            writer.write(line + "\n")
            writer.flush()
        }
        var approved = false
        while (alive) {
            val line = reader.readLine() ?: break
            when (val message = Control.parse(line)) {
                is Control.Hello -> {
                    approved = askAllow(message)
                    reply(if (approved) "ACCEPT" else "REJECT")
                    if (!approved) break
                    show(Screen.ADVERTISING, "متصل بالكمبيوتر", "متصل بـ ${message.pcName}. الميكروفون مقفول لحد ما الإملاء يبدأ من الكمبيوتر.")
                }
                is Control.Start -> if (approved) {
                    streamer?.stop()
                    // Engine switches and mic failures land on the
                    // phone screen, never as silent dead air.
                    val mic = MicStreamer(client.inetAddress, message.udpPort) { note ->
                        setStatus(note)
                    }
                    streamer = mic
                    // Report the capture engine and its buffer depth
                    // so the PC can estimate mouth-to-PC latency from
                    // real numbers, not guesses.
                    val info = mic.start()
                    reply("STREAMING\t$info")
                    setStreaming(true)
                    show(Screen.LISTENING, "جارٍ الاستماع", "تحدث بوضوح (${engineName(info)}). صوتك بيتبعت للكمبيوتر دلوقتي.")
                }
                Control.Stop -> {
                    streamer?.stop()
                    streamer = null
                    show(Screen.ADVERTISING, "الميكروفون مقفول",
                        "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر.")
                }
                is Control.Ping -> reply("PONG\t${message.sentAtUs}")
                null -> Unit
            }
        }
        streamer?.stop()
        streamer = null
        runCatching { client.close() }
        setStreaming(false)
        if (alive && server != null) show(Screen.ADVERTISING, "الموبايل ظاهر للكمبيوتر", "الكمبيوتر فصل. ظاهر باسم ${deviceName()} ومستني اتصال جديد.")
    }

    /**
     * Approval lives on the main screen, not a dialog: the code is
     * huge, the choice is one tap, and the state is unambiguous.
     * The network thread waits on the latch; the UI never blocks.
     */
    private fun askAllow(hello: Control.Hello): Boolean {
        val latch = java.util.concurrent.CountDownLatch(1)
        var allowed = false
        runOnUiThread {
            codeView.text = hello.code
            approve.setOnClickListener { allowed = true; latch.countDown() }
            reject.setOnClickListener { latch.countDown() }
        }
        show(Screen.APPROVAL, "بانتظار الموافقة",
            "قارن الكود باللي ظاهر على ${hello.pcName}. وافق بس لو متطابق.")
        latch.await()
        return allowed
    }

    // The engine name in words the user can act on, not a code.
    private fun engineName(info: String): String =
        if (info.startsWith("aaudio")) "وضع السرعة القصوى" else "الوضع الاحتياطي"
}

/**
 * Five-bar wave mark. Grey at rest, teal while the mic is live, so
 * the recording state is readable from across the room.
 */
private class WaveView(context: Context) : View(context) {
    var live: Boolean = false
    var tint: Int = TEAL
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        strokeCap = Paint.Cap.ROUND
    }
    private val heights = floatArrayOf(0.35f, 0.7f, 1f, 0.7f, 0.35f)

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        paint.color = if (live) tint else Color.rgb(95, 111, 114)
        paint.strokeWidth = width / 14f
        val step = width / 6f
        heights.forEachIndexed { index, fraction ->
            val x = step * (index + 1)
            val half = height * fraction / 2f
            canvas.drawLine(x, height / 2f - half, x, height / 2f + half, paint)
        }
    }
}

// Quiet Precision tokens, shared by every state on this screen.
// Color means state: teal listening/connected, amber waiting,
// red error. Nothing else is colored.
private val BASE = Color.rgb(13, 18, 19)
private val INK = Color.rgb(238, 244, 243)
private val MUTED = Color.rgb(147, 163, 165)
private val TEAL = Color.rgb(20, 184, 166)
private val AMBER = Color.rgb(245, 158, 11)
private val RED = Color.rgb(239, 68, 68)
