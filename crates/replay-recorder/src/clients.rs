//! What each connected player sees: their view, `client.screen` and
//! `client.images`, and every image those lists or a `vis_contents` list name.
//! Hooks on `ClientValueSet::insert` / `erase`, `image_notify_clients` and
//! `image_delete` report which client lists and images changed since the last
//! tick, so unchanged lists and images are skipped.
//!
//! Offsets: reference/structs/atom_instances.md, § "View fields", § "The
//! screen and images containers" and § "Mob-only fields that decide what a
//! player sees". All read on 516.1687, the only build the recorder takes.

use crate::{
	anon,
	appearance::{self, BitSet},
	memory::read,
	recording::{EVENTS, GAME_THREAD, RECORDING},
	scan::prefetch,
	symbols, vis,
};
use byond_heap::{globals, raw_types::Value};
use replay_format::{AtomKind, Image, Record, Ref, View};
use rustc_hash::{FxHashMap, FxHashSet};
use std::{mem, sync::atomic::Ordering};

#[cfg(target_os = "windows")]
mod at {
	pub const EYE: usize = 132;
	pub const VIRTUAL_EYE: usize = 148;
	pub const PERSPECTIVE: usize = 181;
	pub const PIXEL: usize = 256;
	/// The width and height the `view` setter caches after clamping.
	pub const VIEW_SIZE: usize = 300;
	pub const MOB_CKEY: usize = 176;
	pub const MOB_SIGHT: usize = 196;
	pub const MOB_SEE_INFRARED: usize = 198;
	pub const MOB_SEE_IN_DARK: usize = 200;
	pub const MOB_SEE_INVISIBLE: usize = 201;
}
#[cfg(not(target_os = "windows"))]
mod at {
	pub const EYE: usize = 100;
	pub const VIRTUAL_EYE: usize = 116;
	pub const PERSPECTIVE: usize = 149;
	pub const PIXEL: usize = 224;
	pub const VIEW_SIZE: usize = 268;
	pub const MOB_CKEY: usize = 172;
	pub const MOB_SIGHT: usize = 192;
	pub const MOB_SEE_INFRARED: usize = 194;
	pub const MOB_SEE_IN_DARK: usize = 196;
	pub const MOB_SEE_INVISIBLE: usize = 197;
}

const IMAGE_TAG: u8 = 0x0D;
const PREFETCH_AHEAD: usize = 8;
const IMAGE_APPEARANCE: usize = 0;
const IMAGE_LOC: usize = 24;
const IMAGE_VIS_CONTENTS: usize = 36;

#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_note_image_dirty(id: u32, thread_id: u32) {
	if !RECORDING.load(Ordering::Acquire) {
		return;
	}
	if thread_id != GAME_THREAD.load(Ordering::Relaxed) {
		return;
	}
	EVENTS.0.borrow_mut().dirty_images.push(id);
}

#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_note_image_free(id: u32, thread_id: u32) {
	if !RECORDING.load(Ordering::Acquire) {
		return;
	}
	if thread_id != GAME_THREAD.load(Ordering::Relaxed) {
		return;
	}
	EVENTS.0.borrow_mut().freed_images.push(id);
}

#[unsafe(no_mangle)]
pub extern "C" fn replay_recorder_note_container_dirty(container: usize, thread_id: u32) {
	if !RECORDING.load(Ordering::Acquire) {
		return;
	}
	if thread_id != GAME_THREAD.load(Ordering::Relaxed) {
		return;
	}
	let mut events = EVENTS.0.borrow_mut();
	if events.dirty_containers.last().copied() != Some(container) {
		events.dirty_containers.push(container);
	}
}

/// What the file last said, so only changes get written, and the buffers each
/// tick hands the next so a tick reads into memory it already owns.
#[derive(Default)]
pub struct Sent {
	/// Client struct address last paired with each mob; a change forces a fresh
	/// read of both lists.
	client_ptrs: FxHashMap<u32, usize>,
	views: FxHashMap<u32, View>,
	screens: FxHashMap<u32, Vec<Ref>>,
	images_lists: FxHashMap<u32, Vec<u32>>,
	/// Images named by `vis_contents` lists on the previous tick.
	vis_images: Vec<u32>,
	/// Number of stored client `images_lists` + `vis_images` entries naming
	/// each image id. Indexed by image id.
	image_refs: Vec<u32>,
	/// Indexed by image id.
	images: Vec<Option<Image>>,
	/// Dense list of currently held image ids (`images[id].is_some()`), paired
	/// with `held_pos` for O(1) swap-remove.
	held_ids: Vec<u32>,
	held_pos: Vec<u32>,
	/// Every client as BYOND has it this tick, sorted by mob. Its lists hold
	/// last tick's buffers until the next read reuses them.
	clients: Vec<Client>,
	/// Scratch buffers kept between ticks.
	stale: Vec<Image>,
	rewritten: Vec<u32>,
	/// Images whose `ImageGone` went out this tick, for `animation::scan`.
	gone: Vec<u32>,
	check_ids: Vec<u32>,
	maybe_dropped: Vec<u32>,
	missing_ids: Vec<u32>,
	freed_image_set: BitSet,
	dirty_containers: FxHashSet<usize>,
	images_diff: ImagesDiff,
}

#[derive(Default)]
struct ImagesDiff {
	/// Per-image-id generation stamps for `old_mid`, `new_mid`, and `removed`.
	old_stamp: Vec<u32>,
	new_stamp: Vec<u32>,
	removed_stamp: Vec<u32>,
	generation: u32,
	removed: Vec<u32>,
	inserted: Vec<(u32, u32)>,
}

impl ImagesDiff {
	fn next_generation(&mut self) -> u32 {
		let next = self.generation.wrapping_add(1);
		if next == 0 {
			self.old_stamp.fill(0);
			self.new_stamp.fill(0);
			self.removed_stamp.fill(0);
			self.generation = 1;
		} else {
			self.generation = next;
		}
		self.generation
	}
}

