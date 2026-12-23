package app.redline.util

import android.content.Context
import android.media.MediaScannerConnection
import java.io.File

/**
 * Tells Android's media index about files Redline wrote. File managers, galleries and other apps'
 * file pickers list what's in the index, so a file written by path can stay out of sight until then.
 */
object MediaIndex {
    private const val INDEXED_AT = "indexedAt"
    /** A download's last write comes before it gets its final name, so look back past the last pass. */
    private const val MARGIN_MS = 60 * 60 * 1000L
    private val unfinished = setOf("part", "ytdl", "temp")

    /**
     * Adds [outputs] (files, or folders of them) and whatever is new in [downloads] since the last
     * pass: subtitles and covers beside a song, and at first everything earlier versions saved.
     */
    fun add(context: Context, outputs: List<String>, downloads: File) {
        val prefs = context.getSharedPreferences("tools", Context.MODE_PRIVATE)
        val now = System.currentTimeMillis()
        val since = prefs.getLong(INDEXED_AT, 0L) - MARGIN_MS
        val files = (outputs.asSequence().flatMap { File(it).walk() } + newIn(downloads, since))
            .filter { it.isFile }
            .map { it.absolutePath }
            .distinct()
            .toList()
        if (files.isNotEmpty()) MediaScannerConnection.scanFile(context, files.toTypedArray(), null, null)
        prefs.edit().putLong(INDEXED_AT, now).apply()
    }

    internal fun newIn(dir: File, since: Long): Sequence<File> =
        dir.walk().filter { it.isFile && it.lastModified() >= since && it.extension.lowercase() !in unfinished }
}
