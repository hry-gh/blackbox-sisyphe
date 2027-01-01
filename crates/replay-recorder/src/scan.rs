//! What one tick does: drain the hooks' events, find every obj, mob and turf
//! whose look changed since the last tick, and hand the records to the writer.
//! Runs on the game thread at the top of `send_maps`.

use crate::{
	animation, appearance, areas,
	atom_notes::Mode,
	clients, flick,
	memory::read,
	particles,
	recording::{
		self, ATOMS_SKIPPED, CURRENT, EVENTS, OFF_THREAD, OFF_THREAD_COUNT, Recording, StopReason,
	},
	releases, resource, sound, symbols,
	tracy::{Phase, Zone},
	vis,
};
use byond_heap::globals;
use replay_format::{Atom, AtomKind, Record, Ref};
use rustc_hash::FxHasher;
use std::{
	hash::Hasher,
	panic::{AssertUnwindSafe, catch_unwind},
	sync::atomic::Ordering,
	time::Instant,
};

/// What the last tick saw in one obj or mob table slot.
#[derive(Clone, Copy, Default)]
pub struct Slot {
	/// null when the slot was empty
	pub pointer: usize,
	counter: u16,
	/// Whether the last written record had `loc_tag == Ref::TURF`, in which
	/// case `hash` was skipped because turf atoms never skip.
	on_turf: bool,
	/// Of the `Atom` record last written for the slot, minus its counter.
	hash: u64,
}

const PREFETCH_AHEAD: usize = 8;

/// Cap on the preallocated per-tick output buffer, so the huge first tick does
/// not make tick 2 allocate tens of MiB.
const MAX_TICK_PREALLOC: usize = 4 << 20;

/// Ticks between tries at an icon file BYOND would not let us read.
const RETRY_UNREAD_EVERY: u32 = 32;

#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_tick(thread_id: u32) {
	if !recording::RECORDING.load(Ordering::Acquire) {
		return;
	}
	// nothing here is safe to read from another thread; status reports it
	if thread_id != recording::GAME_THREAD.load(Ordering::Relaxed) {
		recording::OFF_THREAD_TICKS.fetch_add(1, Ordering::Relaxed);
		return;
	}
	let outcome = catch_unwind(AssertUnwindSafe(|| {
		let mut current = CURRENT.0.borrow_mut();
		let recording = current.as_mut().expect("RECORDING implies a recording");
		let waiting = unsafe { tick(recording, true) };
		if recording.writer.has_error() {
			Some(StopReason::WriterError)
		} else if waiting > recording.budget_bytes {
			Some(StopReason::WriterBehind)
		} else {
			None
		}
	}));
	let reason = match outcome {
		Ok(None) => return,
		Ok(Some(reason)) => reason,
		Err(_) => StopReason::RecorderError,
	};
	let _ = recording::stop(reason);
}

