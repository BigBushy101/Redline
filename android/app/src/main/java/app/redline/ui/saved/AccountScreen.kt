package app.redline.ui.saved

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.redline.ui.components.BackRow
import app.redline.ui.components.GhostButton
import app.redline.ui.components.PageHeader
import app.redline.ui.components.PagePadding
import app.redline.ui.components.PillButton
import app.redline.ui.components.SectionCard
import app.redline.ui.components.ToggleRow
import app.redline.ui.settings.SignInDialog
import app.redline.ui.theme.LocalAccent
import app.redline.ui.theme.RedlineColors

/**
 * Picks the signed-in YouTube account's liked music and playlists to keep in Music
 * (src/ui/account.rs). Saved, they refresh like any other collection; nothing is changed on
 * YouTube.
 */
@Composable
fun AccountScreen(model: SavedModel, signedIn: Boolean, onSignedIn: (String) -> Unit, onBack: () -> Unit) {
    BackHandler(onBack = onBack)
    var signingIn by remember { mutableStateOf(false) }
    var switching by remember { mutableStateOf(false) }
    if (signingIn || switching) {
        SignInDialog(
            onSignedIn = { path ->
                signingIn = false
                switching = false
                onSignedIn(path)
                // The same file as before when signing in again, so nothing else would reload.
                model.forgetAccount()
            },
            onDismiss = {
                signingIn = false
                switching = false
            },
            switchChannel = switching,
        )
    }
    val lists = model.account
    val error = model.accountError
    LaunchedEffect(signedIn, lists == null && error == null) {
        if (signedIn && lists == null && error == null) model.loadAccount()
    }
    // Each one saved shows as in your music right away.
    LaunchedEffect(model.importing) { model.reloadCollections() }
    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 32.dp)) {
        item {
            BackRow("Add", onBack)
            PageHeader(
                "YouTube",
                "From your account",
                "Pick what to keep in your music. New songs show up here when it refreshes; nothing is changed on YouTube.",
            )
            Spacer(Modifier.height(16.dp))
        }
        when {
            !signedIn -> item {
                Column(Modifier.padding(horizontal = PagePadding)) {
                    SectionCard(title = "Sign in first", subtitle = "Redline reads your playlists with your YouTube sign-in, which stays on this phone.") {
                        PillButton("Sign in to YouTube", { signingIn = true })
                    }
                }
            }
            error != null -> item {
                Column(Modifier.padding(horizontal = PagePadding), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text(error, color = RedlineColors.Text)
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        GhostButton("Try again", model::forgetAccount)
                        GhostButton("Sign in again", { signingIn = true })
                    }
                }
            }
            lists == null -> item {
                Row(Modifier.padding(horizontal = PagePadding), verticalAlignment = Alignment.CenterVertically) {
                    CircularProgressIndicator(Modifier.size(20.dp), color = LocalAccent.current.base, strokeWidth = 2.dp)
                    Spacer(Modifier.width(12.dp))
                    Text("Reading your playlists…", color = RedlineColors.Muted)
                }
            }
            else -> {
                item {
                    val n = model.accountPicked.size
                    val left = model.importing
                    Row(
                        Modifier.padding(horizontal = PagePadding).padding(bottom = 8.dp),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        PillButton(
                            when {
                                left != null -> "Saving, $left to go…"
                                n == 0 -> "Keep in sync"
                                else -> "Keep $n in sync"
                            },
                            model::syncPicked,
                            Modifier.weight(1f),
                            enabled = n > 0 && left == null,
                        )
                        GhostButton("Reload", model::forgetAccount)
                    }
                    GhostButton("Switch channel", { switching = true }, Modifier.padding(horizontal = PagePadding).padding(bottom = 8.dp))
                    model.accountProblem?.let {
                        Text(it, Modifier.padding(horizontal = PagePadding, vertical = 8.dp), color = LocalAccent.current.hover, style = MaterialTheme.typography.bodySmall)
                    }
                }
                items(lists, key = { it.url }) { l ->
                    Column(Modifier.padding(horizontal = PagePadding, vertical = 4.dp)) {
                        if (l.saved || model.collections.any { it.url == l.url }) {
                            Row(Modifier.fillMaxWidth().padding(vertical = 12.dp), verticalAlignment = Alignment.CenterVertically) {
                                Column(Modifier.weight(1f)) {
                                    Text(l.title, style = MaterialTheme.typography.bodyMedium, color = RedlineColors.Text)
                                    Text("In your music", style = MaterialTheme.typography.bodySmall, color = RedlineColors.Subtle)
                                }
                                Icon(Icons.Rounded.CheckCircle, contentDescription = null, tint = LocalAccent.current.base)
                            }
                        } else {
                            ToggleRow(l.title, l.url in model.accountPicked, { on -> model.pickAccount(l.url, on) })
                        }
                    }
                }
            }
        }
    }
}
