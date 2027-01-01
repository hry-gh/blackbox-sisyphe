//! The replay file the recorder writes: a header, then zstd chunks of records.
//! `demowriter/replay_format.md` is the contract; change the two together.

pub mod chat_images;
pub mod chunk;
pub mod ckey_seal;
pub mod codec;
pub mod ddmi;
pub mod pack;
pub mod state;

use std::{
	collections::{HashMap, HashSet},
	io,
};

/// The hasher behind every map a reader keeps. Its keys are small integers
/// and pairs of them, which std's SipHash spends most of reading a round in
/// on. It has to be `Default + Clone` for `State`'s derives. Timed on round
/// 19337 (2026-10-29): aHash read it in 1.6 s faster than Fx on x86_64, and
/// its map updates ran 2 s slower on i686, so each gets its own. Nothing may
/// depend on map order: aHash's seeds are fixed (`no-rng`) unless another
/// crate in the build turns its random seeding on, as eframe does for the
/// native viewer.
pub type FastHasher = cfg_select! {
	target_pointer_width = "64" => ahash::RandomState,
	_ => rustc_hash::FxBuildHasher,
};
pub type FastMap<K, V> = HashMap<K, V, FastHasher>;
pub type FastSet<T> = HashSet<T, FastHasher>;

pub const MAGIC: [u8; 8] = *b"byondrpl";
/// The newest version a reader takes, and the one the recorder writes. It
/// takes every version from 1 up, since a deployed recorder wrote each of
/// them. v5 is a v4 file `replay-dump repack --share-icons` moved the compiled
/// icons out of; a v6 file always has room for the pack's name and stays v6.
/// v7 adds the MobName record. v8 adds the TurfArea and AreaAppearance records,
/// streams zstd frames across pieces (`chunk`) and writes records against
/// what came earlier in their frame (`codec`). v9 adds the Sound record.
///
/// `Record::encode` and `Record::decode_all` at this version are the layout
/// the recorder's game thread hands its writer, never what a v8 file holds.
pub const VERSION: u32 = 9;
/// BYOND's "no id" for strings, appearances and resources.
pub const NONE: u32 = 0xFFFF;

/// A Resource record's `kind` for a sound file: `.ogg`, `.wav` or `.mp3`.
pub const RESOURCE_SOUND: u8 = 2;
/// A Resource record's `kind` for a whole `.dmi`.
pub const RESOURCE_DMI: u8 = 3;
/// A Resource record's `kind` for a font file.
pub const RESOURCE_FONT: u8 = 14;

/// The icon resources a maptext string draws inline. `\icon[x]` reaches the
/// string as `<IMG CLASS=icon SRC=[0xc000NNN]>`: a resource by id, in the low
/// 24 bits under a `0x0c` tag.
pub fn maptext_icons(text: &[u8]) -> impl Iterator<Item = u32> + '_ {
	text.windows(4)
		.enumerate()
		.filter(|(_, window)| window.eq_ignore_ascii_case(b"src="))
		.filter_map(|(at, _)| {
			let rest = &text[at + 4..];
			let start = rest
				.iter()
				.position(|byte| !matches!(byte, b'[' | b'\'' | b'"'))?;
			let rest = rest[start..].strip_prefix(b"0x")?;
			let digits = rest
				.iter()
				.take_while(|byte| byte.is_ascii_hexdigit())
				.count();
			let value = u32::from_str_radix(str::from_utf8(&rest[..digits]).ok()?, 16).ok()?;
			(value >> 24 == 0x0c).then_some(value & 0x00FF_FFFF)
		})
}

/// One per-particle var of a set: var id, value type, value bytes.
pub type ParticleVar<'a> = (u16, u8, &'a [u8]);

/// A particle set's bytes as BYOND sends them to a client, split up: the block
/// of vars that belong to the whole set, then each per-particle var as (var id,
/// value type, value bytes after the length). A null value has type `0xFF` and
/// no bytes. None when the bytes do not have that shape.
pub fn particle_parts(bytes: &[u8]) -> Option<(&[u8], Vec<ParticleVar<'_>>)> {
	let mut input = Input(bytes);
	let whole = input.bytes16().ok()?;
	let mut vars = Vec::new();
	loop {
		let id = input.u16().ok()?;
		if id == 0 {
			return input.0.is_empty().then_some((whole, vars));
		}
		let kind = input.u8().ok()?;
		let value = if kind == 0xFF {
			&[][..]
		} else {
			input.bytes16().ok()?
		};
		vars.push((id, kind, value));
	}
}

/// The icon resources a particle set's `icon` var draws.
pub fn particle_icons(bytes: &[u8]) -> Vec<u32> {
	const ICON: u16 = 0x2B;
	const ICON_LIST: u8 = 0x05;
	let Some((_, vars)) = particle_parts(bytes) else {
		return Vec::new();
	};
	vars.into_iter()
		.filter(|&(id, kind, _)| id == ICON && kind & 0x7F == ICON_LIST)
		.flat_map(|(_, _, value)| {
			// the rand byte, a count, then (resource id, weight) pairs
			let mut input = Input(value.get(1..).unwrap_or_default());
			let count = input.u16().unwrap_or(0);
			(0..count)
				.map_while(move |_| {
					let id = input.u32().ok()?;
					input.f32().ok()?;
					Some(id)
				})
				.collect::<Vec<_>>()
		})
		.collect()
}

/// The one bit left in a v8 piece's tag table.
const TAG_SOUND: u8 = 0;
const TAG_TICK: u8 = 1;
const TAG_MAP_SIZE: u8 = 2;
const TAG_STRING: u8 = 3;
const TAG_APPEARANCE: u8 = 4;
const TAG_RELEASE: u8 = 5;
const TAG_ATOM: u8 = 6;
const TAG_ATOM_GONE: u8 = 7;
const TAG_TURF: u8 = 8;
const TAG_MARKER: u8 = 9;
const TAG_TICK_END: u8 = 10;
const TAG_END: u8 = 11;
const TAG_CHAT: u8 = 12;
const TAG_CLIENT: u8 = 13;
const TAG_FLICK: u8 = 14;
const TAG_VIS_CONTENTS: u8 = 15;
const TAG_VIEW: u8 = 16;
const TAG_SCREEN: u8 = 17;
const TAG_IMAGES: u8 = 18;
const TAG_IMAGE: u8 = 19;
const TAG_IMAGE_GONE: u8 = 20;
const TAG_VIEW_GONE: u8 = 21;
const TAG_RESOURCE: u8 = 22;
const TAG_ANIMATION: u8 = 23;
const TAG_ALIAS: u8 = 24;
const TAG_IMAGES_EDIT: u8 = 25;
const TAG_STORED_RESOURCE: u8 = 26;
const TAG_PARTICLES: u8 = 27;
const TAG_MOB_NAME: u8 = 28;
const TAG_TURF_AREA: u8 = 29;
const TAG_AREA_APPEARANCE: u8 = 30;

/// A Client record's mob slot when there is no mob.
pub const NO_MOB: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
	Windows = 0,
	Linux = 1,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Header {
	/// The format version: what `decode` read, what `encode` writes. The
	/// records after it decode by it.
	pub version: u32,
	pub byond_version: u32,
	pub byond_build: u32,
	pub platform: Platform,
	pub start_unix_ns: u64,
	pub recorder_version: String,
	/// `git rev-parse --short=12 HEAD` when the recorder was built, `+dirty`
	/// when its code had uncommitted changes.
	pub recorder_commit: String,
	/// The build stamp the recorder's symbols are filed under.
	pub recorder_build_id: String,
	/// How many resources the world was compiled with. A resource id at or
	/// past it was made at run time, and the file carries its bytes.
	pub compiled_resources: u32,
	/// The game the world is, as it told `replay_recorder_start`, so a viewer
	/// can rebuild its plane masters for a tick nobody was online. Empty when
	/// it did not say.
	pub codebase: String,
	/// `world.map_format` as BYOND stores it: 0 `TOPDOWN_MAP`, 1
	/// `ISOMETRIC_MAP`, 2 `SIDE_MAP`, 0x8000 `TILED_ICON_MAP`. None in a file
	/// from before v4, or when the DM shim did not pass it.
	pub map_format: Option<u16>,
	/// `world.icon_size` as width and height in pixels. None the same way.
	pub icon_size: Option<[u16; 2]>,
	/// The file name of the icon pack this recording's compiled icons were
	/// moved into, beside the recording. Empty in everything the recorder
	/// writes. Only v5 and up hold it.
	pub icon_pack: String,
}

