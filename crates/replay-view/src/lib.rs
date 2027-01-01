//! Plays a replay recording back for the browser viewer in
//! `tools/replay-viewer`. It reads the file front to back, either all at once
//! or a few chunks at a time as the file arrives (`Viewer::start` and
//! `advance`), then keeps one map in memory and moves it to whatever tick the
//! page asks for, answering with only the rectangle the page draws. Backwards,
//! or far ahead, it starts from the newest snapshot at or before the tick
//! instead of from the start of the file. Compiled to WebAssembly it runs in
//! the page's worker (`web.rs`).

use crate::replay::{FIRST_SPACING, Reader, Scan};
pub use crate::{
	frame::{Rect, animation_appearances, cell_of, thing_tile, tile_of},
	game::{Game, game},
	replay::{ChatLine, Players, Replay, Snapshot, SnapshotInfo, SoundLine, Stored, TickInfo},
	runechat::{Plane, images as runechat_images},
};
use dmi::icon::Icon;
use replay_format::{
	AtomKind, FastMap, Image, NO_MOB, NONE, RESOURCE_FONT, Ref, View, ckey_seal,
	state::{Animated, State},
};
use serde_json::{Value, json};
use std::{
	collections::HashMap,
	io::{Read, Seek},
	sync::Arc,
};

mod ddmi;
mod frame;
mod game;
#[cfg(test)]
mod profile;
mod replay;
mod runechat;
mod sent;
#[cfg(target_arch = "wasm32")]
pub mod web;

/// How many chat messages `chat` sends, the newest ones.
pub const CHAT_LINES: usize = 200;

/// Each icon decoded so far, or why it could not be.
pub type IconCache = FastMap<u32, Result<Arc<Icon>, String>>;

/// Resource `id` as an icon in memory: a file read, or one made at run time
/// rebuilt from the icons it names. `bytes_of` gives a resource's bytes as the
/// file holds them. Every icon it decodes on the way goes in `cache`, so a
/// file that hundreds of made-at-run-time ones start from is decoded once.
pub fn decode_icon<'a>(
	id: u32,
	bytes_of: &impl Fn(u32) -> Option<&'a [u8]>,
	cache: &mut IconCache,
) -> Result<Arc<Icon>, String> {
	if let Some(done) = cache.get(&id) {
		return done.clone();
	}
	let made = decode_uncached(id, bytes_of, cache);
	cache.insert(id, made.clone());
	made
}

fn decode_uncached<'a>(
	id: u32,
	bytes_of: &impl Fn(u32) -> Option<&'a [u8]>,
	cache: &mut IconCache,
) -> Result<Arc<Icon>, String> {
	let bytes = bytes_of(id).ok_or("the file has no Resource record for it")?;
	if !replay_format::ddmi::is_ddmi(bytes) {
		return ddmi::load(bytes).map(Arc::new);
	}
	let ops = replay_format::ddmi::parse(bytes)?;
	let mut missing = None;
	ddmi::run(&ops, &mut |used| {
		decode_icon(used, bytes_of, cache)
			.map_err(|err| missing = Some(format!("icon {used} it is made from: {err}")))
			.ok()
	})
	.ok_or_else(|| missing.unwrap_or_else(|| "its op list left no icon".to_owned()))
}

/// A recording. `R` is anything that reads a file's bytes from any offset: a
/// `File` or `Cursor` natively, a `Blob` in a browser.
pub struct Viewer<R> {
	source: R,
	replay: Replay,
	scan: Scan<R>,
	cursor: Reader<R>,
	/// Each icon's sheet and table, or why it has none, read on first request.
	icons: FastMap<u32, Result<(Vec<u8>, Value), String>>,
	/// Each icon a made-at-run-time one is built from, decoded, so a file that
	/// hundreds of them start from is decoded once.
	// debt: never emptied, so every source a recording uses stays decoded, and
	// a big .dmi is tens of MB of pixels. Keep only the states a recipe asks
	// for if a page runs out of memory
	decoded: IconCache,
	/// What every frame answer so far has given the page.
	sent: sent::Sent,
	/// A cached read-in's snapshots that have not loaded yet, by their place
	/// in the cache.
	pending: Vec<(usize, SnapshotInfo)>,
	/// The tick of the snapshot the last seek restored from.
	#[cfg(test)]
	restored_from: Option<u32>,
}

impl<R: Read + Seek + Clone> Viewer<R> {
	/// A whole file, read to its end.
	pub fn open(replay: R) -> Result<Self, String> {
		Self::open_spaced(replay, FIRST_SPACING)
	}

	fn open_spaced(source: R, spacing: u64) -> Result<Self, String> {
		let mut viewer =
			Self::start_spaced(source, spacing)?.ok_or("the file ends inside its header")?;
		viewer.advance(u64::MAX, true)?;
		Ok(viewer)
	}

	/// A file that is still arriving: the viewer with nothing read yet, or None
	/// while `source` is shorter than the file header. Call `advance` as more
	/// of it arrives.
	pub fn start(source: R) -> Result<Option<Self>, String> {
		Self::start_spaced(source, FIRST_SPACING)
	}

	fn start_spaced(source: R, spacing: u64) -> Result<Option<Self>, String> {
		let Some((replay, scan)) = Replay::start(&source, spacing)? else {
			return Ok(None);
		};
		let cursor = Reader::restore(&source, &replay.snapshots[0])?;
		Ok(Some(Self {
			source,
			replay,
			scan,
			cursor,
			icons: FastMap::default(),
			decoded: FastMap::default(),
			sent: sent::Sent::default(),
			pending: Vec::new(),
			#[cfg(test)]
			restored_from: None,
		}))
	}

	/// A recording whose read-in a cache holds: `replay` as reading it in left
	/// it, `snapshots` where its snapshots are, and every resource. Reading in
	/// counts as finished. Snapshot 0, the empty map after the header, is made
	/// from `source`; the others come later through `add_snapshot`.
	#[cfg(feature = "cache")]
	pub fn from_cache(
		source: R,
		replay: Replay,
		snapshots: &[SnapshotInfo],
		resources: Vec<(u32, u8, Arc<[u8]>)>,
	) -> Result<Self, String> {
		let mut viewer =
			Self::start_spaced(source, FIRST_SPACING)?.ok_or("the file ends inside its header")?;
		let zero = viewer.replay.snapshots[0].clone();
		if snapshots.first() != Some(&zero.info()) {
			return Err("the cache's first snapshot is not this file's start".to_owned());
		}
		viewer.replay = Replay {
			snapshots: vec![zero],
			fresh_resources: resources.iter().map(|&(id, ..)| id).collect(),
			resources: resources
				.into_iter()
				.map(|(id, kind, bytes)| (id, (kind, bytes)))
				.collect(),
			..replay
		};
		viewer.scan.done();
		viewer.pending = snapshots.iter().copied().enumerate().skip(1).collect();
		Ok(viewer)
	}

