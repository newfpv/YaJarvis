package local.yajarvis.session

import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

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
 * Process-wide record of audio resource ownership. Create exactly one per process and give it
 * to every [AudioRunner], including runners of a recreated Activity.
 *
 * When a run cannot confirm that it released every resource, the gate closes. A closed gate
 * refuses every later run, including runs already queued on the worker. Nothing in the process
 * opens it again: the only recovery is the end of the process, which makes the platform drop
 * the recorder, the tone and the audio focus of this app.
 */
class ReleaseGate {
    private val lock = Any()
    private var owned = false
    private var failed = false
    private val watchers = LinkedHashSet<() -> Unit>()

    /** True after a run in this process could not confirm release. */
    val closed: Boolean get() = synchronized(lock) { failed }

    /** Takes exclusive ownership for one run. Returns false if the gate is closed or owned. */
    internal fun enter(): Boolean = synchronized(lock) {
        if (failed || owned) false else {
            owned = true
            true
        }
    }

    /** Ends ownership. Closes the gate for the rest of the process if [released] is false. */
    internal fun exit(released: Boolean) {
        val notify = synchronized(lock) {
            owned = false
            if (released || failed) emptyList() else {
                failed = true
                watchers.toList()
            }
        }
        notify.forEach { it() }
    }

    /** Calls [listener] once when the gate closes; immediately if it is already closed. */
    fun watch(listener: () -> Unit): AutoCloseable {
        val now = synchronized(lock) {
            watchers += listener
            failed
        }
        if (now) listener()
        return AutoCloseable { synchronized(lock) { watchers -= listener } }
    }
}

/**
 * Runs each operation on [worker], which must be serial and shared by the whole process.
 * The run that acquires a resource is its only owner and releases it on the worker before
 * it reports. Each run reports exactly once through [deliver]: the result and whether every
 * release step succeeded. [cancel] never touches a resource and never blocks.
 *
 * Start and cancel ordering: the cancellation of a run is one atomic write. Immediately before
 * each platform call that acquires a resource (focus, recorder, capture start, tone), the run
 * reads that value; no other platform call lies between the read and the acquiring call.
 * A cancellation ordered before that read prevents the call. A cancellation ordered after it
 * takes effect when the call returns: the run then releases at once, before any read.
 */
class AudioRunner(
    private val device: AudioDevice,
    private val worker: Executor,
    private val deliver: Executor,
    private val gate: ReleaseGate,
    private val captureMillis: Long = 3000,
    private val pollMillis: Long = 15,
    private val toneMillis: Int = 200
) : ForegroundAudio {
    private var current: Run? = null

    private class Run(val operation: Operation, val report: (Result, Boolean) -> Unit) {
        private val stop = AtomicReference<Result?>(null)
        private val wake = CountDownLatch(1)
        val reported = AtomicBoolean(false)

        /** The reason of the first cancellation, or null while the run is active. */
        val stopped: Result? get() = stop.get()

        fun cancel(why: Result) {
            if (stop.compareAndSet(null, why)) wake.countDown()
        }

        /** Waits up to [millis]. Returns false if the run was cancelled. */
        fun pause(millis: Long) = !wake.await(millis, TimeUnit.MILLISECONDS)
    }

    private class Cancelled : RuntimeException()

    override val unreleased get() = gate.closed

    override fun watch(listener: () -> Unit): AutoCloseable = gate.watch { deliver.execute(listener) }

    override fun start(operation: Operation, report: (Result, Boolean) -> Unit) {
        check(current == null)
        val run = Run(operation, report)
        current = run
        if (gate.closed) return publish(run, Result.RELEASE_FAILED, true)
        try {
            worker.execute { execute(run) }
        } catch (_: RejectedExecutionException) {
            publish(run, Result.ERROR, true)
        }
    }

    override fun cancel() {
        current?.cancel(Result.STOPPED)
        current = null
    }

    private fun publish(run: Run, result: Result, released: Boolean) {
        if (run.reported.compareAndSet(false, true)) deliver.execute { run.report(result, released) }
    }

    private fun execute(run: Run) {
        // A run queued before the gate closed is refused here and touches no resource.
        if (!gate.enter()) return publish(run, if (gate.closed) Result.RELEASE_FAILED else Result.ERROR, true)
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
                } catch (_: Throwable) {
                    released = false
                }
            }
            gate.exit(released)
            publish(run, run.stopped ?: result, released)
        }
    }

    /** The commitment point. See the class comment. */
    private fun Run.ensureActive() {
        if (stopped != null) throw Cancelled()
    }

    private fun perform(run: Run, owned: ArrayDeque<Release>): Result {
        run.ensureActive()
        val focus = device.focus { run.cancel(Result.NO_FOCUS) } ?: return Result.NO_FOCUS
        owned.addLast(focus)
        return if (run.operation == Operation.MIC) measure(run, owned) else play(run, owned)
    }

    private fun play(run: Run, owned: ArrayDeque<Release>): Result {
        run.ensureActive()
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
        run.ensureActive()
        val input = device.microphone() ?: return Result.ERROR
        owned.addLast(Release(input::release))
        if (!input.ready) return Result.ERROR
        if (!device.permitted()) return Result.DENIED
        run.ensureActive()
        owned.addLast(Release(input::stop))
        if (!input.start()) return Result.ERROR
        run.ensureActive()
        val until = device.now() + captureMillis
        val meter = Meter()
        val buffer = ShortArray(1024)
        try {
            while (device.now() < until) {
                if (!device.permitted()) return Result.DENIED
                run.ensureActive()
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