/// BYOND's own Value tags for the two atom tables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AtomKind {
	Obj = 2,
	Mob = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseKind {
	Appearance = 0,
	String = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientEvent {
	Login = 0,
	Logout = 1,
	/// The client now controls the record's mob.
	Mob = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EndReason {
	Stopped = 0,
	WriterBehind = 1,
	RecorderError = 2,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Atom {
	pub kind: AtomKind,
	pub slot: u32,
	/// The loc Value: tag 0 null, 1 turf (data is the map cell), 2 obj, 3 mob.
	pub loc_tag: u8,
	pub loc_data: u32,
	/// Pixel offsets live on the atom, not in this appearance.
	pub appearance: u32,
	pub dir: u8,
	/// pixel_x, pixel_y, pixel_w, pixel_z
	pub pixel: [i16; 4],
	/// step_x, step_y
	pub step: [f32; 2],
	/// bound_x, bound_y, bound_width, bound_height. The box SIDE_MAP sorts by.
	/// A v4 file always has it; None only comes from an older file, and
	/// encoding None writes zeros.
	pub bounds: Option<[i16; 4]>,
	/// World time of the last icon or icon_state change, which starts the
	/// icon's animation over.
	pub appearance_time: f32,
	/// The slot after it in its container's list of objs (or of mobs), `NONE`
	/// for the last: BYOND draws a tile's things that tie on plane and layer in
	/// that order. Fresh only in the tick it was read: a neighbor's link
	/// changes without its counter moving (`state::State` handles that). None
	/// before v6, and encoding None writes `NONE`.
	pub next: Option<u32>,
}

/// One server-side filter record, field for field whatever its type.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Filter {
	pub kind: u8,
	/// `flags`, or `space` on a color filter.
	pub flags: u16,
	/// Which of the fields below the filter set, as BYOND marks them.
	pub fields: u32,
	pub values: [f32; 7],
	/// RGBA bytes in order.
	pub color: u32,
	pub icon: u32,
	pub render_source: Vec<u8>,
	pub name: u32,
	/// A `color` given as a matrix, or as a color that BYOND turned into one.
	pub color_matrix: Option<[f32; 20]>,
	pub transform: Option<[f32; 6]>,
	pub blend_mode: u8,
}

impl Filter {
	/// The icon it masks or draws with. Only alpha, displace and layer read
	/// one, and a filter with no icon holds 0, which is also the first
	/// resource's id, so an icon only counts on those three when no
	/// `render_source` is set.
	pub fn icon_used(&self) -> Option<u32> {
		const ALPHA: u8 = 7;
		const DISPLACE: u8 = 8;
		const LAYER: u8 = 13;
		let reads_icon = matches!(self.kind, ALPHA | DISPLACE | LAYER);
		(reads_icon && self.render_source.is_empty() && self.icon != NONE).then_some(self.icon)
	}
}

/// A thing on the map by BYOND's Value tag: 1 a turf, whose id is its map cell,
/// 2 an obj slot, 3 a mob slot. Other tags pass through as they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Ref {
	pub tag: u8,
	pub id: u32,
}

impl Ref {
	pub const TURF: u8 = 1;

	pub fn atom(kind: AtomKind, slot: u32) -> Self {
		Self {
			tag: kind as u8,
			id: slot,
		}
	}

	/// The obj or mob this names, or None for a turf or anything else.
	pub fn atom_kind(self) -> Option<AtomKind> {
		// not through the io::Result helper: that formats an error String for
		// every turf, and this runs once per listed image per tick
		match self.tag {
			2 => Some(AtomKind::Obj),
			3 => Some(AtomKind::Mob),
			_ => None,
		}
	}
}

/// One `flick()` the server sent to every client.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Flick {
	pub target: Ref,
	/// Empty when the flick named only an icon.
	pub icon_state: Vec<u8>,
	/// The icon the state plays from, or `NONE`.
	pub icon: u32,
}

/// One node of a target's `animate()` chain, as BYOND keeps it
/// (`reference/structs/animation_node.md`). Times are deciseconds; `start` is
/// world time.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AnimationStep {
	/// Appearance ids before and after the step, `NONE` on a slice node.
	pub from: u32,
	pub to: u32,
	pub time: f32,
	/// The DM `loop` on a sequence's first step, -1 for forever; 1 after it.
	pub loop_count: i32,
	pub start: f32,
	/// `ANIMATION_SLICE`'s own start, on its node only.
	pub slice_delay: f32,
	/// The node's flags as BYOND stores them, bookkeeping bits included, except
	/// `0x8000_0000`, which the recorder clears.
	pub flags: u32,
	/// Set on a sequence's first step, 0 after it.
	pub sequence_id: u16,
	pub easing: u8,
}

impl AnimationStep {
	/// The appearances the step holds a reference on.
	pub fn appearances(&self) -> impl Iterator<Item = u32> {
		[self.from, self.to].into_iter().filter(|&id| id != NONE)
	}
}

/// Where a connected player looks from and what their mob can see, filed under
/// that mob's slot.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct View {
	pub mob: u32,
	pub ckey: Vec<u8>,
	/// `client.eye`: a turf, an obj or mob, or tag 0 for null.
	pub eye: Ref,
	/// Where the view is centered: the eye, or the turf or atom it stands on.
	pub virtual_eye: Ref,
	/// The view's width and height in tiles.
	pub view: [u16; 2],
	/// `client.pixel_x`, `pixel_y`, `pixel_w`, `pixel_z`.
	pub pixel: [i16; 4],
	pub perspective: u8,
	pub sight: u16,
	pub see_invisible: u8,
	pub see_in_dark: u8,
	pub see_infrared: bool,
}

/// An `/image` some client lists in `client.images` or some `vis_contents`
/// list names.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Image {
	pub id: u32,
	pub appearance: u32,
	/// What it is attached to: a turf, obj or mob, tag 4 an area, or tag 0.
	pub loc: Ref,
	pub vis: Vec<Ref>,
}

/// What an `ImagesEdit` does to a client's images list: every id in `removed`
/// leaves, then each (position, id) in `inserted` goes in at that position of
/// the finished list. Returns false when that does not fit the list, which
/// leaves it half edited. The recorder and the reader both use this, so what
/// an edit means cannot differ between them.
pub fn apply_images_edit(list: &mut Vec<u32>, removed: &[u32], inserted: &[(u32, u32)]) -> bool {
	let gone: FastSet<u32> = removed.iter().copied().collect();
	let before = list.len();
	list.retain(|id| !gone.contains(id));
	if before - list.len() != removed.len() {
		return false;
	}
	for &(position, id) in inserted {
		if position as usize > list.len() {
			return false;
		}
		list.insert(position as usize, id);
	}
	true
}

/// One `to_chat` message and the ckeys it reached.
#[derive(Clone, Debug, PartialEq)]
pub struct Chat {
	/// Belongs in the feed everyone can read, not only the recipients' own.
	pub global: bool,
	pub recipients: Vec<Vec<u8>>,
	pub message_type: Vec<u8>,
	pub text: Vec<u8>,
	pub html: Vec<u8>,
	/// The `<img>`s in `html` the recorder could put a picture to. Any other
	/// img showed nothing a recording holds.
	pub images: Vec<ChatImage>,
}

/// One `<img>` in a chat message, found by its src.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatImage {
	/// The src exactly as `html` has it.
	pub src: Vec<u8>,
	pub picture: ChatPicture,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ChatPicture {
	/// An icon resource (`\ref[icon]`, or an asset file the game named). `dir`
	/// 0 and `frame` 0 mean it did not ask for one; `frame` counts from 1.
	Icon {
		resource: u32,
		state: Vec<u8>,
		dir: u8,
		frame: u16,
	},
	/// An obj or mob's appearance as it was when the message went out.
	Appearance(u32),
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Appearance {
	pub name: u32,
	pub icon_state: u32,
	pub maptext: u32,
	pub screen_loc: u32,
	pub render_source: u32,
	pub render_target: u32,
	pub icon: u32,
	/// opacity, density, mouse_opacity, appearance_flags and the rest, as
	/// BYOND packs them.
	pub flags: u64,
	pub dir: u8,
	pub invisibility: i8,
	/// pixel_x, pixel_y, pixel_w, pixel_z
	pub pixel: [i16; 4],
	pub icon_w: i16,
	pub icon_z: i16,
	pub glide_size: f32,
	pub layer: f32,
	pub maptext_x: i16,
	pub maptext_y: i16,
	pub maptext_width: u16,
	pub maptext_height: u16,
	pub color: u32,
	pub blend_mode: u8,
	pub plane: i16,
	pub vis_flags: u16,
	pub transform: Option<[f32; 6]>,
	pub color_matrix: Option<[f32; 20]>,
	pub overlays: Vec<u32>,
	pub underlays: Vec<u32>,
	pub filters: Vec<Filter>,
}

impl Appearance {
	pub fn strings(&self) -> impl Iterator<Item = u32> + '_ {
		[
			self.name,
			self.icon_state,
			self.maptext,
			self.screen_loc,
			self.render_source,
			self.render_target,
		]
		.into_iter()
		.chain(self.filters.iter().map(|filter| filter.name))
		.filter(|&id| id != NONE)
	}
}

