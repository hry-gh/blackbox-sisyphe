//! Sounds leave nothing behind to scan: `client << sound` builds a type-109
//! message in `broadcast_message` and sends it at once, one client at a time.
//! The hook in hooks.cpp sits on that per-client send, so it sees each client
//! that heard the sound, with the bytes it heard: positions and volumes are the
//! game's own per listener.
//!
//! The body starts with the sound file's resource id (`u32`), then `u8`
//! repeat, `u8` wait, `u8` channel, `u16`, and a `u8` flags byte that says
//! which of the rest follow. BYOND's own reader is `client_sound_parse` and
//! its writer `sound_build_message` (reference: the byond-memory-locs Ghidra
//! project).

use crate::{
	appearance::Written,
	clients,
	memory::read,
	recording::{EVENTS, GAME_THREAD, RECORDING},
	resource, symbols,
};
use byond_heap::globals;
use replay_format::{AtomKind, Record};
use std::sync::atomic::Ordering;

const SOUND_MESSAGE: u16 = 109;

#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_note_client_send(client: u32, thread_id: u32) {
	if !RECORDING.load(Ordering::Acquire) || thread_id != GAME_THREAD.load(Ordering::Relaxed) {
		return;
	}
	let message = symbols::get().broadcast_message;
	let (kind, len, data): (u16, u32, usize) =
		unsafe { (read(message), read(message + 4), read(message + 0x0C)) };
	if kind != SOUND_MESSAGE || len < 4 {
		return;
	}
	let Some(mob_slot) = (unsafe { mob_of(client) }) else {
		return;
	};
	let bytes = unsafe { std::slice::from_raw_parts(data as *const u8, len as usize) };
	let mut events = EVENTS.0.borrow_mut();
	let frees_before = events.freed_atoms.len();
	events.sounds.push((mob_slot, bytes.to_vec(), frees_before));
}

/// The mob client `id` is on, the way `send_message_to_client` finds the
/// client.
unsafe fn mob_of(id: u32) -> Option<u32> {
	if id >= globals::client_table_count_value() {
		return None;
	}
	let client = unsafe { *(*globals::client_table_ptr()).add(id as usize) } as usize;
	if client == 0 {
		return None;
	}
	let mob = unsafe { clients::value_ref(client + globals::client_mob_offset()) };
	(mob.atom_kind() == Some(AtomKind::Mob)).then_some(mob.id)
}

/// Writes the tick's sounds, minus any whose mob was freed after the sound:
/// the AtomGone for it is already in the tick, and the slot may hold another
/// mob by now.
pub fn encode(
	sounds: &mut Vec<(u32, Vec<u8>, usize)>,
	freed: &[(AtomKind, u32)],
	written: &mut Written,
	out: &mut Vec<u8>,
) {
	for (mob_slot, message, frees_before) in sounds.drain(..) {
		if freed[frees_before..].contains(&(AtomKind::Mob, mob_slot)) {
			continue;
		}
		let file = u32::from_le_bytes(message[..4].try_into().expect("checked when noted"));
		// one that could not be read is written anyway and retried later, as
		// flicks are
		unsafe { resource::ensure(file, written, out) };
		Record::Sound { mob_slot, message }.encode(out);
	}
}
