package io.theuth.push

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.webkit.WebView
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import app.tauri.Logger
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.firebase.FirebaseApp
import com.google.firebase.installations.FirebaseInstallations
import com.google.firebase.messaging.FirebaseMessaging
import org.json.JSONObject

private const val TAG = "TheuthPush"
private const val PREFS_NAME = "theuth_push_prefs"
private const val KEY_FID = "fcm_fid"
private const val NOTIFICATIONS_ALIAS = "notifications"
private const val EVENT_PUSH_TOKEN = "push-token"
private const val EVENT_PUSH_TAPPED = "push-tapped"
private const val FAMILY_FCM = 2
private const val EXTRA_PUSH_TAP_CONSUMED = "io.theuth.push.tap_consumed"

@TauriPlugin(
    permissions = [
        Permission(
            strings = [Manifest.permission.POST_NOTIFICATIONS],
            alias = NOTIFICATIONS_ALIAS
        )
    ]
)
class PushPlugin(private val activity: Activity) : Plugin(activity) {
    private val eventLock = Any()
    private var pendingTap: JSObject? = null
    private var pendingToken: JSObject? = null

    companion object {
        private val instanceLock = Any()
        private var instance: PushPlugin? = null
        private var earlyToken: JSObject? = null

        internal fun saveCachedFid(context: Context, fid: String) {
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .putString(KEY_FID, fid)
                .apply()
        }

        internal fun clearCachedFid(context: Context) {
            context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .edit()
                .remove(KEY_FID)
                .apply()
        }

        internal fun readCachedFid(context: Context): String? {
            return context.applicationContext
                .getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
                .getString(KEY_FID, null)
                ?.takeIf { it.isNotBlank() }
        }

        internal fun buildTokenPayload(packageName: String, fid: String): JSObject {
            return JSObject().apply {
                put("family", FAMILY_FCM)
                put("token", fid)
                put("app", packageName)
                put("sandbox", false)
            }
        }

        internal fun onInstallationIdRegistered(context: Context, fid: String) {
            saveCachedFid(context, fid)
            val payload = buildTokenPayload(context.packageName, fid)
            val plugin = synchronized(instanceLock) {
                val current = instance
                if (current == null) {
                    earlyToken = payload
                }
                current
            }
            plugin?.emitToken(payload)
        }
    }

    override fun load(webView: WebView) {
        super.load(webView)
        val queuedEarlyToken = synchronized(instanceLock) {
            instance = this
            val tok = earlyToken
            earlyToken = null
            tok
        }
        PushNotifications.ensureChannels(activity)
        queuedEarlyToken?.let { emitToken(it) }
        activity.intent?.let { handlePushIntent(it) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handlePushIntent(intent)
    }

    @Command
    override fun registerListener(invoke: Invoke) {
        val (queuedToken, queuedTap) = synchronized(eventLock) {
            super.registerListener(invoke)
            val tok = if (hasListener(EVENT_PUSH_TOKEN)) {
                val t = pendingToken
                pendingToken = null
                t
            } else {
                null
            }
            val tap = if (hasListener(EVENT_PUSH_TAPPED)) {
                val t = pendingTap
                pendingTap = null
                t
            } else {
                null
            }
            tok to tap
        }
        if (queuedToken != null) {
            trigger(EVENT_PUSH_TOKEN, queuedToken)
        }
        if (queuedTap != null) {
            trigger(EVENT_PUSH_TAPPED, queuedTap)
        }
    }

    @Command
    fun register(invoke: Invoke) {
        if (!isFirebaseAvailable()) {
            // Hard CI-safe rule (§6.5): builds without google-services.json return null cleanly.
            invoke.resolve()
            return
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(
                    activity,
                    Manifest.permission.POST_NOTIFICATIONS
                ) == PackageManager.PERMISSION_GRANTED
            ) {
                performFirebaseRegister(invoke)
            } else {
                requestPermissionForAlias(
                    NOTIFICATIONS_ALIAS,
                    invoke,
                    "notificationsPermissionCallback"
                )
            }
        } else {
            if (NotificationManagerCompat.from(activity).areNotificationsEnabled()) {
                performFirebaseRegister(invoke)
            } else {
                invoke.resolve()
            }
        }
    }

