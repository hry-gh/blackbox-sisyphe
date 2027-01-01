//! Reading appearances and the strings they name out of BYOND, and writing
//! each one to the file the first time something shows it.
//!
//! Layout: reference/structs/appearance.md. Filter record: same doc, § "The
//! misc table and filters".

use crate::{memory::read, resource, symbols};
use replay_format::{Appearance, Filter, NONE, Record, maptext_icons};

/// Ids already in the file. A release clears the id's bit, so the next time
/// something shows that id it gets written again. Resources are never
/// released.
#[derive(Default)]
pub struct Written {
	pub appearances: BitSet,
	pub strings: BitSet,
	pub resources: BitSet,
	/// Resources something named but BYOND would not let us read, for
	/// `resource::retry`. No id twice.
	pub unread: Vec<u32>,
	/// A compiled `.dmi` or sound file was written since the tick last took
	/// this. Chat and the tick's own records both set it, so the tick that
	/// carries them knows.
	pub compiled_icon: bool,
}

#[derive(Default)]
pub struct BitSet(Vec<u64>);

impl BitSet {
	pub fn contains(&self, id: u32) -> bool {
		self.0
			.get(id as usize / 64)
			.is_some_and(|word| word & (1 << (id % 64)) != 0)
	}

	pub fn insert(&mut self, id: u32) {
		let word = id as usize / 64;
		if word >= self.0.len() {
			self.0.resize(word + 1, 0);
		}
		self.0[word] |= 1 << (id % 64);
	}

	/// Whether it was there.
	pub fn remove(&mut self, id: u32) -> bool {
		let Some(word) = self.0.get_mut(id as usize / 64) else {
			return false;
		};
		let was = *word & (1 << (id % 64)) != 0;
		*word &= !(1 << (id % 64));
		was
	}
}

/// Manager offset of the filter table, `Filter *[count]` indexed by filter id.
#[cfg(target_os = "windows")]
const FILTER_TABLE: usize = 356;
#[cfg(not(target_os = "windows"))]
const FILTER_TABLE: usize = 352;

/// Writes `id` and everything it needs, once.
pub unsafe fn ensure(id: u32, written: &mut Written, out: &mut Vec<u8>) {
	if id == NONE || written.appearances.contains(id) {
		return;
	}
	let Some(at) = (unsafe { appearance_at(id) }) else {
		return;
	};
	// before the recursion, so an appearance that somehow lists itself ends
	written.appearances.insert(id);
	let body = unsafe { read_appearance(at) };
	for nested in body.overlays.iter().chain(&body.underlays) {
		unsafe { ensure(*nested, written, out) };
	}
	for string in body.strings() {
		unsafe { ensure_string(string, written, out) };
	}
	// every icon gets its turn: one that fails goes on the retry list, and a
	// later one must not be skipped just because an earlier one failed
	for icon in [body.icon]
		.into_iter()
		.chain(body.filters.iter().filter_map(Filter::icon_used))
	{
		unsafe { resource::ensure(icon, written, out) };
	}
	// an icon only the text draws; one that cannot be read leaves a hole in the
	// text, not the appearance
	if body.maptext != NONE
		&& let Some(text) = unsafe { string_bytes(body.maptext) }
	{
		for icon in maptext_icons(text) {
			unsafe { resource::ensure(icon, written, out) };
		}
	}
	// an icon that could not be read is missing for now; replay-dump flags it
	// and `resource::retry` writes it once it reads
	Record::encode_appearance(id, &body, out);
}

unsafe fn ensure_string(id: u32, written: &mut Written, out: &mut Vec<u8>) {
	if written.strings.contains(id) {
		return;
	}
	let Some(bytes) = (unsafe { string_bytes(id) }) else {
		return;
	};
	written.strings.insert(id);
	Record::encode_string(id, bytes, out);
}

fn manager() -> usize {
	unsafe { read(symbols::get().appearance_manager) }
}

unsafe fn appearance_at(id: u32) -> Option<usize> {
	let mgr = manager();
	if id >= unsafe { read::<u32>(mgr + 68) } {
		return None;
	}
	let at: usize = unsafe { read(read::<usize>(mgr + 64) + 4 * id as usize) };
	(at != 0).then_some(at)
}

