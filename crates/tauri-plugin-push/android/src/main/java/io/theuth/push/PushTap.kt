package io.theuth.push

/**
 * Pure (Android-free) mapping between FCM data fields, notification tap intents, and the
 * `push-tapped` payload. The payload matches the iOS `PushTapPayload` shape produced by
 * `parse_push_tap_payload` (`crates/tauri-plugin-push/src/models.rs`):
 * `{ action, category, session, turn, attention, engine }`, absent fields omitted.
 */
internal object PushTap {
    /** Intent extra set on taps of notifications this plugin posts. */
    const val EXTRA_MARKER = "io.theuth.push.tap"
    /** Intent extra carrying the tapped action id (`default`, `theuth.call_me`, `theuth.read_aloud`). */
    const val EXTRA_ACTION = "io.theuth.push.action"
    /** Intent extra carrying the posted notification's tag, so an action tap can dismiss it. */
    const val EXTRA_NOTIFICATION_TAG = "io.theuth.push.notification_tag"

    const val ACTION_DEFAULT = "default"
    const val ACTION_CALL_ME = "theuth.call_me"
    const val ACTION_READ_ALOUD = "theuth.read_aloud"

    const val CATEGORY_RESPONSE_READY = "theuth.response_ready"
    const val CATEGORY_NEEDS_YOU = "theuth.needs_you"
    const val CATEGORY_TURN_FAILED = "theuth.turn_failed"

    const val CHANNEL_NEEDS_YOU = "needs_you"
    const val CHANNEL_TURNS = "turns"

    private const val DEFAULT_TITLE = "theuth"

    /** FCM data keys forwarded verbatim into the tap intent and the `push-tapped` payload. */
    val META_KEYS: List<String> = listOf("category", "session", "turn", "attention", "engine")

    private fun clean(raw: String?): String? = raw?.trim()?.takeIf { it.isNotEmpty() }

    /**
     * Whether an activity intent is a push notification tap: one this plugin posted (marker),
     * or a system-built FCM notification tap (`google.message_id` / `from`).
     */
    fun isPushTap(hasExtra: (String) -> Boolean): Boolean =
        hasExtra(EXTRA_MARKER) || hasExtra("google.message_id") || hasExtra("from")

    /**
     * Build the `push-tapped` payload from tap intent extras. `action` defaults to `default`
     * (a tap on the notification body); empty/blank fields are dropped.
     */
    fun payload(extra: (String) -> String?): Map<String, String> {
        val out = LinkedHashMap<String, String>()
        out["action"] = clean(extra(EXTRA_ACTION)) ?: ACTION_DEFAULT
        for (key in META_KEYS) {
            clean(extra(key))?.let { out[key] = it }
        }
        return out
    }

    /** Action buttons for a notification, mirroring the iOS categories (only when a session is known). */
    fun actionsFor(category: String?, session: String?): List<String> {
        if (clean(session) == null) return emptyList()
        return when (clean(category)) {
            CATEGORY_NEEDS_YOU -> listOf(ACTION_CALL_ME)
            CATEGORY_RESPONSE_READY -> listOf(ACTION_READ_ALOUD)
            else -> emptyList()
        }
    }

    /** Button label for an action id. */
    fun actionTitle(action: String): String = when (action) {
        ACTION_CALL_ME -> "Call me"
        ACTION_READ_ALOUD -> "Read aloud"
        else -> action
    }

    /** Notification channel for an FCM data message (relay `channel`, else derived from `category`). */
    fun channelFor(data: Map<String, String>): String =
        clean(data["channel"]) ?: if (clean(data["category"]) == CATEGORY_NEEDS_YOU) CHANNEL_NEEDS_YOU else CHANNEL_TURNS

    /** Notification title (fixed generic string; plaintext content never travels through FCM). */
    fun titleFor(data: Map<String, String>): String = clean(data["title"]) ?: DEFAULT_TITLE

    /** Notification body (generic per-event string from the relay, else derived from `category`). */
    fun bodyFor(data: Map<String, String>): String = clean(data["body"]) ?: when (clean(data["category"])) {
        CATEGORY_NEEDS_YOU -> "Needs you"
        CATEGORY_TURN_FAILED -> "Turn failed"
        else -> "Response ready"
    }

    /** Notification tag: the relay's collapse tag (`e1`/`e2`/`e3`), so a new alert replaces the previous one. */
    fun tagFor(data: Map<String, String>): String = clean(data["tag"]) ?: DEFAULT_TITLE

    /** Distinct, stable PendingIntent request code per (tag, action) so extras never collide. */
    fun requestCode(tag: String, action: String): Int = "$tag|$action".hashCode()
}
