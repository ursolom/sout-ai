package com.sout.app

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.net.Uri
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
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
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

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
 *
 * Every size below is in dp, converted once through [dp]. Raw
 * pixels made the layout shrink on high-density screens, which is
 * exactly the phone this app is built for.
 */
class MainActivity : Activity() {
    private lateinit var title: TextView
    private lateinit var status: TextView
    private lateinit var chip: TextView
    private lateinit var codeView: TextView
    private lateinit var expiry: TextView
    private lateinit var detailRow: LinearLayout
    private lateinit var detailLabel: TextView
    private lateinit var detailValue: TextView
    private lateinit var steps: LinearLayout
    private lateinit var wave: WaveView
    private lateinit var primary: Button
    private lateinit var approve: Button
    private lateinit var reject: Button
    private lateinit var stopMic: Button

    // One state at a time; the screen never mixes two meanings.
    // CONNECTED is its own state: approved and paired, microphone
    // still off. Folding it into ADVERTISING told the user the
    // phone was merely visible when it was already connected.
    private enum class Screen { IDLE, ADVERTISING, APPROVAL, CONNECTED, LISTENING, ERROR }

    @Volatile private var screen: Screen = Screen.IDLE
    private val executor = Executors.newSingleThreadExecutor()
    private val mainHandler = Handler(Looper.getMainLooper())
    private var server: ServerSocket? = null
    @Volatile private var clientSocket: Socket? = null
    private var streamer: MicStreamer? = null
    private var nsdManager: NsdManager? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    @Volatile private var alive = true

    // What the primary button does on the error screen. Each error
    // carries its own way out instead of one generic retry.
    private var errorRetry: () -> Unit = { startLink() }
    private var streamStartedAt = 0L
    private var approvalDeadline = 0L

    private fun dp(value: Int): Int =
        (value * resources.displayMetrics.density).toInt()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The whole screen reads right to left; the brand name and
        // the pairing code stay Latin, which Android handles.
        window.decorView.layoutDirection = View.LAYOUT_DIRECTION_RTL
        window.statusBarColor = BASE
        window.navigationBarColor = BASE

