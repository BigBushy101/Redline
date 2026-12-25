package app.redline.ui.saved

import android.app.Application
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.viewModelScope
import app.redline.RedlineApp
import app.redline.core.AccountPlaylistRecord
import app.redline.core.CollectionRecord
import app.redline.core.CollectionSummaryRecord
import app.redline.core.Platform
import app.redline.core.RedlineException
import app.redline.core.ReplacementRecord
import app.redline.core.ReviewRecord
import app.redline.core.SavedPlatformPageRecord
import app.redline.core.SavedTrackRecord
import app.redline.core.TrackRecord
import app.redline.state.MusicState
import app.redline.ui.components.dead
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/** What the Saved pages (and the Save buttons elsewhere) tell the user. */
sealed interface SavedMessage {
    data class Info(val text: String) : SavedMessage
    data class Error(val text: String) : SavedMessage
    /** A link was saved; "View" opens where it went. */
    data class Saved(val text: String, val platform: Platform, val collection: ULong?) : SavedMessage
    /** Downloads for offline were queued. */
    data class Downloading(val text: String) : SavedMessage
}

/**
 * Saved on the Music page (the desktop's `SavedPage`): which collection or "All songs" is
 * open, the links being looked up to save, and the edits, which go to the core through
 * [MusicState]. Refreshes run in the core; their progress comes back in the records.
 */
class SavedModel(app: Application, private val saved: SavedStateHandle) : AndroidViewModel(app) {
    private val state = (app as RedlineApp).state
    private val music: MusicState? get() = state.music

    /** The platform of what's open on the Music page, or null when nothing of Saved's is. */
    var platform by mutableStateOf(saved.get<String>(KEY_PLATFORM)?.let { n -> Platform.entries.firstOrNull { it.name == n } })
        private set
    /** The open collection; null with a [platform] is that platform's "All songs". */
    var collectionId by mutableStateOf(saved.get<Long>(KEY_COLLECTION)?.toULong())
        private set

    /** Every platform's collections, for the Music page's list. */
    var collections by mutableStateOf<List<CollectionSummaryRecord>>(emptyList())
        private set

    /** The open platform's page, collection and "All songs", as last read. */
    var page by mutableStateOf<SavedPlatformPageRecord?>(null)
        private set
    var collection by mutableStateOf<CollectionRecord?>(null)
        private set
    var all by mutableStateOf<List<SavedTrackRecord>?>(null)
        private set

    /** Links being looked up to save. */
    var saving by mutableStateOf<List<String>>(emptyList())
        private set

    /** A link shared to "Save to Redline" while the core was still starting. */
    private var pendingShare: String? = null

    /** Links of an imported list still to look up and save, while an import runs. */
    var importing by mutableStateOf<Int?>(null)
        private set

    /** The account's playlists, or why they couldn't be read; both null until they're read. */
    var account by mutableStateOf<List<AccountPlaylistRecord>?>(null)
        private set
    var accountError by mutableStateOf<String?>(null)
        private set
    /** Why some of the last ones ticked couldn't be saved. */
    var accountProblem by mutableStateOf<String?>(null)
        private set
    /** Links of the ones ticked to keep in sync. */
    var accountPicked by mutableStateOf<Set<String>>(emptySet())
        private set
    private var accountJob: Job? = null

    /** The song "Find replacement…" is open for. */
    var replacing by mutableStateOf<TrackRecord?>(null)
    /** The collection "Fix unavailable" is searching for. */
    var fixing by mutableStateOf<ULong?>(null)
        private set
    /** What it found no clear match for, to review: the collection and its songs. */
    var review by mutableStateOf<Pair<ULong, List<ReviewRecord>>?>(null)
        private set
    /** The collection whose links were last sent to be checked, and how long it was then. */
    private var checked: Pair<ULong, Int>? = null

    private val _messages = Channel<SavedMessage>(Channel.BUFFERED)
    val messages = _messages.receiveAsFlow()

    // ---- Where we are -------------------------------------------------------------------

    /** Opens collection [id], or everything saved from [p] when it's null. */
    fun open(p: Platform, id: ULong?) {
        if (platform != p) page = null
        if (collectionId != id) collection = null
        all = null
        platform = p
        collectionId = id
        saved[KEY_PLATFORM] = p.name
        if (id != null) saved[KEY_COLLECTION] = id.toLong() else saved.remove<Long>(KEY_COLLECTION)
        reload()
    }

    fun close() {
        platform = null
        collectionId = null
        page = null
        collection = null
        all = null
        saved.remove<String>(KEY_PLATFORM)
        saved.remove<Long>(KEY_COLLECTION)
    }