/// Returns how many bytes the writer had waiting before this tick was handed
/// over. `between_procs` is false for the last tick a stop runs, from inside
/// DM's call: BYOND's particle writer throws on a bad value while a proc runs,
/// and a C++ throw through Rust aborts the server, so that tick writes no
/// particles.
pub unsafe fn tick(recording: &mut Recording, between_procs: bool) -> usize {
	let _tick = Zone::open(Phase::Tick);
	let started = Instant::now();
	let mut out = recording
		.writer
		.take_buffer(recording.last_tick_bytes.min(MAX_TICK_PREALLOC));
	recording.seq += 1;
	// server_tick sets it before send_maps runs, so this is this tick's
	let world_time: f32 = unsafe { read(symbols::get().world_time) };
	Record::Tick {
		seq: recording.seq,
		unix_ns: recording::unix_ns(),
		world_time,
	}
	.encode(&mut out);
	if recording.seq == 1 {
		unsafe { resource::write_fonts(&mut recording.written, &mut out) };
	}

	let mut events = std::mem::replace(
		&mut *EVENTS.0.borrow_mut(),
		std::mem::take(&mut recording.spare_events),
	);
	if OFF_THREAD_COUNT.load(Ordering::Relaxed) != recording.off_thread_drained {
		for (kind, id) in OFF_THREAD.lock().unwrap().drain(..) {
			recording.off_thread_drained = recording.off_thread_drained.wrapping_add(1);
			releases::queue(&mut events, kind, id);
		}
	}
	out.append(&mut events.queued);
	let mut freed = std::mem::take(&mut recording.freed);
	releases::write(
		&mut events.releases,
		&mut recording.written,
		&mut freed,
		&mut out,
	);
	if recording.seq.is_multiple_of(RETRY_UNREAD_EVERY) {
		unsafe { resource::retry(&mut recording.written, &mut out) };
	}
	for &(kind, slot) in &events.freed_atoms {
		let slots = match kind {
			AtomKind::Obj => &mut recording.objs,
			AtomKind::Mob => &mut recording.mobs,
		};
		if let Some(seen) = slots.get_mut(slot as usize)
			&& seen.pointer != 0
		{
			recording.atom_notes.moved(kind, slot, seen.pointer, 0);
			*seen = Slot::default();
			atom_gone(&mut recording.vis_sent, &mut freed, kind, slot, &mut out);
		}
	}

	let mut reread = std::mem::take(&mut recording.reread);
	reread.clear();
	let mut vis_out = Vec::new();
	unsafe {
		let zone = Zone::open(Phase::Atoms);
		let noted = recording.atom_notes.collect(&events.freed_atoms);
		for kind in [AtomKind::Obj, AtomKind::Mob] {
			if noted {
				read_noted_atoms(kind, recording, &mut reread, &mut freed, &mut out);
			} else {
				scan_atoms(kind, recording, &mut reread, &mut freed, &mut out);
			}
		}
		if noted && recording.atom_notes.mode == Mode::Check {
			check_atoms(AtomKind::Obj, recording);
			check_atoms(AtomKind::Mob, recording);
		}
		drop(zone);
		let zone = Zone::open(Phase::Turfs);
		// the hooks report in whatever order DM touched the turfs; in cell
		// order the records sit next to their neighbors and zstd finds more
		// repeats
		events.changed_cells.sort_unstable();
		events.changed_cells.dedup();
		let resized = scan_turfs(recording, &events.changed_cells, &mut out);
		areas::scan(recording, &mut out);
		drop(zone);
		let zone = Zone::open(Phase::Vis);
		vis::scan(recording, &reread, resized, &mut vis_out);
		drop(zone);
		if between_procs {
			particles::scan(
				&mut recording.particles,
				&mut recording.written,
				&reread,
				&freed,
				&mut out,
			);
		}
		let zone = Zone::open(Phase::Clients);
		let mut vis_images = std::mem::take(&mut recording.vis_images);
		vis_images.clear();
		vis_images.extend(recording.vis_sent.images());
		if vis_images.len() > 1 {
			vis_images.sort_unstable();
		}
		clients::scan(
			&mut recording.clients,
			&mut recording.written,
			&vis_images,
			&mut events.dirty_images,
			&mut events.freed_images,
			&mut events.dirty_containers,
			&freed,
			resized,
			&mut out,
		);
		recording.vis_images = vis_images;
		// a vis_contents list can name an image, so it goes after the Image
		// records
		out.append(&mut vis_out);
		drop(zone);
		let _zone = Zone::open(Phase::Animations);
		animation::scan(
			&mut recording.animations,
			&mut recording.written,
			&mut events.animated,
			&reread,
			&events.changed_cells,
			&freed,
			&recording.clients,
			world_time,
			resized,
			&mut out,
		);
	}
	flick::encode(
		&mut events.flicks,
		&events.freed_atoms,
		&recording.clients,
		&mut recording.written,
		&mut out,
	);
	sound::encode(
		&mut events.sounds,
		&events.freed_atoms,
		&mut recording.written,
		&mut out,
	);

	// after the atoms, so a slot reused this tick already holds the new mob
	for (mob_slot, name, frees_before) in events.mob_names.drain(..) {
		if !events.freed_atoms[frees_before..].contains(&(AtomKind::Mob, mob_slot)) {
			Record::MobName { mob_slot, name }.encode(&mut out);
		}
	}

	let cost_ns = started.elapsed().as_nanos().min(u32::MAX as u128) as u32;
	recording.last_cost_ns = cost_ns;
	recording.max_cost_ns = recording.max_cost_ns.max(cost_ns);
	Record::TickEnd { cost_ns }.encode(&mut out);
	recording.last_tick_bytes = out.len();
	let icons = std::mem::take(&mut recording.written.compiled_icon);
	let waiting = recording.writer.push(out, icons);
	recording.reread = reread;
	freed.clear();
	recording.freed = freed;
	events.clear();
	recording.spare_events = events;
	waiting
}

