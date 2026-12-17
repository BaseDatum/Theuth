package io.theuth.push

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * Design 42 §6.4 / §7.4: receives Firebase Installation ID (FID) registration callbacks and the
 * relay's FCM data messages.
 *
 * The relay sends data-only messages (fixed generic title/body plus routing metadata), so this
 * service posts the notification itself: that is what lets it carry the "Call me" / "Read aloud"
 * actions and a tap intent with the session/attention metadata. A push that arrives while the app
 * is in the foreground stays silent, like iOS without a `willPresent` delegate (design 42 §0.5).
 */
class TheuthMessagingService : FirebaseMessagingService() {
    override fun onRegistered(installationId: String) {
        super.onRegistered(installationId)
        if (installationId.isNotBlank()) {
            PushPlugin.onInstallationIdRegistered(applicationContext, installationId)
        }
    }

    override fun onMessageReceived(message: RemoteMessage) {
        super.onMessageReceived(message)
        // A legacy notification message is shown by the system tray; only data messages are ours.
        if (message.notification != null || message.data.isEmpty()) {
            return
        }
        if (PushNotifications.isAppInForeground()) {
            return
        }
        PushNotifications.post(applicationContext, message.data)
    }
}
