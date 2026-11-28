package dev.supermessage

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import dev.supermessage.notify.AndroidPoster
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Test
import org.junit.runner.RunWith
import org.unifiedpush.android.connector.UnifiedPush

/**
 * Tapping a note keeps the one running MainActivity and its SessionViewModel (singleTask, so
 * the tap arrives in `onNewIntent`), checked through the Activity alone.
 *
 * No compose rule here, on purpose. While a compose rule is active, a composition the real
 * MainActivity creates is attached to the rule's test Recomposer, and the rule drives that
 * recomposer's frames on the instrumentation thread. This test never uses the rule, so nothing
 * drove it on the main thread: as the rule finished, it ran a pending frame against the
 * MainActivity's slot table from the instrumentation thread (`CalledFromWrongThreadException`
 * at `CompositionImpl.applyChanges <- TestMonotonicFrameClock.performFrame`) while the main
 * thread was tearing the Activity down. The next test in the shard (RecoveryTest) then crashed
 * the process when that Activity's composition was disposed. It was in [NotificationTapTest].
 */
@RunWith(AndroidJUnit4::class)
class NotificationTapActivityTest {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = ApplicationProvider.getApplicationContext()
    private val activities = StartedMainActivities()

    @After
    fun tearDown() {
        // The resets run even when an Activity never reaches DESTROYED, so a fake core cannot
        // leak into the next test on top of that failure.
        try {
            activities.finishAll()
        } finally {
            UnifiedPush.removeDistributor(context)
            AppCore.installRegistrarForTest(null)
            AppCore.installForTest(null)
            activities.manager.cancelAll()
        }
    }

    @Test
    fun tappingANoteKeepsTheSameActivityAndViewModel() {
        activities.grantAndClear()
        val pending = activities.postedTap("!fake:x", "\$tap")
        val first = activities.launch()
        val model = activities.modelOf(first)
        pending.send()
        activities.waitUntil("the tap reached the running Activity") {
            var data: android.net.Uri? = null
            instrumentation.runOnMainSync { data = first.intent.data }
            data == AndroidPoster.openRoomUri("!fake:x")
        }
        instrumentation.waitForIdleSync()
        instrumentation.runOnMainSync { assertFalse(first.isFinishing) }
        assertEquals("one MainActivity", listOf(first), activities.live())
        assertSame(model, activities.modelOf(first))
    }
}