/// The AtomGone record. A reader forgets the atom's `vis_contents` with it, so
/// the recorder does too.
fn atom_gone(
	vis_sent: &mut vis::Sent,
	freed: &mut clients::Freed,
	kind: AtomKind,
	slot: u32,
	out: &mut Vec<u8>,
) {
	vis_sent.remove(Ref::atom(kind, slot));
	freed.free_atom(Ref::atom(kind, slot));
	Record::AtomGone { kind, slot }.encode(out);
}

/// The table's address and how many slots it has, with the recorder's slots
/// grown to match. A shrunk table keeps the slots past its end: they get read
/// again if it grows back.
unsafe fn table_and_count(kind: AtomKind, recording: &mut Recording) -> (*const u32, usize) {
	let (table, count) = match kind {
		AtomKind::Obj => (globals::atom_a_table_ptr(), globals::atom_a_table_count()),
		AtomKind::Mob => (globals::atom_b_table_ptr(), globals::atom_b_table_count()),
	};
	let (table, count) = unsafe { (*table as *const u32, *count as usize) };
	let slots = slots_of(kind, recording);
	if slots.len() < count {
		slots.resize(count, Slot::default());
	}
	(table, count)
}

fn slots_of(kind: AtomKind, recording: &mut Recording) -> &mut Vec<Slot> {
	match kind {
		AtomKind::Obj => &mut recording.objs,
		AtomKind::Mob => &mut recording.mobs,
	}
}

/// Reads every slot. Every atom it reads again goes into `reread`, for the
/// vis pass.
unsafe fn scan_atoms(
	kind: AtomKind,
	recording: &mut Recording,
	reread: &mut Vec<(Ref, usize)>,
	freed: &mut clients::Freed,
	out: &mut Vec<u8>,
) {
	let (table, count) = unsafe { table_and_count(kind, recording) };
	let counter_at = symbols::get().atom_change_counter_offset;
	for slot in 0..count {
		if slot + PREFETCH_AHEAD < count {
			let ahead = unsafe { *table.add(slot + PREFETCH_AHEAD) } as usize;
			if ahead != 0 {
				prefetch(ahead + counter_at);
			}
		}
		let atom = unsafe { *table.add(slot) } as usize;
		unsafe { examine_slot(kind, slot, atom, recording, reread, freed, out) };
	}
}

/// Reads the slots the atom notes named, which `collect` sorted.
unsafe fn read_noted_atoms(
	kind: AtomKind,
	recording: &mut Recording,
	reread: &mut Vec<(Ref, usize)>,
	freed: &mut clients::Freed,
	out: &mut Vec<u8>,
) {
	let (table, count) = unsafe { table_and_count(kind, recording) };
	let counter_at = symbols::get().atom_change_counter_offset;
	let noted = std::mem::take(match kind {
		AtomKind::Obj => &mut recording.atom_notes.objs,
		AtomKind::Mob => &mut recording.atom_notes.mobs,
	});
	// a note can be older than a table that shrank since
	for (at, &slot) in noted.iter().enumerate() {
		if let Some(&ahead_slot) = noted.get(at + PREFETCH_AHEAD)
			&& (ahead_slot as usize) < count
		{
			let ahead = unsafe { *table.add(ahead_slot as usize) } as usize;
			if ahead != 0 {
				prefetch(ahead + counter_at);
			}
		}
		if (slot as usize) >= count {
			continue;
		}
		let atom = unsafe { *table.add(slot as usize) } as usize;
		unsafe { examine_slot(kind, slot as usize, atom, recording, reread, freed, out) };
	}
	match kind {
		AtomKind::Obj => recording.atom_notes.objs = noted,
		AtomKind::Mob => recording.atom_notes.mobs = noted,
	}
}