pub enum ImageCheck {
	Missing,
	Unchanged,
	Changed(Image),
}

impl Sent {
	/// Whether the file holds this image right now: some client or some
	/// `vis_contents` list names it.
	pub fn holds(&self, id: u32) -> bool {
		self.images.get(id as usize).is_some_and(Option::is_some)
	}

	/// The images this tick wrote a record for. The file may not have their
	/// animation chain yet, since a chain can start before its image is listed.
	pub fn rewritten(&self) -> &[u32] {
		&self.rewritten
	}

	/// The images whose `ImageGone` was written this tick.
	pub fn gone(&self) -> &[u32] {
		&self.gone
	}

	fn ref_count(&self, id: u32) -> u32 {
		self.image_refs.get(id as usize).copied().unwrap_or(0)
	}

	fn inc_ref(&mut self, id: u32) {
		let idx = id as usize;
		if self.image_refs.len() <= idx {
			self.image_refs.resize(idx + 1, 0);
		}
		let count = &mut self.image_refs[idx];
		if *count == 0 {
			self.check_ids.push(id);
		}
		*count += 1;
	}

	fn dec_ref(&mut self, id: u32) {
		let idx = id as usize;
		let count = &mut self.image_refs[idx];
		debug_assert!(*count > 0);
		*count -= 1;
		if *count == 0 {
			self.maybe_dropped.push(id);
		}
	}

	fn insert_held_id(&mut self, id: u32) {
		let idx = id as usize;
		if self.held_pos.len() <= idx {
			self.held_pos.resize(idx + 1, u32::MAX);
		}
		let pos = self.held_ids.len() as u32;
		self.held_ids.push(id);
		self.held_pos[idx] = pos;
	}

	fn remove_held_id(&mut self, id: u32) {
		let idx = id as usize;
		let pos = self.held_pos[idx] as usize;
		let last = self.held_ids.pop().expect("held image is in held_ids");
		if pos < self.held_ids.len() {
			self.held_ids[pos] = last;
			self.held_pos[last as usize] = pos as u32;
		}
		self.held_pos[idx] = u32::MAX;
	}

	/// The file forgets a mob's view with its AtomGone or ViewGone.
	pub fn forget_mob(&mut self, slot: u32) {
		self.client_ptrs.remove(&slot);
		self.views.remove(&slot);
		self.screens.remove(&slot);
		if let Some(old_images) = self.images_lists.remove(&slot) {
			for id in old_images {
				self.dec_ref(id);
			}
		}
	}
}

/// One client as BYOND has it this tick.
#[derive(Clone, Debug, PartialEq)]
pub struct Client {
	pub ptr: usize,
	pub view: View,
	pub screen: Vec<Ref>,
	pub images: Vec<u32>,
	/// False when the container hooks reported no edits and the client/mob
	/// pairing is unchanged, so the corresponding Vec was not re-read.
	pub screen_read: bool,
	pub images_read: bool,
	images_changed: bool,
}

/// What went away this tick, and so may sit in a list under the same number
/// as something new. Kept between ticks for its memory: `clear` unsets only
/// what the tick set.
#[derive(Default)]
pub struct Freed {
	objs: BitSet,
	mobs: BitSet,
	appearances: BitSet,
	atoms: Vec<Ref>,
	appearance_ids: Vec<u32>,
}

impl Freed {
	pub fn free_atom(&mut self, atom: Ref) {
		match atom.atom_kind() {
			Some(AtomKind::Obj) => self.objs.insert(atom.id),
			Some(AtomKind::Mob) => self.mobs.insert(atom.id),
			None => unreachable!("only objs and mobs are freed through here"),
		}
		self.atoms.push(atom);
	}

	pub fn free_appearance(&mut self, id: u32) {
		self.appearances.insert(id);
		self.appearance_ids.push(id);
	}

	pub fn atom_freed(&self, thing: Ref) -> bool {
		match thing.atom_kind() {
			Some(AtomKind::Obj) => self.objs.contains(thing.id),
			Some(AtomKind::Mob) => self.mobs.contains(thing.id),
			None => false,
		}
	}

	pub fn appearance_freed(&self, id: u32) -> bool {
		self.appearances.contains(id)
	}

	/// Every obj and mob freed this tick, in the order they were reported.
	pub fn atoms(&self) -> &[Ref] {
		&self.atoms
	}

	pub fn has_atoms(&self) -> bool {
		!self.atoms.is_empty()
	}

	pub fn has_appearances(&self) -> bool {
		!self.appearance_ids.is_empty()
	}