	/// A cached snapshot that has loaded, in any order. Its appearance bodies
	/// are shared with the nearest loaded snapshot on either side where they
	/// are equal, as reading in shares them; each saved snapshot holds its own
	/// copy.
	#[cfg(feature = "cache")]
	pub fn add_snapshot(&mut self, mut snapshot: Snapshot) {
		let snapshots = &self.replay.snapshots;
		let after = snapshots.partition_point(|loaded| loaded.tick <= snapshot.tick);
		let neighbors = [after.checked_sub(1), Some(after)];
		for (id, body) in &mut snapshot.state.appearances {
			let shared = neighbors
				.iter()
				.flatten()
				.filter_map(|&at| snapshots.get(at)?.state.appearances.get(id))
				.find(|other| **other == *body);
			if let Some(other) = shared {
				*body = other.clone();
			}
		}
		let info = snapshot.info();
		self.pending.retain(|(_, pending)| *pending != info);
		self.replay.snapshots.insert(after, Arc::new(snapshot));
	}

	/// The cached snapshot a seek to tick `n` should restore from when it has
	/// not loaded yet, by its place in the cache: one nearer than any loaded.
	pub fn pending_before(&self, n: u32) -> Option<usize> {
		let loaded = self
			.replay
			.snapshots
			.iter()
			.rev()
			.find(|snapshot| snapshot.tick <= n)
			.map_or(0, |snapshot| snapshot.tick);
		self.pending
			.iter()
			.filter(|(_, info)| info.tick <= n && info.tick > loaded)
			.max_by_key(|(_, info)| info.tick)
			.map(|&(index, _)| index)
	}