/// Compares `slot`, which holds `atom` (null when empty), with what the last
/// tick saw there, and writes what changed.
#[inline]
unsafe fn examine_slot(
	kind: AtomKind,
	slot: usize,
	atom: usize,
	recording: &mut Recording,
	reread: &mut Vec<(Ref, usize)>,
	freed: &mut clients::Freed,
	out: &mut Vec<u8>,
) {
	let seen = match kind {
		AtomKind::Obj => &mut recording.objs[slot],
		AtomKind::Mob => &mut recording.mobs[slot],
	};
	let old = seen.pointer;
	if atom == 0 {
		if old != 0 {
			*seen = Slot::default();
			recording.atom_notes.moved(kind, slot as u32, old, 0);
			atom_gone(&mut recording.vis_sent, freed, kind, slot as u32, out);
		}
		return;
	}
	let counter: u16 = unsafe { read(atom + symbols::get().atom_change_counter_offset) };
	if old == atom && seen.counter == counter {
		return;
	}
	let record = unsafe { read_atom(kind, slot as u32, atom) };
	let on_turf = record.loc_tag == Ref::TURF;
	// BYOND bumps the counter for things the record does not hold (a
	// vis_contents edit, a particle var). A reader orders a tile's atoms from
	// the links written this tick, and a neighbor arriving changes our link
	// without moving our counter, so an atom on a turf always writes and never
	// needs hashing.
	let (hash, unchanged) = if on_turf {
		(0, false)
	} else {
		let hash = look_hash(&record, &mut recording.look_scratch);
		(hash, old == atom && !seen.on_turf && seen.hash == hash)
	};
	*seen = Slot {
		pointer: atom,
		counter,
		on_turf,
		hash,
	};
	if old != atom {
		recording.atom_notes.moved(kind, slot as u32, old, atom);
	}
	// a different pointer without a free hook firing: the slot changed
	// hands some way the hooks do not see, so say so rather than glide
	if old != 0 && old != atom {
		atom_gone(&mut recording.vis_sent, freed, kind, slot as u32, out);
	}
	// A freed appearance has to be shown again by whoever holds it, and so does
	// one the file never got (the read failed), which the old scan retried on
	// every move.
	let defined = record.appearance == replay_format::NONE
		|| recording.written.appearances.contains(record.appearance);
	let skip = unchanged && defined && !freed.appearance_freed(record.appearance);
	if skip {
		ATOMS_SKIPPED.fetch_add(1, Ordering::Relaxed);
	} else {
		unsafe { appearance::ensure(record.appearance, &mut recording.written, out) };
		if on_turf {
			Record::Atom(record).encode(out);
		} else {
			out.extend_from_slice(&recording.look_scratch);
		}
	}
	reread.push((Ref::atom(kind, slot as u32), atom));
}

/// What the record says. Hashed from the bytes it would be written as, so a
/// field added to `Atom` later counts without anyone remembering to add it
/// here.
fn look_hash(atom: &Atom, scratch: &mut Vec<u8>) -> u64 {
	scratch.clear();
	Record::Atom(atom.clone()).encode(scratch);
	let mut hasher = FxHasher::default();
	hasher.write(scratch);
	hasher.finish()
}

/// `REPLAY_ATOM_SCAN=check`: after a tick that read only the noted slots,
/// every slot has to match what the recorder holds. One that does not is a
/// change the notes missed, and the panic stops the recording.
unsafe fn check_atoms(kind: AtomKind, recording: &mut Recording) {
	let (table, count) = unsafe { table_and_count(kind, recording) };
	let counter_at = symbols::get().atom_change_counter_offset;
	for (slot, seen) in slots_of(kind, recording)[..count].iter().enumerate() {
		let atom = unsafe { *table.add(slot) } as usize;
		let counter: u16 = match atom {
			0 => 0,
			_ => unsafe { read(atom + counter_at) },
		};
		assert!(
			seen.pointer == atom && seen.counter == counter,
			"atom notes missed {kind:?} slot {slot}: the table has {atom:#x} at counter \
			 {counter}, the recorder holds {:#x} at counter {}",
			seen.pointer,
			seen.counter,
		);
	}
}

