package local.yajarvis.session

import org.junit.Assert.*
import org.junit.Test

class SessionTest {
    private val idle = State()
    private val active = reduce(idle, Event.Mic(true)).state

    @Test fun permissionDoesNotStartCapture() {
        val request = reduce(idle, Event.Mic(false))
        assertEquals(Effect.REQUEST, request.effect)
        for (allowed in listOf(false, true)) {
            val result = reduce(request.state, Event.Permission(allowed))
            assertNull(result.state.operation)
            assertEquals(Effect.NONE, result.effect)
            assertEquals(if (allowed) Result.READY else Result.DENIED, result.state.result)
        }
    }

    @Test fun exclusiveSession() {
        assertEquals(Effect.CAPTURE, reduce(idle, Event.Mic(true)).effect)
        assertEquals(Effect.TONE, reduce(idle, Event.Tone).effect)
        for (event in listOf(Event.Mic(true), Event.Tone, Event.Permission(true))) {
            assertEquals(Step(active), reduce(active, event))
        }
    }

    @Test fun interruptionsReleaseOnceAndRejectStaleCompletion() {
        for (reason in Stop.entries) {
            for (running in listOf(active, reduce(idle, Event.Tone).state)) {
                val stop = reduce(running, Event.Interrupt(reason))
                assertEquals(Effect.CLOSE, stop.effect)
                assertNull(stop.state.operation)
                assertTrue(stop.state.releasing)
                assertEquals(Effect.NONE, reduce(stop.state, Event.Interrupt(reason)).effect)
                assertEquals(Step(stop.state), reduce(stop.state, Event.Mic(true)))
                assertEquals(Step(stop.state), reduce(stop.state, Event.Tone))
                val released = reduce(stop.state, Event.Done(running.id, Result.SIGNAL))
                assertEquals(Effect.NONE, released.effect)
                assertEquals(stop.state.result, released.state.result)
                assertTrue(released.state.idle)
                val next = reduce(released.state, Event.Mic(true)).state
                assertEquals(Step(next), reduce(next, Event.Done(running.id, Result.SIGNAL)))
            }
        }
    }

    @Test fun terminalResultsClose() {
        for (outcome in listOf(Result.ZERO_PCM, Result.SIGNAL, Result.ERROR, Result.NO_DATA, Result.NO_FOCUS)) {
            val step = reduce(active, Event.Done(active.id, outcome))
            assertEquals(Effect.CLOSE, step.effect)
            assertEquals("YJ 0.1 · ${outcome.name}", step.state.summary)
        }
    }

    @Test fun releaseFailureIsVisibleAndBoundToItsRun() {
        val done = reduce(active, Event.Done(active.id, Result.SIGNAL, released = false))
        assertEquals("YJ 0.1 · RELEASE_FAILED", done.state.summary)
        val stop = reduce(active, Event.Interrupt(Stop.USER)).state
        assertEquals("YJ 0.1 · RELEASING", stop.summary)
        assertEquals(Step(stop), reduce(stop, Event.Done(active.id - 1, Result.SIGNAL, released = false)))
        val failed = reduce(stop, Event.Done(active.id, Result.SIGNAL, released = false)).state
        assertEquals("YJ 0.1 · RELEASE_FAILED", failed.summary)
        assertTrue(failed.idle)
        val next = reduce(failed, Event.Tone).state
        val clean = reduce(next, Event.Done(next.id, Result.TONE_END)).state
        assertEquals("YJ 0.1 · TONE_END", clean.summary)
        assertEquals(Step(clean), reduce(clean, Event.Done(stop.id, Result.SIGNAL, released = false)))
    }

    @Test fun emptyIsNotMute() {
        val meter = Meter()
        assertEquals(Result.NO_DATA, meter.result)
        meter.accept(shortArrayOf(0, 0, 7), 2)
        assertEquals(Result.ZERO_PCM, meter.result)
        meter.accept(shortArrayOf(-1), 1)
        meter.accept(shortArrayOf(0), 1)
        assertEquals(Result.SIGNAL, meter.result)
    }
}
