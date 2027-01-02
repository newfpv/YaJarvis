package local.yajarvis.session

import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import org.junit.After
import org.junit.Assert.*
import org.junit.Test

class RunnerTest {
    /** A gate that a fake platform call waits on. The test sees when the call enters. */
    private class Gate {
        val entered = CountDownLatch(1)
        private val open = CountDownLatch(1)
        fun pass() {
            entered.countDown()
            assertTrue(open.await(5, TimeUnit.SECONDS))
        }
        fun awaitEntered() = assertTrue(entered.await(5, TimeUnit.SECONDS))
        fun open() = open.countDown()
    }

    private class Fake : AudioDevice {
        val log = java.util.Collections.synchronizedList(mutableListOf<String>())
        var focusGate: Gate? = null
        var openGate: Gate? = null
        var startGate: Gate? = null
        var fail = emptySet<String>()
        var samples: Short = 0
        var focusLost: (() -> Unit)? = null
        /** Runs inside each permitted() call, with the call number. */
        var onPermitted: (Int) -> Unit = {}
        var permittedCalls = 0
        @Volatile var clock = 0L

        private fun step(name: String) {
            log += name
            if (name in fail) throw IllegalStateException(name)
        }

        override fun permitted(): Boolean {
            onPermitted(++permittedCalls)
            return true
        }
        override fun now() = clock
        override fun focus(lost: () -> Unit): Release? {
            focusGate?.pass()
            log += "focus"
            focusLost = lost
            return Release { step("abandon") }
        }
        override fun microphone(): Microphone? {
            openGate?.pass()
            log += "open"
            return object : Microphone {
                override val ready = true
                override fun start(): Boolean {
                    log += "start"
                    startGate?.pass()
                    return true
                }
                override fun read(buffer: ShortArray): Int {
                    log += "read"
                    buffer[0] = samples
                    clock += 1000
                    return 1
                }
                override fun stop() = step("stop")
                override fun release() = step("release")
            }
        }
        override fun beeper(): Beeper {
            log += "beeper"
            return object : Beeper {
                override fun play(millis: Int): Boolean {
                    log += "play"
                    return true
                }
                override fun stop() = step("stopTone")
                override fun release() = step("releaseTone")
            }
        }
    }

    private val device = Fake()
    /** Process-wide objects. A recreated Activity gets a new runner that shares them. */
    private val worker = Executors.newSingleThreadExecutor()
    private val gate = ReleaseGate()
    private val main = LinkedBlockingQueue<Runnable>()
    private fun runner(gate: ReleaseGate = this.gate) =
        AudioRunner(device, worker, { main.add(it) }, gate, captureMillis = 3000, pollMillis = 1, toneMillis = 1)
    private val runner = runner()
    private val reports = mutableListOf<Pair<Result, Boolean>>()

    @After fun stopWorker() {
        worker.shutdownNow()
    }

    private fun AudioRunner.begin(operation: Operation = Operation.MIC) = start(operation) { r, ok -> reports += r to ok }
    private fun start(operation: Operation = Operation.MIC) = runner.begin(operation)

    /** Runs the next main-thread callback, as the Android main looper would. */
    private fun deliver() {
        val task = main.poll(5, TimeUnit.SECONDS)
        assertNotNull("no report", task)
        task!!.run()
    }

    /** Waits until the worker is idle, then runs every pending main-thread callback. */
    private fun drain() {
        worker.submit {}.get(5, TimeUnit.SECONDS)
        while (true) (main.poll() ?: return).run()
    }

    private fun settle() {
        worker.submit {}.get(5, TimeUnit.SECONDS)
        assertTrue(main.isEmpty())
    }

    @Test fun completedCaptureReleasesInReverseOrderBeforeReport() {
        device.samples = 3
        start()
        deliver()
        assertEquals(listOf(Result.SIGNAL to true), reports)
        assertEquals(listOf("focus", "open", "start", "read", "read", "read", "stop", "release", "abandon"), device.log)
        assertFalse(runner.unreleased)
    }

