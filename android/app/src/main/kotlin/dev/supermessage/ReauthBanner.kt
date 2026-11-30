package dev.supermessage

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.unit.dp
import dev.supermessage.kit.ReauthPrompt

/**
 * "Sign in again", over the app, when the homeserver refused this OAuth session
 * (`Session.reauth`). iOS's `ReauthBanner`.
 *
 * Not a sign-out: the rooms and messages stay on screen behind it, and [onSignInAgain] goes back
 * through the homeserver's own page in a Custom Tab, as the first sign-in did. Signing out instead
 * is offered beside it, after a confirmation, for someone who would rather not.
 */
@Composable
internal fun ReauthBanner(
    prompt: ReauthPrompt,
    busy: Boolean,
    onSignInAgain: () -> Unit,
    onSignOut: () -> Unit,
    modifier: Modifier = Modifier,
) {
    var confirmsSignOut by remember { mutableStateOf(false) }
    Surface(
        modifier = modifier
            .widthIn(max = 560.dp)
            .fillMaxWidth()
            .padding(horizontal = 12.dp, vertical = 8.dp)
            .testTag("reauth-banner"),
        shape = RoundedCornerShape(14.dp),
        color = SupermessageTheme.colors.surfaceRaised,
        border = BorderStroke(1.dp, SupermessageTheme.colors.border),
        shadowElevation = 4.dp,
    ) {
        Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Text(prompt.title, style = MaterialTheme.typography.titleMedium)
            Text(
                prompt.message,
                style = MaterialTheme.typography.bodyMedium,
                color = SupermessageTheme.colors.contentMuted,
            )
            prompt.problem?.let {
                Text(
                    it,
                    style = MaterialTheme.typography.bodyMedium,
                    color = SupermessageTheme.colors.danger,
                    modifier = Modifier.testTag("reauth-problem"),
                )
            }
            Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Button(
                    onClick = onSignInAgain,
                    enabled = !busy,
                    modifier = Modifier.weight(1f).testTag("reauth-sign-in"),
                ) {
                    if (busy) {
                        CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                    } else {
                        Text("Sign in again")
                    }
                }
                OutlinedButton(
                    onClick = { confirmsSignOut = true },
                    enabled = !busy,
                    modifier = Modifier.testTag("reauth-sign-out"),
                ) {
                    Text("Sign out")
                }
            }
        }
    }
    if (confirmsSignOut) {
        AlertDialog(
            onDismissRequest = { confirmsSignOut = false },
            title = { Text("Sign out of this device?") },
            text = { Text("Messages and keys on this device are removed.") },
            confirmButton = {
                TextButton(
                    onClick = {
                        confirmsSignOut = false
                        onSignOut()
                    },
                    modifier = Modifier.testTag("reauth-sign-out-confirm"),
                ) { Text("Sign out") }
            },
            dismissButton = {
                TextButton(onClick = { confirmsSignOut = false }) { Text("Cancel") }
            },
        )
    }
}