#[derive(Clone, Debug, PartialEq)]
pub enum Record {
	Tick {
		seq: u32,
		unix_ns: u64,
		/// `world.time` in deciseconds.
		world_time: f32,
	},
	MapSize {
		maxx: u16,
		maxy: u16,
		maxz: u16,
	},
	String {
		id: u32,
		bytes: Vec<u8>,
	},
	Appearance {
		id: u32,
		body: Box<Appearance>,
	},
	Release {
		kind: ReleaseKind,
		id: u32,
	},
	Atom(Atom),
	AtomGone {
		kind: AtomKind,
		slot: u32,
	},
	Turf {
		cell: u32,
		appearance: u32,
	},
	/// The area a map cell is in now, an index into the areas AreaAppearance
	/// names. `NONE` for no area.
	TurfArea {
		cell: u32,
		area: u32,
	},
	/// What an area looks like now. It draws on every cell in it. `NONE` when
	/// the area is gone.
	AreaAppearance {
		area: u32,
		appearance: u32,
	},
	Marker(Vec<u8>),
	Chat(Chat),
	Client {
		event: ClientEvent,
		ckey: Vec<u8>,
		/// A slot in the mob table, or `NO_MOB`.
		mob_slot: u32,
	},
	/// A recording made with a key writes this alias where it would write the
	/// ckey, in Client, View and Chat records. `sealed` opens to the real ckey
	/// with that key (`ckey_seal`). Always written before the alias is first
	/// used.
	Alias {
		alias: Vec<u8>,
		sealed: Vec<u8>,
	},
	Flick(Flick),
	/// The name game code gave the mob in this slot, for a viewer to show
	/// instead of the name its appearance carries. Empty means it has none
	/// any more. Written after the tick's AtomGone and Atom records, so the
	/// slot already holds the mob it names.
	MobName {
		mob_slot: u32,
		name: Vec<u8>,
	},
	/// A sound BYOND sent the client on that mob: the body of its type-109
	/// message, which starts with the sound file's resource id as a `u32`.
	/// The rest is as BYOND's client reads it (`replay-recorder/src/sound.rs`).
	Sound {
		mob_slot: u32,
		message: Vec<u8>,
	},
	/// An obj's or mob's `particles` now: `set` is the `/particles` datum's id,
	/// and `bytes` its settings exactly as BYOND sends them to a client (read
	/// with `particle_parts`). `NONE` with no bytes means it has none any more.
	/// Written when the atom's particles differ from the last one written.
	Particles {
		owner: Ref,
		set: u32,
		bytes: Vec<u8>,
	},
	/// The target's whole `animate()` chain, oldest step first. Empty means it
	/// has none.
	Animation {
		target: Ref,
		steps: Vec<AnimationStep>,
	},
	/// The holder's whole `vis_contents`, in list order. Empty means cleared.
	VisContents {
		holder: Ref,
		members: Vec<Ref>,
	},
	View(View),
	/// The whole `client.screen` of the client on that mob. Empty means
	/// cleared.
	Screen {
		mob: u32,
		members: Vec<Ref>,
	},
	/// The whole `client.images` of the client on that mob, as image ids.
	Images {
		mob: u32,
		images: Vec<u32>,
	},
	/// A change to the `client.images` of the client on that mob, written
	/// instead of the whole list when that is shorter. `apply_images_edit` says
	/// what it does to the list: `inserted` holds (position in the finished
	/// list, image id), lowest position first.
	ImagesEdit {
		mob: u32,
		removed: Vec<u32>,
		inserted: Vec<(u32, u32)>,
	},
	Image(Image),
	ImageGone {
		id: u32,
	},
	/// The mob's client left it: forget its View, Screen and Images.
	ViewGone {
		mob: u32,
	},
	/// A resource, compiled or made at run time, as BYOND stores it: a DDMI op
	/// list for type 12, a whole `.dmi` for type 3.
	Resource {
		id: u32,
		kind: u8,
		bytes: Vec<u8>,
	},
	/// A Resource whose bytes were moved into the header's icon pack: `len`
	/// bytes at `offset` there, which hash to `hash`.
	StoredResource {
		id: u32,
		kind: u8,
		hash: [u8; 32],
		offset: u64,
		len: u32,
	},
	TickEnd {
		cost_ns: u32,
	},
	End {
		reason: EndReason,
		off_thread_releases: u32,
	},
}

impl Header {
	pub fn encode(&self, out: &mut Vec<u8>) {
		let start = out.len();
		out.extend(MAGIC);
		let version = self.version;
		out.extend(version.to_le_bytes());
		let len_at = out.len();
		out.extend(0u32.to_le_bytes());
		out.extend(self.byond_version.to_le_bytes());
		out.extend(self.byond_build.to_le_bytes());
		out.push(self.platform as u8);
		out.extend(self.start_unix_ns.to_le_bytes());
		put_bytes16(out, self.recorder_version.as_bytes());
		put_bytes16(out, self.recorder_commit.as_bytes());
		put_bytes16(out, self.recorder_build_id.as_bytes());
		out.extend(self.compiled_resources.to_le_bytes());
		put_bytes16(out, self.codebase.as_bytes());
		if version >= 4 {
			match self.map_format {
				Some(format) => {
					out.push(1);
					out.extend(format.to_le_bytes());
				}
				None => out.push(0),
			}
			match self.icon_size {
				Some([width, height]) => {
					out.push(1);
					out.extend(width.to_le_bytes());
					out.extend(height.to_le_bytes());
				}
				None => out.push(0),
			}
		}
		if version >= 5 {
			put_bytes16(out, self.icon_pack.as_bytes());
		}
		let len = (out.len() - start) as u32;
		out[len_at..len_at + 4].copy_from_slice(&len.to_le_bytes());
	}

	/// Returns the header and how many bytes it took.
	pub fn decode(bytes: &[u8]) -> io::Result<(Self, usize)> {
		let mut input = Input(bytes);
		if input.array::<8>()? != MAGIC {
			return Err(invalid("not a replay file"));
		}
		let version = input.u32()?;
		if !(1..=VERSION).contains(&version) {
			return Err(invalid(format!(
				"replay format v{version}, this reads v1 to v{VERSION}"
			)));
		}
		let len = input.u32()? as usize;
		let header = Self {
			version,
			byond_version: input.u32()?,
			byond_build: input.u32()?,
			platform: match input.u8()? {
				0 => Platform::Windows,
				1 => Platform::Linux,
				other => return Err(invalid(format!("platform {other}"))),
			},
			start_unix_ns: input.u64()?,
			recorder_version: String::from_utf8_lossy(input.bytes16()?).into_owned(),
			recorder_commit: String::from_utf8_lossy(input.bytes16()?).into_owned(),
			recorder_build_id: String::from_utf8_lossy(input.bytes16()?).into_owned(),
			compiled_resources: input.u32()?,
			codebase: String::from_utf8_lossy(input.bytes16()?).into_owned(),
			// v1 to v3 had neither
			map_format: if version >= 4 && input.u8()? != 0 {
				Some(input.u16()?)
			} else {
				None
			},
			icon_size: if version >= 4 && input.u8()? != 0 {
				Some([input.u16()?, input.u16()?])
			} else {
				None
			},
			icon_pack: if version >= 5 {
				String::from_utf8_lossy(input.bytes16()?).into_owned()
			} else {
				String::new()
			},
		};
		if len > bytes.len() {
			return Err(invalid("header longer than the file"));
		}
		Ok((header, len))
	}
}