/// Field offsets: handoffs/replay/recorder.md § "Where per-atom state lives",
/// the same on both platforms.
unsafe fn read_atom(kind: AtomKind, slot: u32, atom: usize) -> Atom {
	unsafe {
		Atom {
			kind,
			slot,
			loc_tag: read(atom),
			loc_data: read(atom + 4),
			appearance: read(atom + 100),
			dir: read(atom + 96),
			pixel: [
				read(atom + 36),
				read(atom + 38),
				read(atom + 40),
				read(atom + 42),
			],
			step: [read(atom + 24), read(atom + 28)],
			bounds: Some([
				read(atom + 16),
				read(atom + 18),
				read(atom + 20),
				read(atom + 22),
			]),
			appearance_time: read(atom + 116),
			// the container's list link, obj and mob alike (obj_link_to_loc
			// adds a newcomer at the end)
			next: Some(read(atom + 72)),
		}
	}
}

/// The turf hooks' report: `cell` may show something new. Only the cell, since
/// the replace hook runs before BYOND has stored the new look.
#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_note_turf(cell: u32, thread_id: u32) {
	if !recording::RECORDING.load(Ordering::Acquire) {
		return;
	}
	// only DM changes a turf, and DM only runs on the game thread
	if thread_id != recording::GAME_THREAD.load(Ordering::Relaxed) {
		return;
	}
	EVENTS.0.borrow_mut().changed_cells.push(cell);
}

/// Reads every cell on a resize (the first tick is one), and otherwise only the
/// cells the turf hooks noted. Returns whether it wrote a MapSize.
unsafe fn scan_turfs(recording: &mut Recording, noted: &[u32], out: &mut Vec<u8>) -> bool {
	let symbols = symbols::get();
	let cells: u32 = unsafe { read(symbols.map_cell_count) };
	let maxx: i16 = unsafe { read(symbols.world_maxx) };
	let maxy: i16 = unsafe { read(symbols.world_maxy) };
	let cell_to_slot: usize = unsafe { read(symbols.map_cell_to_turf_slot) };
	let slot_table: usize = unsafe { read(symbols.turf_slot_table) };
	// a resize builds a new cell array, so its address catches a shrink and
	// regrow inside one tick, which leaves the sizes as they were
	let resized = (maxx, maxy, cells, cell_to_slot) != recording.map;
	if !resized {
		for &cell in noted.iter().filter(|&&cell| cell < cells) {
			unsafe { read_cell(recording, cell, cell_to_slot, slot_table, out) };
		}
		return false;
	}
	recording.map = (maxx, maxy, cells, cell_to_slot);
	let per_z = (maxx.max(0) as u32 * maxy.max(0) as u32).max(1);
	Record::MapSize {
		maxx: maxx as u16,
		maxy: maxy as u16,
		maxz: (cells / per_z) as u16,
	}
	.encode(out);
	recording.cells = vec![u32::MAX; cells as usize];
	recording.cell_areas = vec![u32::MAX; cells as usize];
	for cell in 0..cells {
		unsafe { read_cell(recording, cell, cell_to_slot, slot_table, out) };
	}
	true
}

unsafe fn read_cell(
	recording: &mut Recording,
	cell: u32,
	cell_to_slot: usize,
	slot_table: usize,
	out: &mut Vec<u8>,
) {
	let slot: u32 = unsafe { read(cell_to_slot + 4 * cell as usize) };
	// the slot record's +4 is the turf's appearance id, +8 its area
	let (id, area) = if slot == replay_format::NONE {
		(replay_format::NONE, replay_format::NONE)
	} else {
		let record: usize = unsafe { read(slot_table + 4 * slot as usize) };
		unsafe { (read(record + 4), read(record + 8)) }
	};
	// an id can be freed and handed to a new look between two ticks while the
	// cell went away and back; the file has forgotten it then, so the cell gets
	// written again
	let still_known = id == replay_format::NONE || recording.written.appearances.contains(id);
	if recording.cells[cell as usize] != id || !still_known {
		recording.cells[cell as usize] = id;
		unsafe { appearance::ensure(id, &mut recording.written, out) };
		Record::Turf {
			cell,
			appearance: id,
		}
		.encode(out);
	}
	if recording.cell_areas[cell as usize] != area {
		recording.cell_areas[cell as usize] = area;
		Record::TurfArea { cell, area }.encode(out);
	}
}

pub fn prefetch(address: usize) {
	#[cfg(target_arch = "x86")]
	unsafe {
		std::arch::x86::_mm_prefetch::<{ std::arch::x86::_MM_HINT_T0 }>(address as *const i8);
	}
}