    /** Reads the list of collections again (after Saved changed). */
    fun reloadCollections() {
        val music = music ?: return
        viewModelScope.launch {
            collections = music.onMusic { m -> m.savedOverview().platforms.flatMap { m.savedPlatform(it.platform).collections } }
        }
    }

    /** Reads what's open again (after Saved changed, or History changed what's offline). */
    fun reload() {
        val p = platform ?: return
        val music = music ?: return
        val id = collectionId
        viewModelScope.launch {
            val (pageRead, collectionRead, allRead) = music.onMusic { m ->
                Triple(m.savedPlatform(p), id?.let { m.savedCollection(it) }, if (id == null) m.savedAllSongs(p) else null)
            }
            if (platform != p || collectionId != id) return@launch
            // Removed, here or elsewhere.
            if (if (id == null) allRead.isNullOrEmpty() else collectionRead == null) {
                close()
                return@launch
            }
            page = pageRead
            all = allRead
            collection = collectionRead
            if (id != null && collectionRead != null) linksOpened(id, collectionRead)
        }
    }

    // ---- Saving -------------------------------------------------------------------------

    fun isSaving(url: String) = url.trim() in saving

    /** Looks a link up and saves it: a playlist as a collection, anything else as a song. */
    fun saveLink(url: String) {
        val link = url.trim()
        if (link.isEmpty() || link in saving) return
        val music = music ?: return
        saving = saving + link
        viewModelScope.launch {
            try {
                val out = music.onMusicSlow { it.saveLink(link) }
                music.act { } // Saved changed
                state.act { } // and new songs of a kept-offline collection may be queued
                _messages.send(SavedMessage.Saved(out.message, out.platform, out.collectionId))
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error(e.message ?: "Couldn't save that link."))
            } finally {
                saving = saving - link
            }
        }
    }

    /** A link shared to "Save to Redline": saved now, or once the core is ready. */
    fun shareSave(link: String) {
        val l = link.trim()
        if (l.isEmpty()) return
        if (music == null) pendingShare = l else saveLink(l)
    }

    /** A link shared while the core was starting is saved once the player is up. */
    fun onMusicReady() {
        val l = pendingShare ?: return
        pendingShare = null
        if (music != null) saveLink(l)
    }

    /**
     * Saves a link being downloaded, so it's in Saved under its platform too. Nothing is said
     * unless saving fails; saving it again is a no-op.
     */
    fun saveQuietly(url: String) {
        val link = url.trim()
        if (link.isEmpty() || link in saving) return
        val music = music ?: return
        saving = saving + link
        viewModelScope.launch {
            try {
                music.onMusicSlow { it.saveLink(link) }
                music.act { } // Saved changed
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error("Couldn't save it to Saved: ${e.message ?: "the lookup failed"}"))
            } finally {
                saving = saving - link
            }
        }
    }

    // ---- The YouTube account ------------------------------------------------------------

    fun loadAccount() {
        val music = music ?: return
        accountJob?.cancel()
        accountJob = viewModelScope.launch {
            try {
                // In line behind a sign-in that was only just set.
                state.onEngine { }
                val read = music.onMusicSlow { it.accountPlaylists() }
                // yt-dlp can't be stopped part-way; an older sign-in's answer is dropped here.
                ensureActive()
                account = read
            } catch (e: RedlineException) {
                ensureActive()
                accountError = e.message ?: "Couldn't read your playlists."
            }
        }
    }

    /** Back to nothing read; the page reads it again. */
    fun forgetAccount() {
        accountJob?.cancel()
        account = null
        accountError = null
        accountProblem = null
        accountPicked = emptySet()
    }

    fun pickAccount(url: String, on: Boolean) {
        accountPicked = if (on) accountPicked + url else accountPicked - url
    }

    /** Saves the ticked playlists, in the page's order. */
    fun syncPicked() {
        val music = music ?: return
        val picked = account.orEmpty().map { it.url }.filter { it in accountPicked }
        if (picked.isEmpty() || importing != null) return
        accountPicked = emptySet()
        accountProblem = null
        importing = picked.size
        viewModelScope.launch {
            try {
                accountProblem = saveAll(music, picked, skipped = 0)
            } finally {
                importing = null
            }
        }
    }

    // ---- Export and import --------------------------------------------------------------

    /** Writes all of Saved, as a Redline export, to the document the user created. */
    fun exportTo(uri: Uri) {
        val music = music ?: return
        viewModelScope.launch {
            try {
                val json = music.onMusicSlow { it.exportSaved() }
                withContext(Dispatchers.IO) {
                    val resolver = getApplication<Application>().contentResolver
                    (resolver.openOutputStream(uri, "wt") ?: error("it couldn't be opened")).use { it.write(json.toByteArray()) }
                }
                val o = music.onMusicSlow { it.savedOverview() }
                _messages.send(SavedMessage.Info("Exported ${o.collectionCount} collection${if (o.collectionCount == 1u) "" else "s"} and ${songs(o.songCount.toInt())}"))
            } catch (e: Exception) {
                _messages.send(SavedMessage.Error("Couldn't export: ${e.message ?: "the file couldn't be written"}"))
            }
        }
    }

    /**
     * Imports a Redline export (merged in, nothing saved twice) or a text file of links, one
     * per line, which are looked up and saved one at a time.
     */
    fun importFrom(uri: Uri) {
        val music = music ?: return
        if (importing != null) return
        viewModelScope.launch {
            try {
                val text = withContext(Dispatchers.IO) {
                    val resolver = getApplication<Application>().contentResolver
                    (resolver.openInputStream(uri) ?: error("it couldn't be opened")).use { it.readBytes().decodeToString() }
                }
                val out = music.onMusicSlow { it.importSaved(text) }
                music.act { } // Saved changed
                state.act { } // and kept-offline collections may have queued downloads
                if (out.links.isEmpty()) {
                    _messages.send(SavedMessage.Info(out.message))
                    return@launch
                }
                saveAll(music, out.links, out.skipped.toInt())
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error(e.message ?: "Couldn't import that file."))
            } catch (e: Exception) {
                _messages.send(SavedMessage.Error("Couldn't read that file: ${e.message ?: "it couldn't be opened"}"))
            } finally {
                importing = null
            }
        }
    }

    /**
     * Looks up and saves [links] one at a time, then says how it went. [skipped] more
     * were saved already. Returns why any couldn't be saved.
     */
    private suspend fun saveAll(music: MusicState, links: List<String>, skipped: Int): String? {
        _messages.send(SavedMessage.Info("Saving ${links(links.size)}…"))
        var saved = 0
        var failed = 0
        val why = linkedSetOf<String>()
        importing = links.size
        for ((i, link) in links.withIndex()) {
            try {
                music.onMusicSlow { it.saveLink(link) }
                saved++
                music.act { }
            } catch (e: RedlineException) {
                failed++
                e.message?.lineSequence()?.firstOrNull { it.isNotBlank() }?.let(why::add)
            }
            importing = links.size - i - 1
        }
        state.act { } // new songs of a kept-offline collection may be queued
        val parts = buildString {
            append(
                when {
                    saved == 0 -> "Couldn't look up ${links(failed)}"
                    failed == 0 -> "Imported ${links(saved)}"
                    else -> "Imported ${links(saved)}; $failed couldn't be looked up"
                },
            )
            if (skipped > 0) append(" ($skipped saved already)")
            why.firstOrNull()?.let { append(". $it") }
        }
        _messages.send(SavedMessage.Info(parts))
        return why.joinToString("\n").ifEmpty { null }
    }

    // ---- Collections --------------------------------------------------------------------

    fun refresh(id: ULong) = refreshing { it.refreshCollection(id) }

    fun refreshAll(p: Platform) = refreshing { it.refreshPlatform(p) }

    private fun refreshing(call: (app.redline.core.Music) -> Unit) {
        val music = music ?: return
        viewModelScope.launch {
            try {
                music.onMusic(call)
                music.act { }
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error(e.message ?: "Couldn't refresh."))
            }
        }
    }

    fun rename(id: ULong, name: String) {
        if (name.isBlank()) return
        music?.act { it.renameCollection(id, name.trim()) }
    }

    fun remove(id: ULong) {
        if (collectionId == id) close()
        music?.act { it.removeCollection(id) }
    }

    fun clearRemoved(id: ULong) {
        music?.act { it.clearRemoved(id) }
    }

    /** Turning it on downloads everything not downloaded yet, straight away. */
    fun setKeepOffline(id: ULong, on: Boolean) {
        val music = music ?: return
        viewModelScope.launch {
            try {
                val n = music.onMusic { it.setKeepOffline(id, on) }.toInt()
                music.act { }
                if (!on) return@launch
                state.act { } // show the jobs in the queue now
                _messages.send(
                    if (n == 0) {
                        SavedMessage.Info("Everything here is downloaded or on its way")
                    } else {
                        SavedMessage.Downloading("Downloading ${songs(n)} for offline")
                    },
                )
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error(e.message ?: "Couldn't keep it offline."))
            }
        }
    }

    /** "Copy to playlist…": into [playlist], or a new one called [newName]. */
    fun copyToPlaylist(id: ULong, playlist: ULong?, newName: String? = null) {
        val music = music ?: return
        viewModelScope.launch {
            val target = music.editPlaylistsNow { m ->
                val into = playlist ?: newName?.trim()?.takeIf { it.isNotEmpty() }?.let { m.createPlaylist(it) }
                m.copyCollectionToPlaylist(id, into)
            }
            val name = music.playlists.value.firstOrNull { it.id == target }?.name ?: "the playlist"
            _messages.send(SavedMessage.Info("Copied to $name"))
        }
    }

    // ---- Dead links ---------------------------------------------------------------------

    /** Opened, or songs came in: check the links nobody checked lately, and auto-fix. */
    private fun linksOpened(id: ULong, c: CollectionRecord) {
        val music = music ?: return
        val tracks = c.tracks.map { it.track }
        if (checked != id to tracks.size) {
            checked = id to tracks.size
            music.act { it.checkLinks(tracks) }
        }
        // With the auto-replace setting on, a collection with dead songs is fixed once a session.
        if (state.settings.value?.autoReplaceDead == true && fixing == null && tracks.any { it.dead } &&
            music.autoFixed.add("collection:$id")
        ) {
            fixUnavailable(id, quiet = true)
        }
    }

    /** Other uploads of a track's song, for "Find replacement…" (blocks on the IO dispatcher). */
    suspend fun findReplacements(track: TrackRecord): List<ReplacementRecord> =
        music?.onMusicSlow { it.findReplacements(track) }.orEmpty()

    /** Swaps [pick] in for every saved copy of [track], keeping its title and place. */
    fun replace(track: TrackRecord, pick: ReplacementRecord) {
        val music = music ?: return
        viewModelScope.launch {
            val done = music.onMusic { it.replaceSavedTrack(track.location, pick) }
            music.act { } // Saved changed
            _messages.send(if (done) SavedMessage.Info("Replaced with “${pick.title}”") else SavedMessage.Error("That song isn't saved any more."))
        }
    }

    /**
     * "Fix unavailable": searches for each dead song, swaps in the clear matches and opens the
     * review for the rest. [quiet] (the auto-replace setting) only swaps, saying nothing.
     */
    fun fixUnavailable(id: ULong, quiet: Boolean = false) {
        val music = music ?: return
        if (fixing != null) return
        fixing = id
        viewModelScope.launch {
            try {
                val report = music.onMusicSlow { it.fixUnavailableCollection(id) }
                music.act { }
                if (quiet) return@launch
                val n = report.fixed.toInt()
                _messages.send(SavedMessage.Info(if (n == 0 && report.review.isNotEmpty()) "No clear matches; pick from what was found" else "Fixed $n"))
                if (report.review.isNotEmpty()) review = id to report.review
            } catch (e: RedlineException) {
                if (!quiet) _messages.send(SavedMessage.Error(e.message ?: "Couldn't look for replacements."))
            } finally {
                fixing = null
            }
        }
    }

    fun closeReview() {
        review = null
    }

    // ---- Playing and songs --------------------------------------------------------------

    fun playCollection(id: ULong, index: Int = 0, shuffle: Boolean = false) {
        music?.playFrom("collection:$id") { it.playCollection(id, index.toUInt(), shuffle) }
    }

    fun playAll(p: Platform, index: Int = 0, shuffle: Boolean = false) {
        music?.playFrom("platform:${p.name}") { it.playSavedSongs(p, index.toUInt(), shuffle) }
    }

    fun playNext(track: TrackRecord) {
        music?.act { it.playNext(listOf(track)) }
        viewModelScope.launch { _messages.send(SavedMessage.Info("“${track.title}” plays next")) }
    }

    fun queue(track: TrackRecord) {
        music?.act { it.queueTracks(listOf(track)) }
        viewModelScope.launch { _messages.send(SavedMessage.Info("Added “${track.title}” to the queue")) }
    }

    fun removeSong(track: TrackRecord) {
        music?.act { it.removeSavedSong(track.location) }
    }

    fun downloadForOffline(track: TrackRecord) {
        val music = music ?: return
        viewModelScope.launch {
            try {
                music.onMusic { it.downloadForOffline(track) }
                state.act { }
                _messages.send(SavedMessage.Downloading("Downloading “${track.title}” for offline"))
            } catch (e: RedlineException) {
                _messages.send(SavedMessage.Error(e.message ?: "Couldn't queue that download."))
            }
        }
    }

    private companion object {
        const val KEY_PLATFORM = "saved-platform"
        const val KEY_COLLECTION = "saved-collection"
    }
}

/** "1 song", "12 songs". */
fun songs(n: Int) = "$n song${if (n == 1) "" else "s"}"

private fun links(n: Int) = "$n link${if (n == 1) "" else "s"}"