	pub fn clear(&mut self) {
		for atom in self.atoms.drain(..) {
			match atom.atom_kind() {
				Some(AtomKind::Obj) => self.objs.remove(atom.id),
				Some(AtomKind::Mob) => self.mobs.remove(atom.id),
				None => false,
			};
		}
		for id in self.appearance_ids.drain(..) {
			self.appearances.remove(id);
		}
	}
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn scan(
	sent: &mut Sent,
	written: &mut appearance::Written,
	vis_images: &[u32],
	dirty_images: &mut Vec<u32>,
	freed_images: &mut Vec<u32>,
	dirty_containers: &mut Vec<usize>,
	freed: &Freed,
	resized: bool,
	out: &mut Vec<u8>,
) {
	sent.dirty_containers.clear();
	sent.dirty_containers.extend(dirty_containers.drain(..));
	unsafe { read_clients(sent, freed) };
	let table = unsafe { *globals::image_table_ptr() };
	let count = unsafe { *globals::image_table_count() };
	diff(
		sent,
		vis_images,
		Some((dirty_images.as_slice(), freed_images.as_slice())),
		|id, old, force_resend, out| {
			if id >= count {
				return ImageCheck::Missing;
			}
			let image = unsafe { *table.add(id as usize) } as usize;
			if image == 0 {
				return ImageCheck::Missing;
			}
			let appearance: u32 = unsafe { read(image + IMAGE_APPEARANCE) };
			let loc = unsafe { value_ref(image + IMAGE_LOC) };
			let vis_vector: usize = unsafe { read(image + IMAGE_VIS_CONTENTS) };
			unsafe { appearance::ensure(appearance, written, out) };
			if !force_resend
				&& let Some(old) = old
				&& old.appearance == appearance
				&& old.loc == loc
				&& unsafe { vis::members_eq(vis_vector, &old.vis) }
			{
				return ImageCheck::Unchanged;
			}
			ImageCheck::Changed(Image {
				id,
				appearance,
				loc,
				vis: unsafe { vis::members(vis_vector) },
			})
		},
		|id| {
			if id < count {
				prefetch(unsafe { *table.add(id as usize) } as usize);
			}
		},
		freed,
		resized,
		out,
	);
	dirty_images.clear();
	freed_images.clear();
}

/// Every client with a mob, read into the buffers `clients` already holds.
/// Only walks `client.screen` or `client.images` when the container hooks
/// noted an edit or the client/mob pairing changed.
unsafe fn read_clients(sent: &mut Sent, freed: &Freed) {
	let table = unsafe { *globals::client_table_ptr() };
	let count = globals::client_table_count_value() as usize;
	let mob_at = globals::client_mob_offset();
	let screen_at = symbols::get().client_screen_offset;
	let images_at = symbols::get().client_images_offset;
	let mobs = unsafe { *globals::atom_b_table_ptr() };
	let mob_count = unsafe { *globals::atom_b_table_count() } as usize;
	let has_dirty = !sent.dirty_containers.is_empty();
	let has_freed_atoms = freed.has_atoms();
	let mut found = 0;
	for i in 0..count {
		let client = unsafe { *table.add(i) } as usize;
		if client == 0 {
			continue;
		}
		let mob = unsafe { value_ref(client + mob_at) };
		if mob.atom_kind() != Some(AtomKind::Mob) || mob.id as usize >= mob_count {
			continue;
		}
		let mob_ptr = unsafe { *mobs.add(mob.id as usize) } as usize;
		if mob_ptr == 0 {
			continue;
		}
		let (mut ckey, mut screen, mut images) = match sent.clients.get_mut(found) {
			Some(old) => (
				mem::take(&mut old.view.ckey),
				mem::take(&mut old.screen),
				mem::take(&mut old.images),
			),
			None => Default::default(),
		};
		ckey.clear();
		ckey.extend_from_slice(
			unsafe { appearance::string_bytes(read(mob_ptr + at::MOB_CKEY)) }.unwrap_or_default(),
		);
		let view = unsafe {
			View {
				mob: mob.id,
				ckey,
				eye: value_ref(client + at::EYE),
				virtual_eye: value_ref(client + at::VIRTUAL_EYE),
				view: [
					read(client + at::VIEW_SIZE),
					read(client + at::VIEW_SIZE + 2),
				],
				pixel: std::array::from_fn(|i| read(client + at::PIXEL + 2 * i)),
				perspective: read(client + at::PERSPECTIVE),
				sight: read(mob_ptr + at::MOB_SIGHT),
				see_invisible: read(mob_ptr + at::MOB_SEE_INVISIBLE),
				see_in_dark: read(mob_ptr + at::MOB_SEE_IN_DARK),
				see_infrared: read::<u8>(mob_ptr + at::MOB_SEE_INFRARED) & 1 != 0,
			}
		};
		let same_client = (!has_freed_atoms || !freed.atom_freed(mob))
			&& sent.client_ptrs.get(&mob.id).copied() == Some(client);
		let screen_read =
			!same_client || (has_dirty && sent.dirty_containers.contains(&(client + screen_at)));
		if screen_read {
			screen.clear();
			unsafe {
				container(client + screen_at, |value| {
					screen.push(Ref {
						tag: value.tag as u8,
						id: value.data,
					})
				})
			};
		}
		let images_read =
			!same_client || (has_dirty && sent.dirty_containers.contains(&(client + images_at)));
		if images_read {
			images.clear();
			unsafe {
				container(client + images_at, |value| {
					if value.tag as u8 == IMAGE_TAG {
						images.push(value.data);
					}
				})
			};
		}
		let fresh = Client {
			ptr: client,
			view,
			screen,
			images,
			screen_read,
			images_read,
			images_changed: false,
		};
		if found == sent.clients.len() {
			sent.clients.push(fresh);
		} else {
			sent.clients[found] = fresh;
		}
		found += 1;
	}
	sent.clients.truncate(found);
}

/// A Value field as a Ref; only the low byte of the tag dword is the tag.
pub unsafe fn value_ref(at: usize) -> Ref {
	let value: Value = unsafe { read(at) };
	Ref {
		tag: value.tag as u8,
		id: value.data,
	}
}

/// Hands `each` the items of a `client.screen` or `client.images` container in
/// pool order, which is DM's list order while the pool has no hole.
// debt: after a removal the pool keeps a hole until its next indexed read, and
// an insert can land in it, so the order can differ from DM's until then. Only
// screen objects that tie on plane and layer would draw in another order.
unsafe fn container(at: usize, mut each: impl FnMut(Value)) {
	let count: u32 = unsafe { read(at + 16) };
	if count == 0 {
		return;
	}
	let (pages, page_table, mask): (u32, usize, u32) =
		unsafe { (read(at + 20), read(at + 24), read(at + 40)) };
	let per_page = mask + 1;
	let mut handed = 0;
	for page in 0..pages as usize {
		let first: usize = unsafe { read(page_table + 8 * page) };
		if first == 0 {
			continue;
		}
		for node in (0..per_page as usize).map(|slot| first + 44 * slot) {
			// slots past the last item were never handed out, so stop there
			if handed == count {
				return;
			}
			if unsafe { read::<u16>(node + 24) } == 0xFFFF {
				continue;
			}
			each(unsafe { read(node + 28) });
			handed += 1;
		}
	}
}

fn names_freed<'a>(freed: &Freed, refs: impl IntoIterator<Item = &'a Ref>) -> bool {
	refs.into_iter().any(|&thing| freed.atom_freed(thing))
}

