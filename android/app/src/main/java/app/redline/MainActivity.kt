package app.redline

import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.IntentCompat
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import app.redline.ui.RedlineRoot
import app.redline.ui.Tab
import app.redline.ui.batch.BatchModel
import app.redline.ui.convert.ConvertModel
import app.redline.ui.download.DownloadModel
import app.redline.ui.local.LocalModel
import app.redline.ui.playlists.PlaylistsModel
import app.redline.ui.saved.SavedModel
import app.redline.ui.theme.RedlineTheme
import app.redline.util.linkFromShare

/** The one activity: the bottom-bar pages, and where shared links and files come in. */
class MainActivity : ComponentActivity() {
    private val nav: NavModel by viewModels()
    private val download: DownloadModel by viewModels()
    private val batch: BatchModel by viewModels()
    private val convert: ConvertModel by viewModels()
    private val playlists: PlaylistsModel by viewModels()
    private val saved: SavedModel by viewModels()
    private val local: LocalModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The app is always dark, so the system's icons are always light.
        enableEdgeToEdge(SystemBarStyle.dark(Color.TRANSPARENT), SystemBarStyle.dark(Color.TRANSPARENT))
        // A recreated activity (rotation) already handled its intent.
        if (savedInstanceState == null) handle(intent)
        val state = (application as RedlineApp).state
        setContent {
            RedlineTheme {
                RedlineRoot(state, download, batch, convert, playlists, saved, local, nav)
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent?) {
        when {
            intent == null -> Unit
            // A QR handed over from the desktop: show its links in the Batch inbox.
            intent.data?.let { it.scheme == "redline" && it.host == "handoff" } == true -> {
                val links = intent.data?.getQueryParameter("links")
                if (!links.isNullOrBlank()) {
                    nav.openAdd()
                    batch.openWith(links)
                }
            }
            // A link shared to one of the two share targets: save it, or download it right away.
            intent.getStringExtra(EXTRA_SHARE_MODE) != null -> {
                val link = linkFromShare(intent.getCharSequenceExtra(Intent.EXTRA_TEXT))
                if (link == null) {
                    Toast.makeText(this, R.string.share_no_link, Toast.LENGTH_SHORT).show()
                    return
                }
                nav.playerOpen = false
                when (intent.getStringExtra(EXTRA_SHARE_MODE)) {
                    SHARE_SAVE -> {
                        nav.tab = Tab.Music
                        saved.shareSave(link)
                    }
                    SHARE_DOWNLOAD -> {
                        nav.openAdd()
                        batch.open = false
                        download.shareDownload(link)
                    }
                }
            }
            // Videos, songs and pictures shared from the gallery, a file manager...: Convert them.
            isMedia(intent.type) && (intent.action == Intent.ACTION_SEND || intent.action == Intent.ACTION_SEND_MULTIPLE) -> {
                val uris = if (intent.action == Intent.ACTION_SEND) {
                    listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
                } else {
                    IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
                }
                if (uris.isEmpty()) return
                nav.openAdd(convert = true)
                convert.addUris(uris)
            }
            intent.action == Intent.ACTION_SEND && intent.type?.startsWith("text/") == true -> {
                val text = intent.getStringExtra(Intent.EXTRA_TEXT) ?: return
                nav.openAdd()
                batch.open = false
                download.shared(text)
            }
            intent.getBooleanExtra(EXTRA_OPEN_QUEUE, false) -> nav.tab = Tab.Activity
            intent.getBooleanExtra(EXTRA_OPEN_PLAYER, false) -> nav.playerOpen = true
        }
    }

    /** Whether a shared item's MIME type (e.g. video/mp4) is one Convert takes. */
    private fun isMedia(type: String?): Boolean {
        val top = type?.substringBefore('/') ?: return false
        return top == "audio" || top == "video" || top == "image"
    }

    companion object {
        /** Set by the share receivers: save the link, or download it right away. */
        const val EXTRA_SHARE_MODE = "app.redline.SHARE_MODE"
        const val SHARE_SAVE = "save"
        const val SHARE_DOWNLOAD = "download"
        /** Set by the notifications: open on the Activity page. */
        const val EXTRA_OPEN_QUEUE = "app.redline.OPEN_QUEUE"
        /** Set by the player's notification: show the full player. */
        const val EXTRA_OPEN_PLAYER = "app.redline.OPEN_PLAYER"
    }
}

/**
 * The selected page, what's open on it and whether the full player is up, surviving rotation
 * and process death.
 */
class NavModel(private val saved: SavedStateHandle) : ViewModel() {
    private var current by mutableStateOf(saved.get<String>(KEY)?.let(::tabNamed) ?: Tab.Music)
    private var before by mutableStateOf(saved.get<String>(KEY_BACK)?.let(::tabNamed) ?: Tab.Music)
    private var player by mutableStateOf(saved.get<Boolean>(KEY_PLAYER) ?: false)
    private var manage by mutableStateOf(saved.get<Boolean>(KEY_MANAGE) ?: false)
    private var local by mutableStateOf(saved.get<Boolean>(KEY_LOCAL) ?: false)
    private var convert by mutableStateOf(saved.get<Boolean>(KEY_CONVERT) ?: false)
    private var account by mutableStateOf(saved.get<Boolean>(KEY_ACCOUNT) ?: false)

    var tab: Tab
        get() = current
        set(value) {
            // Settings isn't in the bottom bar; Back from it returns to the page it was opened on.
            if (value == Tab.Settings && current != Tab.Settings) {
                before = current
                saved[KEY_BACK] = current.name
            }
            current = value
            saved[KEY] = value.name
        }

    /** The page Settings was opened from. */
    val backFromSettings: Tab get() = before

    var playerOpen: Boolean
        get() = player
        set(value) {
            player = value
            saved[KEY_PLAYER] = value
        }

    /** Whether the set open on the Music page shows its own page, rather than its songs in the list. */
    var managing: Boolean
        get() = manage
        set(value) {
            manage = value
            saved[KEY_MANAGE] = value
        }

    /** "On this phone" is the set open on the Music page. */
    var localOpen: Boolean
        get() = local
        set(value) {
            local = value
            saved[KEY_LOCAL] = value
        }

    /** The Add page shows Convert. */
    var convertOpen: Boolean
        get() = convert
        set(value) {
            convert = value
            saved[KEY_CONVERT] = value
        }

    /** The Add page shows the YouTube account's playlists. */
    var accountOpen: Boolean
        get() = account
        set(value) {
            account = value
            saved[KEY_ACCOUNT] = value
        }

    /** A set the Music page should scroll to, once it's listed. */
    var showSet by mutableStateOf<String?>(null)

    fun openAdd(convert: Boolean = false) {
        convertOpen = convert
        accountOpen = false
        tab = Tab.Add
    }

    private fun tabNamed(name: String) = Tab.entries.firstOrNull { it.name == name }

    private companion object {
        const val KEY = "tab"
        const val KEY_BACK = "tab-before-settings"
        const val KEY_PLAYER = "player-open"
        const val KEY_MANAGE = "managing-set"
        const val KEY_LOCAL = "local-open"
        const val KEY_CONVERT = "convert-open"
        const val KEY_ACCOUNT = "account-open"
    }
}
