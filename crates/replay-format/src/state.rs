//! Replays records into the map they describe, and notes every place the file
//! breaks its own rules. The dump tool and the acceptance test both read
//! through this.

use crate::{
	AnimationStep, Appearance, Atom, AtomKind, ChatPicture, EndReason, FastMap, FastSet, Filter,
	Flick, Image, NONE, Record, Ref, ReleaseKind, View, apply_images_edit, ddmi,
};
use std::sync::Arc;

/// BYOND's Value tag for an image, which is how an Images list names one here.
const IMAGE_TAG: u8 = 0x0D;

fn image_ref(id: u32) -> Ref {
	Ref { tag: IMAGE_TAG, id }
}

/// The map cell an atom stands on, or None when it is inside something or
/// nowhere.
fn on_turf(atom: &Atom) -> Option<u32> {
	(atom.loc_tag == Ref::TURF).then_some(atom.loc_data)
}

/// A per-player list that names other things.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
enum Lister {
	Screen(u32),
	Images(u32),
	/// An image names its `loc` and its `vis` members.
	Image(u32),
}

/// A target's chain with the tick it was written in. A client sent the chain
/// then times it from that tick, so the reader has to as well.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Animated {
	pub steps: Vec<AnimationStep>,
	pub unix_ns: u64,
	pub world_time: f32,
}

/// Cloned for the viewer's seek snapshots. An appearance never changes once
/// defined, so a clone shares the bodies instead of copying them. Equal when
/// every field is, its own bookkeeping included, which is what a read-in
/// cache has to give back.
#[derive(Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct State {
	pub appearances: FastMap<u32, Arc<Appearance>>,
	pub strings: FastMap<u32, Vec<u8>>,
	pub atoms: FastMap<(AtomKind, u32), Atom>,
	/// The objs and mobs standing on each map cell, so a viewer finds what is
	/// on a tile without walking every atom of the round. Within each kind, in
	/// BYOND's own order for the tile (oldest first, the order it draws ties
	/// in) when the file records `Atom::next`, else in the order they came.
	pub on_cell: FastMap<u32, Vec<Ref>>,
	pub cells: Vec<u32>,
	/// The area each map cell is in, `NONE` for none.
	pub cell_areas: Vec<u32>,
	/// The appearance each area shows. An area that is gone is not here.
	pub areas: FastMap<u32, u32>,
	pub map_size: (u16, u16, u16),
	/// Every holder whose `vis_contents` is not empty.
	pub vis_contents: FastMap<Ref, Vec<Ref>>,
	/// The latest flick on each target, with the `unix_ns` of its tick.
	pub flicks: FastMap<Ref, (Flick, u64)>,
	/// Every obj and mob with particles now.
	pub particles: FastMap<Ref, Particles>,
	/// Every target whose last Animation was not empty. Its steps count as
	/// showing their appearances: BYOND holds a reference on each.
	pub animations: FastMap<Ref, Animated>,
	/// The latest Tick's `unix_ns`.
	pub time_ns: u64,
	/// The latest Tick's world time, in deciseconds.
	pub world_time: f32,
	/// The tick being read, until its TickEnd.
	pub tick: Option<u32>,
	pub ticks: u32,
	pub end: Option<(EndReason, u32)>,
	pub errors: Vec<String>,
	/// Each connected player's View, by the mob slot their client is on.
	pub views: FastMap<u32, View>,
	/// `client.screen`, by mob slot. A client with an empty one has none here.
	pub screens: FastMap<u32, Vec<Ref>>,
	/// `client.images` as image ids, by mob slot.
	pub client_images: FastMap<u32, Vec<u32>>,
	/// The name game code gave each mob, by mob slot. A mob with none is not
	/// here.
	pub mob_names: FastMap<u32, Vec<u8>>,
	/// Every image some client or some `vis_contents` list names.
	pub images: FastMap<u32, Image>,
	/// Every resource the file has defined so far.
	pub resources: FastSet<u32>,
	/// Which screens, images and images lists name each obj, mob or image.
	listed_in: FastMap<Ref, FastSet<Lister>>,
	/// The other way round: what each list names.
	names: FastMap<Lister, FastSet<Ref>>,
	/// Lists that named something that went away. Each has to be sent again
	/// before the tick ends, the same as a `vis_contents` holder.
	lists_stale: FastSet<Lister>,
	/// Which holders list each obj, mob or image, so a member going away finds
	/// them.
	held_by: FastMap<Ref, FastSet<Ref>>,
	/// Holders that listed a member when it went away. Each has to get a new
	/// VisContents before the tick ends, the same as a stale appearance.
	vis_stale: FastSet<Ref>,
	/// How many atoms and cells show each appearance id right now.
	shown: FastMap<u32, u32>,
	/// Atoms and cells that showed an appearance when it was released. BYOND
	/// only frees an appearance nothing holds, so each of them has to get a new
	/// record before the tick ends, or the file shows the wrong thing.
	stale: FastMap<u32, u32>,
	/// Strings released in the tick being read.
	strings_released: FastSet<u32>,
	/// Appearances defined in the tick being read. One that names a string
	/// released later in the same tick has to see it written again.
	defined_this_tick: Vec<u32>,
	/// Atoms on a turf read in the tick being read with a `next`, and which
	/// of them came onto their tile in it.
	read_on_turf: Vec<Ref>,
	arrived: FastSet<Ref>,
	/// Every obj and mob read in the tick being read. The recorder writes a
	/// tick's atoms before its MapSize, so these already carry the new size's
	/// cell numbers.
	read_this_tick: FastSet<Ref>,
}

/// An atom's particle set: which `/particles` datum, its settings as
/// BYOND sends them, and the `unix_ns` it was first given that datum. Settings
/// changed later keep the time: particles already out keep going.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Particles {
	pub set: u32,
	pub bytes: Arc<[u8]>,
	pub since_ns: u64,
}

impl State {
	pub fn apply(&mut self, record: &Record) {
		match record {
			Record::Tick {
				seq,
				unix_ns,
				world_time,
			} => {
				if let Some(open) = self.tick {
					self.error(format!("tick {seq} starts before tick {open} ended"));
				}
				self.tick = Some(*seq);
				self.time_ns = *unix_ns;
				self.world_time = *world_time;
			}
			Record::End {
				reason,
				off_thread_releases,
			} => {
				if let Some(open) = self.tick {
					self.error(format!("the file ends inside tick {open}"));
				}
				self.end = Some((*reason, *off_thread_releases));
			}
			_ if self.tick.is_none() => self.error(format!("{record:?} outside a tick")),
			_ => self.apply_in_tick(record),
		}
	}

