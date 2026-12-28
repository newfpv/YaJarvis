package local.yajarvis.session

import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/** A platform resource. [release] may block or throw. */
fun interface Release {
    fun release()
}

interface Microphone {
    /** Returns false if the platform did not create a usable recorder. */
    val ready: Boolean
    fun start(): Boolean
    /** Non-blocking read. Returns the sample count or a negative error. */
    fun read(buffer: ShortArray): Int
    fun stop()
    fun release()
}

interface Beeper {
    fun play(millis: Int): Boolean
    fun stop()
    fun release()
}

/** Platform calls. Every call may block. [AudioRunner] calls them only on its worker. */
interface AudioDevice {
    fun permitted(): Boolean
    /** Requests transient focus. Returns null if denied. [lost] may run on any thread. */
    fun focus(lost: () -> Unit): Release?
    /** Returns null if the platform reports no usable buffer size. */
    fun microphone(): Microphone?
    fun beeper(): Beeper
    fun now(): Long
}

/**
 * Runs each operation on [worker]. The run that acquires a resource is its only owner
 * and releases it on the worker before it reports. Each run reports exactly once
 * through [deliver]: the result and whether every release step succeeded.
 * [close] only cancels; it never touches a resource and never blocks.
 */
class AudioRunner(
    private val device: AudioDevice,
    private val worker: Executor,
    private val deliver: Executor,
    private val captureMillis: Long = 3000,
    private val pollMillis: Long = 15,
    private val toneMillis: Int = 200
) : ForegroundAudio {
    private var current: Run? = null

    private class Run(val operation: Operation, val report: (Result, Boolean) -> Unit) {
        private val cancelled = CountDownLatch(1)
        @Volatile var reason: Result = Result.STOPPED
        val reported = AtomicBoolean(false)
        val active get() = cancelled.count > 0L

        fun cancel(why: Result) {
            if (active) reason = why
            cancelled.countDown()
        }

        /** Waits up to [millis]. Returns false if the run was cancelled. */
        fun pause(millis: Long) = !cancelled.await(millis, TimeUnit.MILLISECONDS)
    }

    private class Cancelled : RuntimeException()

    override fun start(operation: Operation, report: (Result, Boolean) -> Unit) {
        check(current == null)
        val run = Run(operation, report)
        current = run
        try {
            worker.execute { execute(run) }
        } catch (_: RejectedExecutionException) {
            publish(run, Result.ERROR, true)
        }
    }

    override fun close() {
        current?.cancel(Result.STOPPED)
        current = null
    }

    private fun publish(run: Run, result: Result, released: Boolean) {
        if (run.reported.compareAndSet(false, true)) deliver.execute { run.report(result, released) }
    }

    private fun execute(run: Run) {
        val owned = ArrayDeque<Release>()
        var result = Result.ERROR
        try {
            result = try {
                perform(run, owned)
            } catch (_: Cancelled) {
                Result.STOPPED
            } catch (_: SecurityException) {
                Result.DENIED
            } catch (_: RuntimeException) {
                Result.ERROR
            }
        } finally {
            var released = true
            while (owned.isNotEmpty()) {
                try {
                    owned.removeLast().release()
                } catch (_: Exception) {
                    released = false
                }
            }
            publish(run, if (run.active) result else run.reason, released)
        }
    }

    private fun Run.ensureActive() {
        if (!active) throw Cancelled()
    }

    private fun perform(run: Run, owned: ArrayDeque<Release>): Result {
        run.ensureActive()
        val focus = device.focus { run.cancel(Result.NO_FOCUS) } ?: return Result.NO_FOCUS
        owned.addLast(focus)
        run.ensureActive()
        return if (run.operation == Operation.MIC) measure(run, owned) else play(run, owned)
    }

    private fun play(run: Run, owned: ArrayDeque<Release>): Result {
        val beeper = device.beeper()
        owned.addLast(Release(beeper::release))
        run.ensureActive()
        owned.addLast(Release(beeper::stop))
        if (!beeper.play(toneMillis)) return Result.ERROR
        run.pause(toneMillis + 50L)
        run.ensureActive()
        return Result.TONE_END
    }

    private fun measure(run: Run, owned: ArrayDeque<Release>): Result {
        if (!device.permitted()) return Result.DENIED
        val input = device.microphone() ?: return Result.ERROR
        owned.addLast(Release(input::release))
        if (!input.ready) return Result.ERROR
        run.ensureActive()
        if (!device.permitted()) return Result.DENIED
        owned.addLast(Release(input::stop))
        if (!input.start()) return Result.ERROR
        run.ensureActive()
        val until = device.now() + captureMillis
        val meter = Meter()
        val buffer = ShortArray(1024)
        try {
            while (device.now() < until) {
                if (!device.permitted()) return Result.DENIED
                val count = input.read(buffer)
                if (count < 0) return Result.ERROR
                meter.accept(buffer, count)
                buffer.fill(0)
                if (!run.pause(pollMillis)) throw Cancelled()
            }
            return meter.result
        } finally {
            buffer.fill(0)
        }
    }
}