fn stamp_set(stamps: &mut Vec<u32>, id: u32, generation: u32) {
	let idx = id as usize;
	if stamps.len() <= idx {
		stamps.resize(idx + 1, 0);
	}
	stamps[idx] = generation;
}

fn stamp_has(stamps: &[u32], id: u32, generation: u32) -> bool {
	stamps.get(id as usize).copied() == Some(generation)
}

/// Writes what takes the file's images list for `mob` from `old` to `new`: an
/// edit when that is shorter and rebuilds `new` exactly, else the whole list.
fn encode_images_change(
	mob: u32,
	old: &[u32],
	new: &[u32],
	scratch: &mut ImagesDiff,
	out: &mut Vec<u8>,
) {
	if old.is_empty() {
		return Record::encode_images(mob, new, out);
	}
	let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
	let max_suffix = (old.len() - prefix).min(new.len() - prefix);
	let suffix = old[old.len() - max_suffix..]
		.iter()
		.rev()
		.zip(new[new.len() - max_suffix..].iter().rev())
		.take_while(|(a, b)| a == b)
		.count();
	let old_mid = &old[prefix..old.len() - suffix];
	let new_mid = &new[prefix..new.len() - suffix];

	scratch.removed.clear();
	scratch.inserted.clear();

	if old_mid.is_empty() {
		if 2 * new_mid.len() >= new.len() {
			return Record::encode_images(mob, new, out);
		}
		scratch.inserted.extend(
			new_mid
				.iter()
				.enumerate()
				.map(|(offset, &id)| ((prefix + offset) as u32, id)),
		);
		return Record::encode_images_edit(mob, &[], &scratch.inserted, out);
	}

	let generation = scratch.next_generation();
	for &id in old_mid {
		stamp_set(&mut scratch.old_stamp, id, generation);
	}
	for &id in new_mid {
		stamp_set(&mut scratch.new_stamp, id, generation);
	}
	for &id in old_mid {
		if !stamp_has(&scratch.new_stamp, id, generation) {
			scratch.removed.push(id);
			stamp_set(&mut scratch.removed_stamp, id, generation);
		}
	}
	for (offset, &id) in new_mid.iter().enumerate() {
		if !stamp_has(&scratch.old_stamp, id, generation) {
			scratch.inserted.push(((prefix + offset) as u32, id));
		}
	}
	if scratch.removed.len() + 2 * scratch.inserted.len() >= new.len() {
		return Record::encode_images(mob, new, out);
	}
	// `apply_images_edit` removes every occurrence of a removed id across the
	// whole list, so a removed id that also sits in the unchanged prefix or
	// suffix would delete too much.
	if !scratch.removed.is_empty() {
		let in_unchanged = |slice: &[u32]| {
			if scratch.removed.len() == 1 {
				slice.contains(&scratch.removed[0])
			} else {
				slice
					.iter()
					.any(|&id| stamp_has(&scratch.removed_stamp, id, generation))
			}
		};
		if in_unchanged(&old[..prefix]) || in_unchanged(&old[old.len() - suffix..]) {
			return Record::encode_images(mob, new, out);
		}
	}
	// Items that stay can change order (the pool closing a hole), which an edit
	// cannot say, and repeats inside the changed window can also fool the sets.
	let mut ins_at = 0;
	let mut new_i = 0;
	let mut removed_seen = 0;
	for &old_id in old_mid {
		if stamp_has(&scratch.removed_stamp, old_id, generation) {
			removed_seen += 1;
			continue;
		}
		while ins_at < scratch.inserted.len()
			&& scratch.inserted[ins_at].0 as usize == prefix + new_i
		{
			ins_at += 1;
			new_i += 1;
		}
		if new_i >= new_mid.len() || new_mid[new_i] != old_id {
			return Record::encode_images(mob, new, out);
		}
		new_i += 1;
	}
	while ins_at < scratch.inserted.len() && scratch.inserted[ins_at].0 as usize == prefix + new_i {
		ins_at += 1;
		new_i += 1;
	}
	if removed_seen != scratch.removed.len()
		|| new_i != new_mid.len()
		|| ins_at != scratch.inserted.len()
	{
		return Record::encode_images(mob, new, out);
	}
	Record::encode_images_edit(mob, &scratch.removed, &scratch.inserted, out);
}