	fn apply_in_tick(&mut self, record: &Record) {
		match record {
			Record::Tick { .. } | Record::End { .. } => unreachable!("handled by apply"),
			Record::MapSize { maxx, maxy, maxz } => {
				let old = std::mem::replace(&mut self.map_size, (*maxx, *maxy, *maxz));
				self.renumber_cells(old);
				for id in std::mem::take(&mut self.cells) {
					self.unshow(id);
				}
				let cells = *maxx as usize * *maxy as usize * *maxz as usize;
				self.cells = vec![crate::NONE; cells];
				self.cell_areas = vec![crate::NONE; cells];
				// cell numbers change with the size, so every list goes and the
				// recorder sends the ones that are not empty again
				self.vis_contents.clear();
				self.held_by.clear();
				self.vis_stale.clear();
				self.flicks.retain(|target, _| target.tag != Ref::TURF);
				let turfs: Vec<Ref> = self
					.animations
					.keys()
					.filter(|target| target.tag == Ref::TURF)
					.copied()
					.collect();
				for target in turfs {
					self.set_animation(target, Vec::new());
				}
				// an image can sit on a turf or show one, so all of them come
				// again
				self.lists_stale
					.extend(self.images.keys().map(|&id| Lister::Image(id)));
			}
			Record::String { id, bytes } => {
				self.strings.insert(*id, bytes.clone());
			}
			Record::Appearance { id, body } => {
				let icons = [body.icon]
					.into_iter()
					.chain(body.filters.iter().filter_map(Filter::icon_used));
				for icon in icons {
					self.check_resource(icon, || format!("appearance {id}"));
				}
				for string in body.strings() {
					if !self.strings.contains_key(&string) {
						self.error(format!(
							"appearance {id} uses string {string}, never written"
						));
					}
				}
				// `overlays += null` keeps an entry, 0xFFFF, that draws nothing
				for nested in body.overlays.iter().chain(&body.underlays) {
					if *nested != NONE && !self.appearances.contains_key(nested) {
						self.error(format!(
							"appearance {id} uses appearance {nested}, never written"
						));
					}
				}
				self.appearances.insert(*id, Arc::new((**body).clone()));
				self.defined_this_tick.push(*id);
			}
			Record::Release { kind, id } => {
				let known = match kind {
					ReleaseKind::Appearance => {
						let holders = self.shown.get(id).copied().unwrap_or(0);
						if holders > 0 {
							self.stale.insert(*id, holders);
						}
						self.appearances.remove(id).is_some()
					}
					ReleaseKind::String => {
						self.strings_released.insert(*id);
						self.strings.remove(id).is_some()
					}
				};
				if !known {
					self.error(format!("release of {kind:?} {id}, never written"));
				}
			}
			Record::Atom(atom) => {
				self.check_appearance(atom.appearance, || format!("{:?} {}", atom.kind, atom.slot));
				self.show(atom.appearance);
				let me = Ref::atom(atom.kind, atom.slot);
				let old = self.atoms.insert((atom.kind, atom.slot), atom.clone());
				let was_on = old.as_ref().and_then(on_turf);
				if let Some(old) = old {
					self.unshow(old.appearance);
				}
				let now_on = on_turf(atom);
				if was_on != now_on {
					self.leave_cell(was_on, me);
					if let Some(cell) = now_on {
						self.on_cell.entry(cell).or_default().push(me);
						self.arrived.insert(me);
					}
				}
				if now_on.is_some() && atom.next.is_some() {
					self.read_on_turf.push(me);
				}
				self.read_this_tick.insert(me);
			}
			Record::AtomGone { kind, slot } => {
				match self.atoms.remove(&(*kind, *slot)) {
					Some(old) => {
						self.unshow(old.appearance);
						self.leave_cell(on_turf(&old), Ref::atom(*kind, *slot));
					}
					None => self.error(format!("{kind:?} {slot} gone, never written")),
				}
				let gone = Ref::atom(*kind, *slot);
				self.set_vis_contents(gone, Vec::new());
				self.vis_stale.remove(&gone);
				self.flicks.remove(&gone);
				self.particles.remove(&gone);
				self.set_animation(gone, Vec::new());
				if let Some(holders) = self.held_by.get(&gone) {
					self.vis_stale.extend(holders);
				}
				if let Some(listers) = self.listed_in.get(&gone) {
					self.lists_stale.extend(listers);
				}
				// a mob's client and name go with the mob
				if *kind == AtomKind::Mob {
					self.mob_names.remove(slot);
					self.forget_view(*slot);
				}
			}
			Record::Turf { cell, appearance } => {
				self.check_appearance(*appearance, || format!("cell {cell}"));
				let Some(shown) = self.cells.get_mut(*cell as usize) else {
					self.error(format!("cell {cell} is outside the map"));
					return;
				};
				let old = std::mem::replace(shown, *appearance);
				self.show(*appearance);
				self.unshow(old);
			}
			Record::TurfArea { cell, area } => {
				let Some(slot) = self.cell_areas.get_mut(*cell as usize) else {
					self.error(format!("cell {cell} is outside the map"));
					return;
				};
				*slot = *area;
			}
			Record::AreaAppearance { area, appearance } => {
				let old = if *appearance == NONE {
					self.areas.remove(area)
				} else {
					self.check_appearance(*appearance, || format!("area {area}"));
					self.areas.insert(*area, *appearance)
				};
				// an area holds its appearance the way a cell does, so a
				// release while it still shows one is the same error
				self.show(*appearance);
				self.unshow(old.unwrap_or(NONE));
			}
			Record::Chat(chat) => {
				for image in &chat.images {
					let src = || format!("chat image {:?}", String::from_utf8_lossy(&image.src));
					match image.picture {
						ChatPicture::Icon { resource, .. } => self.check_resource(resource, src),
						ChatPicture::Appearance(id) => self.check_appearance(id, src),
					}
				}
			}
			Record::Marker(_) | Record::Client { .. } | Record::Alias { .. } => {}
			Record::MobName { mob_slot, name } => {
				if !self.atoms.contains_key(&(AtomKind::Mob, *mob_slot)) {
					self.error(format!("mob {mob_slot} named, never written"));
				} else if name.is_empty() {
					self.mob_names.remove(mob_slot);
				} else {
					self.mob_names.insert(*mob_slot, name.clone());
				}
			}
			Record::Sound { mob_slot, message } => {
				if !self.atoms.contains_key(&(AtomKind::Mob, *mob_slot)) {
					self.error(format!("sound for mob {mob_slot}, never written"));
				}
				match message.first_chunk::<4>() {
					Some(file) => {
						self.check_resource(u32::from_le_bytes(*file), || {
							format!("a sound for mob {mob_slot}")
						});
					}
					None => self.error(format!("sound for mob {mob_slot} with no file")),
				}
			}
			Record::Resource { id, bytes, .. } => {
				if ddmi::is_ddmi(bytes) {
					match ddmi::parse(bytes) {
						Ok(ops) => {
							for used in ddmi::refs(&ops) {
								self.check_resource(used, || format!("resource {id}"));
							}
						}
						Err(err) => self.error(format!("resource {id}: {err}")),
					}
				}
				if !self.resources.insert(*id) {
					self.error(format!("resource {id} defined twice"));
				}
			}
			// only whole `.dmi` files are moved into a pack, so no op list to
			// check
			Record::StoredResource { id, .. } => {
				if !self.resources.insert(*id) {
					self.error(format!("resource {id} defined twice"));
				}
			}
			Record::Flick(flick) => {
				self.check_resource(flick.icon, || format!("flick on {:?}", flick.target));
				self.check_ref(flick.target, "flick target");
				self.flicks
					.insert(flick.target, (flick.clone(), self.time_ns));
			}
			Record::Particles { owner, set, bytes } => {
				self.check_ref(*owner, "particles' owner");
				if *set == NONE {
					self.particles.remove(owner);
					return;
				}
				if crate::particle_parts(bytes).is_none() {
					self.error(format!("particles of {owner:?} do not read as a set"));
				}
				for icon in crate::particle_icons(bytes) {
					self.check_resource(icon, || format!("particles of {owner:?}"));
				}
				let since_ns = match self.particles.get(owner) {
					Some(was) if was.set == *set => was.since_ns,
					_ => self.time_ns,
				};
				self.particles.insert(*owner, Particles {
					set: *set,
					bytes: bytes.as_slice().into(),
					since_ns,
				});
			}
			Record::Animation { target, steps } => {
				self.check_ref(*target, "animation target");
				for id in steps.iter().flat_map(AnimationStep::appearances) {
					self.check_appearance(id, || format!("animation on {target:?}"));
				}
				self.set_animation(*target, steps.clone());
			}
			Record::VisContents { holder, members } => {
				self.check_ref(*holder, "vis_contents holder");
				for &member in members {
					self.check_ref(member, &format!("member of {holder:?}"));
				}
				self.vis_stale.remove(holder);
				self.set_vis_contents(*holder, members.clone());
			}
			Record::View(view) => {
				self.check_ref(Ref::atom(AtomKind::Mob, view.mob), "view's mob");
				self.check_ref(view.eye, "eye");
				self.check_ref(view.virtual_eye, "virtual eye");
				self.views.insert(view.mob, view.clone());
			}
			Record::Screen { mob, members } => {
				self.check_ref(Ref::atom(AtomKind::Mob, *mob), "screen's mob");
				for &member in members {
					self.check_ref(member, &format!("screen member of mob {mob}"));
				}
				self.relist(Lister::Screen(*mob), members.clone());
				if members.is_empty() {
					self.screens.remove(mob);
				} else {
					self.screens.insert(*mob, members.clone());
				}
			}
			Record::Images { mob, images } => self.set_client_images(*mob, images),
			Record::ImagesEdit {
				mob,
				removed,
				inserted,
			} => {
				// an edit touches only what it names: a busy client lists
				// thousands of images and edits the list most ticks, and
				// refiling all of them on every edit was most of the time it
				// took to read a whole round
				let lister = Lister::Images(*mob);
				let images = self.client_images.entry(*mob).or_default();
				let fits = apply_images_edit(images, removed, inserted);
				if images.is_empty() {
					self.client_images.remove(mob);
				}
				if !fits {
					self.error(format!("mob {mob}'s images edit does not fit its list"));
				}
				// a list nothing went away from still names only live images,
				// so only what came in needs checking
				if !fits || self.lists_stale.contains(&lister) {
					let after = self.client_images.get(mob).cloned().unwrap_or_default();
					self.set_client_images(*mob, &after);
				} else {
					self.check_ref(Ref::atom(AtomKind::Mob, *mob), "images' mob");
					for &(_, id) in inserted {
						if !self.images.contains_key(&id) {
							self.error(format!("mob {mob} lists image {id}, never written"));
						}
					}
					self.relist_edit(lister, removed, inserted);
				}
			}
			Record::Image(image) => {
				self.check_appearance(image.appearance, || format!("image {}", image.id));
				self.check_ref(image.loc, &format!("loc of image {}", image.id));
				for &member in &image.vis {
					self.check_ref(member, &format!("vis member of image {}", image.id));
				}
				self.show(image.appearance);
				if let Some(old) = self.images.insert(image.id, image.clone()) {
					self.unshow(old.appearance);
				}
				let named = [image.loc]
					.into_iter()
					.chain(image.vis.iter().copied())
					.collect();
				self.relist(Lister::Image(image.id), named);
			}
			Record::ImageGone { id } => {
				match self.images.remove(id) {
					Some(old) => self.unshow(old.appearance),
					None => self.error(format!("image {id} gone, never written")),
				}
				self.relist(Lister::Image(*id), Vec::new());
				self.set_animation(image_ref(*id), Vec::new());
				self.flicks.remove(&image_ref(*id));
				if let Some(listers) = self.listed_in.get(&image_ref(*id)) {
					self.lists_stale.extend(listers);
				}
				if let Some(holders) = self.held_by.get(&image_ref(*id)) {
					self.vis_stale.extend(holders);
				}
			}
			Record::ViewGone { mob } => {
				if !self.views.contains_key(mob) {
					self.error(format!("view of mob {mob} gone, never written"));
				}
				self.forget_view(*mob);
			}
			Record::TickEnd { .. } => {
				for lister in std::mem::take(&mut self.lists_stale) {
					self.error(format!(
						"{lister:?} still named something that went away, and was not sent again"
					));
				}
				for (id, holders) in std::mem::take(&mut self.stale) {
					self.error(format!(
						"appearance {id} was released while {holders} atoms or cells still showed \
						 it"
					));
				}
				let released = std::mem::take(&mut self.strings_released);
				for id in std::mem::take(&mut self.defined_this_tick) {
					let Some(body) = self.appearances.get(&id).cloned() else {
						continue;
					};
					for string in body.strings() {
						if released.contains(&string) && !self.strings.contains_key(&string) {
							self.error(format!(
								"appearance {id} uses string {string}, released later in this \
								 tick and not written again"
							));
						}
					}
				}
				for holder in std::mem::take(&mut self.vis_stale) {
					self.error(format!(
						"{holder:?} still listed a member that went away, and was not sent again"
					));
				}
				self.order_tiles();
				self.read_this_tick.clear();
				self.tick = None;
				self.ticks += 1;
			}
		}
	}