        title = TextView(this).apply {
            textSize = 28f
            gravity = Gravity.CENTER
            setTextColor(INK)
            typeface = Typeface.DEFAULT_BOLD
            setLineSpacing(0f, 1.3f)
        }
        status = TextView(this).apply {
            textSize = 15f
            gravity = Gravity.CENTER
            setTextColor(MUTED)
            setLineSpacing(0f, 1.5f)
        }
        // State chip: the dot color is the state, the word says it
        // in Arabic so color is never the only signal.
        chip = TextView(this).apply {
            textSize = 13f
            gravity = Gravity.CENTER
            setPadding(dp(16), dp(7), dp(16), dp(7))
            background = pill(Color.argb(18, 255, 255, 255), rim = true)
        }
        // The comparison code, huge and grouped in threes. It is
        // compared across two screens, never typed.
        codeView = TextView(this).apply {
            textSize = 46f
            gravity = Gravity.CENTER
            letterSpacing = 0.18f
            setTextColor(INK)
            typeface = Typeface.DEFAULT_BOLD
            visibility = View.GONE
        }
        expiry = TextView(this).apply {
            textSize = 13f
            gravity = Gravity.CENTER
            setTextColor(AMBER)
            visibility = View.GONE
        }
        // One stable information row: a label and the real value
        // behind it (this phone's name, the PC's name, how long
        // the mic has been live). Never a dashboard, one fact.
        detailLabel = TextView(this).apply {
            textSize = 12f
            setTextColor(FAINT)
        }
        detailValue = TextView(this).apply {
            textSize = 16f
            setTextColor(INK)
            typeface = Typeface.DEFAULT_BOLD
        }
        detailRow = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(20), dp(14), dp(20), dp(14))
            background = surface()
            addView(detailLabel)
            addView(detailValue)
            visibility = View.GONE
        }
        steps = buildSteps()
        wave = WaveView(this)
        primary = actionButton(teal = true).apply {
            setOnClickListener {
                when (screen) {
                    Screen.ERROR -> errorRetry()
                    Screen.ADVERTISING -> stopLink()
                    else -> startLink()
                }
            }
        }
        approve = actionButton(teal = true).apply {
            text = "السماح بالاتصال"
            visibility = View.GONE
        }
        reject = actionButton(teal = false).apply {
            text = "رفض"
            setTextColor(Color.rgb(252, 165, 165))
            background = pill(Color.argb(28, 228, 94, 94), rim = true)
            visibility = View.GONE
        }
        // Visible only while audio is actually flowing, so stopping
        // the mic is always one obvious, full-width tap away.
        stopMic = actionButton(teal = true).apply {
            text = "إيقاف الميكروفون"
            visibility = View.GONE
            setOnClickListener {
                streamer?.stop()
                streamer = null
                // The PC is still connected; only the mic closed.
                // Saying "advertising" here would be a lie about
                // the state, so this lands on CONNECTED.
                show(
                    Screen.CONNECTED, "الميكروفون مقفول",
                    "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر لما تكون جاهز.",
                )
            }
        }
        val content = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(24), dp(28), dp(24), dp(16))
            addView(TextView(this@MainActivity).apply {
                text = "SŌT · صوت"
                textSize = 15f
                gravity = Gravity.CENTER
                letterSpacing = 0.12f
                setTextColor(MUTED)
            })
            addView(wave, LinearLayout.LayoutParams(dp(120), dp(52)).apply {
                setMargins(0, dp(20), 0, dp(18))
            })
            addView(chip)
            addView(title, matchWrap().apply {
                setMargins(0, dp(18), 0, dp(8))
            })
            addView(status, matchWrap())
            addView(codeView, matchWrap().apply {
                setMargins(0, dp(20), 0, dp(4))
            })
            addView(expiry, matchWrap())
            addView(detailRow, matchWrap().apply {
                setMargins(0, dp(20), 0, 0)
            })
            addView(steps, matchWrap().apply {
                setMargins(0, dp(20), 0, 0)
            })
            addView(TextView(this@MainActivity).apply {
                text = "الصوت لا يغادر شبكتك المحلية."
                textSize = 12f
                gravity = Gravity.CENTER
                setTextColor(FAINT)
            }, matchWrap().apply { setMargins(0, dp(20), 0, 0) })
        }
        // Flat content surface. The only glass is the floating
        // action bar at the bottom, because it is the only thing
        // that floats.
        val actionBar = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(16), dp(16), dp(16), dp(16))
            background = glassBar()
            addView(primary, matchWrap())
            addView(approve, matchWrap())
            addView(reject, matchWrap().apply { setMargins(0, dp(10), 0, 0) })
            addView(stopMic, matchWrap())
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
            ).apply { setMargins(dp(16), 0, dp(16), dp(20)) })
        })
        show(
            Screen.IDLE, "اكتب بصوتك",
            "حوّل موبايلك لميكروفون لاسلكي للكمبيوتر، على نفس شبكة الواي فاي ومن غير أي سحابة.",
        )
    }

    private fun matchWrap() = LinearLayout.LayoutParams(
        LinearLayout.LayoutParams.MATCH_PARENT,
        LinearLayout.LayoutParams.WRAP_CONTENT,
    )

    // Full-width, 56dp: the one action on screen is never a small
    // target, and its label never wraps.
    private fun actionButton(teal: Boolean): Button = Button(this).apply {
        textSize = 17f
        typeface = Typeface.DEFAULT_BOLD
        isAllCaps = false
        minHeight = dp(56)
        setPadding(dp(24), dp(14), dp(24), dp(14))
        if (teal) {
            setTextColor(Color.rgb(4, 35, 31))
            background = pill(TEAL)
        } else {
            setTextColor(INK)
            background = pill(Color.argb(30, 255, 255, 255), rim = true)
        }
    }

    // The three steps between this phone and the PC, shown only
    // before advertising starts, in the order the user does them.
    private fun buildSteps(): LinearLayout {
        val rows = listOf(
            "دوس «ابدأ الإعلان عن الموبايل» تحت",
            "افتح صوت على الكمبيوتر واختر موبايلك من القائمة",
            "قارن رمز التأكيد على الشاشتين ووافق من هنا",
        )
        return LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(16), dp(20), dp(16))
            background = surface()
            rows.forEachIndexed { index, text ->
                addView(LinearLayout(this@MainActivity).apply {
                    orientation = LinearLayout.HORIZONTAL
                    gravity = Gravity.CENTER_VERTICAL
                    if (index > 0) setPadding(0, dp(12), 0, 0)
                    addView(TextView(this@MainActivity).apply {
                        this.text = "${index + 1}"
                        textSize = 12f
                        gravity = Gravity.CENTER
                        setTextColor(TEAL)
                        typeface = Typeface.DEFAULT_BOLD
                        background = pill(TEAL_SURFACE, rim = true)
                    }, LinearLayout.LayoutParams(dp(26), dp(26)))
                    addView(TextView(this@MainActivity).apply {
                        this.text = text
                        textSize = 14f
                        setTextColor(INK)
                        setLineSpacing(0f, 1.4f)
                    }, LinearLayout.LayoutParams(
                        0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f,
                    ).apply { marginStart = dp(12) })
                })
            }
        }
    }

    // Simulated glass for the floating action bar only: translucent
    // fill, hairline rim, one bright top edge. No blur, no wash.
    private fun glassBar(): GradientDrawable = GradientDrawable().apply {
        cornerRadius = dp(28).toFloat()
        setColor(Color.argb(22, 255, 255, 255))
        setStroke(dp(1), Color.argb(46, 255, 255, 255))
    }

    private fun surface(): GradientDrawable = GradientDrawable().apply {
        cornerRadius = dp(16).toFloat()
        setColor(SURFACE)
        setStroke(dp(1), BORDER)
    }

    private fun pill(fill: Int, rim: Boolean = false): GradientDrawable =
        GradientDrawable().apply {
            cornerRadius = dp(999).toFloat()
            setColor(fill)
            if (rim) setStroke(dp(1), Color.argb(52, 255, 255, 255))
        }

    /**
     * Renders one state completely: chip, title, sentence, the one
     * fact row, and which single action is offered. Nothing from
     * the previous state leaks into the next.
     */
    private fun show(
        next: Screen,
        heading: String,
        sentence: String,
        factLabel: String = "",
        factValue: String = "",
    ) = runOnUiThread {
        val previous = screen
        screen = next
        title.text = heading
        status.text = sentence
        val (chipText, chipColor) = when (next) {
            Screen.IDLE -> "جاهز" to MUTED
            Screen.ADVERTISING -> "ظاهر للكمبيوتر" to TEAL
            Screen.APPROVAL -> "بانتظار موافقتك" to AMBER
            Screen.CONNECTED -> "متصل بالكمبيوتر" to TEAL
            Screen.LISTENING -> "جارٍ الاستماع" to TEAL
            Screen.ERROR -> "حدث خطأ" to RED
        }
        chip.text = chipText
        chip.setTextColor(chipColor)
        val dot = GradientDrawable().apply {
            shape = GradientDrawable.OVAL
            setColor(chipColor)
            setSize(dp(8), dp(8))
        }
        chip.setCompoundDrawablesRelativeWithIntrinsicBounds(dot, null, null, null)
        chip.compoundDrawablePadding = dp(8)
        // A gentle pulse while something is genuinely pending or
        // live; stillness everywhere else.
        chip.animate().cancel()
        chip.alpha = 1f
        if (next == Screen.APPROVAL || next == Screen.LISTENING) {
            chip.animate().alpha(0.55f).setDuration(700)
                .withEndAction {
                    if (screen == next) {
                        chip.animate().alpha(1f).setDuration(700).start()
                    }
                }.start()
        }

        codeView.visibility =
            if (next == Screen.APPROVAL) View.VISIBLE else View.GONE
        expiry.visibility =
            if (next == Screen.APPROVAL) View.VISIBLE else View.GONE
        approve.visibility =
            if (next == Screen.APPROVAL) View.VISIBLE else View.GONE
        stopMic.visibility =
            if (next == Screen.LISTENING) View.VISIBLE else View.GONE
        steps.visibility =
            if (next == Screen.IDLE) View.VISIBLE else View.GONE
        detailRow.visibility =
            if (factValue.isEmpty()) View.GONE else View.VISIBLE
        detailLabel.text = factLabel
        detailValue.text = factValue

        // The secondary button is Reject while approving and
        // Disconnect while connected; each state wires its own.
        when (next) {
            Screen.APPROVAL -> {
                reject.text = "رفض"
                reject.visibility = View.VISIBLE
            }
            Screen.CONNECTED -> {
                reject.text = "قطع الاتصال"
                reject.setTextColor(INK)
                reject.background = pill(Color.argb(30, 255, 255, 255), rim = true)
                reject.visibility = View.VISIBLE
                reject.setOnClickListener {
                    // Closing the control socket ends the session
                    // on both sides; the accept loop re-advertises.
                    runCatching { clientSocket?.close() }
                }
            }
            else -> reject.visibility = View.GONE
        }
        primary.visibility = when (next) {
            Screen.APPROVAL, Screen.LISTENING, Screen.CONNECTED -> View.GONE
            else -> View.VISIBLE
        }
        primary.text = when (next) {
            Screen.ADVERTISING -> "إيقاف الإعلان"
            Screen.ERROR -> "حاول من جديد"
            else -> "ابدأ الإعلان عن الموبايل"
        }
        wave.live = next == Screen.LISTENING
        wave.tint = when (next) {
            Screen.APPROVAL -> AMBER
            Screen.ERROR -> RED
            else -> TEAL
        }
        wave.invalidate()

        // Timers belong to their state and die with it.
        if (previous == Screen.LISTENING && next != Screen.LISTENING) {
            mainHandler.removeCallbacks(elapsedTick)
        }
        if (previous == Screen.APPROVAL && next != Screen.APPROVAL) {
            mainHandler.removeCallbacks(expiryTick)
        }
        // State changes crossfade instead of snapping; the content
        // is already correct, motion only explains the change.
        if (previous != next) {
            title.alpha = 0f
            status.alpha = 0f
            title.animate().alpha(1f).setDuration(180).start()
            status.animate().alpha(1f).setDuration(180).start()
        }
    }

    // Elapsed streaming clock, one update per second. It proves
    // the mic is live without pretending to be a level meter.
    private val elapsedTick = object : Runnable {
        override fun run() {
            if (screen != Screen.LISTENING) return
            val secs = (System.currentTimeMillis() - streamStartedAt) / 1000
            detailLabel.text = "مدة البث"
            detailValue.text = if (secs >= 3600) {
                "%d:%02d:%02d".format(secs / 3600, (secs % 3600) / 60, secs % 60)
            } else {
                "%02d:%02d".format(secs / 60, secs % 60)
            }
            detailRow.visibility = View.VISIBLE
            mainHandler.postDelayed(this, 1000)
        }
    }

    // Approval countdown, matching the desktop's one-minute wait
    // so both screens agree on whether a request is still live.
    private val expiryTick = object : Runnable {
        override fun run() {
            if (screen != Screen.APPROVAL) return
            val left = ((approvalDeadline - System.currentTimeMillis()) / 1000)
                .coerceAtLeast(0)
            expiry.text = "ينتهي الطلب خلال %02d:%02d".format(left / 60, left % 60)
            if (left > 0) mainHandler.postDelayed(this, 500)
        }
    }

    override fun onDestroy() {
        alive = false
        mainHandler.removeCallbacks(elapsedTick)
        mainHandler.removeCallbacks(expiryTick)
        stopLink(showIdle = false)
        executor.shutdownNow()
        super.onDestroy()
    }

    private fun setStatus(text: String) = runOnUiThread { status.text = text }

    private fun hasMicPermission(): Boolean =
        checkSelfPermission(Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != MIC_REQUEST) return
        if (grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED) {
            startLink()
        } else {
            // Denied is a state with a way out, not a dead end:
            // explain, then offer the system settings page where
            // the permission actually lives.
            errorRetry = {
                startActivity(Intent(
                    Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                    Uri.parse("package:$packageName"),
                ))
            }
            show(
                Screen.ERROR, "إذن الميكروفون مرفوض",
                "من غير إذن الميكروفون صوت مش هيقدر يبعت صوتك للكمبيوتر. فعّل الإذن من إعدادات التطبيق وارجع هنا.",
            )
            runOnUiThread { primary.text = "فتح إعدادات التطبيق" }
        }
    }

    private fun startLink() {
        if (server != null) return
        // Ask for the microphone at the moment it is needed, with
        // the reason on screen first. Advertising a mic we cannot
        // open would only fail later, mid-session.
        if (!hasMicPermission()) {
            show(
                Screen.IDLE, "محتاجين إذن الميكروفون",
                "صوت بيستخدم ميكروفون الموبايل عشان يبعت صوتك للكمبيوتر على الشبكة المحلية بس.",
            )
            runOnUiThread { primary.text = "السماح بالميكروفون" }
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), MIC_REQUEST)
            return
        }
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
            showAdvertising()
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

    private fun showAdvertising() {
        show(
            Screen.ADVERTISING, "الموبايل ظاهر للكمبيوتر",
            "افتح صوت على الكمبيوتر واختر موبايلك من القائمة عشان نبدأ.",
            factLabel = "ظاهر على الشبكة باسم",
            factValue = deviceName(),
        )
    }

    private fun stopLink(showIdle: Boolean = true) {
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
        if (showIdle) {
            show(
                Screen.IDLE, "اكتب بصوتك",
                "الإعلان واقف. ابدأ الإعلان عشان الكمبيوتر يشوف الموبايل.",
            )
        }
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
        showAdvertising()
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
                errorRetry = {
                    stopLink(showIdle = false)
                    startLink()
                }
                show(
                    Screen.ERROR, "الإعلان على الشبكة فشل",
                    "تأكد إن الجهازين على نفس شبكة الواي فاي، وإن الشبكة مش مانعة اكتشاف الأجهزة، وحاول من جديد.",
                )
            }
            override fun onServiceUnregistered(info: NsdServiceInfo) {}
            override fun onUnregistrationFailed(info: NsdServiceInfo, error: Int) {}
        }
        registration = listener
        nsdManager = getSystemService(Context.NSD_SERVICE) as NsdManager
        nsdManager?.registerService(info, NsdManager.PROTOCOL_DNS_SD, listener)
    }

    private fun handleClient(client: Socket) {
        clientSocket = client
        val reader = BufferedReader(InputStreamReader(client.getInputStream()))
        val writer = OutputStreamWriter(client.getOutputStream())
        fun reply(line: String) {
            writer.write(line + "\n")
            writer.flush()
        }
        var approved = false
        var pcName = ""
        while (alive) {
            val line = reader.readLine() ?: break
            when (val message = Control.parse(line)) {
                is Control.Hello -> {
                    pcName = message.pcName
                    approved = askAllow(message)
                    reply(if (approved) "ACCEPT" else "REJECT")
                    if (!approved) break
                    show(
                        Screen.CONNECTED, "متصل بالكمبيوتر",
                        "الميكروفون مقفول لحد ما الإملاء يبدأ من الكمبيوتر.",
                        factLabel = "الكمبيوتر المتصل",
                        factValue = pcName,
                    )
                }
                is Control.Start -> if (approved) {
                    streamer?.stop()
                    // Engine switches and mic failures land on the
                    // phone screen, in Arabic, never as silent
                    // dead air.
                    val mic = MicStreamer(client.inetAddress, message.udpPort) { note ->
                        setStatus(engineNote(note))
                    }
                    streamer = mic
                    // Report the capture engine and its buffer depth
                    // so the PC can estimate mouth-to-PC latency from
                    // real numbers, not guesses.
                    val info = mic.start()
                    reply("STREAMING\t$info")
                    streamStartedAt = System.currentTimeMillis()
                    show(
                        Screen.LISTENING, "جارٍ الاستماع",
                        "تحدث بوضوح (${engineName(info)}). صوتك بيتبعت للكمبيوتر دلوقتي.",
                        factLabel = "مدة البث",
                        factValue = "00:00",
                    )
                    mainHandler.post(elapsedTick)
                }
                Control.Stop -> {
                    streamer?.stop()
                    streamer = null
                    show(
                        Screen.CONNECTED, "الميكروفون مقفول",
                        "لسه متصل بالكمبيوتر. الإملاء يبدأ من الكمبيوتر لما تكون جاهز.",
                        factLabel = "الكمبيوتر المتصل",
                        factValue = pcName,
                    )
                }
                is Control.Ping -> reply("PONG\t${message.sentAtUs}")
                null -> Unit
            }
        }
        streamer?.stop()
        streamer = null
        runCatching { client.close() }
        if (clientSocket === client) clientSocket = null
        if (alive && server != null) showAdvertising()
    }

    /**
     * Approval lives on the main screen, not a dialog: the code is
     * huge, the choice is one tap, and the state is unambiguous.
     * The network thread waits on the latch; the UI never blocks.
     * The request expires with the desktop's one-minute wait, so a
     * forgotten prompt never stays approvable.
     */
    private fun askAllow(hello: Control.Hello): Boolean {
        val latch = CountDownLatch(1)
        var allowed = false
        approvalDeadline = System.currentTimeMillis() + APPROVAL_TIMEOUT_MS
        runOnUiThread {
            codeView.text = formatCode(hello.code)
            approve.setOnClickListener { allowed = true; latch.countDown() }
            reject.setOnClickListener { latch.countDown() }
        }
        show(
            Screen.APPROVAL, "تأكيد الاتصال",
            "الكمبيوتر ده بيطلب الاتصال بموبايلك. قارن رمز التأكيد باللي ظاهر على شاشته، ووافق بس لو متطابق.",
            factLabel = "اسم الكمبيوتر",
            factValue = hello.pcName,
        )
        mainHandler.post(expiryTick)
        latch.await(APPROVAL_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        return allowed
    }

    // Six digits as two groups of three, matching the desktop.
    private fun formatCode(code: String): String =
        if (code.length == 6) "${code.substring(0, 3)} ${code.substring(3)}"
        else code

    // The engine name in words the user can act on, not a code.
    private fun engineName(info: String): String =
        if (info.startsWith("aaudio")) "وضع السرعة القصوى" else "الوضع الاحتياطي"

    // Capture-engine notes arrive in English from the streamer;
    // the screen speaks Arabic, so translate at the boundary.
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

    private companion object {
        const val MIC_REQUEST = 1
        const val APPROVAL_TIMEOUT_MS = 60_000L
    }
}

/**
 * Five-bar wave mark in the logo's fixed ratio. Grey at rest, the
 * state color while the mic is live, so the recording state is
 * readable from across the room. It does not fake a level: the
 * elapsed clock is the live proof, the mark is the state.
 */
private class WaveView(context: Context) : View(context) {
    var live: Boolean = false
    var tint: Int = TEAL
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        strokeCap = Paint.Cap.ROUND
    }
    private val heights = floatArrayOf(0.22f, 0.62f, 1f, 0.62f, 0.22f)

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        paint.strokeWidth = width / 16f
        val step = width / 6f
        heights.forEachIndexed { index, fraction ->
            // At rest only the middle bar carries the accent.
            paint.color = if (live || index == 2) tint else FAINT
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
private val SURFACE = Color.rgb(21, 28, 29)
private val BORDER = Color.rgb(48, 59, 57)
private val INK = Color.rgb(242, 245, 243)
private val MUTED = Color.rgb(162, 174, 169)
private val FAINT = Color.rgb(126, 138, 133)
private val TEAL = Color.rgb(20, 184, 166)
private val TEAL_SURFACE = Color.rgb(23, 48, 45)
private val AMBER = Color.rgb(229, 179, 94)
private val RED = Color.rgb(228, 94, 94)