/// Writes what changed since `sent`, and what named something freed this tick
/// even when it reads the same, since the number may now mean something new.
/// `dirty_images` is `Some((dirty, freed_images))` in hook-driven mode, or
/// `None` to re-check every held image.
/// Order: ViewGone first, so a mob losing its client cannot wipe what another
/// mob just got; Image before the Images lists that name it; ImageGone last.
#[allow(clippy::too_many_arguments)]
pub fn diff(
	sent: &mut Sent,
	vis_images: &[u32],
	dirty_images: Option<(&[u32], &[u32])>,
	mut check_image: impl FnMut(u32, Option<&Image>, bool, &mut Vec<u8>) -> ImageCheck,
	prefetch: impl Fn(u32),
	freed: &Freed,
	resized: bool,
	out: &mut Vec<u8>,
) {
	sent.clients.sort_unstable_by_key(|client| client.view.mob);
	sent.rewritten.clear();
	sent.gone.clear();
	sent.check_ids.clear();
	sent.maybe_dropped.clear();
	sent.missing_ids.clear();
	let has_freed_atoms = freed.has_atoms();
	let has_freed_appearances = freed.has_appearances();

	// the file already forgot these with their AtomGone
	for thing in freed.atoms() {
		if thing.atom_kind() == Some(AtomKind::Mob) {
			sent.forget_mob(thing.id);
		}
	}

	let mut gone: Vec<u32> = sent
		.views
		.keys()
		.filter(|&&mob| {
			sent.clients
				.binary_search_by_key(&mob, |client| client.view.mob)
				.is_err()
		})
		.copied()
		.collect();
	gone.sort_unstable();
	for mob in gone {
		sent.forget_mob(mob);
		Record::ViewGone { mob }.encode(out);
	}

	// Update refcounts for vis_contents images and for clients whose images
	// list changed. inc_ref runs before dec_ref so newly listed images enter
	// `check_ids` and staying images never flicker to 0.
	if sent.vis_images.as_slice() != vis_images {
		for &id in vis_images {
			sent.inc_ref(id);
		}
		let old_vis = mem::take(&mut sent.vis_images);
		for &id in &old_vis {
			sent.dec_ref(id);
		}
		sent.vis_images = old_vis;
		sent.vis_images.clear();
		sent.vis_images.extend_from_slice(vis_images);
	}

	let mut clients = mem::take(&mut sent.clients);
	for client in &mut clients {
		if !client.images_read {
			client.images_changed = false;
			continue;
		}
		let mob = client.view.mob;
		let unchanged = sent
			.images_lists
			.get(&mob)
			.map_or(client.images.is_empty(), |old| {
				old.as_slice() == client.images.as_slice()
			});
		client.images_changed = !unchanged;
		if unchanged {
			continue;
		}
		for &id in &client.images {
			sent.inc_ref(id);
		}
		if let Some(old) = sent.images_lists.get(&mob) {
			let old_len = old.len();
			for i in 0..old_len {
				let id = sent.images_lists[&mob][i];
				sent.dec_ref(id);
			}
		}
	}

	match dirty_images {
		None => {
			let held = mem::take(&mut sent.held_ids);
			sent.check_ids.extend_from_slice(&held);
			sent.held_ids = held;
		}
		Some((dirty, freed_imgs)) => {
			if resized {
				let held = mem::take(&mut sent.held_ids);
				sent.check_ids.extend_from_slice(&held);
				sent.held_ids = held;
			} else {
				for &id in freed_imgs {
					sent.freed_image_set.insert(id);
					if sent.ref_count(id) > 0 || sent.holds(id) {
						sent.check_ids.push(id);
					}
				}
				for &id in dirty {
					if sent.ref_count(id) > 0 {
						sent.check_ids.push(id);
					}
				}
			}
		}
	}

	if !sent.check_ids.is_empty() {
		sent.check_ids.sort_unstable();
		sent.check_ids.dedup();
		let check_ids = mem::take(&mut sent.check_ids);
		for (at, &id) in check_ids.iter().enumerate() {
			if let Some(&ahead) = check_ids.get(at + PREFETCH_AHEAD) {
				prefetch(ahead);
			}
			let listed = sent.ref_count(id) > 0;
			let old = sent.images.get(id as usize).and_then(Option::as_ref);
			if !listed {
				// an image freed and unlisted in the same tick is handled by
				// `maybe_dropped`; nothing to read for it
				continue;
			}
			let image_freed = sent.freed_image_set.contains(id);
			let force_resend = match old {
				None => true,
				Some(old) => {
					resized
						|| image_freed
						|| (has_freed_appearances && freed.appearance_freed(old.appearance))
						|| (has_freed_atoms
							&& names_freed(freed, [&old.loc].into_iter().chain(&old.vis)))
				}
			};
			match check_image(id, old, force_resend, out) {
				ImageCheck::Missing => {
					if old.is_some() {
						sent.missing_ids.push(id);
					}
				}
				ImageCheck::Unchanged => {}
				ImageCheck::Changed(image) => {
					sent.stale.push(image);
				}
			}
		}
		sent.check_ids = check_ids;
	}
	if let Some((_, freed_imgs)) = dirty_images {
		for &id in freed_imgs {
			sent.freed_image_set.remove(id);
		}
	}

	// `check_ids` was sorted and deduped, so `stale` is already in id order.
	let mut stale = mem::take(&mut sent.stale);
	for image in stale.drain(..) {
		let id = image.id;
		image.encode(out);
		sent.rewritten.push(id);
		if sent.images.len() <= id as usize {
			sent.images.resize_with(id as usize + 1, || None);
		}
		let was_none = sent.images[id as usize].is_none();
		sent.images[id as usize] = Some(image);
		if was_none {
			sent.insert_held_id(id);
		}
	}
	sent.stale = stale;

	for client in &mut clients {
		let mob = client.view.mob;
		sent.client_ptrs.insert(mob, client.ptr);
		if sent.views.get(&mob) != Some(&client.view) {
			let mut view = client.view.clone();
			view.ckey = anon::alias(&view.ckey, out);
			Record::View(view).encode(out);
			sent.views.insert(mob, client.view.clone());
		}
		// A changed list swaps places with the stored one, so the stored one
		// is the new list and the client keeps a buffer to clear next tick.
		let old_screen = sent.screens.get(&mob).map_or(&[][..], Vec::as_slice);
		if client.screen_read {
			if old_screen != client.screen.as_slice()
				|| (has_freed_atoms && names_freed(freed, old_screen))
			{
				Record::encode_screen(mob, &client.screen, out);
				let stored = sent.screens.entry(mob).or_default();
				mem::swap(stored, &mut client.screen);
				if stored.is_empty() {
					sent.screens.remove(&mob);
				}
			}
		} else if has_freed_atoms && !old_screen.is_empty() && names_freed(freed, old_screen) {
			Record::encode_screen(mob, old_screen, out);
		}
		if client.images_changed {
			let old_images = sent.images_lists.get(&mob).map_or(&[][..], Vec::as_slice);
			encode_images_change(mob, old_images, &client.images, &mut sent.images_diff, out);
			let stored = sent.images_lists.entry(mob).or_default();
			mem::swap(stored, &mut client.images);
			if stored.is_empty() {
				sent.images_lists.remove(&mob);
			}
		}
	}
	sent.clients = clients;

	if sent.maybe_dropped.is_empty() && sent.missing_ids.is_empty() {
		return;
	}
	let mut dropped = mem::take(&mut sent.maybe_dropped);
	dropped.retain(|&id| sent.ref_count(id) == 0);
	dropped.append(&mut sent.missing_ids);
	dropped.sort_unstable();
	dropped.dedup();
	for &id in &dropped {
		if sent.images.get(id as usize).is_some_and(Option::is_some) {
			sent.images[id as usize] = None;
			sent.remove_held_id(id);
			sent.gone.push(id);
			Record::ImageGone { id }.encode(out);
		}
	}
	dropped.clear();
	sent.maybe_dropped = dropped;
}

