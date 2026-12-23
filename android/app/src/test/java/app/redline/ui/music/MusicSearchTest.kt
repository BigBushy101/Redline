package app.redline.ui.music

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.MusicNote
import org.junit.Assert.assertEquals
import org.junit.Test

class MusicSearchTest {
    private fun entry(title: String, meta: String) = SearchEntry(title, meta, Icons.Rounded.MusicNote, SearchAction.PlayLocal(0))

    @Test
    fun titlesComeBeforeArtists() {
        val index = listOf(entry("Other", "The Rains"), entry("After rain", ""), entry("Rain", ""), entry("Sun", ""))
        assertEquals(listOf("Rain", "After rain", "Other"), searchMatches(index, "RAIN").map { it.title })
    }
}
