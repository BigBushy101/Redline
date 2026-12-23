package app.redline.ui.music

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.PlaylistAdd
import androidx.compose.material.icons.automirrored.rounded.PlaylistPlay
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material.icons.rounded.DownloadForOffline
import androidx.compose.material.icons.rounded.ExpandLess
import androidx.compose.material.icons.rounded.ExpandMore
import androidx.compose.material.icons.rounded.LibraryMusic
import androidx.compose.material.icons.rounded.Pause
import androidx.compose.material.icons.rounded.PhoneAndroid
import androidx.compose.material.icons.rounded.PlayArrow
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import app.redline.NavModel
import app.redline.core.HistoryRecord
import app.redline.core.Platform
import app.redline.core.PlaylistSummaryRecord
import app.redline.core.RefreshState
import app.redline.core.fmtDuration
import app.redline.state.MusicState
import app.redline.ui.components.Chips
import app.redline.ui.components.Cover
import app.redline.ui.components.EmptyState
import app.redline.ui.components.GhostButton
import app.redline.ui.components.InputField
import app.redline.ui.components.PagePadding
import app.redline.ui.components.PillButton
import app.redline.ui.components.ReplacementDialog
import app.redline.ui.components.TabHeader
import app.redline.ui.local.LocalModel
import app.redline.ui.local.LocalScreen
import app.redline.ui.local.localTracks
import app.redline.ui.playlists.NameDialog
import app.redline.ui.playlists.PlaylistScreen
import app.redline.ui.playlists.PlaylistsModel
import app.redline.ui.playlists.playlistTracks
import app.redline.ui.saved.SavedModel
import app.redline.ui.saved.SavedScreen
import app.redline.ui.saved.refreshStatus
import app.redline.ui.saved.savedTracks
import app.redline.ui.saved.songs
import app.redline.ui.theme.LocalAccent
import app.redline.ui.theme.RedlineColors
import app.redline.ui.theme.color
import app.redline.ui.theme.icon
import app.redline.ui.theme.label

private enum class Filter(val label: String) { All("All"), Playlists("Playlists"), Saved("Saved"), Phone("On phone") }

/** One row of the list: a playlist, a saved collection, a platform's songs, or the phone's. */
private class MusicSet(
    /** As in [MusicState.playingFrom]. */
    val key: String,
    val filter: Filter,
    val name: String,
    val meta: String,
    val thumbnail: String?,
    val icon: ImageVector,
    val tint: Color,
    val open: () -> Unit,
    val play: (shuffle: Boolean) -> Unit,
    val playable: Boolean = true,
    val refreshing: Boolean = false,
    val keptOffline: Boolean = false,
)

/** The [MusicState.playingFrom] name of the set open on the Music page. */
private fun openSet(nav: NavModel, saved: SavedModel, playlists: PlaylistsModel): String? {
    val playlist = playlists.openId
    val collection = saved.collectionId
    val platform = saved.platform
    return when {
        nav.localOpen -> "local"
        playlist != null -> "playlist:$playlist"
        collection != null -> "collection:$collection"
        platform != null -> "platform:${platform.name}"
        else -> null
    }
}

/** Closes whichever set is open: one is at a time. */
fun closeSets(nav: NavModel, saved: SavedModel, playlists: PlaylistsModel) {
    nav.managing = false
    nav.localOpen = false
    saved.close()
    playlists.close()
}

/**
 * All the music in one list: playlists, saved collections and songs, and the songs on this
 * phone, each with Play. Tapping one opens its songs under it; "Manage" goes on to its own page,
 * where the rest of what can be done with it is.
 */