#[cfg(test)]
mod tests {
	use super::*;

	fn obj(slot: u32) -> Ref {
		Ref::atom(AtomKind::Obj, slot)
	}

	fn client(mob: u32, ckey: &str, screen: Vec<Ref>, images: Vec<u32>) -> Client {
		Client {
			ptr: mob as usize,
			view: View {
				mob,
				ckey: ckey.as_bytes().to_vec(),
				eye: Ref::atom(AtomKind::Mob, mob),
				virtual_eye: Ref { tag: 1, id: 0 },
				view: [15, 15],
				pixel: [0; 4],
				perspective: 0,
				sight: 0,
				see_invisible: 0,
				see_in_dark: 2,
				see_infrared: false,
			},
			screen,
			images,
			screen_read: true,
			images_read: true,
			images_changed: false,
		}
	}

	fn image(id: u32, appearance: u32, vis: Vec<Ref>) -> Image {
		Image {
			id,
			appearance,
			loc: obj(1),
			vis,
		}
	}

	/// Runs one tick's diff in full-scan mode and returns the records it wrote.
	fn tick(
		sent: &mut Sent,
		clients: Vec<Client>,
		images: Vec<Image>,
		freed: &Freed,
	) -> Vec<Record> {
		tick_vis(sent, clients, &[], images, freed)
	}

	/// `tick`, with `vis_images` named by some `vis_contents` list.
	fn tick_vis(
		sent: &mut Sent,
		clients: Vec<Client>,
		vis_images: &[u32],
		images: Vec<Image>,
		freed: &Freed,
	) -> Vec<Record> {
		let images: FxHashMap<u32, Image> = images.into_iter().map(|i| (i.id, i)).collect();
		sent.clients = clients;
		let mut out = Vec::new();
		diff(
			sent,
			vis_images,
			None,
			|id, old, force_resend, _| match images.get(&id) {
				None => ImageCheck::Missing,
				Some(image) if !force_resend && old == Some(image) => ImageCheck::Unchanged,
				Some(image) => ImageCheck::Changed(image.clone()),
			},
			|_| {},
			freed,
			false,
			&mut out,
		);
		Record::decode_all(&out, replay_format::VERSION).unwrap()
	}

	fn nothing_freed() -> Freed {
		Freed::default()
	}

	#[test]
	fn a_mob_swap_between_two_clients_rewrites_both_and_drops_neither() {
		let mut sent = Sent::default();
		tick(
			&mut sent,
			vec![
				client(1, "alice", vec![obj(10)], vec![]),
				client(2, "bob", vec![obj(20)], vec![]),
			],
			vec![],
			&nothing_freed(),
		);
		let records = tick(
			&mut sent,
			vec![
				client(1, "bob", vec![obj(20)], vec![]),
				client(2, "alice", vec![obj(10)], vec![]),
			],
			vec![],
			&nothing_freed(),
		);
		assert!(
			!records.iter().any(|r| matches!(r, Record::ViewGone { .. })),
			"{records:?}"
		);
		let views: Vec<(u32, &[u8])> = records
			.iter()
			.filter_map(|r| match r {
				Record::View(view) => Some((view.mob, view.ckey.as_slice())),
				_ => None,
			})
			.collect();
		assert_eq!(views, [(1, &b"bob"[..]), (2, &b"alice"[..])]);
		assert!(records.contains(&Record::Screen {
			mob: 1,
			members: vec![obj(20)]
		}));
	}

	#[test]
	fn a_view_names_its_player_by_alias_when_there_is_a_key() {
		anon::begin("hunter2".to_owned());
		let records = tick(
			&mut Sent::default(),
			vec![client(1, "alice", vec![], vec![])],
			vec![],
			&nothing_freed(),
		);
		anon::end();

		let [Record::Alias { alias, sealed }, Record::View(view), ..] = &records[..] else {
			panic!("expected the Alias record ahead of the View: {records:?}");
		};
		assert_eq!(view.ckey, *alias);
		assert_eq!(
			replay_format::ckey_seal::open("hunter2", alias, sealed).as_deref(),
			Some("alice")
		);
	}

	#[test]
	fn a_client_leaving_sends_view_gone_once() {
		let mut sent = Sent::default();
		tick(
			&mut sent,
			vec![client(1, "alice", vec![obj(10)], vec![3])],
			vec![image(3, 9, vec![])],
			&nothing_freed(),
		);
		let records = tick(&mut sent, vec![], vec![], &nothing_freed());
		assert_eq!(records, [Record::ViewGone { mob: 1 }, Record::ImageGone {
			id: 3
		}]);
		assert_eq!(sent.gone(), [3]);
		assert_eq!(tick(&mut sent, vec![], vec![], &nothing_freed()), []);
		assert_eq!(sent.gone(), &[] as &[u32]);
	}

