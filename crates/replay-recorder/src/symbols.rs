//! Every BYOND address the recorder reads or hooks, found once per process.

use crate::memory::read;
#[cfg(not(target_os = "windows"))]
use byond_catalog::linux::{
	AUXTOOLS_CATALOG, CENSUS_CATALOG, IMAGE_CLEANUP_CATALOG, JIT_CATALOG, RECORDER_CATALOG,
	TRACY_CATALOG,
};
#[cfg(target_os = "windows")]
use byond_catalog::windows::{
	AUXTOOLS_CATALOG, CATALOG, CENSUS_CATALOG, IMAGE_CLEANUP_CATALOG, JIT_CATALOG,
	RECORDER_CATALOG, TRACY_CATALOG, TYPE_PREDICATE_CATALOG,
};
use byond_scan::{Module, RecipeApplicability, Signature, SignatureTreatment, resolve_recipe};
use std::{collections::HashMap, sync::OnceLock};

/// Linux keeps `value_is_icon` in JIT_CATALOG and has no list of this name.
#[cfg(not(target_os = "windows"))]
const TYPE_PREDICATE_CATALOG: &[byond_scan::Recipe] = &[];
#[cfg(not(target_os = "windows"))]
const CATALOG: &[byond_scan::Recipe] = &[];

/// The hard-coded offsets below were all checked on these builds.
const SUPPORTED_VERSION: u32 = 516;
const SUPPORTED_BUILDS: &[u32] = &[1687, 1694];

/// Order matters: `string_id_freelist_push` is found from `string_dec_ref`.
#[cfg(target_os = "windows")]
const NAMES: &[&str] = &[
	"appearance_manager",
	"map_cell_count",
	"map_cell_to_turf_slot",
	"turf_slot_table",
	"world_maxx",
	"world_maxy",
	"get_misc_by_id",
	"send_maps_altsig",
	"appearance_slot_free",
	"string_dec_ref",
	"string_id_freelist_push",
	"obj_free",
	"mob_free",
	"atom_change_counter_offset",
	"flick_build_message",
	"broadcast_message",
	"animate_add_step",
	"map_changed_cells",
	"map_changed_cells_count",
	"cell_image_tracking_buckets",
	"cell_hash_bucket_mask",
	"world_time",
	"client_screen_offset",
	"client_images_offset",
	"value_is_icon",
	"resource_by_id",
	"resource_record_by_uid",
	"turf_set_appearance",
	"turf_replace",
	"turf_notify_clients",
	"particles_write",
	"erase_ref",
	"erase_image_ref",
	"image_delete",
];
#[cfg(not(target_os = "windows"))]
const NAMES: &[&str] = &[
	"appearance_manager",
	"map_cell_count",
	"map_cell_to_turf_slot",
	"turf_slot_table",
	"world_maxx",
	"world_maxy",
	"get_misc_by_id",
	"send_maps_altsig",
	"appearance_slot_free",
	"string_release",
	"obj_free",
	"mob_free",
	"atom_change_counter_offset",
	"flick_build_message",
	"broadcast_message",
	"animate_add_step",
	"map_changed_cells",
	"map_changed_cells_count",
	"cell_image_tracking_buckets",
	"cell_hash_bucket_mask",
	"world_time",
	"client_screen_offset",
	"client_images_offset",
	"value_is_icon",
	"resource_by_id",
	"resource_record_by_uid",
	"turf_set_appearance",
	"turf_replace",
	"turf_notify_clients",
	"particles_write",
	"erase_image_ref",
	"image_delete",
];

/// `(resource table, id, out file object) -> list entry`, null for no entry.
#[cfg(target_os = "windows")]
pub type ResourceById = extern "thiscall" fn(usize, u32, *mut usize) -> usize;
#[cfg(not(target_os = "windows"))]
pub type ResourceById = extern "C" fn(usize, u32, *mut usize) -> usize;
/// `(file object, uid) -> record`, null when the file has no such uid.
pub type ResourceRecordByUid = extern "C" fn(usize, u32) -> usize;
/// `(particles datum id, message, client build)`, cdecl on both platforms.
pub type ParticlesWrite = unsafe extern "C" fn(u32, *mut u8, u32) -> i32;