	/// A map cell is `x + maxx * (y + maxy * z)`, so a new size gives every
	/// tile a new number, and BYOND moves no atom. The atoms keep their tiles
	/// under the new numbers; one whose tile is gone stands nowhere until the
	/// recorder reads it again. Atoms read in this tick came before the
	/// MapSize with the new numbers already, so they stay as they are.
	fn renumber_cells(&mut self, old: (u16, u16, u16)) {
		let (old_x, old_y, _) = (u32::from(old.0), u32::from(old.1), old.2);
		let (new_x, new_y, new_z) = (
			u32::from(self.map_size.0),
			u32::from(self.map_size.1),
			u32::from(self.map_size.2),
		);
		if old_x == 0 || old_y == 0 {
			return;
		}
		let renumber = |cell: u32| {
			let (x, y, z) = (cell % old_x, cell / old_x % old_y, cell / (old_x * old_y));
			(x < new_x && y < new_y && z < new_z).then_some(x + new_x * (y + new_y * z))
		};
		let fresh = &self.read_this_tick;
		let mut on_cell: FastMap<u32, Vec<Ref>> = FastMap::default();
		for (cell, things) in std::mem::take(&mut self.on_cell) {
			for thing in things {
				let at = if fresh.contains(&thing) {
					Some(cell)
				} else {
					renumber(cell)
				};
				if let Some(at) = at {
					on_cell.entry(at).or_default().push(thing);
				}
			}
		}
		self.on_cell = on_cell;
		for (&(kind, slot), atom) in &mut self.atoms {
			if atom.loc_tag != Ref::TURF || fresh.contains(&Ref::atom(kind, slot)) {
				continue;
			}
			match renumber(atom.loc_data) {
				Some(cell) => atom.loc_data = cell,
				None => {
					atom.loc_tag = 0;
					atom.loc_data = 0;
				}
			}
		}
	}