	#[test]
	fn a_mob_slot_reused_starts_over_without_view_gone() {
		let mut sent = Sent::default();
		tick(
			&mut sent,
			vec![client(1, "alice", vec![obj(10)], vec![])],
			vec![],
			&nothing_freed(),
		);
		let mut freed = Freed::default();
		freed.free_atom(Ref::atom(AtomKind::Mob, 1));
		// the same screen, so only forgetting the old mob makes it go out again
		let records = tick(
			&mut sent,
			vec![client(1, "carol", vec![obj(10)], vec![])],
			vec![],
			&freed,
		);
		assert!(
			!records.iter().any(|r| matches!(r, Record::ViewGone { .. })),
			"{records:?}"
		);
		assert!(records.contains(&Record::Screen {
			mob: 1,
			members: vec![obj(10)]
		}));
	}

	#[test]
	fn a_screen_member_freed_and_reused_resends_the_same_screen() {
		let mut sent = Sent::default();
		let now = || vec![client(1, "alice", vec![obj(10)], vec![])];
		tick(&mut sent, now(), vec![], &nothing_freed());
		assert_eq!(tick(&mut sent, now(), vec![], &nothing_freed()), []);
		let mut freed = Freed::default();
		freed.free_atom(obj(10));
		assert_eq!(tick(&mut sent, now(), vec![], &freed), [Record::Screen {
			mob: 1,
			members: vec![obj(10)]
		}]);
	}

	#[test]
	fn an_image_vis_member_replaced_in_its_slot_resends_the_image() {
		let mut sent = Sent::default();
		let now = || vec![client(1, "alice", vec![], vec![3])];
		let shown = || vec![image(3, 9, vec![obj(7)])];
		tick(&mut sent, now(), shown(), &nothing_freed());
		assert_eq!(tick(&mut sent, now(), shown(), &nothing_freed()), []);
		let mut freed = Freed::default();
		freed.free_atom(obj(7));
		assert_eq!(tick(&mut sent, now(), shown(), &freed), [Record::Image(
			image(3, 9, vec![obj(7)])
		)]);
	}

	#[test]
	fn an_image_appearance_released_and_redefined_resends_the_image() {
		let mut sent = Sent::default();
		let now = || vec![client(1, "alice", vec![], vec![3])];
		let shown = || vec![image(3, 9, vec![])];
		tick(&mut sent, now(), shown(), &nothing_freed());
		assert_eq!(tick(&mut sent, now(), shown(), &nothing_freed()), []);
		let mut freed = Freed::default();
		freed.free_appearance(9);
		assert_eq!(tick(&mut sent, now(), shown(), &freed), [Record::Image(
			image(3, 9, vec![])
		)]);
	}

	#[test]
	fn an_image_two_clients_list_is_written_once() {
		let records = tick(
			&mut Sent::default(),
			vec![
				client(1, "alice", vec![], vec![3]),
				client(2, "bob", vec![], vec![3]),
			],
			vec![image(3, 9, vec![])],
			&nothing_freed(),
		);
		let written = records
			.iter()
			.filter(|r| matches!(r, Record::Image(_)))
			.count();
		assert_eq!(written, 1, "{records:?}");
	}

	/// Two ticks of one client: the first lists `before`, the second `after`.
	/// Returns the second tick's records.
	fn relist(before: &[u32], after: &[u32]) -> Vec<Record> {
		let mut sent = Sent::default();
		let shown = |ids: &[u32]| ids.iter().map(|&id| image(id, 9, vec![])).collect();
		let listing = |ids: &[u32]| vec![client(1, "alice", vec![], ids.to_vec())];
		tick(&mut sent, listing(before), shown(before), &nothing_freed());
		tick(&mut sent, listing(after), shown(after), &nothing_freed())
	}

	#[test]
	fn a_list_that_lost_one_image_and_gained_one_is_written_as_an_edit() {
		let records = relist(&[3, 4, 5, 6, 7, 8], &[3, 4, 6, 7, 8, 9]);
		assert!(
			records.contains(&Record::ImagesEdit {
				mob: 1,
				removed: vec![5],
				inserted: vec![(5, 9)],
			}),
			"{records:?}"
		);
		// as many images read as held, and still one of them is gone
		assert!(
			records.contains(&Record::ImageGone { id: 5 }),
			"{records:?}"
		);
	}

	#[test]
	fn an_image_that_took_a_freed_slot_in_the_middle_is_written_at_its_position() {
		let records = relist(&[3, 4, 5, 6, 7, 8], &[3, 4, 9, 6, 7, 8]);
		assert!(
			records.contains(&Record::ImagesEdit {
				mob: 1,
				removed: vec![5],
				inserted: vec![(2, 9)],
			}),
			"{records:?}"
		);
	}

	#[test]
	fn a_list_whose_kept_images_changed_order_is_written_whole() {
		let records = relist(&[3, 4, 5, 6, 7, 8], &[8, 7, 6, 5, 4, 3]);
		assert!(
			records.contains(&Record::Images {
				mob: 1,
				images: vec![8, 7, 6, 5, 4, 3],
			}),
			"{records:?}"
		);
	}

	#[test]
	fn a_list_that_mostly_changed_is_written_whole() {
		let records = relist(&[3, 4, 5], &[6, 7, 8]);
		assert!(
			records.contains(&Record::Images {
				mob: 1,
				images: vec![6, 7, 8],
			}),
			"{records:?}"
		);
	}