#[cfg(target_os = "windows")]
pub const COLOR_MATRIX_OFFSET: usize = 232;
#[cfg(not(target_os = "windows"))]
pub const COLOR_MATRIX_OFFSET: usize = 228;

/// One field per recipe the recorder reads or hooks. `string_dec_ref` and
/// `value_is_icon` are only anchors for other recipes, so they have none.
pub struct Symbols {
	pub build: u32,
	pub appearance_manager: usize,
	pub map_cell_count: usize,
	pub map_cell_to_turf_slot: usize,
	pub turf_slot_table: usize,
	pub world_maxx: usize,
	pub world_maxy: usize,
	pub send_maps_altsig: usize,
	pub appearance_slot_free: usize,
	/// Where the string-free hook goes: `string_id_freelist_push` on Windows,
	/// `string_release` on Linux.
	pub string_free: usize,
	pub obj_free: usize,
	pub mob_free: usize,
	pub atom_change_counter_offset: usize,
	pub flick_build_message: usize,
	pub broadcast_message: usize,
	pub animate_add_step: usize,
	pub turf_set_appearance: usize,
	pub turf_replace: usize,
	pub turf_notify_clients: usize,
	pub image_notify_clients: usize,
	pub image_delete: usize,
	pub client_set_insert: usize,
	pub client_set_erase: usize,
	pub send_message_to_client: usize,
	pub map_changed_cells: usize,
	pub map_changed_cells_count: usize,
	pub cell_image_tracking_buckets: usize,
	pub cell_hash_bucket_mask: usize,
	pub world_time: usize,
	pub client_screen_offset: usize,
	pub client_images_offset: usize,
	pub get_misc_by_id: extern "C" fn(u32) -> *const u8,
	pub resource_by_id: ResourceById,
	pub resource_record_by_uid: ResourceRecordByUid,
	pub particles_write: ParticlesWrite,
}

#[cfg(target_os = "windows")]
const STRING_FREE: &str = "string_id_freelist_push";
#[cfg(not(target_os = "windows"))]
const STRING_FREE: &str = "string_release";

static SYMBOLS: OnceLock<Symbols> = OnceLock::new();

pub fn get() -> &'static Symbols {
	SYMBOLS.get().expect("symbols::init succeeded first")
}

