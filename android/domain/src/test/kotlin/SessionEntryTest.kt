package local.yajarvis.session

import org.junit.Assert.*
import org.junit.Test

class SessionEntryTest {
    private var visible = true
    private var requests = 0
    private var closes = 0
    private var state = State()
    private val callbacks = mutableListOf<(Result, Boolean) -> Unit>()
    private val audio = object : ForegroundAudio {
        override fun start(operation: Operation, report: (Result, Boolean) -> Unit) {
            callbacks.add(report)
        }
        override fun close() { closes++ }
    }
    private val session = Session(audio, { visible }, { requests++ }, { state = it })

    @Test fun noImplicitStart() {
        session.dispatch(Event.Mic(false))
        assertEquals(1, requests)
        session.dispatch(Event.Permission(true))
        visible = false
        session.dispatch(Event.Mic(true))
        assertTrue(callbacks.isEmpty())
        assertNull(state.operation)
    }

    @Test fun lifecycleClosesBeforeReturn() {
        for (reason in Stop.entries) {
            session.dispatch(Event.Mic(true))
            session.dispatch(Event.Interrupt(reason))
            session.dispatch(Event.Interrupt(Stop.BACKGROUND))
            assertEquals(callbacks.size, closes)
            assertNull(state.operation)
            assertTrue(state.releasing)
            callbacks.last()(Result.SIGNAL, true)
            assertTrue(state.idle)
        }
    }

    @Test fun noStartBeforeRelease() {
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Interrupt(Stop.PAUSE))
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Tone)
        session.dispatch(Event.Mic(false))
        assertEquals(1, callbacks.size)
        assertEquals(0, requests)
        callbacks.first()(Result.STOPPED, false)
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
        session.dispatch(Event.Mic(true))
        assertEquals(2, callbacks.size)
    }

    @Test fun lateCallbackDoesNotCloseNewSession() {
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Interrupt(Stop.USER))
        callbacks.first()(Result.SIGNAL, true)
        assertEquals("YJ 0.1 · STOPPED", state.summary)
        session.dispatch(Event.Tone)
        callbacks.first()(Result.SIGNAL, false)
        assertEquals(Operation.TONE, state.operation)
        assertEquals(1, closes)
        callbacks.last()(Result.TONE_END, true)
        assertEquals(2, closes)
        assertEquals("YJ 0.1 · TONE_END", state.summary)
    }
}
