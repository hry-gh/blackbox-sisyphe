//! The one recording a process can have, and the events hooks queue for it
//! between ticks.

use crate::{
	animation, anon,
	appearance::Written,
	atom_notes::{self, Mode},
	clients, pack_worker, particles, resource,
	scan::{self, Slot},
	tracy, vis,
	writer::Writer,
};
use replay_format::{AtomKind, EndReason, Flick, Header, Platform, Record, Ref, ReleaseKind};
use std::{
	cell::RefCell,
	fs::{self, File},
	panic::{AssertUnwindSafe, catch_unwind},
	path::PathBuf,
	sync::{
		Mutex,
		atomic::{AtomicBool, AtomicU32, Ordering},
	},
	time::{SystemTime, UNIX_EPOCH},
};

pub struct GameThreadOnly<T>(pub T);

// SAFETY: every export and every hook that touches these runs on BYOND's game
// thread. Release hooks check the thread before touching anything here.
unsafe impl<T> Sync for GameThreadOnly<T> {}

/// Read by every hook first, so a hook costs one load while nothing records.
pub static RECORDING: AtomicBool = AtomicBool::new(false);
pub static GAME_THREAD: AtomicU32 = AtomicU32::new(0);

#[derive(Default)]
pub struct Events {
	pub releases: Vec<(ReleaseKind, u32)>,
	pub freed_atoms: Vec<(AtomKind, u32)>,
	/// The Marker, Client and Chat records DM sent since the last tick, encoded
	/// as each call came in. A chat's part is the Releases queued before it,
	/// the definitions its pictures use, then its Chat: a later chat's releases
	/// must not land between an earlier chat's pictures and that chat.
	pub queued: Vec<u8>,
	/// Each with how many atom frees had arrived when it was queued, so a free
	/// that came after it says its target is gone.
	pub flicks: Vec<(Flick, usize)>,
	/// Mob slot, message body and atom frees so far, for each sound a client
	/// was sent since the last tick.
	pub sounds: Vec<(u32, Vec<u8>, usize)>,
	/// Mob slot, name and atom frees so far, for each name DM gave a mob since
	/// the last tick, in call order. A free after one says the mob it named is
	/// gone, or the slot holds a new one that never got this name.
	pub mob_names: Vec<(u32, Vec<u8>, usize)>,
	/// Targets `animate()` touched, repeats and all. The tick reads each
	/// chain as it is then, so no free order is needed.
	pub animated: Vec<Ref>,
	/// Map cells whose turf may show something new, repeats and all.
	pub changed_cells: Vec<u32>,
	/// Images whose appearance, attachment or `vis_contents` changed since the
	/// last tick (`image_notify_clients`).
	pub dirty_images: Vec<u32>,
	/// Image ids passed to `image_delete` since the last tick, so a same-tick
	/// slot reuse is still re-read.
	pub freed_images: Vec<u32>,
	/// `client.screen` and `client.images` container addresses that had a node
	/// inserted or erased since the last tick.
	pub dirty_containers: Vec<usize>,
}

impl Events {
	/// Empties every queue and keeps their memory for the next tick.
	pub fn clear(&mut self) {
		let Self {
			releases,
			freed_atoms,
			queued,
			flicks,
			sounds,
			mob_names,
			animated,
			changed_cells,
			dirty_images,
			freed_images,
			dirty_containers,
		} = self;
		releases.clear();
		freed_atoms.clear();
		queued.clear();
		flicks.clear();
		sounds.clear();
		mob_names.clear();
		animated.clear();
		changed_cells.clear();
		dirty_images.clear();
		freed_images.clear();
		dirty_containers.clear();
	}
}

pub static EVENTS: GameThreadOnly<RefCell<Events>> = GameThreadOnly(RefCell::new(Events {
	releases: Vec::new(),
	freed_atoms: Vec::new(),
	queued: Vec::new(),
	flicks: Vec::new(),
	sounds: Vec::new(),
	mob_names: Vec::new(),
	animated: Vec::new(),
	changed_cells: Vec::new(),
	dirty_images: Vec::new(),
	freed_images: Vec::new(),
	dirty_containers: Vec::new(),
}));

/// Releases that arrived on some other thread. Expected to stay empty; the
/// count goes in the file's End record either way.
pub static OFF_THREAD: Mutex<Vec<(u8, u32)>> = Mutex::new(Vec::new());
pub static OFF_THREAD_COUNT: AtomicU32 = AtomicU32::new(0);
/// `send_maps` calls on some other thread, skipped. Expected to stay 0.
pub static OFF_THREAD_TICKS: AtomicU32 = AtomicU32::new(0);
/// Flick messages that did not decode, dropped. Expected to stay 0; one means
/// the message layout in flick.rs is wrong for some kind of flick.
pub static BAD_FLICKS: AtomicU32 = AtomicU32::new(0);
/// `animate_add_step` calls on a target that is not null, a turf, obj, mob,
/// image, area or client, dropped. Expected to stay 0: DM hands
/// `animate_add_step` the atom itself, never a reference-style tag
/// `get_animation_chain_slot` would map.
pub static BAD_ANIMATE_TARGETS: AtomicU32 = AtomicU32::new(0);
/// `Atom` records left out because nothing the record holds changed since the
/// last one for that slot (BYOND bumped the counter for something else).
pub static ATOMS_SKIPPED: AtomicU32 = AtomicU32::new(0);