pub fn init() -> Result<(), String> {
	if SYMBOLS.get().is_some() {
		return Ok(());
	}
	let build = byond_scan::version().map_err(|err| format!("BYOND version unreadable: {err}"))?;
	if build.0 != SUPPORTED_VERSION || !SUPPORTED_BUILDS.contains(&build.1) {
		return Err(format!(
			"BYOND {}.{} is not supported, only 516.1687 and 516.1694",
			build.0, build.1
		));
	}
	byond_heap::symbols::init()?;
	for (available, what) in [
		(byond_heap::globals::atom_a_available(), "obj table"),
		(byond_heap::globals::atom_b_available(), "mob table"),
		(byond_heap::globals::strings_available(), "string table"),
		(byond_heap::globals::client_available(), "client table"),
		(byond_heap::globals::image_available(), "image table"),
		(byond_heap::globals::area_available(), "area table"),
	] {
		if !available {
			return Err(format!("the {what} did not resolve"));
		}
	}

	let module = Module::current().map_err(|err| format!("BYOND module not found: {err}"))?;
	let mut addresses = HashMap::new();
	for &name in NAMES {
		let mut found_any = false;
		let recipe = JIT_CATALOG
			.iter()
			.chain(CATALOG)
			.chain(AUXTOOLS_CATALOG)
			.chain(TRACY_CATALOG)
			.chain(CENSUS_CATALOG)
			.chain(RECORDER_CATALOG)
			.chain(IMAGE_CLEANUP_CATALOG)
			.chain(TYPE_PREDICATE_CATALOG)
			.find(|recipe| {
				if recipe.name != name {
					return false;
				}
				found_any = true;
				recipe
					.versions
					.applicability(build.0, build.1, SUPPORTED_VERSION)
					== Some(RecipeApplicability::Verified)
			})
			.ok_or_else(|| {
				if found_any {
					format!("{name} is not verified on 516.{}", build.1)
				} else {
					format!("byond_catalog has no recipe named {name}")
				}
			})?;
		let value = resolve_recipe(&module, recipe, |name| addresses.get(name).copied())
			.map_err(|err| format!("{name}: {err}"))?;
		addresses.insert(name, value);
	}
	let (image_notify_clients, client_set_insert, client_set_erase) =
		resolve_client_hooks(&module)?;
	let _ = SYMBOLS.set(Symbols {
		build: build.1,
		appearance_manager: addresses["appearance_manager"],
		map_cell_count: addresses["map_cell_count"],
		map_cell_to_turf_slot: addresses["map_cell_to_turf_slot"],
		turf_slot_table: addresses["turf_slot_table"],
		world_maxx: addresses["world_maxx"],
		world_maxy: addresses["world_maxy"],
		send_maps_altsig: addresses["send_maps_altsig"],
		appearance_slot_free: addresses["appearance_slot_free"],
		string_free: addresses[STRING_FREE],
		obj_free: addresses["obj_free"],
		mob_free: addresses["mob_free"],
		atom_change_counter_offset: addresses["atom_change_counter_offset"],
		flick_build_message: addresses["flick_build_message"],
		broadcast_message: addresses["broadcast_message"],
		animate_add_step: addresses["animate_add_step"],
		turf_set_appearance: addresses["turf_set_appearance"],
		turf_replace: addresses["turf_replace"],
		turf_notify_clients: addresses["turf_notify_clients"],
		image_notify_clients,
		image_delete: addresses["image_delete"],
		client_set_insert,
		client_set_erase,
		send_message_to_client: resolve_send_message_to_client(&module)?,
		map_changed_cells: addresses["map_changed_cells"],
		map_changed_cells_count: addresses["map_changed_cells_count"],
		cell_image_tracking_buckets: addresses["cell_image_tracking_buckets"],
		cell_hash_bucket_mask: addresses["cell_hash_bucket_mask"],
		world_time: addresses["world_time"],
		client_screen_offset: addresses["client_screen_offset"],
		client_images_offset: addresses["client_images_offset"],
		get_misc_by_id: unsafe {
			std::mem::transmute::<usize, extern "C" fn(u32) -> *const u8>(
				addresses["get_misc_by_id"],
			)
		},
		resource_by_id: unsafe {
			std::mem::transmute::<usize, ResourceById>(addresses["resource_by_id"])
		},
		resource_record_by_uid: unsafe {
			std::mem::transmute::<usize, ResourceRecordByUid>(addresses["resource_record_by_uid"])
		},
		particles_write: unsafe {
			std::mem::transmute::<usize, ParticlesWrite>(addresses["particles_write"])
		},
	});
	Ok(())
}