    @PermissionCallback
    fun notificationsPermissionCallback(invoke: Invoke) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(
                activity,
                Manifest.permission.POST_NOTIFICATIONS
            ) != PackageManager.PERMISSION_GRANTED
        ) {
            invoke.resolve()
            return
        }
        performFirebaseRegister(invoke)
    }

    @Command
    fun unregister(invoke: Invoke) {
        clearCachedFid(activity)
        synchronized(instanceLock) {
            earlyToken = null
        }
        synchronized(eventLock) {
            pendingToken = null
        }
        if (isFirebaseAvailable()) {
            runCatching {
                FirebaseMessaging.getInstance().unregister()
                    .addOnFailureListener { e ->
                        Logger.warn(TAG, "FCM unregister failed: ${e.message}")
                    }
            }.onFailure { e ->
                Logger.warn(TAG, "FCM unregister threw: ${e.message}")
            }
        }
        invoke.resolve()
    }

    @Command
    fun status(invoke: Invoke) {
        val supported = isFirebaseAvailable()
        val permission = notificationPermissionState()
        val cachedFid = readCachedFid(activity)
        val registered = supported && !cachedFid.isNullOrBlank()
        val tokenObj = if (registered && cachedFid != null) {
            buildTokenPayload(activity.packageName, cachedFid)
        } else {
            null
        }

        val result = JSObject().apply {
            put("supported", supported)
            put("permission", permission)
            put("registered", registered)
            put("token", tokenObj ?: JSONObject.NULL)
        }
        invoke.resolve(result)
    }

    private fun performFirebaseRegister(invoke: Invoke) {
        runCatching {
            FirebaseMessaging.getInstance().register()
                .addOnSuccessListener {
                    fetchInstallationIdAndResolve(invoke)
                }
                .addOnFailureListener { e ->
                    Logger.warn(TAG, "FCM register failed: ${e.message}")
                    invoke.resolve()
                }
        }.onFailure { e ->
            Logger.warn(TAG, "FCM register unavailable: ${e.message}")
            invoke.resolve()
        }
    }

    private fun fetchInstallationIdAndResolve(invoke: Invoke) {
        runCatching {
            FirebaseInstallations.getInstance().id
                .addOnSuccessListener { fid ->
                    val resolvedFid = fid?.takeIf { it.isNotBlank() } ?: readCachedFid(activity)
                    resolveWithFid(invoke, resolvedFid)
                }
                .addOnFailureListener { e ->
                    Logger.warn(TAG, "FirebaseInstallations id lookup failed: ${e.message}")
                    resolveWithFid(invoke, readCachedFid(activity))
                }
        }.onFailure { e ->
            Logger.warn(TAG, "FirebaseInstallations unavailable: ${e.message}")
            resolveWithFid(invoke, readCachedFid(activity))
        }
    }

    private fun resolveWithFid(invoke: Invoke, fid: String?) {
        if (fid.isNullOrBlank()) {
            invoke.resolve()
            return
        }
        saveCachedFid(activity, fid)
        val payload = buildTokenPayload(activity.packageName, fid)
        emitToken(payload)
        invoke.resolve(payload)
    }

    private fun emitToken(payload: JSObject) {
        val deliverNow = synchronized(eventLock) {
            if (hasListener(EVENT_PUSH_TOKEN)) {
                true
            } else {
                pendingToken = payload
                false
            }
        }
        if (deliverNow) {
            trigger(EVENT_PUSH_TOKEN, payload)
        }
    }

    private fun handlePushIntent(intent: Intent) {
        val extras = intent.extras ?: return
        if (!PushTap.isPushTap { extras.containsKey(it) } ||
            extras.getBoolean(EXTRA_PUSH_TAP_CONSUMED, false)
        ) {
            return
        }
        intent.putExtra(EXTRA_PUSH_TAP_CONSUMED, true)
        // An action button tap does not auto-cancel its notification.
        extras.getString(PushTap.EXTRA_NOTIFICATION_TAG)?.let { PushNotifications.cancel(activity, it) }
        // FCM data values (system-built legacy taps) and our own extras are both strings.
        val payload = JSObject()
        for ((key, value) in PushTap.payload { extras.getString(it) }) {
            payload.put(key, value)
        }
        val deliverNow = synchronized(eventLock) {
            if (hasListener(EVENT_PUSH_TAPPED)) {
                true
            } else {
                // Keep the full payload across cold launch: the latest tap wins.
                pendingTap = payload
                false
            }
        }
        if (deliverNow) {
            trigger(EVENT_PUSH_TAPPED, payload)
        }
    }

    private fun isFirebaseAvailable(): Boolean {
        return runCatching { FirebaseApp.getApps(activity).isNotEmpty() }.getOrDefault(false)
    }

    private fun notificationPermissionState(): String {
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            if (ContextCompat.checkSelfPermission(
                    activity,
                    Manifest.permission.POST_NOTIFICATIONS
                ) == PackageManager.PERMISSION_GRANTED
            ) {
                "granted"
            } else {
                when (getPermissionState(NOTIFICATIONS_ALIAS)) {
                    PermissionState.GRANTED -> "granted"
                    PermissionState.DENIED -> "denied"
                    PermissionState.PROMPT, PermissionState.PROMPT_WITH_RATIONALE -> "prompt"
                    null -> "prompt"
                }
            }
        } else {
            if (NotificationManagerCompat.from(activity).areNotificationsEnabled()) {
                "granted"
            } else {
                "denied"
            }
        }
    }
}