impl Record {
	pub fn encode(&self, out: &mut Vec<u8>) {
		match self {
			Self::Tick {
				seq,
				unix_ns,
				world_time,
			} => {
				out.push(TAG_TICK);
				out.extend(seq.to_le_bytes());
				out.extend(unix_ns.to_le_bytes());
				out.extend(world_time.to_le_bytes());
			}
			Self::MapSize { maxx, maxy, maxz } => {
				out.push(TAG_MAP_SIZE);
				out.extend(maxx.to_le_bytes());
				out.extend(maxy.to_le_bytes());
				out.extend(maxz.to_le_bytes());
			}
			Self::String { id, bytes } => Self::encode_string(*id, bytes, out),
			Self::Appearance { id, body } => Self::encode_appearance(*id, body, out),
			Self::Release { kind, id } => {
				out.push(TAG_RELEASE);
				out.push(*kind as u8);
				out.extend(id.to_le_bytes());
			}
			Self::Atom(atom) => {
				out.push(TAG_ATOM);
				atom.encode(out);
			}
			Self::AtomGone { kind, slot } => {
				out.push(TAG_ATOM_GONE);
				out.push(*kind as u8);
				out.extend(slot.to_le_bytes());
			}
			Self::Turf { cell, appearance } => {
				out.push(TAG_TURF);
				out.extend(cell.to_le_bytes());
				out.extend(appearance.to_le_bytes());
			}
			Self::TurfArea { cell, area } => {
				out.push(TAG_TURF_AREA);
				out.extend(cell.to_le_bytes());
				out.extend(area.to_le_bytes());
			}
			Self::AreaAppearance { area, appearance } => {
				out.push(TAG_AREA_APPEARANCE);
				out.extend(area.to_le_bytes());
				out.extend(appearance.to_le_bytes());
			}
			Self::Marker(text) => Self::encode_marker(text, out),
			Self::Chat(chat) => Self::encode_chat(
				chat.global,
				chat.recipients.iter().map(Vec::as_slice),
				&chat.message_type,
				&chat.text,
				&chat.html,
				&chat.images,
				out,
			),
			Self::Client {
				event,
				ckey,
				mob_slot,
			} => Self::encode_client(*event, ckey, *mob_slot, out),
			Self::Alias { alias, sealed } => {
				out.push(TAG_ALIAS);
				put_bytes16(out, alias);
				put_bytes16(out, sealed);
			}
			Self::Flick(flick) => {
				out.push(TAG_FLICK);
				flick.target.encode(out);
				put_bytes16(out, &flick.icon_state);
				out.extend(flick.icon.to_le_bytes());
			}
			Self::MobName { mob_slot, name } => {
				out.push(TAG_MOB_NAME);
				out.extend(mob_slot.to_le_bytes());
				put_bytes16(out, name);
			}
			Self::Sound { mob_slot, message } => {
				out.push(TAG_SOUND);
				out.extend(mob_slot.to_le_bytes());
				put_bytes32(out, message);
			}
			Self::Particles { owner, set, bytes } => {
				Self::encode_particles(*owner, *set, bytes, out)
			}
			Self::Animation { target, steps } => Self::encode_animation(*target, steps, out),
			Self::VisContents { holder, members } => {
				Self::encode_vis_contents(*holder, members, out)
			}
			Self::View(view) => {
				out.push(TAG_VIEW);
				out.extend(view.mob.to_le_bytes());
				put_bytes16(out, &view.ckey);
				view.eye.encode(out);
				view.virtual_eye.encode(out);
				view.view.iter().for_each(|v| out.extend(v.to_le_bytes()));
				view.pixel.iter().for_each(|v| out.extend(v.to_le_bytes()));
				out.push(view.perspective);
				out.extend(view.sight.to_le_bytes());
				out.push(view.see_invisible);
				out.push(view.see_in_dark);
				out.push(u8::from(view.see_infrared));
			}
			Self::Screen { mob, members } => Self::encode_screen(*mob, members, out),
			Self::Images { mob, images } => Self::encode_images(*mob, images, out),
			Self::ImagesEdit {
				mob,
				removed,
				inserted,
			} => Self::encode_images_edit(*mob, removed, inserted, out),
			Self::Image(image) => image.encode(out),
			Self::ImageGone { id } => {
				out.push(TAG_IMAGE_GONE);
				out.extend(id.to_le_bytes());
			}
			Self::ViewGone { mob } => {
				out.push(TAG_VIEW_GONE);
				out.extend(mob.to_le_bytes());
			}
			Self::Resource { id, kind, bytes } => {
				out.push(TAG_RESOURCE);
				out.extend(id.to_le_bytes());
				out.push(*kind);
				put_bytes32(out, bytes);
			}
			Self::StoredResource {
				id,
				kind,
				hash,
				offset,
				len,
			} => {
				out.push(TAG_STORED_RESOURCE);
				out.extend(id.to_le_bytes());
				out.push(*kind);
				out.extend(hash);
				out.extend(offset.to_le_bytes());
				out.extend(len.to_le_bytes());
			}
			Self::TickEnd { cost_ns } => {
				out.push(TAG_TICK_END);
				out.extend(cost_ns.to_le_bytes());
			}
			Self::End {
				reason,
				off_thread_releases,
			} => {
				out.push(TAG_END);
				out.push(*reason as u8);
				out.extend(off_thread_releases.to_le_bytes());
			}
		}
	}

	// The list records, encodable from a borrowed list: the recorder keeps the
	// list it compared against and would otherwise clone it only to encode it.

	pub fn encode_animation(target: Ref, steps: &[AnimationStep], out: &mut Vec<u8>) {
		out.push(TAG_ANIMATION);
		target.encode(out);
		out.extend((steps.len() as u16).to_le_bytes());
		for step in steps {
			out.extend(step.from.to_le_bytes());
			out.extend(step.to.to_le_bytes());
			out.extend(step.time.to_le_bytes());
			out.extend(step.loop_count.to_le_bytes());
			out.extend(step.start.to_le_bytes());
			out.extend(step.slice_delay.to_le_bytes());
			out.extend(step.flags.to_le_bytes());
			out.extend(step.sequence_id.to_le_bytes());
			out.push(step.easing);
		}
	}

	pub fn encode_vis_contents(holder: Ref, members: &[Ref], out: &mut Vec<u8>) {
		out.push(TAG_VIS_CONTENTS);
		holder.encode(out);
		out.extend((members.len() as u16).to_le_bytes());
		members.iter().for_each(|member| member.encode(out));
	}

	pub fn encode_screen(mob: u32, members: &[Ref], out: &mut Vec<u8>) {
		out.push(TAG_SCREEN);
		out.extend(mob.to_le_bytes());
		out.extend((members.len() as u32).to_le_bytes());
		members.iter().for_each(|member| member.encode(out));
	}

	pub fn encode_string(id: u32, bytes: &[u8], out: &mut Vec<u8>) {
		out.push(TAG_STRING);
		out.extend(id.to_le_bytes());
		out.extend((bytes.len() as u32).to_le_bytes());
		out.extend(bytes);
	}

	pub fn encode_appearance(id: u32, body: &Appearance, out: &mut Vec<u8>) {
		out.push(TAG_APPEARANCE);
		out.extend(id.to_le_bytes());
		body.encode(out);
	}

	pub fn encode_marker(text: &[u8], out: &mut Vec<u8>) {
		out.push(TAG_MARKER);
		put_bytes16(out, text);
	}

