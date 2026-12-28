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
        @Volatile var clock = 0L

        private fun step(name: String) {
            log += name
            if (name in fail) throw IllegalStateException(name)
        }

        override fun permitted() = true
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
    private val worker = Executors.newSingleThreadExecutor()
    private val main = LinkedBlockingQueue<Runnable>()
    private val runner = AudioRunner(device, worker, { main.add(it) }, captureMillis = 3000, pollMillis = 1, toneMillis = 1)
    private val reports = mutableListOf<Pair<Result, Boolean>>()

    @After fun stopWorker() {
        worker.shutdownNow()
    }

    private fun start(operation: Operation = Operation.MIC) = runner.start(operation) { r, ok -> reports += r to ok }

    /** Runs the next main-thread callback, as the Android main looper would. */
    private fun deliver() {
        val task = main.poll(5, TimeUnit.SECONDS)
        assertNotNull("no report", task)
        task!!.run()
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
    }

    @Test fun blockedFocusRequestCannotOpenMicrophoneAfterClose() {
        device.focusGate = Gate()
        start()
        device.focusGate!!.awaitEntered()
        runner.close()
        device.focusGate!!.open()
        deliver()
        assertEquals(listOf("focus", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    @Test fun blockedOpenCannotStartCaptureAfterClose() {
        device.openGate = Gate()
        start()
        device.openGate!!.awaitEntered()
        runner.close()
        assertTrue("close must not wait for the worker", main.isEmpty())
        device.openGate!!.open()
        deliver()
        assertEquals(listOf("focus", "open", "release", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
    }

    @Test fun blockedStartStopsWithoutReadAfterClose() {
        device.startGate = Gate()
        start()
        device.startGate!!.awaitEntered()
        runner.close()
        device.startGate!!.open()
        deliver()
        assertEquals(listOf("focus", "open", "start", "stop", "release", "abandon"), device.log)
        assertEquals(listOf(Result.STOPPED to true), reports)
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
            device.log.clear()
            device.fail = setOf(failing)
            reports.clear()
            start()
            deliver()
            runner.close()
            assertEquals(failing, listOf(Result.ZERO_PCM to false), reports)
            assertEquals(failing, listOf("stop", "release", "abandon"), device.log.takeLast(3))
        }
    }

    @Test fun toneReleaseFailureIsReported() {
        device.fail = setOf("stopTone")
        start(Operation.TONE)
        deliver()
        assertEquals(listOf(Result.TONE_END to false), reports)
        assertEquals(listOf("focus", "beeper", "play", "stopTone", "releaseTone", "abandon"), device.log)
    }

    @Test fun nextRunWaitsForPreviousRelease() {
        val gate = Gate()
        device.startGate = gate
        start()
        gate.awaitEntered()
        runner.close()
        start(Operation.TONE)
        assertEquals(listOf("focus", "open", "start"), device.log.toList())
        gate.open()
        deliver()
        deliver()
        runner.close()
        settle()
        assertEquals(
            listOf("focus", "open", "start", "stop", "release", "abandon",
                "focus", "beeper", "play", "stopTone", "releaseTone", "abandon"),
            device.log
        )
        assertEquals(listOf(Result.STOPPED to true, Result.TONE_END to true), reports)
    }
}