	/// The cached snapshots still to load, by their place in the cache.
	pub fn pending(&self) -> impl Iterator<Item = (usize, SnapshotInfo)> + '_ {
		self.pending.iter().copied()
	}

	#[cfg(target_arch = "wasm32")]
	fn source(&self) -> &R {
		&self.source
	}

	/// Reads whole chunks that have fully arrived until it has read at least
	/// `record_budget` records, and returns how many chunks it read. `last`
	/// says nothing more will arrive, so the end of the file is the end of the
	/// recording.
	pub fn advance(&mut self, record_budget: u64, last: bool) -> Result<u32, String> {
		self.scan
			.advance(&mut self.replay, &self.source, record_budget, last)
	}

	/// How many ticks have been read so far.
	pub fn tick_count(&self) -> usize {
		self.replay.ticks.len()
	}

	/// Whether the recorder's End record has been read.
	pub fn ended(&self) -> bool {
		self.replay.ended
	}

	/// What `meta` holds that grows as the file arrives, from tick index
	/// `from`: the new ticks, the tick length, every ckey, whether those are
	/// aliases, whether the recorder's End record has come, whether reading
	/// has finished, and what went wrong.
	pub fn progress(&self, from: usize) -> Value {
		let replay = &self.replay;
		json!({
			"ticks": replay.ticks.iter().skip(from).map(|tick| json!([tick.seq, tick.time_ms])).collect::<Vec<_>>(),
			"tick_ms": replay.tick_ms(),
			"ckeys": replay.ckeys,
			"anonymized": !replay.aliases.is_empty(),
			"ended": replay.ended,
			"done": self.scan.finished(),
			"warnings": replay.warnings,
		})
	}

	/// Whether `advance` has read to the end of the file.
	pub fn finished(&self) -> bool {
		self.scan.finished()
	}

	/// The map's size as reading in or the newest snapshot has it: a short
	/// recording may have only its opening snapshot, taken before the `Map`
	/// record set `map_size`.
	pub fn map_size(&self) -> (u16, u16, u16) {
		let scanned = self.scan.map_size();
		if scanned.0 > 0 {
			return scanned;
		}
		self.replay
			.snapshots
			.last()
			.map(|snapshot| snapshot.state.map_size)
			.filter(|size| size.0 > 0)
			.unwrap_or(self.cursor.state.map_size)
	}

	/// What reading the file in has learned so far.
	pub fn replay(&self) -> &Replay {
		&self.replay
	}

	/// The map as the last `seek` left it.
	pub fn state(&self) -> &State {
		&self.cursor.state
	}

	/// Who controls which mob, as the last `seek` left it.
	pub fn players(&self) -> &Players {
		&self.cursor.players
	}

	/// Every resource read since the last call, with its type and bytes.
	pub fn take_new_resources(&mut self) -> Vec<(u32, u8, Arc<[u8]>)> {
		let replay = &mut self.replay;
		replay
			.fresh_resources
			.drain(..)
			.map(|id| {
				let (kind, bytes) = &replay.resources[&id];
				(id, *kind, bytes.clone())
			})
			.collect()
	}

	/// Moves the map to the end of tick `n`.
	pub fn seek(&mut self, n: u32) -> Result<(), String> {
		// a tick past the last one read may sit in a chunk that has only half
		// arrived, and stepping into that would break the cursor for good
		if n > self.replay.ticks.last().map_or(0, |tick| tick.seq) {
			return Err(format!("tick {n} has not loaded yet"));
		}
		let snapshot = self
			.replay
			.snapshots
			.iter()
			.rev()
			.find(|snapshot| snapshot.tick <= n)
			.unwrap();
		if self.cursor.tick > n || snapshot.tick > self.cursor.tick {
			self.cursor = Reader::restore(&self.source, snapshot)?;
			#[cfg(test)]
			{
				self.restored_from = Some(snapshot.tick);
			}
		}
		while self.cursor.tick < n {
			if self.cursor.step()?.is_none() {
				return Err(format!("the file has no tick {n}"));
			}
		}
		Ok(())
	}

	/// The header, the codebase and its map style and runechat plane (`game`),
	/// the font files, every tick as `[seq, unix
	/// ms]`, the tick length, every client event, every ckey, whether those
	/// are aliases (`anonymized`), every marker, and what went wrong reading
	/// the file.
	pub fn meta(&self) -> Value {
		let replay = &self.replay;
		let mut fonts: Vec<u32> = replay
			.resources
			.iter()
			.filter(|(_, (kind, _))| *kind == RESOURCE_FONT)
			.map(|(&id, _)| id)
			.collect();
		fonts.sort_unstable();
		let game = game(&replay.codebase);
		json!({
			"header": replay.header,
			"codebase": replay.codebase,
			"map_style": game.as_ref().map_or("", |game| game.map_style),
			"runechat": game.map(|game| [game.runechat.plane, game.runechat.range]),
			"map_format": replay.map_format,
			"icon_size": replay.icon_size,
			"fonts": fonts,
			"ticks": replay.ticks.iter().map(|tick| json!([tick.seq, tick.time_ms])).collect::<Vec<_>>(),
			"tick_ms": replay.tick_ms(),
			"clients": replay.clients,
			"ckeys": replay.ckeys,
			"anonymized": !replay.aliases.is_empty(),
			"markers": replay.markers,
			"warnings": replay.warnings,
		})
	}

	/// Each ckey the file hides, by its alias, or "wrong key" when `key` is not
	/// the one it was recorded with.
	pub fn unlock(&self, key: &str) -> Result<Value, String> {
		self.replay
			.aliases
			.iter()
			.map(|(alias, sealed)| {
				let ckey = ckey_seal::open(key, alias, sealed).ok_or("wrong key")?;
				Ok((
					String::from_utf8_lossy(alias).into_owned(),
					Value::from(ckey),
				))
			})
			.collect::<Result<serde_json::Map<_, _>, String>>()
			.map(Value::Object)
	}

	/// One tick, only the tiles in `rect`: their turfs, the objs and mobs on
	/// them, everything a `vis_contents` list among those shows, and every
	/// appearance those use. Plus each player's mob and the tile it stands on.
	/// With `follow`, the rect moves to that player's view center (their mob
	/// when the file has no View for them), same size.
	///
	/// One client's `client.screen` comes too: the followed player's, else the
	/// first one whose eye is on the rect's level, else the first in-game
	/// player's, else the first player's with a View, else the first one in
	/// the file, and the level that player's eye is on (`screen_z`, null
	/// without a View). Following adds that player's View and
	/// `client.images`. Without `follow`, `runechat` (the game's plane for
	/// it, if the page knows one) brings the runechat in the rect, one copy
	/// per speaker.
	pub fn frame(
		&mut self,
		tick: u32,
		mut rect: Rect,
		follow: Option<&str>,
		runechat: Option<Plane>,
	) -> Result<Value, String> {
		self.seek(tick)?;
		let state = &self.cursor.state;
		let players = &self.cursor.players;
		let view_of = |ckey: &str| {
			state
				.views
				.values()
				.find(|view| view.ckey == ckey.as_bytes())
		};
		// the View says what BYOND had; a Client record is what DM said
		let mob_of = |ckey: &str| {
			view_of(ckey)
				.map(|view| view.mob)
				.or_else(|| players.get(ckey).copied().filter(|&slot| slot != NO_MOB))
		};
		let tile = |ckey: &str| frame::thing_tile(state, Ref::atom(AtomKind::Mob, mob_of(ckey)?));
		let followed = follow.and_then(view_of);
		let center = match followed {
			Some(view) => frame::thing_tile(state, view.virtual_eye),
			None => follow.and_then(tile),
		};
		if let Some((x, y, z)) = center {
			let (w, h) = (rect.x1 - rect.x0, rect.y1 - rect.y0);
			rect = Rect {
				x0: x.saturating_sub(w / 2),
				y0: y.saturating_sub(h / 2),
				x1: x.saturating_sub(w / 2) + w,
				y1: y.saturating_sub(h / 2) + h,
				z,
			};
		}
		let clients: Vec<Value> = self
			.replay
			.ckeys
			.iter()
			.map(|ckey| {
				json!({
					"ckey": ckey,
					"online": players.contains_key(ckey) || view_of(ckey).is_some(),
					"mob": mob_of(ckey),
					"name": mob_of(ckey).and_then(|slot| frame::mob_name(state, slot)),
					"tile": tile(ckey).map(|(x, y, z)| [x, y, z]),
				})
			})
			.collect();

		// tgstation's family draws a level's planes as the player's own only
		// while client.eye is on it (hud.dm, eye_z_changed): from anywhere
		// else in a stack of decks they shrink as a deck below, or hide as one
		// above. Then a player in the game before one in the lobby, who has no
		// parallax on screen
		let eye_z = |view: &View| frame::thing_tile(state, view.eye).map(|(_, _, z)| z);
		let borrowed = followed.or_else(|| {
			let views = || self.replay.ckeys.iter().filter_map(|ckey| view_of(ckey));
			views()
				.find(|view| eye_z(view) == Some(rect.z))
				.or_else(|| {
					views().find(|view| {
						frame::thing_tile(state, Ref::atom(AtomKind::Mob, view.mob)).is_some()
					})
				})
				.or_else(|| views().next())
		});
		let screen_mob = borrowed
			.map(|view| view.mob)
			.or_else(|| state.screens.keys().min().copied());
		let screen = screen_mob
			.and_then(|mob| state.screens.get(&mob))
			.cloned()
			.unwrap_or_default();
		let listed: Vec<u32> = match (followed, runechat) {
			(Some(view), _) => state
				.client_images
				.get(&view.mob)
				.cloned()
				.unwrap_or_default(),
			(None, Some(rule)) => runechat::images(state, rule, rect),
			(None, None) => Vec::new(),
		};
		let images: Vec<&Image> = listed
			.iter()
			.filter_map(|id| state.images.get(id))
			.collect();
		let mut seeds = screen.clone();
		for image in &images {
			seeds.extend(image.vis.iter().copied());
			// a turf it sits on is drawn when the rect holds it, like any turf
			seeds.extend(Some(image.loc).filter(|loc| loc.atom_kind().is_some()));
		}
		seeds.extend(followed.map(|view| Ref::atom(AtomKind::Mob, view.mob)));
		let image_anims: Vec<(Ref, &Animated)> = images
			.iter()
			.map(|image| Ref {
				tag: 0x0D,
				id: image.id,
			})
			.filter_map(|target| Some((target, state.animations.get(&target)?)))
			.collect();
		let image_apps: Vec<u32> = images
			.iter()
			.map(|image| image.appearance)
			.chain(
				image_anims
					.iter()
					.flat_map(|(_, animated)| frame::animation_appearances(animated)),
			)
			.collect();

		let replay = &self.replay;
		let sent = &self.sent;
		let mut out = frame::export(
			state,
			tick,
			rect,
			&seeds,
			&image_apps,
			|time| replay.unix_ms(time),
			|id, body| sent.has_appearance(id, body),
		);
		for (target, animated) in image_anims {
			let key = frame::anim_key(target).expect("an image has a key");
			out["anims"][key] = frame::animation_message(animated, |time| replay.unix_ms(time));
		}
		// (moved in, as export does: json! copies what it is handed)
		out["clients"] = Value::Array(clients);
		out["screen"] = json!(frame::refs(&screen));
		out["screen_z"] = json!(borrowed.and_then(eye_z));
		if let Some(view) = followed {
			out["view"] = json!({
				"mob": view.mob,
				"eye": frame::refs(&[view.eye])[0],
				"virtual_eye": frame::refs(&[view.virtual_eye])[0],
				"virtual_eye_tile": center.map(|(x, y, z)| [x, y, z]),
				"size": view.view,
				"pixel": view.pixel,
				"perspective": view.perspective,
				"sight": view.sight,
				"see_invisible": view.see_invisible,
				"see_in_dark": view.see_in_dark,
				"see_infrared": view.see_infrared,
			});
		}
		let mut flick_icons = Vec::new();
		out["images"] = images
			.iter()
			.map(|image| {
				let mut entry = json!({
					"id": image.id,
					"appearance": image.appearance,
					"loc": frame::refs(&[image.loc])[0],
					"vis": frame::refs(&image.vis),
					"runechat": runechat.is_some_and(|rule| runechat::is_runechat(state, rule, image)),
				});
				if let Some((flick, time_ns)) = state.flicks.get(&Ref {
					tag: 0x0D,
					id: image.id,
				}) {
					entry["flick"] = frame::flick_json(flick, *time_ns);
					flick_icons.push(flick.icon);
				}
				entry
			})
			.collect();
		let icons = out["icons"].as_array_mut().expect("export lists icons");
		for icon in flick_icons {
			if icon != NONE && !icons.contains(&json!(icon)) {
				icons.push(json!(icon));
			}
		}
		self.sent.trim(&mut out, state);
		Ok(out)
	}

	/// The last 200 messages up to `tick`: `ckey`'s own chat log, or without
	/// one the feed everyone can read. Each has its `index` in the whole chat,
	/// which the page keeps its built rows by.
	pub fn chat(&self, tick: u32, ckey: Option<&str>) -> Value {
		let replay = &self.replay;
		let feed = match ckey {
			Some(ckey) => replay.chat_of.get(ckey).map_or(&[][..], Vec::as_slice),
			None => &replay.global_chat,
		};
		let end = feed.partition_point(|&index| replay.chat[index].tick <= tick);
		let ticks = &replay.ticks;
		let lines: Vec<Value> = feed[end.saturating_sub(CHAT_LINES)..end]
			.iter()
			.map(|&index| {
				let line: &ChatLine = &replay.chat[index];
				let at = ticks.partition_point(|tick| tick.seq < line.tick);
				json!({
					"index": index,
					"tick": line.tick,
					"time_ms": ticks.get(at).map(|tick| tick.time_ms),
					"type": line.kind,
					"text": line.text,
					"html": line.html,
					"images": line.images.iter().cloned().collect::<HashMap<_, _>>(),
				})
			})
			.collect();
		Value::Array(lines)
	}

	/// Chat picture `n`, which a chat line's `images` names.
	pub fn picture(&self, n: usize) -> Result<&Value, String> {
		self.replay
			.pictures
			.get(n)
			.ok_or_else(|| format!("no chat picture {n}"))
	}

	fn icon(&mut self, id: u32) -> &Result<(Vec<u8>, Value), String> {
		if !self.icons.contains_key(&id) {
			let files = self
				.icon_files(id)
				.map_err(|err| format!("icon {id} left out: {err}"));
			self.icons.insert(id, files);
		}
		&self.icons[&id]
	}

	fn icon_files(&mut self, id: u32) -> Result<(Vec<u8>, Value), String> {
		let bytes = self.resource_bytes(id)?;
		if replay_format::ddmi::is_ddmi(bytes) {
			let icon = self.decoded(id)?;
			return frame::icon_sheet(&icon);
		}
		let bytes = bytes.to_vec();
		// a PNG with no DMI text is one unnamed state. A .dmi that fails (a
		// sheet too big to draw) fails the same way rebuilt, after seconds of
		// work
		match frame::dmi_files(bytes.clone())? {
			Some(files) => Ok(files),
			None => frame::icon_sheet(&ddmi::load(&bytes)?),
		}
	}

	fn decoded(&mut self, id: u32) -> Result<Arc<Icon>, String> {
		let resources = &self.replay.resources;
		decode_icon(
			id,
			&|id| resources.get(&id).map(|(_, bytes)| &bytes[..]),
			&mut self.decoded,
		)
	}

	/// Resource `id`'s bytes as the file holds them, or why there are none.
	pub fn resource_bytes(&self, id: u32) -> Result<&[u8], String> {
		self.replay
			.resources
			.get(&id)
			.map(|(_, bytes)| &bytes[..])
			.ok_or_else(|| "the file has no Resource record for it".to_owned())
	}

	/// Icon `id`'s table, in seeker's format, or why it has none.
	pub fn icon_table(&mut self, id: u32) -> Result<&Value, String> {
		self.icon(id)
			.as_ref()
			.map(|(_, table)| table)
			.map_err(Clone::clone)
	}

	/// Icon `id`'s sheet as a PNG, or why it has none.
	pub fn icon_png(&mut self, id: u32) -> Result<&[u8], String> {
		self.icon(id)
			.as_ref()
			.map(|(png, _)| png.as_slice())
			.map_err(Clone::clone)
	}
}