	pub fn encode_chat<'a>(
		global: bool,
		recipients: impl ExactSizeIterator<Item = &'a [u8]>,
		message_type: &[u8],
		text: &[u8],
		html: &[u8],
		images: &[ChatImage],
		out: &mut Vec<u8>,
	) {
		out.push(TAG_CHAT);
		out.push(u8::from(global));
		out.extend((recipients.len() as u16).to_le_bytes());
		for ckey in recipients {
			put_bytes16(out, ckey);
		}
		put_bytes16(out, message_type);
		put_bytes32(out, text);
		put_bytes32(out, html);
		out.extend((images.len() as u16).to_le_bytes());
		for image in images {
			put_bytes16(out, &image.src);
			match &image.picture {
				ChatPicture::Icon {
					resource,
					state,
					dir,
					frame,
				} => {
					out.push(0);
					out.extend(resource.to_le_bytes());
					put_bytes16(out, state);
					out.push(*dir);
					out.extend(frame.to_le_bytes());
				}
				ChatPicture::Appearance(id) => {
					out.push(1);
					out.extend(id.to_le_bytes());
				}
			}
		}
	}

	pub fn encode_client(event: ClientEvent, ckey: &[u8], mob_slot: u32, out: &mut Vec<u8>) {
		out.push(TAG_CLIENT);
		out.push(event as u8);
		put_bytes16(out, ckey);
		out.extend(mob_slot.to_le_bytes());
	}

	pub fn encode_particles(owner: Ref, set: u32, bytes: &[u8], out: &mut Vec<u8>) {
		out.push(TAG_PARTICLES);
		owner.encode(out);
		out.extend(set.to_le_bytes());
		put_bytes32(out, bytes);
	}

	pub fn encode_images(mob: u32, images: &[u32], out: &mut Vec<u8>) {
		out.push(TAG_IMAGES);
		out.extend(mob.to_le_bytes());
		out.extend((images.len() as u32).to_le_bytes());
		images.iter().for_each(|id| out.extend(id.to_le_bytes()));
	}

	pub fn encode_images_edit(
		mob: u32,
		removed: &[u32],
		inserted: &[(u32, u32)],
		out: &mut Vec<u8>,
	) {
		out.push(TAG_IMAGES_EDIT);
		out.extend(mob.to_le_bytes());
		out.extend((removed.len() as u32).to_le_bytes());
		removed.iter().for_each(|id| out.extend(id.to_le_bytes()));
		out.extend((inserted.len() as u32).to_le_bytes());
		for (position, id) in inserted {
			out.extend(position.to_le_bytes());
			out.extend(id.to_le_bytes());
		}
	}

	/// Every record in one chunk's decompressed bytes, written in format
	/// `version`.
	pub fn decode_all(mut bytes: &[u8], version: u32) -> io::Result<Vec<Self>> {
		let mut records = Vec::new();
		while !bytes.is_empty() {
			let mut input = Input(bytes);
			records.push(Self::decode(&mut input, version)?);
			bytes = input.0;
		}
		Ok(records)
	}

	/// The first record in `bytes` and how many bytes it took, so a caller can
	/// copy records it leaves alone byte for byte.
	pub fn decode_one(bytes: &[u8], version: u32) -> io::Result<(Self, usize)> {
		let mut input = Input(bytes);
		let record = Self::decode(&mut input, version)?;
		Ok((record, bytes.len() - input.0.len()))
	}

	fn decode(input: &mut Input, version: u32) -> io::Result<Self> {
		let tag = input.u8()?;
		Self::decode_body(tag, input, version)
	}

	/// The record a `tag` names, from the bytes after the tag.
	fn decode_body(tag: u8, input: &mut Input, version: u32) -> io::Result<Self> {
		Ok(match tag {
			TAG_TICK => Self::Tick {
				seq: input.u32()?,
				unix_ns: input.u64()?,
				world_time: input.f32()?,
			},
			TAG_MAP_SIZE => Self::MapSize {
				maxx: input.u16()?,
				maxy: input.u16()?,
				maxz: input.u16()?,
			},
			TAG_STRING => {
				let id = input.u32()?;
				let len = input.u32()? as usize;
				Self::String {
					id,
					bytes: input.take(len)?.to_vec(),
				}
			}
			TAG_APPEARANCE => Self::Appearance {
				id: input.u32()?,
				body: Box::new(Appearance::decode(input)?),
			},
			TAG_RELEASE => Self::Release {
				kind: match input.u8()? {
					0 => ReleaseKind::Appearance,
					1 => ReleaseKind::String,
					other => return Err(invalid(format!("release kind {other}"))),
				},
				id: input.u32()?,
			},
			TAG_ATOM => Self::Atom(Atom::decode(input, version)?),
			TAG_ATOM_GONE => Self::AtomGone {
				kind: atom_kind(input.u8()?)?,
				slot: input.u32()?,
			},
			TAG_TURF => Self::Turf {
				cell: input.u32()?,
				appearance: input.u32()?,
			},
			TAG_TURF_AREA => Self::TurfArea {
				cell: input.u32()?,
				area: input.u32()?,
			},
			TAG_AREA_APPEARANCE => Self::AreaAppearance {
				area: input.u32()?,
				appearance: input.u32()?,
			},
			TAG_MARKER => Self::Marker(input.bytes16()?.to_vec()),
			TAG_CHAT => {
				let global = input.u8()? != 0;
				let count = input.u16()?;
				let mut recipients = Vec::with_capacity(count as usize);
				for _ in 0..count {
					recipients.push(input.bytes16()?.to_vec());
				}
				let message_type = input.bytes16()?.to_vec();
				let text = input.bytes32()?.to_vec();
				let html = input.bytes32()?.to_vec();
				// v1 had no picture list
				let count = if version >= 2 { input.u16()? } else { 0 };
				let mut images = Vec::with_capacity(count as usize);
				for _ in 0..count {
					let src = input.bytes16()?.to_vec();
					let picture = match input.u8()? {
						0 => ChatPicture::Icon {
							resource: input.u32()?,
							state: input.bytes16()?.to_vec(),
							dir: input.u8()?,
							frame: input.u16()?,
						},
						1 => ChatPicture::Appearance(input.u32()?),
						other => return Err(invalid(format!("chat picture kind {other}"))),
					};
					images.push(ChatImage { src, picture });
				}
				Self::Chat(Chat {
					global,
					recipients,
					message_type,
					text,
					html,
					images,
				})
			}
			TAG_CLIENT => Self::Client {
				event: match input.u8()? {
					0 => ClientEvent::Login,
					1 => ClientEvent::Logout,
					2 => ClientEvent::Mob,
					other => return Err(invalid(format!("client event {other}"))),
				},
				ckey: input.bytes16()?.to_vec(),
				mob_slot: input.u32()?,
			},
			TAG_ALIAS => Self::Alias {
				alias: input.bytes16()?.to_vec(),
				sealed: input.bytes16()?.to_vec(),
			},
			TAG_FLICK => Self::Flick(Flick {
				target: Ref::decode(input)?,
				icon_state: input.bytes16()?.to_vec(),
				icon: input.u32()?,
			}),
			TAG_MOB_NAME => Self::MobName {
				mob_slot: input.u32()?,
				name: input.bytes16()?.to_vec(),
			},
			TAG_SOUND => Self::Sound {
				mob_slot: input.u32()?,
				message: input.bytes32()?.to_vec(),
			},
			TAG_PARTICLES => Self::Particles {
				owner: Ref::decode(input)?,
				set: input.u32()?,
				bytes: input.bytes32()?.to_vec(),
			},
			TAG_ANIMATION => {
				let target = Ref::decode(input)?;
				let count = input.u16()?;
				let mut steps = Vec::with_capacity(count as usize);
				for _ in 0..count {
					steps.push(AnimationStep {
						from: input.u32()?,
						to: input.u32()?,
						time: input.f32()?,
						loop_count: input.u32()? as i32,
						start: input.f32()?,
						slice_delay: input.f32()?,
						flags: input.u32()?,
						sequence_id: input.u16()?,
						easing: input.u8()?,
					});
				}
				Self::Animation { target, steps }
			}
			TAG_VIS_CONTENTS => {
				let holder = Ref::decode(input)?;
				let count = input.u16()?;
				let mut members = Vec::with_capacity(count as usize);
				for _ in 0..count {
					members.push(Ref::decode(input)?);
				}
				Self::VisContents { holder, members }
			}
			TAG_VIEW => Self::View(View {
				mob: input.u32()?,
				ckey: input.bytes16()?.to_vec(),
				eye: Ref::decode(input)?,
				virtual_eye: Ref::decode(input)?,
				view: [input.u16()?, input.u16()?],
				pixel: [input.i16()?, input.i16()?, input.i16()?, input.i16()?],
				perspective: input.u8()?,
				sight: input.u16()?,
				see_invisible: input.u8()?,
				see_in_dark: input.u8()?,
				see_infrared: input.u8()? != 0,
			}),
			TAG_SCREEN => {
				let mob = input.u32()?;
				let count = input.u32()?;
				let mut members = Vec::with_capacity(count.min(4096) as usize);
				for _ in 0..count {
					members.push(Ref::decode(input)?);
				}
				Self::Screen { mob, members }
			}
			TAG_IMAGES => {
				let mob = input.u32()?;
				let count = input.u32()?;
				let mut images = Vec::with_capacity(count.min(4096) as usize);
				for _ in 0..count {
					images.push(input.u32()?);
				}
				Self::Images { mob, images }
			}
			TAG_IMAGES_EDIT => {
				let mob = input.u32()?;
				let count = input.u32()?;
				let mut removed = Vec::with_capacity(count.min(4096) as usize);
				for _ in 0..count {
					removed.push(input.u32()?);
				}
				let count = input.u32()?;
				let mut inserted = Vec::with_capacity(count.min(4096) as usize);
				for _ in 0..count {
					inserted.push((input.u32()?, input.u32()?));
				}
				Self::ImagesEdit {
					mob,
					removed,
					inserted,
				}
			}
			TAG_IMAGE => {
				let (id, appearance, loc) = (input.u32()?, input.u32()?, Ref::decode(input)?);
				let count = input.u16()?;
				let mut vis = Vec::with_capacity(count as usize);
				for _ in 0..count {
					vis.push(Ref::decode(input)?);
				}
				Self::Image(Image {
					id,
					appearance,
					loc,
					vis,
				})
			}
			TAG_IMAGE_GONE => Self::ImageGone { id: input.u32()? },
			TAG_VIEW_GONE => Self::ViewGone { mob: input.u32()? },
			TAG_RESOURCE => Self::Resource {
				id: input.u32()?,
				kind: input.u8()?,
				bytes: input.bytes32()?.to_vec(),
			},
			TAG_STORED_RESOURCE => Self::StoredResource {
				id: input.u32()?,
				kind: input.u8()?,
				hash: input.array()?,
				offset: input.u64()?,
				len: input.u32()?,
			},
			TAG_TICK_END => Self::TickEnd {
				cost_ns: input.u32()?,
			},
			TAG_END => Self::End {
				reason: match input.u8()? {
					0 => EndReason::Stopped,
					1 => EndReason::WriterBehind,
					2 => EndReason::RecorderError,
					other => return Err(invalid(format!("end reason {other}"))),
				},
				off_thread_releases: input.u32()?,
			},
			other => return Err(invalid(format!("record tag {other}"))),
		})
	}
}

impl Ref {
	fn encode(self, out: &mut Vec<u8>) {
		out.push(self.tag);
		out.extend(self.id.to_le_bytes());
	}

	fn decode(input: &mut Input) -> io::Result<Self> {
		Ok(Self {
			tag: input.u8()?,
			id: input.u32()?,
		})
	}
}

impl Image {
	/// The whole Image record, tag included.
	pub fn encode(&self, out: &mut Vec<u8>) {
		out.push(TAG_IMAGE);
		out.extend(self.id.to_le_bytes());
		out.extend(self.appearance.to_le_bytes());
		self.loc.encode(out);
		out.extend((self.vis.len() as u16).to_le_bytes());
		self.vis.iter().for_each(|member| member.encode(out));
	}
}

