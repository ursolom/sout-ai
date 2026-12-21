package com.sout.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder

/**
 * Foreground service holding the link while the screen is off.
 * Started from the visible app (Android 11 microphone rules),
 * typed microphone so capture keeps working locked, and always
 * visible in a notification the owner can act on: open the app,
 * answer an approval, or stop everything. No silent background
 * microphone, ever.
 */
class LinkService : Service() {
    private val stateListener: (LinkEngine.UiState) -> Unit =
        { state -> updateNotification(state) }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        createChannels()
        LinkEngine.addListener(stateListener)
        LinkEngine.approvalListener = { state -> showApproval(state) }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                LinkEngine.stop()
                stopForeground(STOP_FOREGROUND_REMOVE)
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_APPROVE -> {
                LinkEngine.approve()
                cancelApproval()
            }
            ACTION_REJECT -> {
                LinkEngine.reject()
                cancelApproval()
            }
            ACTION_DISCONNECT -> LinkEngine.disconnect()
            else -> {
                // Foreground first, then the link: the system
                // kills a service that is slow to show itself.
                startForegroundWith(LinkEngine.state)
                LinkEngine.start(this)
            }
        }
        return START_STICKY
    }

    override fun onDestroy() {
        LinkEngine.removeListener(stateListener)
        LinkEngine.approvalListener = null
        LinkEngine.stop()
        super.onDestroy()
    }

    private fun createChannels() {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_LINK, "حالة الاتصال",
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = "إعلان صوت والبث أثناء قفل الشاشة"
            },
        )
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_APPROVAL, "طلبات الاتصال",
                NotificationManager.IMPORTANCE_HIGH,
            ).apply {
                description = "موافقة على اتصال الكمبيوتر بالموبايل"
            },
        )
    }

    private fun activityIntent(): PendingIntent = PendingIntent.getActivity(
        this, 0,
        Intent(this, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or
                Intent.FLAG_ACTIVITY_CLEAR_TOP
        },
        PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
    )

    private fun serviceIntent(action: String, requestCode: Int): PendingIntent =
        PendingIntent.getService(
            this, requestCode,
            Intent(this, LinkService::class.java).setAction(action),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

    private fun statusText(state: LinkEngine.UiState): Pair<String, String> =
        when (state.screen) {
            LinkEngine.Screen.ADVERTISING ->
                "صوت ظاهر للكمبيوتر" to
                    "الإعلان شغال، وتقدر تقفل الشاشة."
            LinkEngine.Screen.APPROVAL ->
                "طلب اتصال من ${state.pcName}" to
                    "رمز التأكيد ${state.code}. وافق بس لو مطابق لشاشة الكمبيوتر."
            LinkEngine.Screen.CONNECTED ->
                "متصل بـ ${state.pcName}" to
                    "الميكروفون مقفول لحد ما الإملاء يبدأ من الكمبيوتر."
            LinkEngine.Screen.LISTENING ->
                "صوت بيبث دلوقتي" to
                    "صوتك واصل لـ ${state.pcName}. دوس للإيقاف من هنا."
            else -> "صوت" to state.sentence
        }

    private fun buildNotification(state: LinkEngine.UiState): Notification {
        val (title, text) = statusText(state)
        val builder = Notification.Builder(this, CHANNEL_LINK)
            .setSmallIcon(R.drawable.ic_sout)
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(activityIntent())
            .setOngoing(true)
            .setOnlyAlertOnce(true)
        when (state.screen) {
            LinkEngine.Screen.LISTENING,
            LinkEngine.Screen.CONNECTED,
            -> builder.addAction(
                Notification.Action.Builder(
                    null, "قطع الاتصال",
                    serviceIntent(ACTION_DISCONNECT, 1),
                ).build(),
            )
            else -> Unit
        }
        builder.addAction(
            Notification.Action.Builder(
                null, "إيقاف صوت",
                serviceIntent(ACTION_STOP, 2),
            ).build(),
        )
        return builder.build()
    }

    private fun startForegroundWith(state: LinkEngine.UiState) {
        val notification = buildNotification(state)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            // Microphone is the honest type: this service holds
            // capture. Connected-device covers the LAN link.
            startForeground(
                NOTIFICATION_LINK, notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE or
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            )
        } else {
            startForeground(NOTIFICATION_LINK, notification)
        }
    }

    private fun updateNotification(state: LinkEngine.UiState) {
        if (state.screen != LinkEngine.Screen.APPROVAL) cancelApproval()
        val manager = getSystemService(NotificationManager::class.java)
        manager.notify(NOTIFICATION_LINK, buildNotification(state))
    }

    /**
     * Approval must reach a locked phone: high-importance
     * notification, Allow/Reject actions, and a full-screen
     * intent that opens the approval screen with the code.
     */
    private fun showApproval(state: LinkEngine.UiState) {
        val notification = Notification.Builder(this, CHANNEL_APPROVAL)
            .setSmallIcon(R.drawable.ic_sout)
            .setContentTitle("طلب اتصال من ${state.pcName}")
            .setContentText(
                "رمز التأكيد ${state.code}. وافق بس لو مطابق لشاشة الكمبيوتر.",
            )
            .setCategory(Notification.CATEGORY_CALL)
            .setContentIntent(activityIntent())
            .setFullScreenIntent(activityIntent(), true)
            .setOngoing(true)
            .setTimeoutAfter(60_000)
            .addAction(
                Notification.Action.Builder(
                    null, "رفض",
                    serviceIntent(ACTION_REJECT, 3),
                ).build(),
            )
            .addAction(
                Notification.Action.Builder(
                    null, "سماح بالاتصال",
                    serviceIntent(ACTION_APPROVE, 4),
                ).build(),
            )
            .build()
        getSystemService(NotificationManager::class.java)
            .notify(NOTIFICATION_APPROVAL, notification)
    }

    private fun cancelApproval() {
        getSystemService(NotificationManager::class.java)
            .cancel(NOTIFICATION_APPROVAL)
    }

    companion object {
        const val ACTION_START = "com.sout.app.START_LINK"
        const val ACTION_STOP = "com.sout.app.STOP_LINK"
        const val ACTION_APPROVE = "com.sout.app.APPROVE"
        const val ACTION_REJECT = "com.sout.app.REJECT"
        const val ACTION_DISCONNECT = "com.sout.app.DISCONNECT"

        private const val CHANNEL_LINK = "link"
        private const val CHANNEL_APPROVAL = "approval"
        private const val NOTIFICATION_LINK = 1
        private const val NOTIFICATION_APPROVAL = 2

        fun start(context: Context) {
            val intent = Intent(context, LinkService::class.java)
                .setAction(ACTION_START)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                context.startForegroundService(intent)
            } else {
                context.startService(intent)
            }
        }

        fun stop(context: Context) {
            context.startService(
                Intent(context, LinkService::class.java)
                    .setAction(ACTION_STOP),
            )
        }
    }
}