/// These read `crates/replay-recorder/test/playback`'s recording, which
/// `crates/replay-recorder/run_playback.ps1` makes before it runs them.
#[cfg(test)]
mod tests {
	use super::*;
	use replay_format::chunk::ChunkReader;
	use std::{
		cell::Cell,
		env, fs,
		io::{self, BufReader, Cursor, SeekFrom},
		path::PathBuf,
		rc::Rc,
		sync::Arc,
	};

	type Bytes = Cursor<Arc<[u8]>>;

	const WHOLE_MAP: Rect = Rect {
		x0: 0,
		y0: 0,
		x1: 23,
		y1: 15,
		z: 0,
	};

	fn dir() -> PathBuf {
		PathBuf::from(env::var("REPLAY_PLAYBACK_DIR").expect("REPLAY_PLAYBACK_DIR is not set"))
	}

	fn facts() -> Value {
		serde_json::from_str(&fs::read_to_string(dir().join("playback.json")).unwrap()).unwrap()
	}

	fn bytes(name: &str) -> Bytes {
		Cursor::new(fs::read(dir().join(name)).unwrap().into())
	}

	fn viewer(spacing: u64) -> Viewer<Bytes> {
		Viewer::open_spaced(bytes("playback.replay"), spacing).unwrap()
	}

	/// A whole answer, as a page that holds nothing yet gets it.
	fn frame<R: Read + Seek + Clone>(
		viewer: &mut Viewer<R>,
		tick: u32,
		rect: Rect,
		follow: Option<&str>,
	) -> Value {
		viewer.sent = sent::Sent::default();
		viewer
			.frame(tick, rect, follow, None)
			.unwrap_or_else(|err| panic!("tick {tick}: {err}"))
	}

