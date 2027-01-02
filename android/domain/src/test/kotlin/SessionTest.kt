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
        assertTrue(done.state.blocked)
        val stop = reduce(active, Event.Interrupt(Stop.USER)).state
        assertEquals("YJ 0.1 · RELEASING", stop.summary)
        assertEquals(Step(stop), reduce(stop, Event.Done(active.id - 1, Result.SIGNAL, released = false)))
        val failed = reduce(stop, Event.Done(active.id, Result.SIGNAL, released = false)).state
        assertEquals("YJ 0.1 · RELEASE_FAILED", failed.summary)
        assertTrue(failed.blocked)
        assertFalse(failed.idle)
        for (event in listOf(Event.Mic(true), Event.Mic(false), Event.Tone, Event.Permission(true),
            Event.Interrupt(Stop.USER), Event.Done(failed.id, Result.SIGNAL), Event.Unreleased)) {
            assertEquals(Step(failed), reduce(failed, event))
        }
    }

    @Test fun gateRefusalBlocks() {
        val refused = reduce(active, Event.Done(active.id, Result.RELEASE_FAILED, released = true)).state
        assertTrue(refused.blocked)
        assertEquals(Result.RELEASE_FAILED, refused.result)
    }

    @Test fun gateClosureBlocksEveryState() {
        val stop = reduce(active, Event.Interrupt(Stop.USER)).state
        for (state in listOf(idle, active, stop)) {
            val step = reduce(state, Event.Unreleased)
            assertEquals(if (state.operation != null) Effect.CLOSE else Effect.NONE, step.effect)
            assertNull(step.state.operation)
            assertTrue(step.state.blocked)
            assertEquals(state.operation != null || state.releasing, step.state.releasing)
            val end = if (step.state.releasing) reduce(step.state, Event.Done(state.id, Result.SIGNAL)).state else step.state
            assertEquals("YJ 0.1 · RELEASE_FAILED", end.summary)
            assertTrue(end.blocked)
            assertEquals(Step(end), reduce(end, Event.Mic(true)))
        }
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