impl Atom {
	fn encode(&self, out: &mut Vec<u8>) {
		out.push(self.kind as u8);
		out.extend(self.slot.to_le_bytes());
		out.push(self.loc_tag);
		out.extend(self.loc_data.to_le_bytes());
		out.extend(self.appearance.to_le_bytes());
		out.push(self.dir);
		self.pixel.iter().for_each(|v| out.extend(v.to_le_bytes()));
		self.step.iter().for_each(|v| out.extend(v.to_le_bytes()));
		self.bounds
			.unwrap_or_default()
			.iter()
			.for_each(|v| out.extend(v.to_le_bytes()));
		out.extend(self.appearance_time.to_le_bytes());
		out.extend(self.next.unwrap_or(NONE).to_le_bytes());
	}

	fn decode(input: &mut Input, version: u32) -> io::Result<Self> {
		let mut atom = Self {
			kind: atom_kind(input.u8()?)?,
			slot: input.u32()?,
			loc_tag: input.u8()?,
			loc_data: input.u32()?,
			appearance: input.u32()?,
			dir: input.u8()?,
			pixel: [input.i16()?, input.i16()?, input.i16()?, input.i16()?],
			step: [input.f32()?, input.f32()?],
			// v1 to v3 did not record it
			bounds: if version >= 4 {
				Some([input.i16()?, input.i16()?, input.i16()?, input.i16()?])
			} else {
				None
			},
			appearance_time: input.f32()?,
			next: None,
		};
		// up to v7, BYOND's own change counter, which nothing read
		if version < 8 {
			input.u16()?;
		}
		if version >= 6 {
			atom.next = Some(input.u32()?);
		}
		Ok(atom)
	}
}

impl Appearance {
	fn encode(&self, out: &mut Vec<u8>) {
		for id in [
			self.name,
			self.icon_state,
			self.maptext,
			self.screen_loc,
			self.render_source,
			self.render_target,
			self.icon,
		] {
			out.extend(id.to_le_bytes());
		}
		out.extend(self.flags.to_le_bytes());
		out.push(self.dir);
		out.push(self.invisibility as u8);
		for v in self.pixel.iter().chain([&self.icon_w, &self.icon_z]) {
			out.extend(v.to_le_bytes());
		}
		out.extend(self.glide_size.to_le_bytes());
		out.extend(self.layer.to_le_bytes());
		out.extend(self.maptext_x.to_le_bytes());
		out.extend(self.maptext_y.to_le_bytes());
		out.extend(self.maptext_width.to_le_bytes());
		out.extend(self.maptext_height.to_le_bytes());
		out.extend(self.color.to_le_bytes());
		out.push(self.blend_mode);
		out.extend(self.plane.to_le_bytes());
		out.extend(self.vis_flags.to_le_bytes());
		put_floats(out, self.transform.as_ref().map(|t| &t[..]));
		put_floats(out, self.color_matrix.as_ref().map(|m| &m[..]));
		for list in [&self.overlays, &self.underlays] {
			out.extend((list.len() as u16).to_le_bytes());
			list.iter().for_each(|id| out.extend(id.to_le_bytes()));
		}
		Filter::encode_list(&self.filters, out);
	}

	fn decode(input: &mut Input) -> io::Result<Self> {
		let mut appearance = Self {
			name: input.u32()?,
			icon_state: input.u32()?,
			maptext: input.u32()?,
			screen_loc: input.u32()?,
			render_source: input.u32()?,
			render_target: input.u32()?,
			icon: input.u32()?,
			flags: input.u64()?,
			dir: input.u8()?,
			invisibility: input.u8()? as i8,
			pixel: [input.i16()?, input.i16()?, input.i16()?, input.i16()?],
			icon_w: input.i16()?,
			icon_z: input.i16()?,
			glide_size: input.f32()?,
			layer: input.f32()?,
			maptext_x: input.i16()?,
			maptext_y: input.i16()?,
			maptext_width: input.u16()?,
			maptext_height: input.u16()?,
			color: input.u32()?,
			blend_mode: input.u8()?,
			plane: input.i16()?,
			vis_flags: input.u16()?,
			transform: input.floats()?,
			color_matrix: input.floats()?,
			overlays: Vec::new(),
			underlays: Vec::new(),
			filters: Vec::new(),
		};
		for list in [&mut appearance.overlays, &mut appearance.underlays] {
			let count = input.u16()?;
			for _ in 0..count {
				list.push(input.u32()?);
			}
		}
		appearance.filters = Filter::decode_list(input)?;
		Ok(appearance)
	}
}

impl Filter {
	/// A count byte, then each filter.
	fn encode_list(filters: &[Self], out: &mut Vec<u8>) {
		out.push(filters.len() as u8);
		for filter in filters {
			out.push(filter.kind);
			out.extend(filter.flags.to_le_bytes());
			out.extend(filter.fields.to_le_bytes());
			filter
				.values
				.iter()
				.for_each(|v| out.extend(v.to_le_bytes()));
			out.extend(filter.color.to_le_bytes());
			out.extend(filter.icon.to_le_bytes());
			put_bytes16(out, &filter.render_source);
			out.extend(filter.name.to_le_bytes());
			put_floats(out, filter.color_matrix.as_ref().map(|m| &m[..]));
			put_floats(out, filter.transform.as_ref().map(|t| &t[..]));
			out.push(filter.blend_mode);
		}
	}

	fn decode_list(input: &mut Input) -> io::Result<Vec<Self>> {
		let count = input.u8()?;
		let mut filters = Vec::with_capacity(count.into());
		for _ in 0..count {
			let (kind, flags, fields) = (input.u8()?, input.u16()?, input.u32()?);
			let mut values = [0.0; 7];
			for value in &mut values {
				*value = input.f32()?;
			}
			filters.push(Self {
				kind,
				flags,
				fields,
				values,
				color: input.u32()?,
				icon: input.u32()?,
				render_source: input.bytes16()?.to_vec(),
				name: input.u32()?,
				color_matrix: input.floats()?,
				transform: input.floats()?,
				blend_mode: input.u8()?,
			});
		}
		Ok(filters)
	}
}

fn atom_kind(tag: u8) -> io::Result<AtomKind> {
	Ref { tag, id: 0 }
		.atom_kind()
		.ok_or_else(|| invalid(format!("atom kind {tag}")))
}

fn put_bytes16(out: &mut Vec<u8>, bytes: &[u8]) {
	let len = bytes.len().min(u16::MAX as usize);
	out.extend((len as u16).to_le_bytes());
	out.extend(&bytes[..len]);
}

fn put_bytes32(out: &mut Vec<u8>, bytes: &[u8]) {
	out.extend((bytes.len() as u32).to_le_bytes());
	out.extend(bytes);
}

/// Gives back the memory of a buffer that once held something big: the first
/// tick can be tens of MiB, and the recorder is a 32-bit process.
fn shrink_big<T>(buffer: &mut Vec<T>) {
	if buffer.capacity() * size_of::<T>() > 1 << 20 {
		*buffer = Vec::new();
	}
}

/// LEB128: seven bits a byte, low first, top bit set on all but the last.
fn put_var(out: &mut Vec<u8>, mut value: u64) {
	while value >= 0x80 {
		out.push(value as u8 | 0x80);
		value >>= 7;
	}
	out.push(value as u8);
}

/// Zigzag, so a small negative number stays short.
fn put_zig(out: &mut Vec<u8>, value: i64) {
	put_var(out, ((value << 1) ^ (value >> 63)) as u64);
}

/// An id that may be `NONE`: 0 for `NONE`, the id plus one otherwise.
fn put_opt(out: &mut Vec<u8>, id: u32) {
	put_var(out, if id == NONE { 0 } else { u64::from(id) + 1 });
}

/// A presence byte, then the floats when present.
fn put_floats(out: &mut Vec<u8>, floats: Option<&[f32]>) {
	out.push(u8::from(floats.is_some()));
	floats
		.into_iter()
		.flatten()
		.for_each(|v| out.extend(v.to_le_bytes()));
}