	fn last_tick<R>(viewer: &Viewer<R>) -> u32 {
		viewer.replay.ticks.last().unwrap().seq
	}

	/// Where each sequence of a target's exported chain starts, in unix ms: the
	/// first from the header's delay, every later one from its own.
	fn sequence_starts(frame: &Value, key: &str) -> Vec<f64> {
		let anim = &frame["anims"][key];
		let t = anim["t"]
			.as_f64()
			.unwrap_or_else(|| panic!("{key} has no animation"));
		let at = |delay: &Value| t + delay.as_f64().unwrap() * 100.0;
		let steps = anim["steps"].as_array().unwrap();
		[at(&anim["t0"])]
			.into_iter()
			.chain(
				steps[1..]
					.iter()
					.filter_map(|step| step.get("delay").map(at)),
			)
			.collect()
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn animations_start_on_the_wall_clock_where_dm_said() {
		let anim = &facts()["anim"];
		let number = |key: &str| anim[key].as_f64().unwrap();
		let slot = |key: &str| format!("obj:{}", number(key));
		let mut viewer = viewer(FIRST_SPACING);
		let tick_at = |world_time: f64| {
			*viewer
				.replay
				.ticks
				.iter()
				.find(|tick| f64::from(tick.world_time) == world_time)
				.unwrap_or_else(|| panic!("no tick at world time {world_time}"))
		};
		let call = tick_at(number("time")).time_ms;
		let end_loop = tick_at(number("end_loop_time"));
		let frame = frame(&mut viewer, end_loop.seq, WHOLE_MAP, None);
		let close = |got: &[f64], wanted: &[f64]| {
			got.len() == wanted.len() && got.iter().zip(wanted).all(|(a, b)| (a - b).abs() < 1.0)
		};
		let checks = [
			("faded", vec![call]),
			// the turn waits 4 ds, the parallel shift 2 ds
			("turned", vec![call + 400.0, call + 200.0]),
			("looped", vec![
				call,
				end_loop.time_ms + (number("end_loop_start") - number("end_loop_time")) * 100.0,
			]),
		];
		for (name, wanted) in checks {
			let got = sequence_starts(&frame, &slot(name));
			assert!(
				close(&got, &wanted),
				"{name} starts at {got:?}, DM said {wanted:?}"
			);
		}
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn seeking_back_through_snapshots_matches_reading_forward() {
		// no snapshot past the start, so every tick comes from reading forward
		let mut forward = viewer(u64::MAX);
		let last = last_tick(&forward);
		let expected: Vec<Value> = (1..=last)
			.map(|n| frame(&mut forward, n, WHOLE_MAP, None))
			.collect();

		let mut seeking = viewer(1);
		assert!(
			seeking.replay.snapshots.len() > 5,
			"{} snapshots, so seeking barely used them",
			seeking.replay.snapshots.len()
		);
		frame(&mut seeking, last, WHOLE_MAP, None);
		for n in (1..=last).rev() {
			assert!(
				frame(&mut seeking, n, WHOLE_MAP, None) == expected[n as usize - 1],
				"tick {n} differs after seeking back"
			);
		}
	}

	/// A file that has only partly arrived: reads and seeks see as many bytes
	/// as `limit` allows, and the limit grows.
	#[derive(Clone)]
	struct Capped {
		bytes: Arc<[u8]>,
		limit: Rc<Cell<u64>>,
		position: u64,
	}

	impl Capped {
		fn end(&self) -> u64 {
			self.limit.get().min(self.bytes.len() as u64)
		}
	}

	impl Read for Capped {
		fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
			let from = self.position.min(self.end());
			let n = buf.len().min((self.end() - from) as usize);
			buf[..n].copy_from_slice(&self.bytes[from as usize..from as usize + n]);
			self.position = from + n as u64;
			Ok(n)
		}
	}

	impl Seek for Capped {
		fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
			let position = match to {
				SeekFrom::Start(at) => Some(at),
				SeekFrom::End(by) => self.end().checked_add_signed(by),
				SeekFrom::Current(by) => self.position.checked_add_signed(by),
			};
			self.position = position.ok_or_else(|| io::Error::other("seek before the start"))?;
			Ok(self.position)
		}
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn streaming_in_pieces_matches_opening_whole() {
		let file: Arc<[u8]> = fs::read(dir().join("playback.replay")).unwrap().into();
		let mut whole = viewer(1);
		let last = last_tick(&whole);

		let header_len = u64::from(u32::from_le_bytes(file[12..16].try_into().unwrap()));
		let limit = Rc::new(Cell::new(0));
		let source = Capped {
			bytes: file.clone(),
			limit: limit.clone(),
			position: 0,
		};
		for cut in [0, 5, 16, header_len - 1] {
			limit.set(cut);
			assert!(
				Viewer::start_spaced(source.clone(), 1).unwrap().is_none(),
				"a file cut at {cut} of its {header_len} header bytes started"
			);
		}
		limit.set(header_len);
		let mut streamed = Viewer::start_spaced(source, 1).unwrap().unwrap();

		// every chunk's start, and the cuts that fall inside its two length
		// words and just before the next chunk
		let mut cuts = Vec::new();
		let mut at = header_len;
		while at + 8 <= file.len() as u64 {
			let compressed = u64::from(u32::from_le_bytes(
				file[at as usize..at as usize + 4].try_into().unwrap(),
			));
			cuts.extend([at + 1, at + 5, at + 8, at + 9, at + 8 + compressed - 1]);
			at += 8 + compressed;
		}
		cuts.retain(|&cut| cut < file.len() as u64);
		cuts.sort_unstable();
		cuts.dedup();

		for (n, &cut) in cuts.iter().enumerate() {
			limit.set(cut);
			while streamed.advance(1, false).unwrap() > 0 {}
			assert!(
				!streamed.replay.ended,
				"ended at {cut}, before the last chunk"
			);
			assert!(streamed.replay.warnings.is_empty(), "a warning at {cut}");
			let Some(loaded) = streamed.replay.ticks.last().map(|tick| tick.seq) else {
				continue;
			};
			if n % 6 != 0 {
				continue;
			}
			let err = streamed
				.frame(loaded + 1, WHOLE_MAP, None, None)
				.expect_err("a tick that has not arrived drew");
			assert!(err.contains("not loaded"), "cut {cut}: {err}");
			assert!(
				frame(&mut streamed, loaded, WHOLE_MAP, None)
					== frame(&mut whole, loaded, WHOLE_MAP, None),
				"tick {loaded} differs at cut {cut}"
			);
		}

		limit.set(file.len() as u64);
		streamed.advance(u64::MAX, true).unwrap();
		assert_eq!(streamed.replay.ended, whole.replay.ended);
		assert_eq!(streamed.meta(), whole.meta());
		for (feed, ckey) in [
			("alice", Some("alice")),
			("bob", Some("bob")),
			("all", None),
		] {
			assert_eq!(streamed.chat(last, ckey), whole.chat(last, ckey), "{feed}");
		}
		for n in 1..=last {
			assert!(
				frame(&mut streamed, n, WHOLE_MAP, None) == frame(&mut whole, n, WHOLE_MAP, None),
				"tick {n} differs after streaming"
			);
		}
	}

	/// What mirror.mjs keeps: every body an answer gave, by its key.
	#[derive(Default)]
	struct Page {
		appearances: HashMap<String, Value>,
		atoms: HashMap<String, Value>,
		images: HashMap<String, Value>,
		/// Appearance bodies that came again different under an id the page
		/// had, which is the case an id alone gets wrong.
		replaced: usize,
	}

	impl Page {
		/// Takes in `answer` and hands back the whole answer it stands for.
		fn apply(&mut self, mut answer: Value) -> Value {
			for (id, body) in answer["appearances"].as_object().unwrap() {
				if let Some(old) = self.appearances.insert(id.clone(), body.clone()) {
					self.replaced += usize::from(old != *body);
				}
			}
			for atom in answer["atoms"].as_array().unwrap() {
				let key = format!("{}:{}", atom["kind"].as_str().unwrap(), atom["slot"]);
				self.atoms.insert(key, atom.clone());
			}
			for image in answer["images"].as_array().unwrap() {
				self.images.insert(image["id"].to_string(), image.clone());
			}
			let whole = |held: &HashMap<String, Value>, keys: &Value| -> Vec<Value> {
				let key = |key: &Value| key.as_str().map_or_else(|| key.to_string(), str::to_owned);
				keys.as_array()
					.unwrap()
					.iter()
					.map(|k| held[&key(k)].clone())
					.collect()
			};
			answer["appearances"] = Value::Object(
				answer["shown"]
					.as_array()
					.unwrap()
					.iter()
					.map(|id| (id.to_string(), self.appearances[&id.to_string()].clone()))
					.collect(),
			);
			answer["atoms"] = Value::Array(whole(&self.atoms, &answer["atom_keys"]));
			answer["images"] = Value::Array(whole(&self.images, &answer["image_ids"]));
			answer
		}
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn answers_with_only_what_changed_add_up_to_whole_ones() {
		let mut answering = viewer(FIRST_SPACING);
		let mut fresh = viewer(FIRST_SPACING);
		let last = last_tick(&answering);
		let left = Rect {
			x1: 11,
			..WHOLE_MAP
		};
		let right = Rect { x0: 8, ..WHOLE_MAP };
		// forward with the rect panning each tick, following each player in
		// turn, then seeks back and forward again
		let mut walk: Vec<(u32, Rect, Option<&str>)> = (1..=last)
			.map(|n| {
				let follow = [None, Some("alice"), Some("bob")][(n as usize / 7) % 3];
				(n, if n % 2 == 0 { left } else { right }, follow)
			})
			.collect();
		walk.extend([
			(last / 2, WHOLE_MAP, None),
			(1, left, Some("alice")),
			(last, right, None),
		]);
		let mut page = Page::default();
		for (n, rect, follow) in walk {
			let answer = answering.frame(n, rect, follow, None).unwrap();
			let rebuilt = page.apply(answer);
			assert!(
				rebuilt == frame(&mut fresh, n, rect, follow),
				"tick {n}, {rect:?}, following {follow:?}: the answers add up to something else"
			);
		}
		assert!(
			page.replaced > 0,
			"no appearance id came back with another body, so that was never tested"
		);
	}

	/// What differs between two icons, as seeker's own check compares them:
	/// size, each state's name, dirs, frames, movement and delays, and the
	/// pixels, where a clear pixel matches any clear pixel.
	fn icon_difference(ours: &Icon, theirs: &Icon) -> Option<String> {
		let shape = |icon: &Icon| {
			let states: Vec<String> = (icon.states.iter())
				.map(|s| {
					let delays = (s.frames > 1).then_some(&s.delay);
					format!(
						"{:?} {}x{} {} {delays:?}",
						s.name, s.dirs, s.frames, s.movement
					)
				})
				.collect();
			format!("{}x{} [{}]", icon.width, icon.height, states.join(", "))
		};
		if shape(ours) != shape(theirs) {
			return Some(format!("{} vs the server's {}", shape(ours), shape(theirs)));
		}
		let pairs = (ours.states.iter().zip(&theirs.states))
			.flat_map(|(a, b)| a.images.iter().zip(&b.images))
			.flat_map(|(a, b)| a.pixels().zip(b.pixels()));
		let differing = pairs
			.filter(|(a, b)| (a[3] != 0 || b[3] != 0) && a != b)
			.count();
		(differing > 0).then(|| format!("{differing} pixels differ"))
	}

	/// The Linux server's x87 math rounds a few pixels the other way from the
	/// Windows client the viewer copies, as seeker measured
	/// (test/groups/render-ddmi.mjs). Skipped there, named in the output.
	const LINUX_X87: [&str; 3] = ["map", "turn45", "turn_eight"];

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn icons_made_at_run_time_rebuild_to_the_servers_own_pixels() {
		let facts = facts();
		let mut viewer = viewer(FIRST_SPACING);
		let last = last_tick(&viewer);
		viewer.seek(last).unwrap();
		let compiled = ChunkReader::new(BufReader::new(bytes("playback.replay")))
			.unwrap()
			.0
			.compiled_resources;
		let state = &viewer.cursor.state;
		let icon_of = |kind, slot: &Value| {
			let atom = &state.atoms[&(kind, slot.as_u64().unwrap() as u32)];
			state.appearances[&atom.appearance].icon
		};
		let cases: Vec<(String, u32, String)> = facts["ddmi"]
			.as_object()
			.unwrap()
			.iter()
			.map(|(name, case)| {
				let flat = case["flat"].as_str().unwrap().to_owned();
				(name.clone(), icon_of(AtomKind::Obj, &case["slot"]), flat)
			})
			.collect();
		let dressed = &state.atoms[&(
			AtomKind::Mob,
			facts["overlay"]["slot"].as_u64().unwrap() as u32,
		)];
		let coat = state.appearances[&state.appearances[&dressed.appearance].overlays[0]].icon;
		assert!(cases.len() >= 70, "{} cases", cases.len());

		let linux = viewer.replay.header.contains(" Linux,");
		let (mut failures, mut skipped) = (Vec::new(), Vec::new());
		for (name, icon, flat) in &cases {
			// icon(file) with nothing else is the file itself
			assert!(
				*icon >= compiled || name == "whole",
				"{name}: icon {icon} is one of the {compiled} compiled ones, so this checks \
				 nothing"
			);
			if linux && LINUX_X87.contains(&name.as_str()) {
				skipped.push(name.as_str());
				continue;
			}
			let theirs = ddmi::load(&fs::read(dir().join(flat)).unwrap()).unwrap();
			let result = viewer.decoded(*icon).and_then(|ours| {
				viewer.icon_table(*icon)?;
				Ok(icon_difference(&ours, &theirs))
			});
			match result {
				Ok(None) => {}
				Ok(Some(difference)) => failures.push(format!("{name}: {difference}")),
				Err(err) => failures.push(format!("{name}: {err}")),
			}
		}
		eprintln!("skipped on a Linux recording: {skipped:?}");
		assert!(failures.is_empty(), "{failures:#?}");

		assert!(
			coat >= compiled,
			"the overlay's icon {coat} is a compiled one"
		);
		viewer.icon_table(coat).unwrap();
		let resources = &viewer.replay.resources;
		for kind in [3, 12] {
			assert!(
				resources.values().any(|(k, _)| *k == kind),
				"no Resource of type {kind}"
			);
		}
		let names_one_made_at_run_time = resources
			.values()
			.filter_map(|(_, bytes)| replay_format::ddmi::parse(bytes).ok())
			.any(|ops| replay_format::ddmi::refs(&ops).any(|id| id >= compiled));
		assert!(
			names_one_made_at_run_time,
			"no op list names a resource made at run time"
		);
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn appearance_time_becomes_the_wall_time_of_its_tick() {
		let mut viewer = viewer(FIRST_SPACING);
		let (tick, slot) = viewer
			.replay
			.markers
			.iter()
			.find_map(|(tick, text)| {
				Some((*tick, text.strip_prefix("icon ")?.parse::<u32>().ok()?))
			})
			.expect("no icon marker");
		let last = last_tick(&viewer);
		let frame = frame(&mut viewer, last, WHOLE_MAP, None);
		let atom = frame["atoms"]
			.as_array()
			.unwrap()
			.iter()
			.find(|atom| atom["kind"] == "obj" && atom["slot"] == slot)
			.expect("the changed obj is not in the frame");
		let at = viewer
			.replay
			.ticks
			.iter()
			.find(|info| info.seq == tick)
			.unwrap();
		// serde_json parses a float to within one ulp; a wrong tick is 50 ms
		// off
		let app_t = atom["app_t"].as_f64().expect("no app_t");
		assert!(
			(app_t - at.time_ms).abs() < 1.0,
			"app_t {app_t}, the tick was at {}",
			at.time_ms
		);
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn a_rect_holds_what_its_vis_contents_show_from_elsewhere() {
		let vis = &facts()["vis"];
		let number = |key: &str| vis[key].as_u64().unwrap();
		let mut viewer = viewer(FIRST_SPACING);
		// the holder stands on DM's (3,3,1)
		let rect = Rect {
			x0: 1,
			y0: 1,
			x1: 3,
			y1: 3,
			z: 0,
		};
		let frame = frame(&mut viewer, 1, rect, None);
		let atoms = frame["atoms"].as_array().unwrap();
		let has_obj = |want: &dyn Fn(&Value) -> bool| {
			atoms.iter().any(|atom| atom["kind"] == "obj" && want(atom))
		};
		assert!(has_obj(&|atom| atom["slot"] == number("holder")));
		let far = number("far_cell");
		assert!(
			frame["turfs"]
				.as_array()
				.unwrap()
				.iter()
				.any(|turf| turf[0] == far),
			"the far turf is missing"
		);
		assert!(
			has_obj(&|atom| atom["loc"] == json!([1, far])),
			"the mark on the far turf is missing"
		);
		assert!(
			has_obj(&|atom| atom["slot"] == number("nowhere")),
			"the obj that is nowhere is missing"
		);
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn following_a_player_finds_the_tile_it_marked() {
		let mut viewer = viewer(FIRST_SPACING);
		let markers = viewer.replay.markers.clone();
		let (mut checked, mut offline, mut in_locker) = (0, 0, 0);
		let mut bob_mobs = std::collections::BTreeMap::new();
		let rect = Rect {
			x0: 0,
			y0: 0,
			x1: 4,
			y1: 4,
			z: 0,
		};
		for (tick, text) in markers {
			let Some((ckey, at)) = text.split_once(' ') else {
				continue;
			};
			if ckey == "icon" {
				continue;
			}
			let frame = frame(&mut viewer, tick, rect, Some(ckey));
			let client = frame["clients"]
				.as_array()
				.unwrap()
				.iter()
				.find(|client| client["ckey"] == ckey)
				.unwrap_or_else(|| panic!("tick {tick}: no client {ckey}"));
			checked += 1;
			if at == "offline" {
				offline += 1;
				assert_eq!(client["online"], false, "tick {tick}: {ckey}");
				continue;
			}
			let wanted: Vec<u64> = at
				.split(',')
				.map(|n| n.parse::<u64>().unwrap() - 1)
				.collect();
			assert_eq!(client["tile"], json!(wanted), "tick {tick}: {ckey}");
			let rect: Vec<u64> = serde_json::from_value(frame["rect"].clone()).unwrap();
			assert!(
				(rect[0]..=rect[2]).contains(&wanted[0])
					&& (rect[1]..=rect[3]).contains(&wanted[1])
					&& frame["z"] == wanted[2],
				"tick {tick}: the rect {rect:?} on z {} misses {ckey} at {wanted:?}",
				frame["z"]
			);
			let slot = client["mob"].as_u64().unwrap() as u32;
			if ckey == "bob" {
				let name = client["name"].as_str().unwrap_or_default().to_owned();
				bob_mobs.insert(slot, name);
			}
			if viewer.cursor.state.atoms[&(AtomKind::Mob, slot)].loc_tag != Ref::TURF {
				in_locker += 1;
			}
		}
		assert!(checked > 400, "{checked} markers");
		assert!(offline > 0, "alice never logged out");
		assert!(in_locker > 0, "nobody was ever inside the locker");
		assert_eq!(bob_mobs.len(), 2, "bob never switched mobs");
		// the first mob has the name DM gave it, the second looks as it is
		let mut names: Vec<&str> = bob_mobs.values().map(String::as_str).collect();
		names.sort();
		assert_eq!(names, ["Bob Custom", "walker"]);
	}

	/// Distinct appearance bodies across every snapshot, counted by pointer.
	#[cfg(feature = "cache")]
	fn bodies<R>(viewer: &Viewer<R>) -> usize {
		let mut seen = std::collections::HashSet::new();
		for snapshot in &viewer.replay.snapshots {
			for body in snapshot.state.appearances.values() {
				seen.insert(Arc::as_ptr(body));
			}
		}
		seen.len()
	}

	#[cfg(feature = "cache")]
	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn a_cached_viewer_answers_like_a_fresh_one() {
		// snapshots spaced 1 apart, so there are many to arrive
		let mut fresh = viewer(1);
		let last = last_tick(&fresh);
		let infos = fresh.replay.snapshot_infos();
		assert!(infos.len() > 5, "{} snapshots", infos.len());
		let saved_replay = postcard::to_allocvec(&fresh.replay).unwrap();
		let saved: Vec<Vec<u8>> = fresh
			.replay
			.snapshots
			.iter()
			.map(|snapshot| postcard::to_allocvec(&**snapshot).unwrap())
			.collect();
		let resources: Vec<(u32, u8, Arc<[u8]>)> = fresh
			.replay
			.resources
			.iter()
			.map(|(&id, (kind, bytes))| (id, *kind, bytes.clone()))
			.collect();
		let mut cached = Viewer::from_cache(
			bytes("playback.replay"),
			postcard::from_bytes(&saved_replay).unwrap(),
			&infos,
			resources,
		)
		.unwrap();
		assert!(cached.finished());
		assert_eq!(cached.advance(u64::MAX, true).unwrap(), 0);

		// every snapshot but the first, in a scrambled order, with seeks
		// forward and back between arrivals
		let mut order: Vec<usize> = (1..infos.len()).collect();
		order.sort_by_key(|&i| (i * 7919) % infos.len());
		let (mut checked, mut restores) = (0, 0);
		let mut check = |cached: &mut Viewer<Bytes>, fresh: &mut Viewer<Bytes>, n: u32| {
			let expected = cached
				.replay
				.snapshots
				.iter()
				.rev()
				.find(|snapshot| snapshot.tick <= n)
				.unwrap()
				.tick;
			cached.restored_from = None;
			cached.seek(n).unwrap();
			if let Some(from) = cached.restored_from {
				restores += 1;
				assert_eq!(from, expected, "tick {n} restored from the wrong snapshot");
			}
			fresh.seek(n).unwrap();
			// (at the last tick, a snapshot taken at the end of the file holds
			// the End record and reading forward stops before it: the same map)
			let without_end = |state: &State| {
				let mut state = state.clone();
				state.end = None;
				state
			};
			assert!(
				without_end(&cached.cursor.state) == without_end(&fresh.cursor.state),
				"tick {n}: the maps differ"
			);
			assert!(
				cached.cursor.players == fresh.cursor.players,
				"tick {n}: the players differ"
			);
			for follow in [None, Some("alice"), Some("bob")] {
				assert!(
					frame(cached, n, WHOLE_MAP, follow) == frame(fresh, n, WHOLE_MAP, follow),
					"tick {n}, following {follow:?}: the answers differ"
				);
			}
			checked += 1;
		};
		let steps = order.len() as u32;
		for (step, &index) in order.iter().enumerate() {
			let step = step as u32;
			for n in [last * (step + 1) / steps, last - last * step / steps, 1] {
				check(&mut cached, &mut fresh, n.clamp(1, last));
			}
			cached.add_snapshot(postcard::from_bytes(&saved[index]).unwrap());
		}
		for n in (1..=last).rev().step_by(3) {
			check(&mut cached, &mut fresh, n);
		}
		assert!(cached.pending.is_empty());
		assert!(
			checked > 30 && restores > 10,
			"{checked} seeks, {restores} restores"
		);

		assert_eq!(cached.meta(), fresh.meta());
		for ckey in [Some("alice"), Some("bob"), None] {
			assert_eq!(cached.chat(last, ckey), fresh.chat(last, ckey), "{ckey:?}");
		}
		for n in 0..fresh.replay.pictures.len() {
			assert_eq!(cached.picture(n), fresh.picture(n), "picture {n}");
		}
		for &id in fresh.replay.resources.keys() {
			assert_eq!(
				cached.resource_bytes(id),
				fresh.resource_bytes(id),
				"resource {id}"
			);
		}

		// a body two neighboring snapshots both hold is one body, as reading
		// in leaves it; and sharing never makes more bodies than reading in
		// has. Not exactly as many: an id released and defined again with an
		// equal body is two bodies read in, and may become one here
		for pair in cached.replay.snapshots.windows(2) {
			for (id, body) in &pair[0].state.appearances {
				if let Some(other) = pair[1].state.appearances.get(id)
					&& other == body
				{
					assert!(Arc::ptr_eq(other, body), "appearance {id} is two copies");
				}
			}
		}
		assert!(
			bodies(&cached) <= bodies(&fresh),
			"{} bodies cached, {} read in",
			bodies(&cached),
			bodies(&fresh)
		);
	}

	#[test]
	#[ignore = "needs a recording from crates/replay-recorder/run_playback"]
	fn chat_holds_each_players_own_messages() {
		let wanted = &facts()["chat"];
		let viewer = viewer(FIRST_SPACING);
		let last = last_tick(&viewer);
		for (feed, ckey) in [
			("alice", Some("alice")),
			("bob", Some("bob")),
			("everyone", None),
		] {
			let lines = viewer.chat(last, ckey);
			assert_eq!(
				lines.as_array().unwrap().len() as u64,
				wanted[feed].as_u64().unwrap(),
				"{feed}: {lines}"
			);
			// playback.dm: a line with plain text is text even when it has
			// HTML too, as tgchat has it
			let html: Vec<bool> = lines
				.as_array()
				.unwrap()
				.iter()
				.map(|line| line["html"].as_bool().unwrap())
				.collect();
			let wanted_html: &[bool] = match feed {
				"alice" => &[false, false, true],
				"bob" => &[false, false, false],
				_ => &[true],
			};
			assert_eq!(html, wanted_html, "{feed}: {lines}");
			// each earlier tick shows exactly the lines from that tick and
			// before
			let ticks: Vec<u64> = lines
				.as_array()
				.unwrap()
				.iter()
				.map(|line| line["tick"].as_u64().unwrap())
				.collect();
			for n in 0..last {
				let shown = viewer.chat(n, ckey);
				let shown: Vec<u64> = shown
					.as_array()
					.unwrap()
					.iter()
					.map(|line| line["tick"].as_u64().unwrap())
					.collect();
				let due: Vec<u64> = ticks
					.iter()
					.copied()
					.filter(|&at| at <= u64::from(n))
					.collect();
				assert_eq!(shown, due, "{feed} at tick {n}");
			}
		}
	}
}
