package dev.supermessage

import android.Manifest
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.test.core.app.ApplicationProvider
import androidx.test.platform.app.InstrumentationRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import dev.supermessage.notify.AndroidPoster
import uniffi.supermessage_core.NotificationCategory
import uniffi.supermessage_core.PlannedNotification

/**
 * The real MainActivity, started at the root of the app's own task, and the notes whose taps
 * reach it. Shared by [NotificationTapTest] and [NotificationTapActivityTest].
 *
 * The real Activity is started in its own task, as `LinkIntentTest` does: `ActivityScenario`
 * cannot close a singleTask Activity that a NEW_TASK | CLEAR_TOP intent has reached (it stays
 * PAUSED behind its EmptyActivity).
 */
internal class StartedMainActivities {
    private val instrumentation = InstrumentationRegistry.getInstrumentation()
    private val context: Context = ApplicationProvider.getApplicationContext()
    val manager: NotificationManager = context.getSystemService(NotificationManager::class.java)
    private val started = mutableListOf<MainActivity>()

    fun grantAndClear() {
        instrumentation.uiAutomation.grantRuntimePermission(context.packageName, Manifest.permission.POST_NOTIFICATIONS)
        manager.cancelAll()
    }

    fun launch(): MainActivity =
        (instrumentation.startActivitySync(
            Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
        ) as MainActivity).also { started += it }

    fun modelOf(activity: MainActivity): SessionViewModel {
        var model: SessionViewModel? = null
        instrumentation.runOnMainSync { model = androidx.lifecycle.ViewModelProvider(activity)[SessionViewModel::class.java] }
        return model!!
    }

    /** Every MainActivity not yet destroyed, this test's or any other's. */
    fun live(): List<MainActivity> {
        var found = emptyList<MainActivity>()
        instrumentation.runOnMainSync {
            val monitor = ActivityLifecycleMonitorRegistry.getInstance()
            found = Stage.values()
                .filter { it != Stage.DESTROYED }
                .flatMap { monitor.getActivitiesInStage(it) }
                .filterIsInstance<MainActivity>()
                .distinct()
        }
        return found
    }

    /**
     * Finishes every live MainActivity and waits until each is DESTROYED: the ones this test
     * started, and any second instance, which is the very bug these tests look for and would
     * otherwise outlive the test as well.
     *
     * `finishAndRemoveTask` only asks, and `waitForIdleSync` returns long before the destroy.
     * On CI an activity left that way was destroyed 0.6 s later, inside the next test
     * (RecoveryTest), and its composition crashed the process there as it was disposed
     * (`ArrayIndexOutOfBoundsException ... SlotWriter.moveSlotGapTo`). Its slot table had been
     * changed from the instrumentation thread as NotificationTapTest's compose rule finished
     * (`CalledFromWrongThreadException ... TestMonotonicFrameClock.performFrame`). Waiting here,
     * inside the test, keeps an activity from outliving the test that started it.
     */
    fun finishAll() {
        try {
            val live = (started + live()).distinct()
            instrumentation.runOnMainSync { live.forEach { it.finishAndRemoveTask() } }
            waitUntil("every MainActivity is destroyed") { live().isEmpty() }
        } finally {
            started.clear()
        }
        instrumentation.waitForIdleSync()
    }

    fun waitUntil(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 10_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "never: $what" }
            Thread.sleep(50)
        }
    }

    /** Posts a note for [roomId] as the signed-in account, and hands back its tap. */
    fun postedTap(roomId: String, tag: String): PendingIntent {
        AndroidPoster(context, accountId = "@me:x").post(
            PlannedNotification(
                id = tag, roomId = roomId, eventId = tag, title = "Lyra", subtitle = null,
                body = "hello", category = NotificationCategory.MESSAGE, permission = null, gate = null,
            ),
        )
        // The system takes a post asynchronously.
        waitUntil("the note appears") { manager.activeNotifications.any { it.tag == tag } }
        return manager.activeNotifications.single { it.tag == tag }.notification.contentIntent
    }
}