	/// Puts each tile's objs, and its mobs, in BYOND's order from the links
	/// read this tick. BYOND adds a newcomer at the end of the tile's list and
	/// never moves the rest, so the atoms that came this tick are a run at the
	/// end, each read this tick with a fresh link to the next. Following those
	/// links back from the last finds the run; everything before it keeps its
	/// place. A link read in an earlier tick can be stale (a neighbor's link
	/// changes without its counter moving), so only this tick's are followed.
	fn order_tiles(&mut self) {
		let read = std::mem::take(&mut self.read_on_turf);
		let arrived = std::mem::take(&mut self.arrived);
		let mut groups: FastMap<(u32, u8), FastMap<u32, u32>> = FastMap::default();
		for me in read {
			let Some(atom) = me
				.atom_kind()
				.and_then(|kind| self.atoms.get(&(kind, me.id)))
			else {
				continue;
			};
			let (Some(cell), Some(next)) = (on_turf(atom), atom.next) else {
				continue;
			};
			groups
				.entry((cell, me.tag))
				.or_default()
				.insert(me.id, next);
		}
		for ((cell, tag), links) in groups {
			let before: FastMap<u32, u32> =
				links.iter().map(|(&slot, &next)| (next, slot)).collect();
			let mut run: Vec<u32> = links
				.iter()
				.find(|&(_, &next)| next == NONE)
				.map(|(&slot, _)| slot)
				.into_iter()
				.collect();
			// (a file whose links loop would never end this)
			while let Some(&slot) = run.last().and_then(|last| before.get(last))
				&& run.len() < links.len()
			{
				run.push(slot);
			}
			run.reverse();
			let run: Vec<Ref> = run.into_iter().map(|id| Ref { tag, id }).collect();
			let Some(list) = self.on_cell.get_mut(&cell) else {
				continue;
			};
			list.retain(|thing| !run.contains(thing));
			list.extend(&run);
			let strays: Vec<Ref> = list
				.iter()
				.filter(|thing| thing.tag == tag && arrived.contains(thing) && !run.contains(thing))
				.copied()
				.collect();
			for stray in strays {
				self.error(format!(
					"{stray:?} came onto cell {cell} but is not in the run its links end with"
				));
			}
		}
	}

	fn leave_cell(&mut self, cell: Option<u32>, thing: Ref) {
		let Some(cell) = cell else {
			return;
		};
		if let Some(list) = self.on_cell.get_mut(&cell) {
			list.retain(|&on| on != thing);
			if list.is_empty() {
				self.on_cell.remove(&cell);
			}
		}
	}

	fn check_appearance(&mut self, id: u32, what: impl FnOnce() -> String) {
		if !self.appearances.contains_key(&id) {
			let what = what();
			self.error(format!(
				"{what} shows appearance {id}, which is not defined"
			));
		}
	}

	/// A resource has to be defined before something uses it.
	fn check_resource(&mut self, id: u32, what: impl FnOnce() -> String) {
		if id != NONE && !self.resources.contains(&id) {
			let what = what();
			self.error(format!(
				"{what} uses resource {id}, which was never written"
			));
		}
	}

	/// An obj or mob has to be live; a turf has to be inside the map.
	fn check_ref(&mut self, thing: Ref, what: &str) {
		let exists = match thing.atom_kind() {
			Some(kind) => self.atoms.contains_key(&(kind, thing.id)),
			None if thing.tag == Ref::TURF => (thing.id as usize) < self.cells.len(),
			None if thing.tag == IMAGE_TAG => self.images.contains_key(&thing.id),
			// nothing the file records, so nothing to check it against
			None => true,
		};
		if !exists {
			self.error(format!("{what} {thing:?} does not exist"));
		}
	}