fn invalid(message: impl Into<String>) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, message.into())
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
	fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
		if len > self.0.len() {
			return Err(invalid("record cut short"));
		}
		let (taken, rest) = self.0.split_at(len);
		self.0 = rest;
		Ok(taken)
	}

	fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
		Ok(self.take(N)?.try_into().unwrap())
	}

	fn u8(&mut self) -> io::Result<u8> {
		Ok(self.array::<1>()?[0])
	}

	fn u16(&mut self) -> io::Result<u16> {
		self.array().map(u16::from_le_bytes)
	}

	fn i16(&mut self) -> io::Result<i16> {
		self.array().map(i16::from_le_bytes)
	}

	fn u32(&mut self) -> io::Result<u32> {
		self.array().map(u32::from_le_bytes)
	}

	fn u64(&mut self) -> io::Result<u64> {
		self.array().map(u64::from_le_bytes)
	}

	fn f32(&mut self) -> io::Result<f32> {
		self.array().map(f32::from_le_bytes)
	}

	fn var(&mut self) -> io::Result<u64> {
		let mut value = 0;
		for shift in (0..64).step_by(7) {
			let byte = self.u8()?;
			value |= u64::from(byte & 0x7F) << shift;
			if byte < 0x80 {
				return Ok(value);
			}
		}
		Err(invalid("varint longer than 64 bits"))
	}

	/// A varint that has to fit a u32.
	fn var32(&mut self) -> io::Result<u32> {
		u32::try_from(self.var()?).map_err(|_| invalid("varint past u32"))
	}

	fn zig(&mut self) -> io::Result<i64> {
		let value = self.var()?;
		Ok((value >> 1) as i64 ^ -((value & 1) as i64))
	}

	fn opt(&mut self) -> io::Result<u32> {
		match self.var()? {
			0 => Ok(NONE),
			id => u32::try_from(id - 1).map_err(|_| invalid("id past u32")),
		}
	}

	fn bytes16(&mut self) -> io::Result<&'a [u8]> {
		let len = self.u16()? as usize;
		self.take(len)
	}

	fn bytes32(&mut self) -> io::Result<&'a [u8]> {
		let len = self.u32()? as usize;
		self.take(len)
	}

	fn floats<const N: usize>(&mut self) -> io::Result<Option<[f32; N]>> {
		if self.u8()? == 0 {
			return Ok(None);
		}
		let mut floats = [0.0; N];
		for float in &mut floats {
			*float = self.f32()?;
		}
		Ok(Some(floats))
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn maptext_icons_are_the_resources_under_the_icon_tag() {
		let text = b"a <IMG CLASS=icon SRC=[0xc000427] ICONSTATE='radio'> b <img src='0xc001648'> \
			<IMG SRC=[0x3000010]> <IMG SRC=[0xc00]>";
		assert_eq!(maptext_icons(text).collect::<Vec<_>>(), [0x427, 0x1648]);
	}

	pub(crate) fn sample_appearance() -> Appearance {
		Appearance {
			name: 10,
			icon_state: 11,
			maptext: NONE,
			screen_loc: NONE,
			render_source: 12,
			render_target: NONE,
			icon: 3,
			flags: 0x8000_0000_0204,
			dir: 4,
			invisibility: -1,
			pixel: [1, -2, 3, -4],
			icon_w: 5,
			icon_z: -6,
			glide_size: 2.5,
			layer: 3.0,
			maptext_x: 7,
			maptext_y: 8,
			maptext_width: 64,
			maptext_height: 32,
			color: 0xFF00_00FF,
			blend_mode: 2,
			plane: -7,
			vis_flags: 0x1234,
			transform: Some([1.0, 0.0, 2.0, 0.0, 1.0, -3.0]),
			color_matrix: None,
			overlays: vec![20, 21],
			underlays: vec![],
			filters: vec![Filter {
				kind: 2,
				flags: 1,
				fields: 0x23,
				values: [20.0, 0.0, 1.0, 2.0, 0.5, 0.25, 0.125],
				color: 0xFFC0_B0A0,
				icon: NONE,
				render_source: b"rs".to_vec(),
				name: 13,
				color_matrix: Some(std::array::from_fn(|i| i as f32)),
				transform: Some([2.0, 0.0, 0.0, 0.0, 2.0, 0.0]),
				blend_mode: 4,
			}],
		}
	}

	#[test]
	fn every_record_survives_a_round_trip() {
		let records = every_record();
		let mut bytes = Vec::new();
		records.iter().for_each(|record| record.encode(&mut bytes));
		assert_eq!(Record::decode_all(&bytes, VERSION).unwrap(), records);
	}

	/// One or more of every record, each field away from its default.
	pub(crate) fn every_record() -> Vec<Record> {
		vec![
			Record::Tick {
				seq: 7,
				unix_ns: 1_800_000_000_000_000_000,
				world_time: 1234.5,
			},
			Record::MapSize {
				maxx: 255,
				maxy: 200,
				maxz: 12,
			},
			Record::String {
				id: 10,
				bytes: b"\xffnot utf8".to_vec(),
			},
			Record::Appearance {
				id: 99,
				body: Box::new(sample_appearance()),
			},
			Record::Release {
				kind: ReleaseKind::String,
				id: 10,
			},
			Record::Atom(Atom {
				kind: AtomKind::Mob,
				slot: 123_456,
				loc_tag: 1,
				loc_data: 780_299,
				appearance: 99,
				dir: 8,
				pixel: [-32, 16, 0, 4],
				step: [5.0, -6.5],
				bounds: Some([-32, 0, 96, 64]),
				appearance_time: 1234.5,
				next: Some(77),
			}),
			Record::AtomGone {
				kind: AtomKind::Obj,
				slot: 4,
			},
			Record::Turf {
				cell: 780_299,
				appearance: 99,
			},
			Record::Marker(b"case".to_vec()),
			Record::Client {
				event: ClientEvent::Mob,
				ckey: b"alice".to_vec(),
				mob_slot: 42,
			},
			Record::Alias {
				alias: b"anon1".to_vec(),
				sealed: vec![7; 41],
			},
			Record::Chat(Chat {
				global: true,
				recipients: vec![b"alice".to_vec(), b"bob".to_vec()],
				message_type: b"ooc".to_vec(),
				text: Vec::new(),
				// past a u16 length, which a bytes16 field would cut
				html: vec![b'x'; 70_000],
				images: vec![
					ChatImage {
						src: b"[0xc000427]?state=a".to_vec(),
						picture: ChatPicture::Icon {
							resource: 0x427,
							state: b"a".to_vec(),
							dir: 4,
							frame: 2,
						},
					},
					ChatImage {
						src: b"[0x2000010]".to_vec(),
						picture: ChatPicture::Appearance(77),
					},
				],
			}),
			Record::MobName {
				mob_slot: 18,
				name: b"Jane Doe".to_vec(),
			},
			Record::MobName {
				mob_slot: 18,
				name: Vec::new(),
			},
			Record::Sound {
				mob_slot: 18,
				message: vec![0x2A, 0x01, 0, 0, 0, 0, 5, 0x64, 0, 0x02],
			},
			Record::TurfArea {
				cell: 780_299,
				area: 70_000,
			},
			Record::AreaAppearance {
				area: 70_000,
				appearance: NONE,
			},
			Record::Flick(Flick {
				target: Ref {
					tag: 1,
					id: 780_299,
				},
				icon_state: b"deny".to_vec(),
				icon: 12,
			}),
			Record::Animation {
				target: Ref {
					tag: 13,
					id: 70_000,
				},
				steps: vec![
					AnimationStep {
						from: NONE,
						to: NONE,
						time: 5.0,
						loop_count: -1,
						start: 12.5,
						slice_delay: -2.0,
						flags: 0x8,
						sequence_id: 0,
						easing: 0,
					},
					AnimationStep {
						from: 4,
						to: 70_001,
						time: 0.25,
						loop_count: 3,
						start: 1e6,
						slice_delay: 0.0,
						flags: 0xA003_0004,
						sequence_id: 65_535,
						easing: 0x81,
					},
				],
			},
			Record::Animation {
				target: Ref { tag: 2, id: 4 },
				steps: vec![],
			},
			Record::VisContents {
				holder: Ref::atom(AtomKind::Obj, 4),
				members: vec![Ref::atom(AtomKind::Mob, 42), Ref { tag: 1, id: 7 }],
			},
			Record::View(View {
				mob: 42,
				ckey: b"alice".to_vec(),
				eye: Ref { tag: 1, id: 7 },
				virtual_eye: Ref::atom(AtomKind::Obj, 4),
				view: [21, 15],
				pixel: [-8, 16, 0, 2],
				perspective: 1,
				sight: 0x1234,
				see_invisible: 30,
				see_in_dark: 2,
				see_infrared: true,
			}),
			Record::Screen {
				mob: 42,
				members: vec![Ref::atom(AtomKind::Obj, 4)],
			},
			Record::Images {
				mob: 42,
				images: vec![3, 900_000],
			},
			Record::ImagesEdit {
				mob: 42,
				removed: vec![3],
				inserted: vec![(0, 7), (2, 900_001)],
			},
			Record::Image(Image {
				id: 3,
				appearance: 99,
				loc: Ref { tag: 4, id: 2 },
				vis: vec![Ref::atom(AtomKind::Obj, 4)],
			}),
			Record::ImageGone { id: 3 },
			Record::ViewGone { mob: 42 },
			Record::Resource {
				id: 70_000,
				kind: 12,
				bytes: b"DDMI\x01\0\0\0\0".to_vec(),
			},
			Record::TickEnd { cost_ns: 1_400_000 },
			Record::End {
				reason: EndReason::WriterBehind,
				off_thread_releases: 3,
			},
		]
	}

	/// The live server's recorder (`e5e8450f`) writes v1, whose Chat ends at
	/// the html.
	#[test]
	fn a_v1_chat_reads_with_no_pictures() {
		let chat = Chat {
			global: true,
			recipients: vec![b"alice".to_vec()],
			message_type: b"ooc".to_vec(),
			text: b"hi".to_vec(),
			html: b"<b>hi</b>".to_vec(),
			images: Vec::new(),
		};
		let mut bytes = Vec::new();
		Record::Chat(chat.clone()).encode(&mut bytes);
		// v2's empty picture count, then a record after it
		assert_eq!(bytes.split_off(bytes.len() - 2), [0, 0]);
		Record::TickEnd { cost_ns: 7 }.encode(&mut bytes);
		assert_eq!(Record::decode_all(&bytes, 1).unwrap(), [
			Record::Chat(chat),
			Record::TickEnd { cost_ns: 7 }
		]);
		assert!(Record::decode_all(&bytes, VERSION).is_err());
	}

	fn sample_atom() -> Atom {
		Atom {
			kind: AtomKind::Obj,
			slot: 9,
			loc_tag: 1,
			loc_data: 5,
			appearance: 7,
			dir: 2,
			pixel: [1, 2, 3, 4],
			step: [0.5, 0.25],
			bounds: Some([-32, 0, 96, 64]),
			appearance_time: 3.0,
			next: Some(NONE),
		}
	}

	/// An Atom as v4 and v5 wrote it: everything up to BYOND's change
	/// counter, no link.
	fn v5_atom_bytes() -> Vec<u8> {
		let mut bytes = Vec::new();
		Record::Atom(sample_atom()).encode(&mut bytes);
		bytes.truncate(bytes.len() - 4);
		bytes.extend(11u16.to_le_bytes());
		bytes
	}

	/// v6 and v7 put the link after the counter; the recorder's own layout
	/// has no counter.
	#[test]
	fn a_v7_atom_reads_past_its_counter() {
		let mut bytes = v5_atom_bytes();
		bytes.extend(NONE.to_le_bytes());
		Record::TickEnd { cost_ns: 7 }.encode(&mut bytes);
		assert_eq!(Record::decode_all(&bytes, 7).unwrap(), [
			Record::Atom(sample_atom()),
			Record::TickEnd { cost_ns: 7 }
		]);
		assert!(Record::decode_all(&bytes, VERSION).is_err());
	}

	/// v1 to v3 wrote no bounds, between the step and the icon time.
	#[test]
	fn a_v3_atom_reads_with_no_bounds() {
		let mut bytes = v5_atom_bytes();
		// the tag, then kind, slot, loc, appearance, dir, pixel and step
		let bounds_at = 1 + 1 + 4 + 1 + 4 + 4 + 1 + 8 + 8;
		bytes.drain(bounds_at..bounds_at + 8);
		Record::TickEnd { cost_ns: 7 }.encode(&mut bytes);
		assert_eq!(Record::decode_all(&bytes, 3).unwrap(), [
			Record::Atom(Atom {
				bounds: None,
				next: None,
				..sample_atom()
			}),
			Record::TickEnd { cost_ns: 7 }
		]);
		assert!(Record::decode_all(&bytes, VERSION).is_err());
	}

	#[test]
	fn a_v5_atom_reads_with_no_link() {
		let mut bytes = v5_atom_bytes();
		Record::TickEnd { cost_ns: 7 }.encode(&mut bytes);
		assert_eq!(Record::decode_all(&bytes, 5).unwrap(), [
			Record::Atom(Atom {
				next: None,
				..sample_atom()
			}),
			Record::TickEnd { cost_ns: 7 }
		]);
		assert!(Record::decode_all(&bytes, VERSION).is_err());
	}

	fn sample_header() -> Header {
		Header {
			version: VERSION,
			byond_version: 516,
			byond_build: 1687,
			platform: Platform::Linux,
			start_unix_ns: 42,
			recorder_version: "0.1.0".to_owned(),
			recorder_commit: "a1d0fe4f1234+dirty".to_owned(),
			recorder_build_id: "1793000000".to_owned(),
			compiled_resources: 4321,
			codebase: "monkestation".to_owned(),
			map_format: Some(2),
			icon_size: Some([32, 64]),
			icon_pack: String::new(),
		}
	}

	#[test]
	fn header_survives_a_round_trip() {
		for header in [
			sample_header(),
			Header {
				map_format: None,
				icon_size: None,
				..sample_header()
			},
			Header {
				icon_pack: "icons.pack".to_owned(),
				..sample_header()
			},
			Header {
				version: 5,
				icon_pack: "icons.pack".to_owned(),
				..sample_header()
			},
			Header {
				version: 4,
				..sample_header()
			},
		] {
			let mut bytes = Vec::new();
			header.encode(&mut bytes);
			bytes.extend(b"rest");
			let (decoded, len) = Header::decode(&bytes).unwrap();
			assert_eq!(decoded, header);
			assert_eq!(&bytes[len..], b"rest");
		}
	}

	/// v3's header ends at the codebase; the two world fields are v4's.
	#[test]
	fn a_v3_header_ends_at_the_codebase() {
		let header = Header {
			version: 3,
			map_format: None,
			icon_size: None,
			..sample_header()
		};
		let mut bytes = Vec::new();
		header.encode(&mut bytes);
		assert!(bytes.ends_with(b"monkestation"));
		let (decoded, taken) = Header::decode(&bytes).unwrap();
		assert_eq!(decoded, header);
		assert_eq!(taken, bytes.len());
	}

	/// `repack --share-icons` restamps a deployed recorder's v4 header only
	/// when encoding it again gives the same bytes, so a v4 header encodes to
	/// exactly the layout the v4 recorder wrote, field by field.
	#[test]
	fn a_v4_header_encodes_as_the_v4_recorder_wrote_it() {
		let mut v4 = Vec::new();
		v4.extend(MAGIC);
		v4.extend(4u32.to_le_bytes());
		v4.extend(0u32.to_le_bytes());
		v4.extend(516u32.to_le_bytes());
		v4.extend(1687u32.to_le_bytes());
		v4.push(1);
		v4.extend(42u64.to_le_bytes());
		for text in ["0.1.0", "a1d0fe4f1234+dirty", "1793000000"] {
			put_bytes16(&mut v4, text.as_bytes());
		}
		v4.extend(4321u32.to_le_bytes());
		put_bytes16(&mut v4, b"monkestation");
		v4.push(1);
		v4.extend(2u16.to_le_bytes());
		v4.push(1);
		v4.extend(32u16.to_le_bytes());
		v4.extend(64u16.to_le_bytes());
		let len = v4.len() as u32;
		v4[12..16].copy_from_slice(&len.to_le_bytes());

		let mut bytes = Vec::new();
		Header {
			version: 4,
			..sample_header()
		}
		.encode(&mut bytes);
		assert_eq!(bytes, v4);
	}

	#[test]
	fn a_stored_resource_survives_a_round_trip() {
		let stored = Record::StoredResource {
			id: 7,
			kind: 3,
			hash: [0xAB; 32],
			offset: 1 << 33,
			len: 1234,
		};
		let mut bytes = Vec::new();
		stored.encode(&mut bytes);
		Record::TickEnd { cost_ns: 7 }.encode(&mut bytes);
		let (record, used) = Record::decode_one(&bytes, VERSION).unwrap();
		assert_eq!(record, stored);
		assert_eq!(
			Record::decode_one(&bytes[used..], VERSION).unwrap().0,
			Record::TickEnd { cost_ns: 7 }
		);
	}

	#[test]
	fn a_header_reads_every_version_up_to_this_one() {
		let mut bytes = Vec::new();
		Header {
			icon_pack: "icons.pack".to_owned(),
			..sample_header()
		}
		.encode(&mut bytes);
		for (version, reads) in [
			(0, false),
			(1, true),
			(2, true),
			(6, true),
			(VERSION, true),
			(VERSION + 1, false),
		] {
			bytes[8..12].copy_from_slice(&u32::to_le_bytes(version));
			assert_eq!(Header::decode(&bytes).is_ok(), reads, "v{version}");
		}
	}

	#[test]
	fn an_images_edit_removes_then_inserts_at_the_finished_positions() {
		let mut list = vec![5, 6, 7, 8];
		assert!(apply_images_edit(&mut list, &[6, 8], &[(0, 1), (3, 2)]));
		assert_eq!(list, [1, 5, 7, 2]);
	}

	#[test]
	fn an_images_edit_that_does_not_fit_its_list_is_refused() {
		assert!(!apply_images_edit(&mut vec![5, 6], &[9], &[]));
		assert!(!apply_images_edit(&mut vec![5, 6], &[], &[(3, 1)]));
	}

	#[test]
	fn a_header_cut_before_its_resource_count_is_refused() {
		let mut bytes = Vec::new();
		sample_header().encode(&mut bytes);
		bytes.truncate(bytes.len() - 2);
		assert!(Header::decode(&bytes).is_err());
	}
}
