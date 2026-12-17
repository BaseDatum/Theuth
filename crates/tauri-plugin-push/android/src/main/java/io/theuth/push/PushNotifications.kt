package io.theuth.push

import android.Manifest
import android.app.ActivityManager
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import app.tauri.Logger

private const val TAG = "TheuthPush"
private const val NOTIFICATION_ID = 0

/** Posts theuth push notifications from FCM data messages (with "Call me" / "Read aloud" actions). */
internal object PushNotifications {
    fun ensureChannels(context: Context) {
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            ?: return
        manager.createNotificationChannel(
            NotificationChannel(PushTap.CHANNEL_NEEDS_YOU, "Needs you", NotificationManager.IMPORTANCE_HIGH)
        )
        manager.createNotificationChannel(
            NotificationChannel(PushTap.CHANNEL_TURNS, "Finished", NotificationManager.IMPORTANCE_DEFAULT)
        )
    }

    /** Whether the app process is in the foreground (a foreground push stays silent, design 42 §0.5). */
    fun isAppInForeground(): Boolean {
        val info = ActivityManager.RunningAppProcessInfo()
        ActivityManager.getMyMemoryState(info)
        return info.importance == ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
    }

    /** Post the notification for one FCM data message. */
    fun post(context: Context, data: Map<String, String>) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            return
        }
        val manager = NotificationManagerCompat.from(context)
        if (!manager.areNotificationsEnabled()) {
            return
        }
        ensureChannels(context)
        val tag = PushTap.tagFor(data)
        val channel = PushTap.channelFor(data)
        val contentIntent = tapIntent(context, data, tag, PushTap.ACTION_DEFAULT) ?: return
        val builder = NotificationCompat.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_stat_theuth)
            .setContentTitle(PushTap.titleFor(data))
            .setContentText(PushTap.bodyFor(data))
            .setAutoCancel(true)
            .setDefaults(NotificationCompat.DEFAULT_SOUND)
            .setPriority(
                if (channel == PushTap.CHANNEL_NEEDS_YOU) NotificationCompat.PRIORITY_HIGH
                else NotificationCompat.PRIORITY_DEFAULT
            )
            .setContentIntent(contentIntent)
        for (action in PushTap.actionsFor(data["category"], data["session"])) {
            val pending = tapIntent(context, data, tag, action) ?: continue
            builder.addAction(0, PushTap.actionTitle(action), pending)
        }
        try {
            manager.notify(tag, NOTIFICATION_ID, builder.build())
        } catch (e: SecurityException) {
            Logger.warn(TAG, "posting push notification refused: ${e.message}")
        }
    }

    /** Dismiss a notification this plugin posted (an action button tap does not auto-cancel it). */
    fun cancel(context: Context, tag: String) {
        NotificationManagerCompat.from(context).cancel(tag, NOTIFICATION_ID)
    }

    private fun tapIntent(
        context: Context,
        data: Map<String, String>,
        tag: String,
        action: String
    ): PendingIntent? {
        val launch = context.packageManager.getLaunchIntentForPackage(context.packageName) ?: return null
        launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        launch.putExtra(PushTap.EXTRA_MARKER, true)
        launch.putExtra(PushTap.EXTRA_ACTION, action)
        launch.putExtra(PushTap.EXTRA_NOTIFICATION_TAG, tag)
        for (key in PushTap.META_KEYS) {
            data[key]?.let { launch.putExtra(key, it) }
        }
        return PendingIntent.getActivity(
            context,
            PushTap.requestCode(tag, action),
            launch,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
    }
}
