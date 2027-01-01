//! Patching the hooks in. They go in on the first start and stay: a stopped
//! recorder costs one flag load per hooked call.

use crate::{recording::GameThreadOnly, symbols};
use retour::RawDetour;
use std::{cell::RefCell, ffi::c_void};

unsafe extern "C" {
	static mut replay_recorder_send_maps_original: *const c_void;
	static mut replay_recorder_appearance_slot_free_original: *const c_void;
	static mut replay_recorder_string_free_original: *const c_void;
	static mut replay_recorder_obj_free_original: *const c_void;
	static mut replay_recorder_mob_free_original: *const c_void;
	static mut replay_recorder_flick_original: *const c_void;
	static mut replay_recorder_animate_original: *const c_void;
	static mut replay_recorder_turf_set_appearance_original: *const c_void;
	static mut replay_recorder_turf_replace_original: *const c_void;
	static mut replay_recorder_turf_notify_original: *const c_void;
	static mut replay_recorder_image_notify_original: *const c_void;
	static mut replay_recorder_image_delete_original: *const c_void;
	static mut replay_recorder_client_set_insert_original: *const c_void;
	static mut replay_recorder_client_set_erase_original: *const c_void;
	static mut replay_recorder_client_send_original: *const c_void;
	static replay_recorder_appearance_slot_free_hook: *const c_void;
	static replay_recorder_turf_set_appearance_hook: *const c_void;
	static replay_recorder_turf_replace_hook: *const c_void;
	static replay_recorder_turf_notify_hook: *const c_void;
	static replay_recorder_image_delete_hook: *const c_void;
	static replay_recorder_client_set_insert_hook: *const c_void;
	static replay_recorder_client_set_erase_hook: *const c_void;

	// Only their addresses are taken, so the signatures here do not matter.
	fn replay_recorder_send_maps_hook();
	fn replay_recorder_string_free_hook();
	fn replay_recorder_obj_free_hook();
	fn replay_recorder_mob_free_hook();
	fn replay_recorder_flick_hook();
	fn replay_recorder_animate_hook();
	fn replay_recorder_image_notify_hook();
	fn replay_recorder_client_send_hook();
}

// Dropping a `RawDetour` disables it, so these live as long as the process.
static DETOURS: GameThreadOnly<RefCell<Vec<RawDetour>>> = GameThreadOnly(RefCell::new(Vec::new()));

/// All of them or none. A failed enable drops the detours already live, which
/// unpatches them.
pub fn install() -> Result<(), String> {
	if !DETOURS.0.borrow().is_empty() {
		return Ok(());
	}
	let symbols = symbols::get();
	let targets = [
		(
			"send_maps_altsig",
			symbols.send_maps_altsig,
			replay_recorder_send_maps_hook as *const (),
			&raw mut replay_recorder_send_maps_original,
		),
		(
			"appearance_slot_free",
			symbols.appearance_slot_free,
			unsafe { replay_recorder_appearance_slot_free_hook } as *const (),
			&raw mut replay_recorder_appearance_slot_free_original,
		),
		(
			"string_free",
			symbols.string_free,
			replay_recorder_string_free_hook as *const (),
			&raw mut replay_recorder_string_free_original,
		),
		(
			"obj_free",
			symbols.obj_free,
			replay_recorder_obj_free_hook as *const (),
			&raw mut replay_recorder_obj_free_original,
		),
		(
			"mob_free",
			symbols.mob_free,
			replay_recorder_mob_free_hook as *const (),
			&raw mut replay_recorder_mob_free_original,
		),
		(
			"flick_build_message",
			symbols.flick_build_message,
			replay_recorder_flick_hook as *const (),
			&raw mut replay_recorder_flick_original,
		),
		(
			"animate_add_step",
			symbols.animate_add_step,
			replay_recorder_animate_hook as *const (),
			&raw mut replay_recorder_animate_original,
		),
		(
			"turf_set_appearance",
			symbols.turf_set_appearance,
			unsafe { replay_recorder_turf_set_appearance_hook } as *const (),
			&raw mut replay_recorder_turf_set_appearance_original,
		),
		(
			"turf_replace",
			symbols.turf_replace,
			unsafe { replay_recorder_turf_replace_hook } as *const (),
			&raw mut replay_recorder_turf_replace_original,
		),
		(
			"turf_notify_clients",
			symbols.turf_notify_clients,
			unsafe { replay_recorder_turf_notify_hook } as *const (),
			&raw mut replay_recorder_turf_notify_original,
		),
		(
			"image_notify_clients",
			symbols.image_notify_clients,
			replay_recorder_image_notify_hook as *const (),
			&raw mut replay_recorder_image_notify_original,
		),
		(
			"image_delete",
			symbols.image_delete,
			unsafe { replay_recorder_image_delete_hook } as *const (),
			&raw mut replay_recorder_image_delete_original,
		),
		(
			"client_set_insert",
			symbols.client_set_insert,
			unsafe { replay_recorder_client_set_insert_hook } as *const (),
			&raw mut replay_recorder_client_set_insert_original,
		),
		(
			"client_set_erase",
			symbols.client_set_erase,
			unsafe { replay_recorder_client_set_erase_hook } as *const (),
			&raw mut replay_recorder_client_set_erase_original,
		),
		(
			"send_message_to_client",
			symbols.send_message_to_client,
			replay_recorder_client_send_hook as *const (),
			&raw mut replay_recorder_client_send_original,
		),
	];
	let mut detours = Vec::with_capacity(targets.len());
	for (name, target, hook, original) in targets {
		let detour = unsafe { RawDetour::new(target as *const (), hook) }
			.map_err(|err| format!("could not build the {name} detour: {err}"))?;
		// before enabling: the hook calls through this the moment it is live
		unsafe { *original = detour.trampoline() as *const () as *const c_void };
		unsafe { detour.enable() }
			.map_err(|err| format!("could not enable the {name} detour: {err}"))?;
		detours.push(detour);
	}
	*DETOURS.0.borrow_mut() = detours;
	Ok(())
}

#[cfg(unix)]
static ATOM_NOTES: GameThreadOnly<RefCell<Vec<inline_hook::NoteHook>>> =
	GameThreadOnly(RefCell::new(Vec::new()));

/// Patches every counter bump and both table stores, all or none like the
/// detours. Stays in once a recording that wanted it started; a later
/// recording in sweep mode just ignores what the rings get.
#[cfg(unix)]
pub fn install_atom_notes() -> Result<(), String> {
	use crate::{
		atom_notes::{BUMPED, CREATED_MOBS, CREATED_OBJS},
		atom_sites,
	};

	if !ATOM_NOTES.0.borrow().is_empty() {
		return Ok(());
	}
	let sites = atom_sites::find()?;
	let hooks = sites
		.bumps
		.iter()
		.map(|&(site, register)| (site, register, &BUMPED))
		.chain([
			(sites.obj_created.0, sites.obj_created.1, &CREATED_OBJS),
			(sites.mob_created.0, sites.mob_created.1, &CREATED_MOBS),
		])
		.map(|(site, register, ring)| {
			// SAFETY: atom_sites checked each site is the one whole store it
			// expects, and these run on the game thread only. symbols::init
			// pinned the build these sites were read on
			unsafe { inline_hook::NoteHook::install(site, register, ring) }
				.map_err(|err| format!("could not patch the atom note at {site:#x}: {err}"))
		})
		// a failure drops the hooks already in, which unpatches them
		.collect::<Result<Vec<_>, _>>()?;
	*ATOM_NOTES.0.borrow_mut() = hooks;
	Ok(())
}
