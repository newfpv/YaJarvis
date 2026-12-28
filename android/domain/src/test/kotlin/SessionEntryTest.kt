package local.yajarvis.session

import org.junit.Assert.*
import org.junit.Test

class SessionEntryTest {
    private var visible = true
    private var requests = 0
    private var cancels = 0
    private var state = State()
    private val callbacks = mutableListOf<(Result, Boolean) -> Unit>()
    private val watchers = mutableListOf<() -> Unit>()
    private val audio = object : ForegroundAudio {
        override var unreleased = false
        override fun start(operation: Operation, report: (Result, Boolean) -> Unit) {
            callbacks.add(report)
        }
        override fun cancel() { cancels++ }
        override fun watch(listener: () -> Unit): AutoCloseable {
            watchers += listener
            return AutoCloseable { watchers -= listener }
        }
    }
    private fun session() = Session(audio, { visible }, { requests++ }, { state = it })
    private val session = session()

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
            assertEquals(callbacks.size, cancels)
            assertNull(state.operation)
            assertTrue(state.releasing)
            callbacks.last()(Result.SIGNAL, true)
            assertTrue(state.idle)
        }
    }

    @Test fun failedReleaseBlocksEveryLaterStart() {
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Interrupt(Stop.PAUSE))
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Tone)
        session.dispatch(Event.Mic(false))
        assertEquals(1, callbacks.size)
        assertEquals(0, requests)
        callbacks.first()(Result.STOPPED, false)
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
        assertTrue(state.blocked)
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Tone)
        session.dispatch(Event.Mic(false))
        session.dispatch(Event.Permission(true))
        assertEquals(1, callbacks.size)
        assertEquals(0, requests)
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
    }

    @Test fun lateCallbackDoesNotCloseNewSession() {
        session.dispatch(Event.Mic(true))
        session.dispatch(Event.Interrupt(Stop.USER))
        callbacks.first()(Result.SIGNAL, true)
        assertEquals("YJ 0.1 · STOPPED", state.summary)
        session.dispatch(Event.Tone)
        callbacks.first()(Result.SIGNAL, false)
        assertEquals(Operation.TONE, state.operation)
        assertEquals(1, cancels)
        callbacks.last()(Result.TONE_END, true)
        assertEquals(2, cancels)
        assertEquals("YJ 0.1 · TONE_END", state.summary)
    }

    /** Failure before recreation: the new session starts blocked and shows the failure. */
    @Test fun recreatedSessionShowsRetainedFailure() {
        session.close()
        audio.unreleased = true
        val recreated = session()
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
        assertTrue(state.blocked)
        assertFalse(state.idle)
        val before = callbacks.size
        for (event in listOf(Event.Mic(true), Event.Tone, Event.Mic(false), Event.Permission(true))) {
            recreated.dispatch(event)
        }
        assertEquals(before, callbacks.size)
        assertEquals(0, requests)
        assertTrue(state.blocked)
    }

    /** Failure during recreation: the gate closes while the new session is idle. */
    @Test fun gateClosureReachesIdleSession() {
        assertEquals(1, watchers.size)
        watchers.toList().forEach { it() }
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
        assertTrue(state.blocked)
        session.dispatch(Event.Mic(true))
        assertTrue(callbacks.isEmpty())
    }

    /** The gate closes while this session has a queued run: cancel it and wait for its report. */
    @Test fun gateClosureCancelsQueuedRun() {
        session.dispatch(Event.Tone)
        watchers.toList().forEach { it() }
        assertEquals(1, cancels)
        assertTrue(state.releasing)
        assertTrue(state.blocked)
        assertFalse(state.idle)
        callbacks.single()(Result.RELEASE_FAILED, true)
        assertFalse(state.releasing)
        assertEquals("YJ 0.1 · RELEASE_FAILED", state.summary)
        assertFalse(state.idle)
    }

    @Test fun closeCancelsAndStopsWatch() {
        session.dispatch(Event.Mic(true))
        session.close()
        assertEquals(1, cancels)
        assertTrue(watchers.isEmpty())
    }
}
