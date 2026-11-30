package dev.supermessage

import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import dev.supermessage.kit.ReauthPrompt
import org.junit.Assert.assertEquals
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** The "Sign in again" prompt a refused OAuth session shows instead of signing out. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35])
class ReauthBannerTest {
    @get:Rule val compose = createComposeRule()

    private var signIns = 0
    private var signOuts = 0

    private fun banner(prompt: ReauthPrompt, busy: Boolean = false) = compose.setContent {
        SupermessageTheme {
            ReauthBanner(prompt = prompt, busy = busy, onSignInAgain = { signIns++ }, onSignOut = { signOuts++ })
        }
    }

    @Test
    fun signingInAgainIsOneTap() {
        banner(ReauthPrompt(keepsDevice = true))
        compose.onNodeWithText(ReauthPrompt(keepsDevice = true).message).assertIsDisplayed()
        compose.onNodeWithTag("reauth-sign-in").performClick()
        assertEquals(1, signIns)
        assertEquals(0, signOuts)
    }

    @Test
    fun signingOutInsteadIsConfirmedFirst() {
        banner(ReauthPrompt(keepsDevice = true))
        compose.onNodeWithTag("reauth-sign-out").performClick()
        assertEquals("one tap must not wipe the device", 0, signOuts)
        compose.onNodeWithText("Cancel").performClick()
        assertEquals(0, signOuts)
        compose.onNodeWithTag("reauth-sign-out").performClick()
        compose.onNodeWithText("Sign out of this device?").assertIsDisplayed()
        compose.onNodeWithTag("reauth-sign-out-confirm").performClick()
        assertEquals(1, signOuts)
    }

    @Test
    fun aNewDeviceAndAProblemAreSaid() {
        banner(ReauthPrompt(keepsDevice = false, problem = "Sign in as @me:x to continue."))
        compose.onNodeWithText(ReauthPrompt(keepsDevice = false).message).assertIsDisplayed()
        compose.onNodeWithTag("reauth-problem").assertIsDisplayed()
        compose.onNodeWithText("Sign in as @me:x to continue.").assertIsDisplayed()
    }
}
