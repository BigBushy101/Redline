package app.redline.ui.music

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.QueueMusic
import androidx.compose.material.icons.rounded.Bookmarks
import androidx.compose.material.icons.rounded.MusicNote
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.redline.core.Music
import app.redline.core.Platform
import app.redline.core.TrackRecord
import app.redline.core.platformLabel
import app.redline.ui.components.PagePadding
import app.redline.ui.saved.songs
import app.redline.ui.theme.LocalAccent
import app.redline.ui.theme.RedlineColors

sealed interface SearchAction {
    data class PlaySaved(val platform: Platform, val index: Int) : SearchAction
    data class OpenCollection(val platform: Platform, val id: ULong) : SearchAction
    data class OpenPlaylist(val id: ULong) : SearchAction
    data class PlayPlaylistTrack(val id: ULong, val index: Int) : SearchAction
    data class PlayLocal(val index: Int) : SearchAction
}

data class SearchEntry(val title: String, val meta: String, val icon: ImageVector, val action: SearchAction)

/** Everything the search box looks through; reads the whole library, so off the main thread. */
fun searchIndex(m: Music, local: List<TrackRecord>): List<SearchEntry> = buildList {
    for (p in m.playlists()) {
        add(SearchEntry(p.name, "Playlist · " + songs(p.trackCount.toInt()), Icons.AutoMirrored.Rounded.QueueMusic, SearchAction.OpenPlaylist(p.id)))
        m.playlist(p.id)?.tracks?.forEachIndexed { i, t ->
            add(SearchEntry(t.title, withArtist(p.name, t.artist), Icons.Rounded.MusicNote, SearchAction.PlayPlaylistTrack(p.id, i)))
        }
    }
    for (p in m.savedOverview().platforms) {
        for (c in m.savedPlatform(p.platform).collections) {
            add(SearchEntry(c.name, platformLabel(c.platform) + " · " + songs(c.songCount.toInt()), Icons.Rounded.Bookmarks, SearchAction.OpenCollection(c.platform, c.id)))
        }
        m.savedAllSongs(p.platform).forEachIndexed { i, item ->
            val meta = p.label + if (item.removed) " · removed" else ""
            add(SearchEntry(item.track.title, withArtist(meta, item.track.artist), Icons.Rounded.MusicNote, SearchAction.PlaySaved(p.platform, i)))
        }
    }
    local.forEachIndexed { i, t ->
        add(SearchEntry(t.title, withArtist("On this phone", t.artist), Icons.Rounded.PhoneAndroid, SearchAction.PlayLocal(i)))
    }
}

/** The entries matching [query], titles that start with it first. */
fun searchMatches(index: List<SearchEntry>, query: String): List<SearchEntry> =
    index.mapNotNull { e -> rank(e.title, e.meta, query)?.let { it to e } }
        .sortedWith(compareBy({ it.first }, { it.second.title.lowercase() }))
        .take(40)
        .map { it.second }

/** The matches as rows; [found] is null while the library is still being read. */
fun LazyListScope.searchResults(found: List<SearchEntry>?, onPick: (SearchAction) -> Unit) {
    if (found.isNullOrEmpty()) {
        item {
            Row(Modifier.padding(PagePadding), verticalAlignment = Alignment.CenterVertically) {
                if (found == null) {
                    CircularProgressIndicator(Modifier.size(16.dp), color = LocalAccent.current.base, strokeWidth = 2.dp)
                    Spacer(Modifier.width(8.dp))
                }
                Text(if (found == null) "Reading your library…" else "No matches in your music.", color = RedlineColors.Muted)
            }
        }
        return
    }
    items(found) { entry ->
        Row(
            Modifier.fillMaxWidth().clickable { onPick(entry.action) }.padding(horizontal = PagePadding, vertical = 10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Icon(entry.icon, contentDescription = null, tint = LocalAccent.current.base, modifier = Modifier.size(22.dp))
            Spacer(Modifier.width(12.dp))
            Column(Modifier.weight(1f)) {
                Text(entry.title, style = MaterialTheme.typography.bodyLarge, color = RedlineColors.Text, maxLines = 1, overflow = TextOverflow.Ellipsis)
                Text(entry.meta, style = MaterialTheme.typography.bodySmall, color = RedlineColors.Muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

private fun withArtist(meta: String, artist: String?): String =
    if (artist.isNullOrBlank()) meta else "$artist · $meta"

private fun rank(title: String, meta: String, query: String): Int? = when {
    title.startsWith(query, ignoreCase = true) -> 0
    title.contains(query, ignoreCase = true) -> 1
    meta.contains(query, ignoreCase = true) -> 2
    else -> null
}