	fn set_vis_contents(&mut self, holder: Ref, members: Vec<Ref>) {
		for old in self.vis_contents.remove(&holder).into_iter().flatten() {
			if let Some(holders) = self.held_by.get_mut(&old) {
				holders.remove(&holder);
				if holders.is_empty() {
					self.held_by.remove(&old);
				}
			}
		}
		if members.is_empty() {
			return;
		}
		for &member in &members {
			if member.atom_kind().is_some() || member.tag == IMAGE_TAG {
				self.held_by.entry(member).or_default().insert(holder);
			}
		}
		self.vis_contents.insert(holder, members);
	}

	fn set_client_images(&mut self, mob: u32, images: &[u32]) {
		self.check_ref(Ref::atom(AtomKind::Mob, mob), "images' mob");
		for id in images {
			if !self.images.contains_key(id) {
				self.error(format!("mob {mob} lists image {id}, never written"));
			}
		}
		let named = images.iter().map(|&id| image_ref(id)).collect();
		self.relist(Lister::Images(mob), named);
		if images.is_empty() {
			self.client_images.remove(&mob);
		} else {
			self.client_images.insert(mob, images.to_vec());
		}
	}

	/// Points what `lister` names at `named`, and drops it from the lists that
	/// have to be sent again.
	fn relist(&mut self, lister: Lister, named: Vec<Ref>) {
		self.lists_stale.remove(&lister);
		let named: FastSet<Ref> = named
			.into_iter()
			.filter(|thing| thing.atom_kind().is_some() || thing.tag == IMAGE_TAG)
			.collect();
		let old = self.names.remove(&lister).unwrap_or_default();
		// a list sent again is mostly what it was; refiling only the difference
		// keeps every entry's set of listers from being freed and made again
		for &gone in old.difference(&named) {
			self.unlist(gone, lister);
		}
		for &thing in named.difference(&old) {
			self.listed_in.entry(thing).or_default().insert(lister);
		}
		if !named.is_empty() {
			self.names.insert(lister, named);
		}
	}

	/// `relist` for an images list edited in place, touching only what the edit
	/// names. An id both removed and inserted (a move) stays listed.
	fn relist_edit(&mut self, lister: Lister, removed: &[u32], inserted: &[(u32, u32)]) {
		self.lists_stale.remove(&lister);
		let names = self.names.entry(lister).or_default();
		for &id in removed {
			names.remove(&image_ref(id));
		}
		for &(_, id) in inserted {
			names.insert(image_ref(id));
		}
		if names.is_empty() {
			self.names.remove(&lister);
		}
		for &id in removed {
			self.unlist(image_ref(id), lister);
		}
		for &(_, id) in inserted {
			self.listed_in
				.entry(image_ref(id))
				.or_default()
				.insert(lister);
		}
	}

	fn unlist(&mut self, thing: Ref, lister: Lister) {
		if let Some(listers) = self.listed_in.get_mut(&thing) {
			listers.remove(&lister);
			if listers.is_empty() {
				self.listed_in.remove(&thing);
			}
		}
	}

	/// Empty `steps` forgets the target's chain.
	fn set_animation(&mut self, target: Ref, steps: Vec<AnimationStep>) {
		for id in steps.iter().flat_map(AnimationStep::appearances) {
			self.show(id);
		}
		let old = if steps.is_empty() {
			self.animations.remove(&target)
		} else {
			let now = Animated {
				steps,
				unix_ns: self.time_ns,
				world_time: self.world_time,
			};
			self.animations.insert(target, now)
		};
		for id in old
			.iter()
			.flat_map(|old| &old.steps)
			.flat_map(AnimationStep::appearances)
		{
			self.unshow(id);
		}
	}

	fn forget_view(&mut self, mob: u32) {
		self.views.remove(&mob);
		self.screens.remove(&mob);
		self.client_images.remove(&mob);
		self.relist(Lister::Screen(mob), Vec::new());
		self.relist(Lister::Images(mob), Vec::new());
	}

	fn show(&mut self, id: u32) {
		*self.shown.entry(id).or_default() += 1;
	}

	fn unshow(&mut self, id: u32) {
		if let Some(count) = self.shown.get_mut(&id) {
			*count = count.saturating_sub(1);
		}
		if let Some(holders) = self.stale.get_mut(&id) {
			*holders -= 1;
			if *holders == 0 {
				self.stale.remove(&id);
			}
		}
	}

	fn error(&mut self, message: String) {
		let at = self
			.tick
			.map_or("outside a tick".to_owned(), |tick| format!("tick {tick}"));
		self.errors.push(format!("{at}: {message}"));
	}

