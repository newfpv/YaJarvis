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
    val releasing: Boolean = false
) {
    val idle get() = operation == null && !releasing
    val summary get() = "YJ 0.1 · ${operation?.name ?: if (releasing) "RELEASING" else result.name}"
}

sealed interface Event {
    data class Mic(val allowed: Boolean) : Event
    data object Tone : Event
    data class Permission(val allowed: Boolean) : Event
    data class Interrupt(val reason: Stop) : Event
    /** Run [id] ended. [released] is false if a release step failed. */
    data class Done(val id: Long, val result: Result, val released: Boolean = true) : Event
}

enum class Effect { NONE, REQUEST, CAPTURE, TONE, CLOSE }
data class Step(val state: State, val effect: Effect = Effect.NONE)

fun reduce(state: State, event: Event): Step {
    fun start(op: Operation, effect: Effect) = Step(State(op, id = state.id + 1), effect)
    fun finish(result: Result, releasing: Boolean) =
        Step(State(result = result, id = state.id, releasing = releasing), Effect.CLOSE)
    if (state.operation != null) return when {
        event is Event.Done && event.id == state.id ->
            finish(if (event.released) event.result else Result.RELEASE_FAILED, false)
        event is Event.Interrupt -> finish(when (event.reason) {
            Stop.PERMISSION -> Result.DENIED
            Stop.FOCUS -> Result.NO_FOCUS
            else -> Result.STOPPED
        }, true)
        else -> Step(state)
    }
    if (state.releasing) return when {
        event is Event.Done && event.id == state.id -> Step(State(
            result = if (event.released) state.result else Result.RELEASE_FAILED,
            id = state.id
        ))
        else -> Step(state)
    }
    return when (event) {
        is Event.Mic -> if (event.allowed) start(Operation.MIC, Effect.CAPTURE)
            else Step(state, Effect.REQUEST)
        Event.Tone -> start(Operation.TONE, Effect.TONE)
        is Event.Permission -> Step(state.copy(result = if (event.allowed) Result.READY else Result.DENIED))
        else -> Step(state)
    }
}

interface ForegroundAudio : AutoCloseable {
    /** Calls [report] exactly once, on the dispatch thread, after the run attempted every release step. */
    fun start(operation: Operation, report: (result: Result, released: Boolean) -> Unit)

    /** Cancels the current run. Does not block and does not release resources itself. */
    override fun close()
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

class Session(
    private val audio: ForegroundAudio,
    private val foreground: () -> Boolean,
    private val request: () -> Unit,
    private val render: (State) -> Unit
) {
    private var state = State()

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
            Effect.CLOSE -> audio.close()
            Effect.NONE -> Unit
        }
        render(state)
    }
}