pub struct Recording {
	pub path: PathBuf,
	pub writer: Writer,
	pub budget_bytes: usize,
	pub seq: u32,
	pub objs: Vec<Slot>,
	pub mobs: Vec<Slot>,
	/// Room for `scan::look_hash` to encode into, kept to skip an allocation
	/// for every atom the scan reads.
	pub look_scratch: Vec<u8>,
	pub atom_notes: atom_notes::Notes,
	/// What each map cell showed at the last tick. `u32::MAX` makes every cell
	/// look changed, which is how a new map size re-sends them all.
	pub cells: Vec<u32>,
	/// The area each map cell was in at the last tick, reset with `cells`.
	pub cell_areas: Vec<u32>,
	/// The appearance each area showed at the last tick, by area id.
	pub areas: Vec<u32>,
	/// `(maxx, maxy, cell count, cell array address)` at the last tick.
	pub map: (i16, i16, u32, usize),
	pub vis_sent: vis::Sent,
	pub animations: animation::Sent,
	pub particles: particles::Sent,
	pub clients: clients::Sent,
	pub written: Written,
	/// Every obj and mob the last tick read again, kept for its memory.
	pub reread: Vec<(Ref, usize)>,
	/// Images named by `vis_contents`, kept for its memory.
	pub vis_images: Vec<u32>,
	/// The appearances chats released since the last tick, which the tick adds
	/// to and then takes. Empty after a tick, kept for its memory.
	pub freed: clients::Freed,
	/// Swapped into `EVENTS` at the top of a tick, so the hooks queue into
	/// memory the tick before left behind.
	pub spare_events: Events,
	/// Off-thread releases already drained from `OFF_THREAD`.
	pub off_thread_drained: u32,
	/// How many bytes the last tick wrote, so the next one allocates once.
	pub last_tick_bytes: usize,
	pub last_cost_ns: u32,
	pub max_cost_ns: u32,
}

/// What `status` reports after a recording ended.
#[derive(Default)]
pub struct Finished {
	pub path: PathBuf,
	pub ticks: u32,
	pub reason: Option<&'static str>,
	pub error: Option<String>,
}

pub static CURRENT: GameThreadOnly<RefCell<Option<Recording>>> = GameThreadOnly(RefCell::new(None));
pub static LAST: GameThreadOnly<RefCell<Option<Finished>>> = GameThreadOnly(RefCell::new(None));

pub fn unix_ns() -> u64 {
	SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |since| since.as_nanos() as u64)
}

