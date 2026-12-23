package app.redline.ui.activity

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.History
import androidx.compose.material.icons.rounded.Search
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.redline.core.HistoryRecord
import app.redline.core.JobRecord
import app.redline.core.JobState
import app.redline.ui.components.EmptyState
import app.redline.ui.components.InputField
import app.redline.ui.components.PagePadding
import app.redline.ui.components.PillButton
import app.redline.ui.components.TabHeader
import app.redline.ui.theme.LocalAccent
import app.redline.ui.theme.RedlineColors

/**
 * Downloads and conversions in one list: under way, then the ones that didn't finish, then
 * everything that did (the desktop's Queue and History pages).
 */
@Composable
fun ActivityScreen(
    jobs: List<JobRecord>,
    history: List<HistoryRecord>,
    onJob: (QueueAction) -> Unit,
    onEntry: (HistoryAction) -> Unit,
    onAdd: () -> Unit,
) {
    val active = jobs.filter { it.state.active() }
    // Finished jobs are in the history already.
    val stopped = jobs.filter { !it.state.active() && it.state != JobState.DONE }
    var errorShown by remember { mutableStateOf<JobRecord?>(null) }
    var confirmClear by rememberSaveable { mutableStateOf(false) }
    var search by rememberSaveable { mutableStateOf("") }
    val query = search.trim()
    val shown = if (query.isEmpty()) history else history.filter { it.matches(query) }

    LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
        item { TabHeader("Activity") }
        if (active.isEmpty() && stopped.isEmpty() && history.isEmpty()) {
            item {
                EmptyState(Icons.Rounded.History, "Nothing here yet", "Downloads and conversions show up here.") {
                    PillButton("Add music", onAdd)
                }
            }
            return@LazyColumn
        }
        if (active.isNotEmpty()) {
            item { SectionHeader("In progress", "Cancel all") { onJob(QueueAction.CancelAll) } }
            items(active, key = { "job:${it.id}" }) { job ->
                JobRow(job, onJob, showError = { errorShown = job })
                Spacer(Modifier.height(4.dp))
            }
        }
        if (stopped.isNotEmpty()) {
            item { SectionHeader("Didn't finish", "Clear") { onJob(QueueAction.ClearFinished) } }
            items(stopped, key = { "job:${it.id}" }) { job ->
                JobRow(job, onJob, showError = { errorShown = job })
                Spacer(Modifier.height(4.dp))
            }
        }
        if (history.isNotEmpty()) {
            item {
                SectionHeader("Finished", "Clear") { confirmClear = true }
                Column(Modifier.padding(horizontal = PagePadding).padding(bottom = 12.dp)) {
                    InputField(search, { search = it }, placeholder = "Search titles, links and files", leading = Icons.Rounded.Search, shapeRound = true)
                }
            }
            if (shown.isEmpty()) {
                item { Text("No matches.", Modifier.padding(horizontal = PagePadding), color = RedlineColors.Muted) }
            }
            items(shown, key = { "${it.index}:${it.finishedAt}:${it.title}" }) { entry ->
                EntryRow(entry, onEntry)
                Spacer(Modifier.height(4.dp))
            }
        }
    }
    errorShown?.let { job ->
        AlertDialog(
            onDismissRequest = { errorShown = null },
            containerColor = RedlineColors.Elevated,
            title = { Text(job.title, maxLines = 2, overflow = TextOverflow.Ellipsis) },
            text = { Text(job.error ?: job.detail, color = RedlineColors.Muted) },
            confirmButton = { TextButton(onClick = { errorShown = null }) { Text("Close", color = RedlineColors.Text) } },
        )
    }
    if (confirmClear) {
        // One tap on a phone is easier to hit by accident than the desktop's button.
        AlertDialog(
            onDismissRequest = { confirmClear = false },
            containerColor = RedlineColors.Elevated,
            title = { Text("Clear finished?") },
            text = { Text("The list is cleared; downloaded files stay where they are.", color = RedlineColors.Muted) },
            confirmButton = {
                TextButton(onClick = {
                    confirmClear = false
                    onEntry(HistoryAction.Clear)
                }) { Text("Clear", color = LocalAccent.current.hover) }
            },
            dismissButton = { TextButton(onClick = { confirmClear = false }) { Text("Cancel", color = RedlineColors.Muted) } },
        )
    }
}

@Composable
private fun SectionHeader(title: String, action: String, onAction: () -> Unit) {
    Row(
        Modifier.fillMaxWidth().padding(start = PagePadding, end = 8.dp, top = 8.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(title, style = MaterialTheme.typography.titleLarge, color = RedlineColors.Text)
        TextButton(onClick = onAction) { Text(action, color = RedlineColors.Muted) }
    }
}
