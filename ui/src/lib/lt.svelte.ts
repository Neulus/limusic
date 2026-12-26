// Reactive Listen Together state, driven by the Rust `lt-state` event. The modal + home-header
// button read this; mutations go through `api` commands. context/19.
import type { LtState } from './api';

export const lt = $state<LtState>({
	status: 'disconnected',
	role: 'none',
	requesting: false,
	roomCode: null,
	myId: null,
	serverUrl: '',
	roomServerUrl: '',
	defaultServerUrl: '',
	autoAdmit: false,
	allowGuests: false,
	alwaysHostAs: null,
	shared: false,
	awaitingGuests: false,
	roomAdvertised: false,
	guestControl: false,
	users: [],
	currentTrack: null,
	queue: [],
	pendingJoins: [],
	suggestions: []
});

export function roomInUse(): boolean {
	return lt.role !== 'none' && !lt.awaitingGuests;
}

/** Replace the reactive state from a fresh `lt-state` snapshot. */
export function applyLtState(s: LtState) {
	Object.assign(lt, s);
}
