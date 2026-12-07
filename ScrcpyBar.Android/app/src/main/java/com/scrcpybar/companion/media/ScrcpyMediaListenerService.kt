package com.scrcpybar.companion.media

import android.app.Notification
import android.os.Bundle
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification

/**
 * Grants this app notification listener access, which is the only supported way for a normal
 * application to enumerate [android.media.session.MediaSession] instances.
 *
 * It is also used as a metadata fallback: media-style notifications carry the title/artist even
 * when the publishing app exposes no `MediaMetadata`.
 */
class ScrcpyMediaListenerService : NotificationListenerService() {

    private val repository by lazy { MediaRepository.get(this) }

    override fun onListenerConnected() {
        super.onListenerConnected()
        repository.onListenerConnected()
    }

    override fun onListenerDisconnected() {
        repository.onListenerDisconnected()
        super.onListenerDisconnected()
    }

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        super.onNotificationPosted(sbn)
        publishHints()
    }

    override fun onNotificationRemoved(sbn: StatusBarNotification?) {
        super.onNotificationRemoved(sbn)
        publishHints()
    }

    // activeNotifications is a binder call and the scan is O(all notifications):
    // keep both off the main thread that delivers the callbacks.
    private val workExecutor = java.util.concurrent.Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "scrcpybar-hints").apply { isDaemon = true }
    }

    private fun publishHints() {
        workExecutor.execute {
            val active = runCatching { activeNotifications }.getOrNull() ?: return@execute
            val hints = LinkedHashMap<String, MediaRepository.NotificationHint>()
            for (sbn in active) {
                if (sbn.packageName == packageName) continue
                val notification = sbn.notification ?: continue
                val extras = notification.extras ?: continue
                // Only media-style notifications: EXTRA_TITLE/EXTRA_TEXT on arbitrary
                // notifications (messages, mail) must never leak over /state.
                if (extras.containsKey(Notification.EXTRA_MEDIA_SESSION)) {
                    hints[sbn.packageName] = readHint(extras)
                }
            }
            repository.updateNotificationHints(hints)
        }
    }

    private fun readHint(extras: Bundle): MediaRepository.NotificationHint {
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString()?.takeIf { it.isNotBlank() }
        val text = extras.getCharSequence(Notification.EXTRA_TEXT)?.toString()?.takeIf { it.isNotBlank() }
        return MediaRepository.NotificationHint(title = title, artist = text)
    }
}