@Composable
fun MusicScreen(
    nav: NavModel,
    saved: SavedModel,
    playlistsModel: PlaylistsModel,
    local: LocalModel,
    music: MusicState,
    playlists: List<PlaylistSummaryRecord>,
    history: List<HistoryRecord>,
    onAdd: () -> Unit,
) {
    val savedVersion by music.savedVersion.collectAsStateWithLifecycle()
    val playlistsVersion by music.playlistsVersion.collectAsStateWithLifecycle()
    val linkVersion by music.linkCheckVersion.collectAsStateWithLifecycle()
    // Read again after edits and refreshes, when History changes which links have a downloaded
    // copy, and when link checks find dead ones.
    LaunchedEffect(savedVersion) { saved.reloadCollections() }
    LaunchedEffect(saved.platform, saved.collectionId, savedVersion, history, linkVersion) { saved.reload() }
    LaunchedEffect(playlistsModel.openId, playlistsVersion, savedVersion, history, linkVersion) { playlistsModel.reload() }
    LifecycleResumeEffect(Unit) {
        // Songs, or the permission to read them, may have come or gone while away.
        local.permissionChanged()
        local.rescan()
        onPauseOrDispose { }
    }

    // The snapshot changes ten times a second while playing; only these matter here.
    val snapshot = music.snapshot.collectAsStateWithLifecycle()
    val from by music.playingFrom.collectAsStateWithLifecycle()
    val playingSet by remember {
        derivedStateOf { snapshot.value?.takeIf(MusicState::loaded)?.let { s -> s.playlistId?.let { "playlist:$it" } ?: from } }
    }
    val isPlaying by remember { derivedStateOf { snapshot.value?.isPlaying == true } }
    val queue by music.queue.collectAsStateWithLifecycle()

    val opened = openSet(nav, saved, playlistsModel)
    // Without a known set (playing since before a restart), any row of that song is marked.
    val current = queue.firstOrNull { it.isCurrent }?.track?.location?.takeIf { playingSet == null || playingSet == opened }

    // Kept here, above the pages, so the list is where it was on the way back.
    val list = rememberLazyListState()
    var filter by rememberSaveable { mutableStateOf(Filter.All) }
    var query by rememberSaveable { mutableStateOf("") }

    saved.replacing?.let { t ->
        ReplacementDialog(t, search = { saved.findReplacements(t) }, onPick = { saved.replace(t, it) }, onDismiss = { saved.replacing = null })
    }
    playlistsModel.replacing?.let { (i, t) ->
        ReplacementDialog(
            t,
            search = { playlistsModel.findReplacements(t) },
            onPick = { pick -> playlistsModel.openId?.let { playlistsModel.replace(it, i, pick) } },
            onDismiss = { playlistsModel.replacing = null },
        )
    }

    if (opened != null && nav.managing) {
        val back = { nav.managing = false }
        when {
            nav.localOpen -> LocalScreen(local, current, back)
            playlistsModel.openId != null -> PlaylistScreen(playlistsModel, current, back)
            else -> SavedScreen(saved, current, playlists, back)
        }
        return
    }

    val overview by music.savedOverview.collectAsStateWithLifecycle()
    val sets = buildList {
        for (p in playlists) {
            add(
                MusicSet(
                    "playlist:${p.id}", Filter.Playlists, p.name,
                    listOfNotNull("Playlist", songs(p.trackCount.toInt()), p.durationSecs.takeIf { it > 0 }?.let(::fmtDuration)).joinToString(" · "),
                    p.thumbnail, Icons.AutoMirrored.Rounded.PlaylistPlay, LocalAccent.current.base,
                    open = { playlistsModel.open(p.id) },
                    play = { playlistsModel.play(p.id, shuffle = it) },
                    playable = p.trackCount > 0u,
                ),
            )
        }
        add(
            MusicSet(
                "local", Filter.Phone, "On this phone",
                if (local.allowed) songs(local.tracks.size) else "Tap to let Redline see your music",
                null, Icons.Rounded.PhoneAndroid, RedlineColors.Muted,
                open = { nav.localOpen = true },
                play = { local.play(shuffle = it) },
                playable = local.tracks.isNotEmpty(),
            ),
        )
        for (c in saved.collections) {
            add(
                MusicSet(
                    "collection:${c.id}", Filter.Saved, c.name,
                    listOfNotNull(
                        c.platform.label,
                        songs(c.songCount.toInt()),
                        // Only what needs a look: "Synced 1 h ago" is on its own page.
                        refreshStatus(c).takeIf { c.refresh != RefreshState.IDLE || c.syncError != null },
                    ).joinToString(" · "),
                    c.thumbnail, Icons.AutoMirrored.Rounded.PlaylistPlay, c.platform.color,
                    open = { saved.open(c.platform, c.id) },
                    play = { saved.playCollection(c.id, shuffle = it) },
                    playable = c.songCount > 0u,
                    refreshing = c.refresh == RefreshState.RUNNING,
                    keptOffline = c.keepOffline,
                ),
            )
        }
        for (p in overview?.platforms.orEmpty()) {
            add(
                MusicSet(
                    "platform:${p.platform.name}", Filter.Saved, if (p.platform == Platform.OTHER) "From other sites" else "All from ${p.label}", songs(p.songCount.toInt()),
                    null, p.platform.icon, p.platform.color,
                    open = { saved.open(p.platform, null) },
                    play = { saved.playAll(p.platform, shuffle = it) },
                    playable = p.songCount > 0u,
                ),
            )
        }
    }
    val shown = sets.filter { filter == Filter.All || it.filter == filter }

    // Scrolls to a set opened from elsewhere, or whose songs were above or below the screen.
    val show = nav.showSet
    LaunchedEffect(show, shown.map { it.key }) {
        if (show == null) return@LaunchedEffect
        if (show == LIST_TOP) {
            list.requestScrollToItem(0)
            nav.showSet = null
            return@LaunchedEffect
        }
        val at = shown.indexOfFirst { it.key == show }
        when {
            at >= 0 -> {
                list.requestScrollToItem(HEADER_ITEMS + at)
                nav.showSet = null
            }
            sets.any { it.key == show } -> filter = Filter.All
        }
    }

    /** Whether the open set's row has scrolled off the top, so closing it would lose the place. */
    fun scrolledPast(): Boolean {
        val at = shown.indexOfFirst { it.key == opened }
        return at >= 0 && list.firstVisibleItemIndex > HEADER_ITEMS + at
    }

    fun close() {
        if (scrolledPast()) nav.showSet = opened
        closeSets(nav, saved, playlistsModel)
    }

    fun open(set: MusicSet, manage: Boolean = false) {
        if (scrolledPast()) nav.showSet = set.key
        closeSets(nav, saved, playlistsModel)
        set.open()
        nav.managing = manage
    }

    val focus = LocalFocusManager.current
    val searching = query.isNotBlank()
    val index by produceState<List<SearchEntry>?>(null, searching, savedVersion, playlistsVersion, local.tracks) {
        val tracks = local.tracks
        if (searching) value = music.onMusicSlow { searchIndex(it, tracks) }
    }
    val found = remember(index, query) { index?.let { searchMatches(it, query.trim()) } }
    if (opened != null) BackHandler { close() }
    if (searching) BackHandler { query = "" }

    fun pick(action: SearchAction) {
        focus.clearFocus()
        when (action) {
            is SearchAction.PlaySaved -> saved.playAll(action.platform, action.index)
            is SearchAction.PlayPlaylistTrack -> playlistsModel.play(action.id, action.index)
            is SearchAction.PlayLocal -> local.play(action.index)
            is SearchAction.OpenCollection -> {
                closeSets(nav, saved, playlistsModel)
                saved.open(action.platform, action.id)
                nav.showSet = "collection:${action.id}"
                query = ""
            }
            is SearchAction.OpenPlaylist -> {
                closeSets(nav, saved, playlistsModel)
                playlistsModel.open(action.id)
                nav.showSet = "playlist:${action.id}"
                query = ""
            }
        }
    }

    var creating by rememberSaveable { mutableStateOf(false) }
    if (creating) {
        NameDialog("New playlist", "", "Create", onConfirm = {
            closeSets(nav, saved, playlistsModel)
            nav.managing = true // its own page is where songs are added
            playlistsModel.create(it)
        }, onDismiss = { creating = false })
    }

    LazyColumn(Modifier.fillMaxSize(), state = list, contentPadding = PaddingValues(bottom = 24.dp)) {
        // One item: showing a set counts on it (HEADER_ITEMS).
        item(key = "header") {
            Column {
                TabHeader("Your music") {
                    IconButton(onClick = { creating = true }) {
                        Icon(Icons.AutoMirrored.Rounded.PlaylistAdd, contentDescription = "New playlist", tint = RedlineColors.Text)
                    }
                }
                Column(Modifier.padding(horizontal = PagePadding).padding(bottom = 8.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                    InputField(
                        query,
                        { query = it },
                        placeholder = "Songs, playlists, artists",
                        leading = Icons.Rounded.Search,
                        shapeRound = true,
                        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
                        trailing = if (query.isNotEmpty()) {
                            { IconButton(onClick = { query = "" }) { Icon(Icons.Rounded.Close, "Clear search", tint = RedlineColors.Muted) } }
                        } else {
                            null
                        },
                    )
                    if (!searching) Chips(filter, Filter.entries.map { it to it.label }, { filter = it })
                    for (url in saved.saving) Working("Looking up $url…")
                    saved.importing?.let { Working("Importing, $it link${if (it == 1) "" else "s"} to go…") }
                }
            }
        }
        if (searching) {
            searchResults(found, ::pick)
            return@LazyColumn
        }
        for (set in shown) {
            val isOpen = set.key == opened
            val playing = set.key == playingSet
            item(key = set.key) {
                SetRow(
                    set,
                    open = isOpen,
                    current = playing,
                    playing = playing && isPlaying,
                    onOpen = {
                        when {
                            isOpen -> close()
                            // Its page asks for the permission.
                            set.key == "local" && !local.allowed -> open(set, manage = true)
                            else -> open(set)
                        }
                    },
                    onPlay = { if (playing) music.toggle() else set.play(false) },
                )
            }
            if (!isOpen) continue
            item(key = "actions") {
                Row(Modifier.padding(horizontal = PagePadding), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    GhostButton("Shuffle", { set.play(true) }, enabled = set.playable)
                    GhostButton("Manage", { nav.managing = true })
                }
            }
            val playlist = playlistsModel.detail
            val collection = saved.collection
            val all = saved.all
            val platform = saved.platform
            when {
                nav.localOpen -> localTracks(local.tracks.withIndex().toList(), current, local)
                playlist != null -> playlistTracks(playlistsModel, playlist, playlist.tracks.withIndex().toList(), current)
                collection != null -> {
                    val s = collection.summary
                    savedTracks(collection.tracks.withIndex().toList(), s.platform.label, current, { saved.playCollection(s.id, it) }, saved)
                }
                all != null && platform != null ->
                    savedTracks(all.withIndex().toList(), platform.label, current, { saved.playAll(platform, it) }, saved)
                else -> item(key = "loading") {
                    Box(Modifier.fillMaxWidth().padding(16.dp), contentAlignment = Alignment.Center) {
                        CircularProgressIndicator(Modifier.size(24.dp), color = LocalAccent.current.base, strokeWidth = 2.dp)
                    }
                }
            }
        }
        if (shown.none { it.playable }) {
            item(key = "empty") {
                EmptyState(
                    Icons.Rounded.LibraryMusic,
                    "Nothing to play here yet",
                    "Save or download something from a link, or make a playlist.",
                ) { PillButton("Add music", onAdd) }
            }
        }
    }
}

/** For [NavModel.showSet]: the start of the list. */
const val LIST_TOP = "top"

/** The list's items before its first set. */
private const val HEADER_ITEMS = 1

@Composable
private fun Working(text: String) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        CircularProgressIndicator(Modifier.size(16.dp), color = LocalAccent.current.base, strokeWidth = 2.dp)
        Spacer(Modifier.width(10.dp))
        Text(text, style = MaterialTheme.typography.bodySmall, color = RedlineColors.Muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
private fun SetRow(set: MusicSet, open: Boolean, current: Boolean, playing: Boolean, onOpen: () -> Unit, onPlay: () -> Unit) {
    val accent = LocalAccent.current
    Row(
        Modifier
            .fillMaxWidth()
            .background(if (open) RedlineColors.Card else RedlineColors.Bg)
            .clickable(onClickLabel = if (open) "Close" else "Show songs", onClick = onOpen)
            .padding(start = PagePadding, end = 8.dp, top = 6.dp, bottom = 6.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Cover(set.thumbnail, set.icon, size = 56.dp, tint = set.tint)
        Spacer(Modifier.width(12.dp))
        Column(Modifier.weight(1f)) {
            Text(
                set.name,
                style = MaterialTheme.typography.titleMedium,
                color = if (current) accent.hover else RedlineColors.Text,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                Text(
                    set.meta,
                    Modifier.weight(1f, fill = false),
                    style = MaterialTheme.typography.bodySmall,
                    color = RedlineColors.Muted,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (set.refreshing) {
                    CircularProgressIndicator(Modifier.size(12.dp), color = accent.base, strokeWidth = 2.dp)
                } else if (set.keptOffline) {
                    Icon(Icons.Rounded.DownloadForOffline, "Kept offline", tint = accent.base, modifier = Modifier.size(14.dp))
                }
            }
        }
        Icon(if (open) Icons.Rounded.ExpandLess else Icons.Rounded.ExpandMore, contentDescription = null, tint = RedlineColors.Muted)
        IconButton(onClick = onPlay, enabled = set.playable) {
            Box(
                Modifier.size(40.dp).background(if (set.playable) RedlineColors.Text else RedlineColors.Elevated, CircleShape),
                contentAlignment = Alignment.Center,
            ) {
                Icon(
                    if (playing) Icons.Rounded.Pause else Icons.Rounded.PlayArrow,
                    if (playing) "Pause ${set.name}" else "Play ${set.name}",
                    tint = if (set.playable) RedlineColors.Black else RedlineColors.Subtle,
                )
            }
        }
    }
}
