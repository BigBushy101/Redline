package app.redline.util

import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

class MediaIndexTest {
    @get:Rule val dir = TemporaryFolder()

    @Test
    fun findsNewFinishedFiles() {
        val album = dir.newFolder("album")
        File(album, "song.mp3").writeText("x")
        File(album, "song.webm.part").writeText("x")
        File(album, "old.mp3").apply { writeText("x"); setLastModified(1_000) }
        val names = { since: Long -> MediaIndex.newIn(dir.root, since).map { it.name }.toSet() }
        assertEquals(setOf("song.mp3"), names(5_000))
        assertEquals(setOf("song.mp3", "old.mp3"), names(-1))
        assertEquals(emptySet<String>(), MediaIndex.newIn(File(dir.root, "missing"), 0).toSet())
    }
}