#[allow(clippy::too_many_arguments)]
pub fn start(
	path: PathBuf,
	codebase: String,
	ckey_key: String,
	budget_bytes: usize,
	thread_id: u32,
	map_format: Option<u16>,
	icon_size: Option<[u16; 2]>,
	atom_scan: Mode,
	icon_pack: Option<String>,
) -> Result<(), String> {
	if CURRENT.0.borrow().is_some() {
		return Err("a recording is already running".to_owned());
	}
	if let Some(parent) = path
		.parent()
		.filter(|parent| !parent.as_os_str().is_empty())
	{
		fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
	}
	if icon_pack
		.as_ref()
		.is_some_and(|name| path.with_file_name(name) == path)
	{
		return Err("the icon pack cannot be the recording's own file".to_owned());
	}
	let file = File::create_new(&path).map_err(|err| format!("{}: {err}", path.display()))?;
	let (byond_version, byond_build) = byond_scan::version().map_err(|err| err.to_string())?;
	let header = Header {
		version: replay_format::VERSION,
		byond_version,
		byond_build,
		platform: if cfg!(target_os = "windows") {
			Platform::Windows
		} else {
			Platform::Linux
		},
		start_unix_ns: unix_ns(),
		recorder_version: env!("CARGO_PKG_VERSION").to_owned(),
		recorder_commit: env!("REPLAY_RECORDER_GIT_COMMIT").to_owned(),
		recorder_build_id: env!("REPLAY_RECORDER_BUILD_ID").to_owned(),
		compiled_resources: resource::compiled_count(),
		codebase,
		map_format,
		icon_size,
		icon_pack: String::new(),
	};
	// before the thread starts, which may already have a pack error to report
	pack_worker::reset_stats();
	let icon_pack = icon_pack.map(|name| (path.with_file_name(&name), name));
	let writer = Writer::spawn(file, header, budget_bytes, icon_pack)
		.map_err(|err| format!("could not start the writer thread: {err}"))?;
	// anything queued before this recording belongs to no file
	*EVENTS.0.borrow_mut() = Events::default();
	OFF_THREAD.lock().unwrap().clear();
	OFF_THREAD_COUNT.store(0, Ordering::Relaxed);
	OFF_THREAD_TICKS.store(0, Ordering::Relaxed);
	BAD_FLICKS.store(0, Ordering::Relaxed);
	BAD_ANIMATE_TARGETS.store(0, Ordering::Relaxed);
	ATOMS_SKIPPED.store(0, Ordering::Relaxed);
	atom_notes::reset_counts();
	GAME_THREAD.store(thread_id, Ordering::Relaxed);
	anon::begin(ckey_key);
	tracy::find();
	*CURRENT.0.borrow_mut() = Some(Recording {
		path,
		writer,
		budget_bytes,
		seq: 0,
		objs: Vec::new(),
		mobs: Vec::new(),
		look_scratch: Vec::new(),
		atom_notes: atom_notes::Notes::new(atom_scan),
		cells: Vec::new(),
		cell_areas: Vec::new(),
		areas: Vec::new(),
		map: (0, 0, 0, 0),
		vis_sent: vis::Sent::default(),
		animations: animation::Sent::default(),
		particles: particles::Sent::default(),
		clients: clients::Sent::default(),
		written: Written::default(),
		reread: Vec::new(),
		vis_images: Vec::new(),
		freed: clients::Freed::default(),
		spare_events: Events::default(),
		off_thread_drained: 0,
		last_tick_bytes: 0,
		last_cost_ns: 0,
		max_cost_ns: 0,
	});
	RECORDING.store(true, Ordering::Release);
	Ok(())
}

/// Why a recording ended. `WriterError` has no `EndReason`: the writer thread
/// is gone by then, so no End record can reach the file.
#[derive(Clone, Copy)]
pub enum StopReason {
	Stopped,
	WriterBehind,
	WriterError,
	RecorderError,
}

fn push_end(writer: &Writer, reason: EndReason) {
	let mut bytes = Vec::new();
	Record::End {
		reason,
		off_thread_releases: OFF_THREAD_COUNT.load(Ordering::Relaxed),
	}
	.encode(&mut bytes);
	writer.push(bytes, false);
}

/// Ends the file with `reason` and keeps a summary for `status`.
pub fn stop(reason: StopReason) -> Result<(), String> {
	let Some(mut recording) = CURRENT.0.borrow_mut().take() else {
		return Err("no recording is running".to_owned());
	};
	RECORDING.store(false, Ordering::Release);
	// what DM sent since the last tick would be lost, and a chat can free ids
	// the map still shows, so a plain stop runs one more whole tick. the other
	// reasons come right after a tick
	let ticked = matches!(reason, StopReason::Stopped).then(|| {
		catch_unwind(AssertUnwindSafe(|| unsafe {
			scan::tick(&mut recording, false)
		}))
	});
	let reason = match ticked {
		Some(Err(_)) => StopReason::RecorderError,
		_ => reason,
	};
	anon::end();
	// a check run on a world that never asks for the status still shows
	// whether it checked anything
	if recording.atom_notes.mode == Mode::Check {
		eprintln!(
			"replay recorder: atom notes check: {} ticks read the noted slots and passed, {} read \
			 every slot",
			atom_notes::HOOK_TICKS.load(Ordering::Relaxed),
			atom_notes::SWEEP_TICKS.load(Ordering::Relaxed),
		);
	}
	let (name, result) = match reason {
		StopReason::Stopped => {
			push_end(&recording.writer, EndReason::Stopped);
			("stopped", recording.writer.finish())
		}
		StopReason::RecorderError => {
			push_end(&recording.writer, EndReason::RecorderError);
			("recorder_error", recording.writer.finish())
		}
		StopReason::WriterBehind => {
			push_end(&recording.writer, EndReason::WriterBehind);
			// debt: finishing here would make the game thread wait on a writer
			// that is behind because the disk is stuck. dropping the writer
			// lets it drain and exit alone, but a world that exits first loses
			// the file's tail
			drop(recording.writer);
			("writer_behind", Ok(()))
		}
		StopReason::WriterError => {
			let error = recording
				.writer
				.error()
				.unwrap_or_else(|| "the writer thread exited".to_owned());
			("writer_error", Err(error))
		}
	};
	*LAST.0.borrow_mut() = Some(Finished {
		path: recording.path,
		ticks: recording.seq,
		reason: Some(name),
		error: result.clone().err(),
	});
	result
}
