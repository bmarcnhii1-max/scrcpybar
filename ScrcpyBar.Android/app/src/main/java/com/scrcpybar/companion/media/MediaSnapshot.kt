package com.scrcpybar.companion.media

import android.media.Rating
import android.media.session.PlaybackState
import org.json.JSONArray
import org.json.JSONObject

/**
 * Immutable view of one [android.media.session.MediaController] at a point in time.
 */
data class MediaSnapshot(
    val packageName: String,
    val appLabel: String,
    val title: String?,
    val artist: String?,
    val album: String?,
    val durationMs: Long,
    val positionMs: Long,
    val bufferedPositionMs: Long,
    val playbackSpeed: Float,
    val playbackState: Int,
    /** Bitmask of [PlaybackState.ACTION_*] advertised by the session. */
    val actions: Long,
    val isPlaying: Boolean,
    val artworkUri: String?,
    val updatedAtEpochMs: Long,
    /** MediaSession rating type (Rating.RATING_*): RATING_HEART means like/unlike works. */
    val ratingType: Int,
    /** Current heart state; null when the player exposes no rating. */
    val isLiked: Boolean?
) {

    val stateName: String
        get() = when (playbackState) {
            PlaybackState.STATE_NONE -> "none"
            PlaybackState.STATE_PLAYING -> "playing"
            PlaybackState.STATE_PAUSED -> "paused"
            PlaybackState.STATE_BUFFERING -> "buffering"
            PlaybackState.STATE_STOPPED -> "stopped"
            PlaybackState.STATE_ERROR -> "error"
            PlaybackState.STATE_FAST_FORWARDING -> "fastForwarding"
            PlaybackState.STATE_REWINDING -> "rewinding"
            PlaybackState.STATE_CONNECTING -> "connecting"
            PlaybackState.STATE_SKIPPING_TO_PREVIOUS -> "skippingToPrevious"
            PlaybackState.STATE_SKIPPING_TO_NEXT -> "skippingToNext"
            PlaybackState.STATE_SKIPPING_TO_QUEUE_ITEM -> "skippingToQueueItem"
            else -> "unknown"
        }

    fun supports(action: String): Boolean = action in capabilities()

    /**
     * What this session can actually do, from its advertised [actions] and rating type.
     * An unknown action mask (0) keeps the historical full list.
     */
    fun capabilities(): List<String> {
        if (actions == 0L) return SUPPORTED_ACTIONS
        val caps = ArrayList<String>(SUPPORTED_ACTIONS.size)
        fun has(action: Long) = actions and action != 0L
        if (has(PlaybackState.ACTION_PLAY)) caps += "play"
        if (has(PlaybackState.ACTION_PAUSE)) caps += "pause"
        if (has(PlaybackState.ACTION_PLAY_PAUSE) ||
            (has(PlaybackState.ACTION_PLAY) && has(PlaybackState.ACTION_PAUSE))
        ) caps += "playPause"
        if (has(PlaybackState.ACTION_SKIP_TO_NEXT)) caps += "next"
        if (has(PlaybackState.ACTION_SKIP_TO_PREVIOUS)) caps += "previous"
        if (has(PlaybackState.ACTION_STOP)) caps += "stop"
        if (has(PlaybackState.ACTION_SEEK_TO)) caps += "seek"
        if (has(PlaybackState.ACTION_SET_RATING) ||
            ratingType == Rating.RATING_HEART ||
            ratingType == Rating.RATING_THUMB_UP_DOWN
        ) {
            caps += "like"
            caps += "unlike"
        }
        return caps
    }

    /**
     * @param artworkUrl absolute URL of [MediaSnapshot.artworkUri] on the companion server.
     *   The access token is deliberately not included (query strings leak into logs);
     *   authenticated consumers must send the bearer header themselves.
     */
    fun toJson(artworkUrl: String?): JSONObject = JSONObject().apply {
        put("packageName", packageName)
        put("appLabel", appLabel)
        put("title", title ?: JSONObject.NULL)
        put("artist", artist ?: JSONObject.NULL)
        put("album", album ?: JSONObject.NULL)
        put("durationMs", durationMs)
        put("positionMs", positionMs)
        put("bufferedPositionMs", bufferedPositionMs)
        put("playbackSpeed", if (playbackSpeed.isFinite()) playbackSpeed.toDouble() else 0.0)
        put("playbackState", playbackState)
        put("playbackStateName", stateName)
        put("isPlaying", isPlaying)
        put("artworkUrl", artworkUrl ?: JSONObject.NULL)
        put("artworkUri", artworkUri ?: JSONObject.NULL)
        put("updatedAtEpochMs", updatedAtEpochMs)
        put("ratingType", ratingType)
        put("isLiked", isLiked ?: JSONObject.NULL)
        put("actions", JSONArray(capabilities()))
    }

    companion object {
        val SUPPORTED_ACTIONS = listOf(
            "play",
            "pause",
            "playPause",
            "next",
            "previous",
            "stop",
            "seek",
            "like",
            "unlike"
        )
    }
}