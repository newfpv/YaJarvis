package local.yajarvis.session

enum class Operation { MIC, TONE }
enum class Stop { USER, BACK, PAUSE, BACKGROUND, WINDOW, FOCUS, PERMISSION, DESTROY }
enum class Result {
    READY, DENIED, STOPPED, SIGNAL, ZERO_PCM, NO_DATA, TONE_END, NO_FOCUS, ERROR, RELEASE_FAILED
}

data class State(
    val operation: Operation? = null,
    val result: Result = Result.READY,
    val id: Long = 0,
    /** The audio layer has not yet confirmed that run [id] released its resources. */
    val releasing: Boolean = false,
    /** A run in this process could not confirm release. Only the end of the process clears it. */
    val blocked: Boolean = false
) {
    val idle get() = operation == null && !releasing && !blocked
    val summary get() = "YJ 0.1 · ${operation?.name ?: if (releasing) "RELEASING" else result.name}"
}

sealed interface Event {
    data class Mic(val allowed: Boolean) : Event
    data object Tone : Event
    data class Permission(val allowed: Boolean) : Event
    data class Interrupt(val reason: Stop) : Event
    /** Run [id] ended. [released] is false if a release step failed. */
    data class Done(val id: Long, val result: Result, val released: Boolean = true) : Event
    /** The process-wide release gate closed. A run of any session could not confirm release. */
    data object Unreleased : Event
}

enum class Effect { NONE, REQUEST, CAPTURE, TONE, CLOSE }
data class Step(val state: State, val effect: Effect = Effect.NONE)

fun reduce(state: State, event: Event): Step {
    fun start(op: Operation, effect: Effect) = Step(State(op, id = state.id + 1), effect)
    fun settle(done: Event.Done, result: Result): State {
        val failed = state.blocked || !done.released || done.result == Result.RELEASE_FAILED
        return State(result = if (failed) Result.RELEASE_FAILED else result, id = state.id, blocked = failed)
    }
    if (event is Event.Unreleased) return if (state.operation != null) Step(
        State(result = Result.RELEASE_FAILED, id = state.id, releasing = true, blocked = true), Effect.CLOSE
    ) else Step(state.copy(result = Result.RELEASE_FAILED, blocked = true))
    if (state.operation != null) return when {
        event is Event.Done && event.id == state.id -> Step(settle(event, event.result), Effect.CLOSE)
        event is Event.Interrupt -> Step(State(
            result = when (event.reason) {
                Stop.PERMISSION -> Result.DENIED
                Stop.FOCUS -> Result.NO_FOCUS
                else -> Result.STOPPED
            },
            id = state.id,
            releasing = true
        ), Effect.CLOSE)
        else -> Step(state)
    }
    if (state.releasing) return when {
        event is Event.Done && event.id == state.id -> Step(settle(event, state.result))
        else -> Step(state)
    }
    if (state.blocked) return Step(state)
    return when (event) {
        is Event.Mic -> if (event.allowed) start(Operation.MIC, Effect.CAPTURE)
            else Step(state, Effect.REQUEST)
        Event.Tone -> start(Operation.TONE, Effect.TONE)
        is Event.Permission -> Step(state.copy(result = if (event.allowed) Result.READY else Result.DENIED))
        else -> Step(state)
    }
}

interface ForegroundAudio {
    /** True after a run in this process could not confirm release. Only the end of the process clears it. */
    val unreleased: Boolean

    /**
     * Calls [report] exactly once, on the dispatch thread, after the run attempted every release step.
     * If [unreleased] is true, or becomes true before the run begins, the run touches no resource and
     * reports [Result.RELEASE_FAILED].
     */
    fun start(operation: Operation, report: (result: Result, released: Boolean) -> Unit)

    /** Cancels the current run. Does not block and does not release resources itself. */
    fun cancel()

    /** Calls [listener] on the dispatch thread when [unreleased] becomes true, or soon if it is true now. */
    fun watch(listener: () -> Unit): AutoCloseable
}

class Meter {
    var result = Result.NO_DATA
        private set

    fun accept(samples: ShortArray, count: Int) {
        if (count > 0 && result == Result.NO_DATA) result = Result.ZERO_PCM
        for (i in 0 until count) {
            if (samples[i] != 0.toShort()) {
                result = Result.SIGNAL
                break
            }
        }
    }
}

/** One per Activity. Reads the process-wide release state at creation, so recreation never clears it. */
class Session(
    private val audio: ForegroundAudio,
    private val foreground: () -> Boolean,
    private val request: () -> Unit,
    private val render: (State) -> Unit
) : AutoCloseable {
    private var state = if (audio.unreleased) State(result = Result.RELEASE_FAILED, blocked = true) else State()
    private val watch = audio.watch { dispatch(Event.Unreleased) }

    init {
        render(state)
    }

    fun dispatch(event: Event) {
        val step = reduce(state, event)
        state = step.state
        when (step.effect) {
            Effect.REQUEST -> if (foreground()) request()
            Effect.CAPTURE, Effect.TONE -> {
                val id = state.id
                if (!foreground()) return dispatch(Event.Done(id, Result.STOPPED))
                audio.start(requireNotNull(state.operation)) { result, released ->
                    dispatch(Event.Done(id, result, released))
                }
            }
            Effect.CLOSE -> audio.cancel()
            Effect.NONE -> Unit
        }
        render(state)
    }

    /** Stops the current run and stops the watch of the release gate. */
    override fun close() {
        dispatch(Event.Interrupt(Stop.DESTROY))
        watch.close()
    }
}