	pub fn string(&self, id: u32) -> Option<&[u8]> {
		self.strings.get(&id).map(Vec::as_slice)
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::{NONE, tests::sample_appearance};

	fn plain() -> Box<Appearance> {
		Box::new(Appearance {
			name: NONE,
			icon_state: NONE,
			render_source: NONE,
			icon: NONE,
			overlays: vec![],
			filters: vec![],
			..sample_appearance()
		})
	}

	fn atom(appearance: u32) -> Atom {
		Atom {
			kind: AtomKind::Obj,
			slot: 1,
			loc_tag: 1,
			loc_data: 0,
			appearance,
			dir: 2,
			pixel: [0; 4],
			step: [0.0; 2],
			bounds: None,
			appearance_time: 0.0,
			next: None,
		}
	}

	fn tick(seq: u32) -> Record {
		Record::Tick {
			seq,
			unix_ns: 0,
			world_time: 0.0,
		}
	}

	fn run(records: &[Record]) -> Vec<String> {
		let mut state = State::default();
		records.iter().for_each(|record| state.apply(record));
		state.errors
	}

	fn release(id: u32) -> Record {
		Record::Release {
			kind: ReleaseKind::Appearance,
			id,
		}
	}

	fn define(id: u32) -> Record {
		Record::Appearance { id, body: plain() }
	}

	/// Obj `slot` on map cell `cell` (of a 3x1 map), linking to `next`.
	fn linked(slot: u32, cell: u32, next: u32) -> Record {
		Record::Atom(Atom {
			slot,
			loc_data: cell,
			next: Some(next),
			..atom(1)
		})
	}

	/// The ticks given, each closed, after one that sets up the map; the
	/// objs on cell 0 and the errors.
	fn tile_order(ticks: &[&[Record]]) -> (Vec<u32>, Vec<String>) {
		let mut state = State::default();
		let setup = [
			tick(1),
			Record::MapSize {
				maxx: 3,
				maxy: 1,
				maxz: 1,
			},
			define(1),
		];
		let closed = ticks.iter().enumerate().flat_map(|(at, records)| {
			[tick(at as u32 + 2)]
				.into_iter()
				.chain(records.iter().cloned())
				.chain([Record::TickEnd { cost_ns: 0 }])
		});
		for record in setup
			.into_iter()
			.chain([Record::TickEnd { cost_ns: 0 }])
			.chain(closed)
		{
			state.apply(&record);
		}
		let on = state
			.on_cell
			.get(&0)
			.into_iter()
			.flatten()
			.map(|thing| thing.id)
			.collect();
		(on, state.errors)
	}

	/// After a resize, an obj nobody read keeps its tile under the new cell
	/// number, and one read in the resize tick already has the new number.
	#[test]
	fn a_resize_moves_unread_objs_to_their_tiles_new_cell_only() {
		let mut state = State::default();
		let records = [
			tick(1),
			Record::MapSize {
				maxx: 3,
				maxy: 2,
				maxz: 1,
			},
			define(1),
			// (1, 1) and (2, 1), cells 4 and 5 on a 3-wide map
			linked(1, 4, NONE),
			linked(2, 5, NONE),
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			// the map is 4 wide now: obj 2 read first, already at (2, 1) = cell
			// 6
			linked(2, 6, NONE),
			Record::MapSize {
				maxx: 4,
				maxy: 2,
				maxz: 1,
			},
			Record::TickEnd { cost_ns: 0 },
		];
		records.iter().for_each(|record| state.apply(record));
		let cell = |slot| state.atoms[&(AtomKind::Obj, slot)].loc_data;
		assert_eq!((cell(1), cell(2)), (5, 6));
		let on = |cell| {
			state
				.on_cell
				.get(&cell)
				.map(|list| list.iter().map(|t| t.id).collect::<Vec<_>>())
		};
		assert_eq!((on(5), on(6)), (Some(vec![1]), Some(vec![2])));
		assert_eq!(state.errors, Vec::<String>::new());
	}

	#[test]
	fn a_tile_keeps_the_order_its_links_give_not_slot_order() {
		// made 5 then 2: the recorder reads slot 2 first
		let (on, errors) = tile_order(&[&[linked(2, 0, NONE), linked(5, 0, 2)]]);
		assert_eq!(on, [5, 2]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn a_stale_link_on_a_neighbor_nobody_read_again_is_not_followed() {
		let (on, errors) = tile_order(&[
			&[linked(1, 0, 2), linked(2, 0, 3), linked(3, 0, NONE)],
			// 2 leaves; 1 still says 2 in the file. 4 comes after 3
			&[linked(2, 1, NONE), linked(4, 0, NONE)],
		]);
		assert_eq!(on, [1, 3, 4]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn leaving_and_coming_back_in_one_tick_goes_to_the_end() {
		// the file only sees 2 read again on the same cell, now last
		let (on, errors) =
			tile_order(
				&[&[linked(1, 0, 2), linked(2, 0, 3), linked(3, 0, NONE)], &[
					linked(2, 0, NONE),
				]],
			);
		assert_eq!(on, [1, 3, 2]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn a_tick_with_no_fresh_last_link_changes_nothing() {
		let (on, errors) =
			tile_order(
				&[&[linked(1, 0, 2), linked(2, 0, 3), linked(3, 0, NONE)], &[
					linked(1, 0, 2),
				]],
			);
		assert_eq!(on, [1, 2, 3]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn a_newcomer_whose_links_do_not_reach_the_end_is_an_error() {
		let (_, errors) = tile_order(&[
			&[linked(1, 0, NONE)],
			// 2 came, but says 1 is after it
			&[linked(2, 0, 1)],
		]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("not in the run"));
	}

	#[test]
	fn an_id_reused_with_its_atom_rewritten_is_clean() {
		let errors = run(&[
			tick(1),
			define(5),
			Record::Atom(atom(5)),
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			release(5),
			define(5),
			Record::Atom(atom(5)),
			Record::TickEnd { cost_ns: 0 },
		]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn an_id_reused_under_an_atom_nobody_rewrote_is_an_error() {
		let errors = run(&[
			tick(1),
			define(5),
			Record::Atom(atom(5)),
			release(5),
			define(5),
			Record::TickEnd { cost_ns: 0 },
		]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("still showed it"));
	}

	fn named(id: u32, name: u32) -> Record {
		Record::Appearance {
			id,
			body: Box::new(Appearance { name, ..*plain() }),
		}
	}

	fn release_string(id: u32) -> Record {
		Record::Release {
			kind: ReleaseKind::String,
			id,
		}
	}

	fn string(id: u32) -> Record {
		Record::String {
			id,
			bytes: b"p-1".to_vec(),
		}
	}

	#[test]
	fn an_appearance_naming_a_string_released_after_it_is_an_error() {
		let errors = run(&[
			tick(1),
			string(684),
			named(10, 684),
			release_string(684),
			Record::TickEnd { cost_ns: 0 },
		]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(
			errors[0].contains("appearance 10") && errors[0].contains("string 684"),
			"{errors:?}"
		);
	}

	#[test]
	fn a_released_string_written_again_before_its_user_is_clean() {
		let errors = run(&[
			tick(1),
			string(684),
			release_string(684),
			string(684),
			named(10, 684),
			Record::TickEnd { cost_ns: 0 },
		]);
		assert_eq!(errors, Vec::<String>::new());
	}

	#[test]
	fn a_member_gone_needs_its_holder_sent_again() {
		let member = Atom { slot: 2, ..atom(5) };
		let holder = Ref::atom(AtomKind::Obj, 1);
		let start = [
			tick(1),
			define(5),
			Record::Atom(atom(5)),
			Record::Atom(member),
			Record::VisContents {
				holder,
				members: vec![Ref::atom(AtomKind::Obj, 2)],
			},
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			Record::AtomGone {
				kind: AtomKind::Obj,
				slot: 2,
			},
		];
		let resent = run(&[&start[..], &[
			Record::VisContents {
				holder,
				members: vec![],
			},
			Record::TickEnd { cost_ns: 0 },
		]]
		.concat());
		assert_eq!(resent, Vec::<String>::new());
		let forgotten = run(&[&start[..], &[Record::TickEnd { cost_ns: 0 }]].concat());
		assert_eq!(forgotten.len(), 1, "{forgotten:?}");
		assert!(forgotten[0].contains("still listed a member"));
	}

	#[test]
	fn an_image_gone_needs_its_vis_holder_sent_again() {
		let holder = Ref::atom(AtomKind::Obj, 1);
		let glow = Ref { tag: 0x0D, id: 3 };
		let start = [
			tick(1),
			define(5),
			Record::Atom(atom(5)),
			Record::Image(Image {
				id: 3,
				appearance: 5,
				loc: Ref { tag: 0, id: 0 },
				vis: vec![],
			}),
			Record::VisContents {
				holder,
				members: vec![glow],
			},
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			Record::ImageGone { id: 3 },
		];
		let resent = run(&[&start[..], &[
			Record::VisContents {
				holder,
				members: vec![],
			},
			Record::TickEnd { cost_ns: 0 },
		]]
		.concat());
		assert_eq!(resent, Vec::<String>::new());
		let forgotten = run(&[&start[..], &[Record::TickEnd { cost_ns: 0 }]].concat());
		assert_eq!(forgotten.len(), 1, "{forgotten:?}");
		assert!(forgotten[0].contains("still listed a member"));
	}

	#[test]
	fn a_released_appearance_needs_its_chain_sent_again() {
		let animated = |steps| Record::Animation {
			target: Ref::atom(AtomKind::Obj, 1),
			steps,
		};
		let step = AnimationStep {
			from: 5,
			to: 6,
			time: 10.0,
			loop_count: 1,
			start: 0.0,
			slice_delay: 0.0,
			flags: 0,
			sequence_id: 1,
			easing: 0,
		};
		let start = [
			tick(1),
			define(5),
			define(6),
			Record::Atom(atom(6)),
			animated(vec![step]),
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			release(5),
		];
		let resent = run(&[&start[..], &[animated(vec![]), Record::TickEnd {
			cost_ns: 0,
		}]]
		.concat());
		assert_eq!(resent, Vec::<String>::new());
		let forgotten = run(&[&start[..], &[Record::TickEnd { cost_ns: 0 }]].concat());
		assert_eq!(forgotten.len(), 1, "{forgotten:?}");
		assert!(forgotten[0].contains("appearance 5"), "{forgotten:?}");
	}

	#[test]
	fn a_screen_member_gone_needs_the_screen_sent_again() {
		let mob = Atom {
			kind: AtomKind::Mob,
			slot: 7,
			..atom(5)
		};
		let screen = |members| Record::Screen { mob: 7, members };
		let start = [
			tick(1),
			define(5),
			Record::Atom(atom(5)),
			Record::Atom(mob),
			screen(vec![Ref::atom(AtomKind::Obj, 1)]),
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			Record::AtomGone {
				kind: AtomKind::Obj,
				slot: 1,
			},
		];
		let resent = run(&[&start[..], &[screen(vec![]), Record::TickEnd {
			cost_ns: 0,
		}]]
		.concat());
		assert_eq!(resent, Vec::<String>::new());
		let forgotten = run(&[&start[..], &[Record::TickEnd { cost_ns: 0 }]].concat());
		assert_eq!(forgotten.len(), 1, "{forgotten:?}");
		assert!(forgotten[0].contains("Screen(7)"), "{forgotten:?}");
	}

	fn mob_atom(slot: u32) -> Record {
		Record::Atom(Atom {
			kind: AtomKind::Mob,
			slot,
			..atom(5)
		})
	}

	fn mob_named(mob_slot: u32, name: &[u8]) -> Record {
		Record::MobName {
			mob_slot,
			name: name.to_vec(),
		}
	}

	#[test]
	fn a_mob_name_is_replaced_by_the_next_and_cleared_by_an_empty_one() {
		let mut state = State::default();
		for record in [
			tick(1),
			define(5),
			mob_atom(7),
			mob_named(7, b"Jane"),
			mob_named(7, b"Jane Doe"),
		] {
			state.apply(&record);
		}
		assert_eq!(state.mob_names.get(&7), Some(&b"Jane Doe".to_vec()));
		state.apply(&mob_named(7, b""));
		assert!(state.mob_names.is_empty());
		assert_eq!(state.errors, Vec::<String>::new());
	}

	#[test]
	fn a_mob_name_goes_with_its_mob_and_a_new_mob_in_the_slot_starts_with_none() {
		let mut state = State::default();
		for record in [
			tick(1),
			define(5),
			mob_atom(7),
			mob_named(7, b"Jane"),
			Record::TickEnd { cost_ns: 0 },
			tick(2),
			Record::AtomGone {
				kind: AtomKind::Mob,
				slot: 7,
			},
			mob_atom(7),
			Record::TickEnd { cost_ns: 0 },
		] {
			state.apply(&record);
		}
		assert!(state.mob_names.is_empty());
		assert_eq!(state.errors, Vec::<String>::new());
	}

	#[test]
	fn naming_a_mob_nothing_wrote_is_an_error() {
		let errors = run_in_tick(&[define(5), Record::Atom(atom(5)), mob_named(1, b"Jane")]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("mob 1 named"), "{errors:?}");
	}

	fn run_in_tick(records: &[Record]) -> Vec<String> {
		run(&[&[tick(1)], records, &[Record::TickEnd { cost_ns: 0 }]].concat())
	}

	fn resource(id: u32, bytes: &[u8]) -> Record {
		Record::Resource {
			id,
			kind: 12,
			bytes: bytes.to_vec(),
		}
	}

	/// A DDMI that pushes icon `id` and does nothing with it.
	fn ddmi_of(id: u32) -> Vec<u8> {
		[&b"DDMI\x06\0\0\0\x01"[..], &id.to_le_bytes(), &[0]].concat()
	}

	#[test]
	fn an_icon_has_to_be_written_before_it_is_used() {
		let with_icon = |icon| Record::Appearance {
			id: 5,
			body: Box::new(Appearance { icon, ..*plain() }),
		};
		assert_eq!(
			run_in_tick(&[resource(3, b"png"), with_icon(3)]),
			Vec::<String>::new()
		);
		assert_eq!(
			run_in_tick(&[resource(12, b"png"), with_icon(12)]),
			Vec::<String>::new()
		);
		let errors = run_in_tick(&[with_icon(12)]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("resource 12"), "{errors:?}");
	}

	#[test]
	fn a_filter_icon_and_a_ddmi_source_are_checked_too() {
		let masked = Record::Appearance {
			id: 5,
			body: Box::new(Appearance {
				filters: vec![Filter {
					kind: 7,
					render_source: vec![],
					icon: 12,
					name: NONE,
					..sample_appearance().filters[0].clone()
				}],
				..*plain()
			}),
		};
		assert_eq!(run_in_tick(&[masked]).len(), 1);
		assert_eq!(
			run_in_tick(&[
				resource(3, b"png"),
				resource(11, &ddmi_of(3)),
				resource(12, &ddmi_of(11))
			]),
			Vec::<String>::new()
		);
		let errors = run_in_tick(&[resource(12, &ddmi_of(11))]);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("resource 11"), "{errors:?}");
	}

	/// The kept index, sorted, against a walk over every atom.
	fn cells_match_a_walk(state: &State) {
		let mut walked: FastMap<u32, Vec<Ref>> = FastMap::default();
		for atom in state.atoms.values() {
			if let Some(cell) = on_turf(atom) {
				walked
					.entry(cell)
					.or_default()
					.push(Ref::atom(atom.kind, atom.slot));
			}
		}
		let sorted = |map: &FastMap<u32, Vec<Ref>>| {
			let mut all: Vec<(u32, Vec<Ref>)> = map
				.iter()
				.map(|(&cell, list)| {
					let mut list = list.clone();
					list.sort();
					(cell, list)
				})
				.collect();
			all.sort();
			all
		};
		assert_eq!(sorted(&state.on_cell), sorted(&walked));
	}

	#[test]
	fn the_cell_index_follows_moves_containers_and_deletions() {
		let at = |slot, loc_tag, loc_data| {
			Record::Atom(Atom {
				slot,
				loc_tag,
				loc_data,
				..atom(5)
			})
		};
		let steps = [
			at(1, 1, 3),
			at(2, 1, 3),
			// a move, a step inside a locker, out onto another tile, and the
			// same record again
			at(1, 1, 4),
			at(2, 2, 1),
			at(2, 1, 9),
			at(2, 1, 9),
			Record::AtomGone {
				kind: AtomKind::Obj,
				slot: 1,
			},
			at(1, 1, 9),
		];
		let mut state = State::default();
		for record in [tick(1), define(5)].iter().chain(&steps) {
			state.apply(record);
			cells_match_a_walk(&state);
		}
		assert_eq!(state.on_cell.len(), 1, "{:?}", state.on_cell);
		assert_eq!(state.on_cell[&9].len(), 2);
	}

	#[test]
	fn an_area_holds_its_appearance_like_a_cell() {
		let shown = |appearance| Record::AreaAppearance {
			area: 3,
			appearance,
		};
		let end = Record::TickEnd { cost_ns: 0 };
		let base = [
			tick(1),
			define(5),
			shown(5),
			end.clone(),
			tick(2),
			release(5),
		];
		let left = run(&[&base[..], std::slice::from_ref(&end)].concat());
		assert_eq!(left.len(), 1, "{left:?}");
		let gone = run(&[&base[..], &[shown(NONE), end]].concat());
		assert_eq!(gone, Vec::<String>::new());
	}

	#[test]
	fn showing_an_unwritten_appearance_is_an_error() {
		let errors = run(&[tick(1), Record::Atom(atom(9)), Record::TickEnd {
			cost_ns: 0,
		}]);
		assert_eq!(errors.len(), 1, "{errors:?}");
	}

	/// A mob with a client that lists images 3 and 4, 3 first.
	fn client_listing_images() -> Vec<Record> {
		let image = |id| {
			Record::Image(Image {
				id,
				appearance: 5,
				loc: Ref::atom(AtomKind::Mob, 7),
				vis: vec![],
			})
		};
		vec![
			tick(1),
			define(5),
			Record::Atom(Atom {
				kind: AtomKind::Mob,
				slot: 7,
				..atom(5)
			}),
			image(3),
			image(4),
			Record::Images {
				mob: 7,
				images: vec![3],
			},
		]
	}

	#[test]
	fn an_images_edit_changes_the_list_it_names() {
		let mut state = State::default();
		let mut records = client_listing_images();
		records.push(Record::ImagesEdit {
			mob: 7,
			removed: vec![],
			inserted: vec![(0, 4)],
		});
		records.iter().for_each(|record| state.apply(record));
		assert_eq!(state.client_images[&7], [4, 3]);
		assert_eq!(state.errors, Vec::<String>::new());
	}

	#[test]
	fn an_images_edit_that_does_not_fit_its_list_is_an_error() {
		let mut records = client_listing_images();
		records.push(Record::ImagesEdit {
			mob: 7,
			removed: vec![4],
			inserted: vec![],
		});
		let errors = run(&records);
		assert_eq!(errors.len(), 1, "{errors:?}");
		assert!(errors[0].contains("does not fit"), "{errors:?}");
	}

	// an edit only checks what it inserts, which is right only while nothing in
	// the list has gone away
	#[test]
	fn an_images_edit_after_an_image_went_away_has_to_drop_it() {
		let mut start = client_listing_images();
		start.extend([
			Record::ImagesEdit {
				mob: 7,
				removed: vec![],
				inserted: vec![(0, 4)],
			},
			Record::ImageGone { id: 3 },
		]);
		let end = Record::TickEnd { cost_ns: 0 };
		let kept = run(&[&start[..], &[
			Record::ImagesEdit {
				mob: 7,
				removed: vec![4],
				inserted: vec![(0, 4)],
			},
			end.clone(),
		]]
		.concat());
		assert_eq!(kept.len(), 1, "{kept:?}");
		assert!(kept[0].contains("image 3"), "{kept:?}");
		let dropped = run(&[&start[..], &[
			Record::ImagesEdit {
				mob: 7,
				removed: vec![3],
				inserted: vec![],
			},
			end,
		]]
		.concat());
		assert_eq!(dropped, Vec::<String>::new());
	}
}