pub unsafe fn string_bytes<'a>(id: u32) -> Option<&'a [u8]> {
	use byond_heap::globals::{strings_len, strings_table};
	if id >= unsafe { *strings_len() } {
		return None;
	}
	let entry = unsafe { *(*strings_table()).add(id as usize) };
	if entry.is_null() {
		return None;
	}
	let text = unsafe { *(entry as *const *const std::ffi::c_char) };
	if text.is_null() {
		return None;
	}
	Some(unsafe { std::ffi::CStr::from_ptr(text) }.to_bytes())
}

/// The ids in a misc-table list: `u16` count at `+0`, id array at `+8`.
unsafe fn misc_ids(id: u32) -> (usize, usize) {
	if id == NONE {
		return (0, 0);
	}
	let entry = (symbols::get().get_misc_by_id)(id) as usize;
	if entry == 0 {
		return (0, 0);
	}
	let count = unsafe { read::<u16>(entry) } as usize;
	if count == 0 {
		return (0, 0);
	}
	let ids: usize = unsafe { read(entry + 8) };
	if ids == 0 { (0, 0) } else { (ids, count) }
}

unsafe fn misc_list(id: u32) -> Vec<u32> {
	let (ids, count) = unsafe { misc_ids(id) };
	(0..count)
		.map(|at| unsafe { read::<u32>(ids + 4 * at) })
		.collect()
}

unsafe fn floats<const N: usize>(at: usize) -> [f32; N] {
	std::array::from_fn(|i| unsafe { read(at + 4 * i) })
}

unsafe fn read_appearance(at: usize) -> Appearance {
	let matrix: usize = unsafe { read(at + symbols::COLOR_MATRIX_OFFSET) };
	let (filter_ids, filter_count) = unsafe { misc_ids(read(at + 184)) };
	let filters = if filter_count == 0 {
		Vec::new()
	} else {
		let table: usize = unsafe { read(manager() + FILTER_TABLE) };
		(0..filter_count)
			.map(|i| unsafe { read_filter(table, read(filter_ids + 4 * i)) })
			.collect()
	};
	unsafe {
		Appearance {
			name: read(at + 28),
			icon_state: read(at + 52),
			maptext: read(at + 104),
			screen_loc: read(at + 40),
			render_source: read(at + 188),
			render_target: read(at + 192),
			icon: read(at + 48),
			flags: read(at + 72),
			dir: read(at + 80),
			invisibility: read(at + 81),
			pixel: [read(at + 84), read(at + 86), read(at + 88), read(at + 90)],
			icon_w: read(at + 92),
			icon_z: read(at + 94),
			glide_size: read(at + 96),
			layer: read(at + 100),
			maptext_x: read(at + 108),
			maptext_y: read(at + 110),
			maptext_width: read(at + 112),
			maptext_height: read(at + 114),
			color: read(at + 176),
			blend_mode: read(at + 180),
			plane: read(at + 182),
			vis_flags: read(at + 196),
			transform: (read::<u8>(at + 181) != 0).then(|| floats(at + 152)),
			color_matrix: (matrix != 0).then(|| floats(matrix)),
			overlays: misc_list(read(at + 56)),
			underlays: misc_list(read(at + 60)),
			filters,
		}
	}
}

/// The 96-byte filter record, the same on both platforms.
unsafe fn read_filter(table: usize, id: u32) -> Filter {
	let at: usize = unsafe { read(table + 4 * id as usize) };
	let render_source: usize = unsafe { read(at + 44) };
	let matrix: usize = unsafe { read(at + 52) };
	let transform: usize = unsafe { read(at + 56) };
	unsafe {
		Filter {
			kind: read(at),
			flags: read(at + 2),
			fields: read(at + 4),
			values: floats(at + 8),
			color: read(at + 36),
			icon: read(at + 40),
			render_source: if render_source == 0 {
				Vec::new()
			} else {
				std::ffi::CStr::from_ptr(render_source as *const std::ffi::c_char)
					.to_bytes()
					.to_vec()
			},
			// an unnamed filter holds 0 here, not BYOND's usual 0xFFFF
			name: match read(at + 48) {
				0 => NONE,
				id => id,
			},
			color_matrix: (matrix != 0).then(|| floats(matrix)),
			transform: (transform != 0).then(|| floats(transform)),
			blend_mode: read(at + 60),
		}
	}
}
