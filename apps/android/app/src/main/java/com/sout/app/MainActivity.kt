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
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import java.io.BufferedReader
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.Executors

/**
 * Link-test screen: advertise by name, approve the PC, stream the mic.
 * The real companion UI replaces this once the link is proven.
 */
class MainActivity : Activity() {
    private lateinit var status: TextView
    private val executor = Executors.newSingleThreadExecutor()
    private var server: ServerSocket? = null
    private var streamer: MicStreamer? = null
    private var nsdManager: NsdManager? = null
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    @Volatile private var alive = true

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        status = TextView(this).apply {
            textSize = 18f
            gravity = Gravity.CENTER
        }
        val toggle = Button(this).apply {
            text = "Start advertising"
            setOnClickListener {
                if (server == null) startLink() else stopLink()
                text = if (server == null) "Start advertising" else "Stop"
            }
        }
        setContentView(LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(64, 64, 64, 64)
            addView(TextView(this@MainActivity).apply {
                text = "SŌT microphone"
                textSize = 28f
                gravity = Gravity.CENTER
            })
            addView(status)
            addView(toggle)
        })
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), 1)
        }
        setStatus("Idle. Same Wi-Fi as the PC, then start advertising.")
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
            setStatus("Visible as ${deviceName()} (port ${socket.localPort}). Waiting for the PC...")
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
        setStatus("Stopped.")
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
        setStatus("Visible as ${deviceName()} (port $port). Waiting for the PC...")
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
                setStatus("mDNS failed ($error). Use --host with this phone's IP and port $port.")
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
                    setStatus("Connected to ${message.pcName}. Mic is off until dictation starts.")
                }
                is Control.Start -> if (approved) {
                    streamer?.stop()
                    val mic = MicStreamer(client.inetAddress, message.udpPort)
                    streamer = mic
                    // Report the capture engine and its buffer depth
                    // so the PC can estimate mouth-to-PC latency from
                    // real numbers, not guesses.
                    reply("STREAMING\t${mic.start()}")
                    setStatus("Streaming microphone to the PC.")
                }
                Control.Stop -> {
                    streamer?.stop()
                    streamer = null
                    setStatus("Mic off. Still connected.")
                }
                is Control.Ping -> reply("PONG\t${message.sentAtUs}")
                null -> Unit
            }
        }
        streamer?.stop()
        streamer = null
        runCatching { client.close() }
        if (alive && server != null) setStatus("PC disconnected. Waiting again...")
    }

    private fun askAllow(hello: Control.Hello): Boolean {
        val latch = java.util.concurrent.CountDownLatch(1)
        var allowed = false
        runOnUiThread {
            AlertDialog.Builder(this)
                .setTitle("Allow ${hello.pcName}?")
                .setMessage("Code ${hello.code}\n\nAllow only if the same code is on the PC screen.")
                .setPositiveButton("Allow") { _, _ -> allowed = true; latch.countDown() }
                .setNegativeButton("Deny") { _, _ -> latch.countDown() }
                .setOnCancelListener { latch.countDown() }
                .show()
        }
        latch.await()
        return allowed
    }
}
