package dtt.a800s.ui.haptics

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dtt.a800s.connection.ConnectionState
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

/**
 * What finished or failed, from a view model: felt only while the screen shows. An outcome that comes
 * while it doesn't is dropped, not kept for the return.
 */
@Composable
fun HapticOutcomes(outcomes: Flow<HapticEvent>) {
    val haptics = rememberHaptics()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(outcomes, lifecycle, haptics) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) { outcomes.collect(haptics::perform) }
    }
}

/**
 * Feels the changes of a [state] that shows, by what [eventFor] says of the value before and the new
 * one. What the screen opens with, or finds when it comes back, is no change. [during]: the least
 * lifecycle state in which it is felt.
 */
@Composable
fun <T> HapticChanges(state: Flow<T>, during: Lifecycle.State = Lifecycle.State.STARTED, eventFor: (before: T, now: T) -> HapticEvent?) {
    val haptics = rememberHaptics()
    val event by rememberUpdatedState(eventFor)
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(state, lifecycle, haptics) {
        lifecycle.repeatOnLifecycle(during) { state.hapticEvents { before, now -> event(before, now) }.collect(haptics::perform) }
    }
}

/** The events of a state's changes; the first value of each collection is only what to compare with. */
internal fun <T> Flow<T>.hapticEvents(eventFor: (before: T, now: T) -> HapticEvent?): Flow<HapticEvent> = flow {
    var last: List<T>? = null // a list, since T may be null
    collect { now ->
        val before = last
        last = listOf(now)
        if (before != null) eventFor(before.single(), now)?.let { emit(it) }
    }
}

/**
 * The camera link: once when it is there, once when it goes. The tries in between (Connecting,
 * Disconnected and again) are silent, and so is unpairing, which has its own outcome.
 */
internal fun linkHaptic(before: ConnectionState, now: ConnectionState): HapticEvent? {
    val was = before is ConnectionState.Connected
    return when {
        now is ConnectionState.Connected -> if (was) null else HapticEvent.Success
        now is ConnectionState.NotPaired -> null
        else -> if (was) HapticEvent.Warning else null
    }
}