/// 516.1687 and 516.1694 signatures for image dirty tracking and
/// `client.screen` / `client.images` container mutations. Each must match once
/// in the binary.
fn resolve_client_hooks(module: &Module) -> Result<(usize, usize, usize), String> {
	#[cfg(target_os = "windows")]
	const IMAGE_NOTIFY: &str =
		"55 8B EC 51 53 56 8B 75 08 6A 0D 56 E8 ?? ?? ?? ?? 56 8B D8 89 55 FC";
	#[cfg(not(target_os = "windows"))]
	const IMAGE_NOTIFY: &str =
		"57 56 53 83 EC 20 8B 5C 24 30 8D 44 24 18 83 EC 04 6A 0D 53 50 E8 ?? ?? ?? ??";

	#[cfg(target_os = "windows")]
	const CLIENT_SET_INSERT: &str =
		"55 8B EC 83 EC 2C 83 C8 FF 66 89 45 EC 8B 45 08 89 45 F0 8B 45 0C 56 89 45 F4";
	#[cfg(not(target_os = "windows"))]
	const CLIENT_SET_INSERT: &str =
		"56 53 BB FF FF FF FF 83 EC 54 F3 0F 7E 44 24 64 8B 74 24 60 66 89 5C 24 3C 66 0F 6F C8";

	// `client_set_erase` shares its prologue with sibling RB-tree templates, so
	// anchor at `client_set_remove`'s call to it instead.
	#[cfg(target_os = "windows")]
	const CLIENT_SET_ERASE_CALL: (&str, usize) = (
		"8B 46 20 8D 4E 24 53 8B 5E 1C 51 89 45 0C E8 ?? ?? ?? ?? 83 C4 04 8B CF 56 E8 ?? ?? ?? \
		 ?? 85 C0 75 09",
		25,
	);
	#[cfg(not(target_os = "windows"))]
	const CLIENT_SET_ERASE_CALL: (&str, usize) = (
		"F3 0F 7E 43 1C 83 EC 0C 8D 43 24 0F 29 44 24 0C 50 E8 ?? ?? ?? ?? 58 5A 53 56 E8 ?? ?? \
		 ?? ?? 83 C4 10",
		26,
	);

	let image_notify = unique_sig(module, IMAGE_NOTIFY, "image_notify_clients")?;
	let set_insert = unique_sig(module, CLIENT_SET_INSERT, "client_set_insert")?;
	let erase_hit = unique_sig(module, CLIENT_SET_ERASE_CALL.0, "client_set_erase")?;
	let call_site = erase_hit + CLIENT_SET_ERASE_CALL.1;
	let rel: i32 = unsafe { read(call_site + 1) };
	let set_erase = call_site
		.wrapping_add(5)
		.wrapping_add(rel as isize as usize);
	Ok((image_notify, set_insert, set_erase))
}

/// 516.1687 and 516.1694 signature for the per-client send every sound goes
/// out through. It must match once in the binary.
fn resolve_send_message_to_client(module: &Module) -> Result<usize, String> {
	#[cfg(target_os = "windows")]
	const SEND_MESSAGE_TO_CLIENT: &str = "55 8B EC FF 75 08 E8 ?? ?? ?? ?? 83 C4 04 85 C0 74 29 \
	                                      0F B6 0D ?? ?? ?? ?? 66 3B 88 28 04 00 00 74 19 FF 75 \
	                                      08 66 89 88 28 04 00 00 68 ?? ?? ?? ?? E8";
	#[cfg(not(target_os = "windows"))]
	const SEND_MESSAGE_TO_CLIENT: &str = "56 53 83 EC 10 0F B7 5C 24 1C 53 E8 ?? ?? ?? ?? 83 C4 \
	                                      10 85 C0 74 31 0F B6 35 ?? ?? ?? ?? 0F B7 88 00 04 00 \
	                                      00 39 CE 74 1F 66 89 B0 00 04 00 00 83 C4 04 89 DA B8";
	unique_sig(module, SEND_MESSAGE_TO_CLIENT, "send_message_to_client")
}

fn unique_sig(module: &Module, mask: &str, name: &'static str) -> Result<usize, String> {
	let hits = Signature::new(SignatureTreatment::NoOffset, mask)
		.find_all(module, name)
		.map_err(|err| format!("{name}: {err}"))?;
	if hits.len() != 1 {
		return Err(format!("{name}: matched {} times, expected 1", hits.len()));
	}
	Ok(hits[0])
}
