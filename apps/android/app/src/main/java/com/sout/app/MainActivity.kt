package com.sout.app

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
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
 * Arabic RTL, one screen, every state in plain words. The glass is
 * simulated with a translucent fill and a hairline rim: Android 11
 * has no backdrop blur, and a fake blur would cost frames on the
 * exact device whose audio latency we are protecting. One teal
 * accent, neutral dark surfaces, nothing decorative without a job.
 */
class MainActivity : Activity() {
    private lateinit var status: TextView
    private lateinit var wave: WaveView
    private lateinit var stopMic: Button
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

        status = TextView(this).apply {
            textSize = 17f
            gravity = Gravity.CENTER
            setTextColor(Color.rgb(220, 228, 232))
            setLineSpacing(0f, 1.35f)
        }
        wave = WaveView(this)
        val toggle = Button(this).apply {
            text = "ابدأ الإعلان عن الموبايل"
            textSize = 17f
            setTextColor(Color.rgb(8, 20, 20))
            background = pill(Color.rgb(53, 196, 181))
            setPadding(48, 28, 48, 28)
            setOnClickListener {
                if (server == null) startLink() else stopLink()
                text = if (server == null) "ابدأ الإعلان عن الموبايل" else "إيقاف الإعلان"
            }
        }
        // Visible only while audio is actually flowing, so stopping
        // the mic is always one obvious tap away.
        stopMic = Button(this).apply {
            text = "إيقاف الميكروفون"
            textSize = 16f
            setTextColor(Color.rgb(255, 180, 170))
            background = pill(Color.argb(40, 255, 120, 100))
            setPadding(48, 24, 48, 24)
            visibility = View.GONE
            setOnClickListener {
                streamer?.stop()
                streamer = null
                setStreaming(false)
                setStatus("الميكروفون مقفول. لسه متصل بالكمبيوتر.")
            }
        }
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(56, 64, 56, 64)
            background = glass()
            addView(TextView(this@MainActivity).apply {
                text = "SŌT"
                textSize = 34f
                gravity = Gravity.CENTER
                setTextColor(Color.WHITE)
            })
            addView(TextView(this@MainActivity).apply {
                text = "قولها.. تتكتب"
                textSize = 16f
                gravity = Gravity.CENTER
                setTextColor(Color.rgb(140, 160, 168))
                setPadding(0, 8, 0, 40)
            })
            addView(wave, LinearLayout.LayoutParams(360, 120))
            addView(status, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(0, 40, 0, 40) })
            addView(toggle)
            addView(stopMic, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ).apply { setMargins(0, 24, 0, 0) })
        }
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(40, 40, 40, 40)
            setBackgroundColor(Color.rgb(16, 20, 24))
            addView(card, LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT,
            ))
        })
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1)
        }
        setStatus("جاهز. خلّي الموبايل والكمبيوتر على نفس الواي فاي، وبعدين ابدأ الإعلان.")
    }

    // Simulated glass: translucent neutral fill, hairline rim that
    // catches the light on the top edge. No blur, no gradient wash.
    private fun glass(): GradientDrawable = GradientDrawable().apply {
        cornerRadius = 48f
        setColor(Color.argb(28, 255, 255, 255))
        setStroke(2, Color.argb(70, 255, 255, 255))
    }

    private fun pill(fill: Int): GradientDrawable = GradientDrawable().apply {
        cornerRadius = 999f
        setColor(fill)
    }

    private fun setStreaming(on: Boolean) = runOnUiThread {
        wave.live = on
        wave.invalidate()
        stopMic.visibility = if (on) View.VISIBLE else View.GONE
    }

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
            setStatus("الموبايل ظاهر باسم ${deviceName()}. مستني الكمبيوتر يتصل...")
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
        setStatus("الإعلان واقف. دوس ابدأ الإعلان عشان الكمبيوتر يشوف الموبايل.")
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
        setStatus("الموبايل ظاهر باسم ${deviceName()}. مستني الكمبيوتر يتصل...")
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
                setStatus("الإعلان التلقائي فشل. اتصل من الكمبيوتر بـ --host وعنوان الموبايل والمنفذ $port.")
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
                    setStatus("متصل بـ ${message.pcName}. الميكروفون مقفول لحد ما الإملاء يبدأ.")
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
                    setStatus("الميكروفون شغال وبيبعت للكمبيوتر (${engineName(info)}). اتكلم براحتك.")
                }
                Control.Stop -> {
                    streamer?.stop()
                    streamer = null
                    setStreaming(false)
                    setStatus("الميكروفون مقفول. لسه متصل بالكمبيوتر.")
                }
                is Control.Ping -> reply("PONG\t${message.sentAtUs}")
                null -> Unit
            }
        }
        streamer?.stop()
        streamer = null
        runCatching { client.close() }
        setStreaming(false)
        if (alive && server != null) setStatus("الكمبيوتر فصل. مستني اتصال جديد...")
    }

    private fun askAllow(hello: Control.Hello): Boolean {
        val latch = java.util.concurrent.CountDownLatch(1)
        var allowed = false
        runOnUiThread {
            AlertDialog.Builder(this)
                .setTitle("تسمح لـ ${hello.pcName}؟")
                .setMessage("الكود ${hello.code}\n\nوافق بس لو نفس الكود ظاهر على شاشة الكمبيوتر.")
                .setPositiveButton("موافقة") { _, _ -> allowed = true; latch.countDown() }
                .setNegativeButton("رفض") { _, _ -> latch.countDown() }
                .setOnCancelListener { latch.countDown() }
                .show()
        }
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
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        strokeCap = Paint.Cap.ROUND
    }
    private val heights = floatArrayOf(0.35f, 0.7f, 1f, 0.7f, 0.35f)

    override fun onDraw(canvas: Canvas) {
        super.onDraw(canvas)
        paint.color = if (live) Color.rgb(53, 196, 181) else Color.rgb(90, 105, 112)
        paint.strokeWidth = width / 14f
        val step = width / 6f
        heights.forEachIndexed { index, fraction ->
            val x = step * (index + 1)
            val half = height * fraction / 2f
            canvas.drawLine(x, height / 2f - half, x, height / 2f + half, paint)
        }
    }
}