    @Test fun blockedFocusRequestCannotOpenMicrophoneAfterCancel() {
        device.focusGate = Gate()
        start()
        device.focusGate!!.awaitEntered()
        runner.cancel()
        device.focusGate!!.open()
        deliver()
        assertEquals(listOf("focus", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    @Test fun blockedOpenCannotStartCaptureAfterCancel() {
        device.openGate = Gate()
        start()
        device.openGate!!.awaitEntered()
        runner.cancel()
        assertTrue("cancel must not wait for the worker", main.isEmpty())
        device.openGate!!.open()
        deliver()
        assertEquals(listOf("focus", "open", "release", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    /** Finding 2: a cancel after the last earlier check, but before the start commitment, must prevent start. */
    @Test fun cancelBeforeCommitmentPreventsEachAcquisition() {
        // Call 1 precedes the recorder open, call 2 precedes the capture start.
        val expected = mapOf(
            1 to listOf("focus", "abandon"),
            2 to listOf("focus", "open", "release", "abandon")
        )
        for ((call, log) in expected) {
            device.log.clear()
            reports.clear()
            device.permittedCalls = 0
            val run = runner()
            device.onPermitted = { if (it == call) run.cancel() }
            run.begin()
            deliver()
            assertEquals("cancel in call $call", log, device.log.toList())
            assertEquals(listOf(Result.STOPPED to true), reports)
            device.onPermitted = {}
            drain()
        }
    }

    /** The residual window: cancel after commitment. Capture stops and releases as soon as start returns. */
    @Test fun cancelDuringStartReleasesWhenStartReturns() {
        device.startGate = Gate()
        start()
        device.startGate!!.awaitEntered()
        runner.cancel()
        device.startGate!!.open()
        deliver()
        assertEquals(listOf("focus", "open", "start", "stop", "release", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    @Test fun cancelDuringPermissionBeforeReadPreventsRead() {
        device.onPermitted = { if (it == 3) runner.cancel() }
        start()
        deliver()
        assertEquals(listOf("focus", "open", "start", "stop", "release", "abandon"), device.log.toList())
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    @Test fun concurrentContendersHaveOnlyOneOwner() {
        val contenders = Executors.newFixedThreadPool(2)
        val ready = CountDownLatch(2)
        val go = CountDownLatch(1)
        try {
            val results = (1..2).map {
                contenders.submit<Boolean> {
                    ready.countDown()
                    check(go.await(5, TimeUnit.SECONDS))
                    gate.enter()
                }
            }
            assertTrue(ready.await(5, TimeUnit.SECONDS))
            go.countDown()
            assertEquals(listOf(false, true), results.map { it.get(5, TimeUnit.SECONDS) }.sorted())
            gate.exit(true)
            assertTrue(gate.enter())
            gate.exit(true)
        } finally {
            go.countDown()
            contenders.shutdownNow()
        }
    }

    @Test fun focusLossEndsCaptureWithRelease() {
        device.startGate = Gate()
        start()
        device.startGate!!.awaitEntered()
        device.focusLost!!()
        device.startGate!!.open()
        deliver()
        assertEquals(listOf(Result.NO_FOCUS to true), reports)
        assertFalse("read" in device.log)
    }

    @Test fun everyReleaseStepRunsAndFailureIsReported() {
        for (failing in listOf("stop", "release", "abandon")) {
            val gate = ReleaseGate()
            device.log.clear()
            device.fail = setOf(failing)
            reports.clear()
            runner(gate).begin()
            deliver()
            assertEquals(failing, listOf(Result.ZERO_PCM to false), reports)
            assertEquals(failing, listOf("stop", "release", "abandon"), device.log.takeLast(3))
            assertTrue(failing, gate.closed)
        }
    }

    @Test fun toneReleaseFailureIsReported() {
        device.fail = setOf("stopTone")
        start(Operation.TONE)
        deliver()
        assertEquals(listOf(Result.TONE_END to false), reports)
        assertEquals(listOf("focus", "beeper", "play", "stopTone", "releaseTone", "abandon"), device.log)
        assertTrue(runner.unreleased)
    }

    @Test fun nextRunWaitsForPreviousRelease() {
        val gate = Gate()
        device.startGate = gate
        start()
        gate.awaitEntered()
        runner.cancel()
        start(Operation.TONE)
        assertEquals(listOf("focus", "open", "start"), device.log.toList())
        gate.open()
        deliver()
        deliver()
        runner.cancel()
        settle()
        assertEquals(
            listOf("focus", "open", "start", "stop", "release", "abandon",
                "focus", "beeper", "play", "stopTone", "releaseTone", "abandon"),
            device.log
        )
        assertEquals(listOf(Result.STOPPED to true, Result.TONE_END to true), reports)
    }

    /** Finding 1: failure before recreation. The recreated runner sees it and touches nothing. */
    @Test fun failedReleaseBlocksRunnerOfRecreatedActivity() {
        device.fail = setOf("release")
        start()
        deliver()
        runner.cancel()
        val recreated = runner()
        assertTrue(recreated.unreleased)
        device.log.clear()
        recreated.begin(Operation.TONE)
        deliver()
        assertEquals(listOf(Result.ZERO_PCM to false, Result.RELEASE_FAILED to true), reports)
        assertEquals(emptyList<String>(), device.log.toList())
        settle()
        assertEquals(emptyList<String>(), device.log.toList())
    }

    @Test fun closedGateRefusesWithoutQueueingOnWorker() {
        device.fail = setOf("release")
        start()
        deliver()
        val queued = mutableListOf<Runnable>()
        val recreated = AudioRunner(device, { queued += it }, { main.add(it) }, gate)
        recreated.begin(Operation.TONE)
        assertTrue(queued.isEmpty())
        deliver()
        assertEquals(Result.RELEASE_FAILED to true, reports.last())
    }

    /** Finding 1: failure during recreation. A run queued behind the failing run never starts. */
    @Test fun queuedRunAfterFailedReleaseTouchesNothing() {
        device.fail = setOf("abandon")
        device.startGate = Gate()
        start()
        device.startGate!!.awaitEntered()
        runner.cancel()
        val recreated = runner()
        var notified = 0
        val watch = recreated.watch { notified++ }
        assertFalse(recreated.unreleased)
        recreated.begin(Operation.TONE)
        device.startGate!!.open()
        drain()
        assertEquals(listOf("focus", "open", "start", "stop", "release", "abandon"), device.log.toList())
        assertEquals(listOf(Result.STOPPED to false, Result.RELEASE_FAILED to true), reports)
        assertEquals(1, notified)
        watch.close()
    }

    @Test fun closedGateNotifiesNewWatcherAndClosedWatcherHearsNothing() {
        var early = 0
        runner.watch { early++ }.close()
        device.fail = setOf("release")
        start()
        drain()
        assertEquals(0, early)
        var late = 0
        runner().watch { late++ }
        drain()
        assertEquals(1, late)
    }

    /** Recovery: only a new process has a new gate. The same process never reopens the gate. */
    @Test fun onlyNewProcessGateAllowsAnotherRun() {
        device.fail = setOf("release")
        start()
        deliver()
        runner.cancel()
        device.fail = emptySet()
        repeat(3) {
            val again = runner()
            again.begin(Operation.TONE)
            deliver()
            again.cancel()
        }
        assertEquals(3, reports.count { it == Result.RELEASE_FAILED to true })
        device.log.clear()
        runner(ReleaseGate()).begin(Operation.TONE)
        deliver()
        assertEquals(Result.TONE_END to true, reports.last())
        assertEquals(listOf("focus", "beeper", "play", "stopTone", "releaseTone", "abandon"), device.log.toList())
    }

    /** End to end: Session, Activity recreation, queued run, failed release, stale result. */
    @Test fun recreatedSessionKeepsFailureAndIgnoresStaleResult() {
        val rendered = mutableListOf<State>()
        fun session() = Session(runner(), { true }, {}, { rendered += it })
        device.fail = setOf("release")
        device.startGate = Gate()
        val first = session()
        first.dispatch(Event.Mic(true))
        device.startGate!!.awaitEntered()
        first.close()
        val second = session()
        assertTrue(rendered.last().idle)
        second.dispatch(Event.Mic(true))
        assertEquals(Operation.MIC, rendered.last().operation)
        device.startGate!!.open()
        drain()
        val failed = rendered.last()
        assertEquals("YJ 0.1 · RELEASE_FAILED", failed.summary)
        assertTrue(failed.blocked)
        assertFalse(failed.releasing)
        assertEquals(1, device.log.count { it == "focus" })
        second.dispatch(Event.Tone)
        second.dispatch(Event.Mic(true))
        second.dispatch(Event.Permission(true))
        drain()
        assertEquals(failed, rendered.last())
        second.close()
        val third = session()
        assertTrue(rendered.last().blocked)
        third.dispatch(Event.Tone)
        drain()
        assertEquals(1, device.log.count { it == "focus" })
        third.close()
    }
}
