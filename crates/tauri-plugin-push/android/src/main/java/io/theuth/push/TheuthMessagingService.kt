package io.theuth.push

import com.google.firebase.messaging.FirebaseMessagingService

/**
 * Design 42 §6.4 / §7.4: receives Firebase Installation ID (FID) registration callbacks.
 *
 * Intentionally does NOT override `onMessageReceived` so FCM notification messages delivered
 * while the app is in the foreground remain silent (design 42 §0.5).
 */
class TheuthMessagingService : FirebaseMessagingService() {
    override fun onRegistered(installationId: String) {
        super.onRegistered(installationId)
        if (installationId.isNotBlank()) {
            PushPlugin.onInstallationIdRegistered(applicationContext, installationId)
        }
    }
}