	#[test]
	fn images_edit_handles_appends_middle_inserts_and_duplicates() {
		let cases: &[(&[u32], &[u32], bool)] = &[
			(&[3, 4, 5, 6], &[3, 4, 5, 6, 7], true),
			(&[3, 4, 5, 6], &[3, 4, 9, 5, 6], true),
			(&[3, 4, 5, 6], &[3, 4, 6], true),
			// duplicate 3 sits in the unchanged prefix, so removing the second
			// 3 cannot be expressed as a value-based removal
			(&[3, 4, 5, 3, 6], &[3, 4, 5, 6], false),
			(&[3, 4, 5, 6, 3], &[4, 5, 6, 3], false),
			(&[3, 4, 5, 4, 6], &[3, 4, 5, 6], false),
		];
		let mut scratch = ImagesDiff::default();
		for &(old, new, expect_edit) in cases {
			let mut out = Vec::new();
			encode_images_change(1, old, new, &mut scratch, &mut out);
			let [record] = &Record::decode_all(&out, replay_format::VERSION).unwrap()[..] else {
				panic!("expected one record for {old:?} -> {new:?}");
			};
			match record {
				Record::ImagesEdit {
					removed, inserted, ..
				} => {
					assert!(expect_edit, "unexpected edit for {old:?} -> {new:?}");
					let mut rebuilt = old.to_vec();
					assert!(
						replay_format::apply_images_edit(&mut rebuilt, removed, inserted),
						"edit failed for {old:?} -> {new:?}: {record:?}"
					);
					assert_eq!(rebuilt, new, "edit mismatch for {old:?} -> {new:?}");
				}
				Record::Images { images, .. } => {
					assert!(!expect_edit, "expected edit for {old:?} -> {new:?}");
					assert_eq!(images, new);
				}
				other => panic!("unexpected record {other:?}"),
			}
		}
	}

	#[test]
	fn rewritten_names_only_the_images_written_this_tick() {
		let mut sent = Sent::default();
		let now = || vec![client(1, "alice", vec![], vec![3, 4])];
		tick(
			&mut sent,
			now(),
			vec![image(3, 9, vec![]), image(4, 9, vec![])],
			&nothing_freed(),
		);
		assert_eq!(sent.rewritten(), [3, 4]);
		tick(
			&mut sent,
			now(),
			vec![image(3, 9, vec![]), image(4, 10, vec![])],
			&nothing_freed(),
		);
		assert_eq!(sent.rewritten(), [4]);
	}

	#[test]
	fn an_image_only_a_vis_list_names_is_written_once_and_dropped_with_the_list() {
		let mut sent = Sent::default();
		let shown = || vec![image(3, 9, vec![])];
		assert_eq!(
			tick_vis(&mut sent, vec![], &[3], shown(), &nothing_freed()),
			[Record::Image(image(3, 9, vec![]))]
		);
		assert_eq!(
			tick_vis(&mut sent, vec![], &[3], shown(), &nothing_freed()),
			[]
		);
		assert_eq!(
			tick_vis(&mut sent, vec![], &[], vec![], &nothing_freed()),
			[Record::ImageGone { id: 3 }]
		);
	}

	#[test]
	fn an_image_a_client_dropped_stays_while_a_vis_list_names_it() {
		let mut sent = Sent::default();
		let shown = || vec![image(3, 9, vec![])];
		tick_vis(
			&mut sent,
			vec![client(1, "alice", vec![], vec![3])],
			&[3],
			shown(),
			&nothing_freed(),
		);
		let records = tick_vis(
			&mut sent,
			vec![client(1, "alice", vec![], vec![])],
			&[3],
			shown(),
			&nothing_freed(),
		);
		assert!(
			!records
				.iter()
				.any(|r| matches!(r, Record::ImageGone { .. })),
			"{records:?}"
		);
		assert!(sent.holds(3));
	}

	#[test]
	fn an_image_only_a_vis_list_names_is_written_again_when_it_changes() {
		let mut sent = Sent::default();
		tick_vis(
			&mut sent,
			vec![],
			&[3],
			vec![image(3, 9, vec![])],
			&nothing_freed(),
		);
		tick_vis(
			&mut sent,
			vec![],
			&[3],
			vec![image(3, 10, vec![])],
			&nothing_freed(),
		);
		assert_eq!(sent.rewritten(), [3]);
	}

	#[test]
	fn incremental_mode_reads_only_dirty_or_freed_images() {
		let mut sent = Sent::default();
		let mut live: FxHashMap<u32, Image> = [image(3, 9, vec![]), image(4, 9, vec![])]
			.into_iter()
			.map(|i| (i.id, i))
			.collect();
		let run = |sent: &mut Sent,
		           clients: Vec<Client>,
		           dirty: &[u32],
		           freed_imgs: &[u32],
		           live: &FxHashMap<u32, Image>| {
			sent.clients = clients;
			let mut out = Vec::new();
			let mut checked = Vec::new();
			diff(
				sent,
				&[],
				Some((dirty, freed_imgs)),
				|id, old, force_resend, _| {
					checked.push(id);
					match live.get(&id) {
						None => ImageCheck::Missing,
						Some(img) if !force_resend && old == Some(img) => ImageCheck::Unchanged,
						Some(img) => ImageCheck::Changed(img.clone()),
					}
				},
				|_| {},
				&nothing_freed(),
				false,
				&mut out,
			);
			let records = Record::decode_all(&out, replay_format::VERSION).unwrap();
			(records, checked)
		};

		// tick 1: new client lists 3 and 4, both read
		let (_, checked) = run(
			&mut sent,
			vec![client(1, "alice", vec![], vec![3, 4])],
			&[],
			&[],
			&live,
		);
		assert_eq!(checked, [3, 4]);

		// tick 2: nothing dirty, container not re-read -> zero image reads
		let mut unchanged = client(1, "alice", vec![], vec![]);
		unchanged.screen_read = false;
		unchanged.images_read = false;
		let (records, checked) = run(&mut sent, vec![unchanged.clone()], &[], &[], &live);
		assert!(records.is_empty());
		assert!(checked.is_empty());

		// tick 3: image 4 changed -> only 4 is read and written
		live.insert(4, image(4, 10, vec![]));
		let (records, checked) = run(&mut sent, vec![unchanged.clone()], &[4], &[], &live);
		assert_eq!(checked, [4]);
		assert_eq!(records, [Record::Image(image(4, 10, vec![]))]);

		// tick 4: image 3 deleted and reused in the same tick with identical
		// fields -> freed_imgs forces a resend
		let (records, checked) = run(&mut sent, vec![unchanged], &[], &[3], &live);
		assert_eq!(checked, [3]);
		assert_eq!(records, [Record::Image(image(3, 9, vec![]))]);
	}
}
