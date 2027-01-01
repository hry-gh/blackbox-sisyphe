//! The recording read once at startup, or as it arrives: every tick's time,
//! client event, marker and chat message, plus snapshots of the map that
//! seeking restarts from.

use crate::frame;
use replay_format::{
	ChatPicture, ClientEvent, FastMap, NO_MOB, Record, chunk::ChunkReader, state::State,
};
use serde_json::{Value, json};
use std::{
	collections::VecDeque,
	io::{BufReader, Read, Seek, SeekFrom},
	sync::Arc,
};

/// When there are more snapshots than this, every other one goes and the
/// spacing doubles, so a round of any length keeps at most this many. The
/// whole map at the end of a 110 s Monkestation boot (255x255, 10 levels,
/// 122k appearances) took 41 MB, so 24 stays under 1 GB even before snapshots
/// share their appearances. Both i686 and wasm32 have 32-bit pointers, so that
/// size holds in a browser too.
pub(crate) const MAX_SNAPSHOTS: usize = 24;
/// Records between snapshots until the first thinning. Spaced by records, not
/// ticks, because a tick that loads a map level holds a million of them. About
/// 0.1 s of reading on that boot.
pub const FIRST_SPACING: u64 = 250_000;

/// The fixed part of the file header, which says how long the whole header is.
const HEADER_FIXED: u64 = 16;

/// Which mob each logged-in ckey controls; `NO_MOB` before it has one.
pub type Players = FastMap<String, u32>;

/// A copy of the map where a zstd frame starts, which reading can restart
/// from.
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct Snapshot {
	pub(crate) state: State,
	players: Players,
	/// The last tick it holds, 0 before the first.
	pub tick: u32,
	/// Where the chunk after it starts.
	position: u64,
	/// The file's format version, to read on from `position` in.
	version: u32,
}

/// Where a snapshot sits, without the map: what a read-in cache lists so a
/// seek knows which snapshot it wants before that one has loaded.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct SnapshotInfo {
	pub tick: u32,
	pub position: u64,
	pub version: u32,
}

impl Snapshot {
	pub fn info(&self) -> SnapshotInfo {
		SnapshotInfo {
			tick: self.tick,
			position: self.position,
			version: self.version,
		}
	}
}

/// The file read record by record into a `State`.
pub struct Reader<R> {
	pub state: State,
	pub players: Players,
	chunks: ChunkReader<BufReader<R>>,
	/// The rest of the chunk being read.
	pending: VecDeque<Record>,
	/// The last tick whose TickEnd was applied, 0 before the first.
	pub tick: u32,
	/// How many records it applied.
	records: u64,
}

impl<R: Read + Seek + Clone> Reader<R> {
	fn open(source: &R) -> Result<(replay_format::Header, Self), String> {
		let mut input = source.clone();
		input
			.seek(SeekFrom::Start(0))
			.map_err(|err| err.to_string())?;
		let (header, chunks) =
			ChunkReader::new(BufReader::new(input)).map_err(|err| format!(".replay: {err}"))?;
		Ok((header.clone(), Self {
			state: State::default(),
			players: Players::default(),
			chunks,
			pending: VecDeque::new(),
			tick: 0,
			records: 0,
		}))
	}

	pub fn restore(source: &R, snapshot: &Snapshot) -> Result<Self, String> {
		let mut input = source.clone();
		input
			.seek(SeekFrom::Start(snapshot.position))
			.map_err(|err| err.to_string())?;
		Ok(Self {
			state: snapshot.state.clone(),
			players: snapshot.players.clone(),
			chunks: ChunkReader::resume(BufReader::new(input), snapshot.position, snapshot.version),
			pending: VecDeque::new(),
			tick: snapshot.tick,
			records: 0,
		})
	}

	/// Applies the next record and hands it back, or None at the end.
	pub fn step(&mut self) -> Result<Option<Record>, String> {
		while self.pending.is_empty() {
			match self.chunks.next_chunk().map_err(|err| err.to_string())? {
				Some(chunk) => self.pending = chunk.into(),
				None => return Ok(None),
			}
		}
		let record = self.pending.pop_front().unwrap();
		match &record {
			Record::TickEnd { .. } => self.tick = self.state.tick.unwrap_or(self.tick),
			Record::Client {
				event,
				ckey,
				mob_slot,
			} => {
				let ckey = String::from_utf8_lossy(ckey).into_owned();
				match event {
					ClientEvent::Login | ClientEvent::Mob => {
						self.players.insert(ckey, *mob_slot);
					}
					ClientEvent::Logout => {
						self.players.remove(&ckey);
					}
				}
			}
			_ => {}
		}
		self.state.apply(&record);
		self.records += 1;
		Ok(Some(record))
	}

	/// Only means something between pieces, where a frame starts.
	fn snapshot(&self) -> Snapshot {
		Snapshot {
			state: self.state.clone(),
			players: self.players.clone(),
			tick: self.tick,
			position: self.chunks.position(),
			version: self.chunks.version(),
		}
	}
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct TickInfo {
	pub seq: u32,
	pub time_ms: f64,
	pub world_time: f32,
}

#[derive(Clone, Debug)]
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct ChatLine {
	pub tick: u32,
	pub kind: String,
	/// The plain text, or the HTML when the game sent no plain text.
	pub text: String,
	/// `text` is the HTML. tgchat puts plain text in as text, so a `<b>` in it
	/// shows as typed.
	pub html: bool,
	/// Each `<img>` src the recorder put a picture to, with that picture's
	/// index in `Replay::pictures`.
	pub images: Vec<(String, usize)>,
}

/// `message` is the raw body of BYOND's sound message, with positions relative
/// to the player it was sent to.
#[derive(Clone, Debug)]
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct SoundLine {
	pub tick: u32,
	pub message: Vec<u8>,
}

/// What the startup pass has learned so far. It only grows, and a finished
/// file stops it growing. A read-in cache saves the snapshots and resources
/// apart, so a seek loads only the snapshot it needs.
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct Replay {
	pub header: String,
	/// The game it was recorded from, empty when the world did not say.
	pub codebase: String,
	/// The world's `map_format` and `icon_size`, None in a file from before v4.
	pub map_format: Option<u16>,
	pub icon_size: Option<[u16; 2]>,
	pub ticks: Vec<TickInfo>,
	/// `[tick, event, ckey, mob slot or null]`
	#[cfg_attr(feature = "cache", serde(with = "json_text"))]
	pub clients: Vec<Value>,
	/// Every ckey in the file, in the order they first show up. A recording
	/// made with a key holds aliases here.
	pub ckeys: Vec<String>,
	/// Each alias with its ckey sealed under the recording's key.
	pub aliases: Vec<(Vec<u8>, Vec<u8>)>,
	pub markers: Vec<(u32, String)>,
	pub chat: Vec<ChatLine>,
	/// Where in `chat` the feed everyone can read is, and each ckey's own log,
	/// so asking for the end of one is a binary search rather than a walk
	/// through every message of the round.
	pub global_chat: Vec<usize>,
	pub chat_of: FastMap<String, Vec<usize>>,
	pub sounds: Vec<SoundLine>,
	/// Indices into `sounds`, by the ckey controlling the mob at the time.
	pub sounds_of: FastMap<String, Vec<usize>>,
	/// The chat's pictures: `{icon, state, dir, frame}` for an icon, or
	/// `frame::picture`'s answer for an obj or mob.
	#[cfg_attr(feature = "cache", serde(with = "json_text"))]
	pub pictures: Vec<Value>,
	/// Shared, so a cache's writer gets them without a copy.
	#[cfg_attr(feature = "cache", serde(skip))]
	pub snapshots: Vec<Arc<Snapshot>>,
	/// Each resource made at run time: its type and bytes. Kept here rather
	/// than in the snapshots, since one is never released. Shared, so the
	/// native viewer's icon thread gets them without a copy.
	#[cfg_attr(feature = "cache", serde(skip))]
	pub resources: FastMap<u32, (u8, Arc<[u8]>)>,
	/// Resources read since the last `take_new_resources`, in file order.
	#[cfg_attr(feature = "cache", serde(skip))]
	pub fresh_resources: Vec<u32>,
	/// The icon pack the compiled icons were moved into, a file beside the
	/// recording; empty when they are all inside it.
	pub icon_pack: String,
	/// Each icon whose bytes are in the pack, in file order. Only the native
	/// viewer reads packs.
	pub stored: Vec<Stored>,
	/// What went wrong reading it; a browser has no stderr to print them on.
	pub warnings: Vec<String>,
	/// The recorder's End record has been read, so the file is complete.
	pub ended: bool,
}

/// Where a resource's bytes are in the icon pack.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "cache", derive(serde::Serialize, serde::Deserialize))]
pub struct Stored {
	pub id: u32,
	pub hash: [u8; 32],
	pub offset: u64,
	pub len: u32,
}

/// JSON values as JSON text: postcard can write a `serde_json::Value` but not
/// read one back, since its format does not describe itself.
#[cfg(feature = "cache")]
mod json_text {
	use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};
	use serde_json::Value;

	pub fn serialize<S: Serializer>(values: &[Value], out: S) -> Result<S::Ok, S::Error> {
		Value::Array(values.to_vec()).to_string().serialize(out)
	}

	pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<Value>, D::Error> {
		let text = String::deserialize(input)?;
		serde_json::from_str(&text).map_err(D::Error::custom)
	}
}

/// Where the startup pass stands between calls to `advance`.
pub struct Scan<R> {
	reader: Reader<R>,
	spacing: u64,
	last_snapshot: u64,
	finished: bool,
}

/// How many bytes `source` holds right now.
fn available<R: Read + Seek + Clone>(source: &R) -> Result<u64, String> {
	source
		.clone()
		.seek(SeekFrom::End(0))
		.map_err(|err| err.to_string())
}

/// Whether the chunk that starts at `position` has arrived in full. Asking
/// before reading matters: `ChunkReader` drops the bytes of a chunk it cannot
/// finish, so reading again once the rest arrives would start in the wrong
/// place.
fn chunk_is_whole<R: Read + Seek + Clone>(source: &R, position: u64) -> Result<bool, String> {
	let end = available(source)?;
	if end < position + 8 {
		return Ok(false);
	}
	let mut input = source.clone();
	input
		.seek(SeekFrom::Start(position))
		.map_err(|err| err.to_string())?;
	let mut compressed_len = [0; 4];
	input
		.read_exact(&mut compressed_len)
		.map_err(|err| err.to_string())?;
	Ok(end >= position + 8 + u64::from(u32::from_le_bytes(compressed_len)))
}

impl Replay {
	/// Reads the header and takes the first snapshot, or None while the file
	/// is still shorter than its header (a recording that has just begun).
	pub fn start<R: Read + Seek + Clone>(
		source: &R,
		spacing: u64,
	) -> Result<Option<(Self, Scan<R>)>, String> {
		let end = available(source)?;
		if end < HEADER_FIXED {
			return Ok(None);
		}
		let mut input = source.clone();
		input
			.seek(SeekFrom::Start(0))
			.map_err(|err| err.to_string())?;
		let mut fixed = [0; HEADER_FIXED as usize];
		input
			.read_exact(&mut fixed)
			.map_err(|err| err.to_string())?;
		// a URL that is no recording would otherwise be waited on for a header
		// length read out of whatever it is
		if fixed[..8] != replay_format::MAGIC {
			return Err("not a replay file".to_owned());
		}
		let header_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap());
		if end < u64::from(header_len) {
			return Ok(None);
		}
		let (header, reader) = Reader::open(source)?;
		let replay = Self {
			header: format!(
				"BYOND {}.{} {:?}, recorder {} commit {} build {}",
				header.byond_version,
				header.byond_build,
				header.platform,
				header.recorder_version,
				header.recorder_commit,
				header.recorder_build_id
			),
			codebase: header.codebase.clone(),
			map_format: header.map_format,
			icon_size: header.icon_size,
			ticks: Vec::new(),
			clients: Vec::new(),
			ckeys: Vec::new(),
			aliases: Vec::new(),
			markers: Vec::new(),
			chat: Vec::new(),
			global_chat: Vec::new(),
			chat_of: FastMap::default(),
			sounds: Vec::new(),
			sounds_of: FastMap::default(),
			pictures: Vec::new(),
			snapshots: vec![Arc::new(reader.snapshot())],
			resources: FastMap::default(),
			fresh_resources: Vec::new(),
			icon_pack: header.icon_pack.clone(),
			stored: Vec::new(),
			warnings: Vec::new(),
			ended: false,
		};
		let scan = Scan {
			reader,
			spacing,
			last_snapshot: 0,
			finished: false,
		};
		Ok(Some((replay, scan)))
	}

	/// World time (deciseconds) as unix ms: exact for a change made during the
	/// recording, which lands on its own tick. One from before assumes world
	/// time kept pace with the wall clock since. None before the first tick.
	pub fn unix_ms(&self, world_time: f32) -> Option<f64> {
		let at = self
			.ticks
			.partition_point(|tick| tick.world_time < world_time);
		let tick = self.ticks.get(at).or(self.ticks.last())?;
		Some(tick.time_ms - f64::from(tick.world_time - world_time) * 100.0)
	}

	pub fn snapshot_infos(&self) -> Vec<SnapshotInfo> {
		self.snapshots
			.iter()
			.map(|snapshot| snapshot.info())
			.collect()
	}

	/// The median time from one tick to the next in world time, which is what
	/// glides follow.
	pub fn tick_ms(&self) -> f64 {
		let mut steps: Vec<f64> = self
			.ticks
			.windows(2)
			.map(|pair| f64::from(pair[1].world_time - pair[0].world_time) * 100.0)
			.filter(|&step| step > 0.0)
			.collect();
		// the page asks again as ticks arrive, so avoid a full sort of a long
		// round
		let middle = steps.len() / 2;
		match steps.get(middle) {
			Some(_) => *steps.select_nth_unstable_by(middle, f64::total_cmp).1,
			None => 100.0,
		}
	}
}

impl<R: Read + Seek + Clone> Scan<R> {
	/// Reads whole chunks that have fully arrived in `source` until it has
	/// read at least `record_budget` records, and returns how many chunks it
	/// read. With `last`, nothing more will ever arrive:
	/// it reads to the real end, and says so in `replay.warnings` if the file
	/// ends in a cut-short chunk. Once it has done that, it does nothing more.
	pub fn advance(
		&mut self,
		replay: &mut Replay,
		source: &R,
		record_budget: u64,
		last: bool,
	) -> Result<u32, String> {
		if self.finished {
			return Ok(0);
		}
		let reader = &mut self.reader;
		let mut chunks = 0;
		let mut read = 0;
		loop {
			if reader.pending.is_empty() {
				// counted in records because a repacked chunk holds 16 MiB of
				// them
				if read >= record_budget {
					return Ok(chunks);
				}
				if !last && !chunk_is_whole(source, reader.chunks.position())? {
					return Ok(chunks);
				}
				chunks += 1;
			}
			let Some(record) = reader.step()? else {
				break;
			};
			read += 1;
			let tick = reader.state.tick.unwrap_or(reader.tick);
			match record {
				Record::Tick {
					seq,
					unix_ns,
					world_time,
				} => replay.ticks.push(TickInfo {
					seq,
					time_ms: unix_ns as f64 / 1e6,
					world_time,
				}),
				Record::Client {
					event,
					ckey,
					mob_slot,
				} => {
					let ckey = String::from_utf8_lossy(&ckey).into_owned();
					if !replay.ckeys.contains(&ckey) {
						replay.ckeys.push(ckey.clone());
					}
					let event = match event {
						ClientEvent::Login => "login",
						ClientEvent::Logout => "logout",
						ClientEvent::Mob => "mob",
					};
					let mob = (mob_slot != NO_MOB).then_some(mob_slot);
					replay.clients.push(json!([tick, event, ckey, mob]));
				}
				// a player the game never told the recorder about still has a
				// View
				Record::View(view) if !view.ckey.is_empty() => {
					let ckey = String::from_utf8_lossy(&view.ckey).into_owned();
					if !replay.ckeys.contains(&ckey) {
						replay.ckeys.push(ckey);
					}
				}
				Record::Alias { alias, sealed } => replay.aliases.push((alias, sealed)),
				Record::Marker(text) => replay
					.markers
					.push((tick, String::from_utf8_lossy(&text).into_owned())),
				Record::Chat(chat) => {
					let images = chat
						.images
						.iter()
						.map(|image| {
							let picture = match &image.picture {
								ChatPicture::Icon {
									resource,
									state,
									dir,
									frame,
								} => json!({
									"icon": resource,
									"state": String::from_utf8_lossy(state),
									"dir": dir,
									"frame": frame,
								}),
								ChatPicture::Appearance(id) => frame::picture(&reader.state, *id),
							};
							replay.pictures.push(picture);
							(
								String::from_utf8_lossy(&image.src).into_owned(),
								replay.pictures.len() - 1,
							)
						})
						.collect();
					let html = chat.text.is_empty();
					let text = if html { chat.html } else { chat.text };
					let index = replay.chat.len();
					if chat.global {
						replay.global_chat.push(index);
					}
					for ckey in &chat.recipients {
						let ckey = String::from_utf8_lossy(ckey).into_owned();
						replay.chat_of.entry(ckey).or_default().push(index);
					}
					replay.chat.push(ChatLine {
						tick,
						kind: String::from_utf8_lossy(&chat.message_type).into_owned(),
						text: String::from_utf8_lossy(&text).into_owned(),
						html,
						images,
					});
				}
				Record::Sound { mob_slot, message } => {
					if let Some(view) = reader.state.views.get(&mob_slot) {
						let ckey = String::from_utf8_lossy(&view.ckey).into_owned();
						replay
							.sounds_of
							.entry(ckey)
							.or_default()
							.push(replay.sounds.len());
						replay.sounds.push(SoundLine { tick, message });
					}
				}
				Record::Resource { id, kind, bytes } => {
					replay.resources.insert(id, (kind, bytes.into()));
					replay.fresh_resources.push(id);
				}
				Record::StoredResource {
					id,
					hash,
					offset,
					len,
					..
				} => replay.stored.push(Stored {
					id,
					hash,
					offset,
					len,
				}),
				Record::End { .. } => replay.ended = true,
				_ => {}
			}
			// v8 reads on only from where a zstd frame starts
			if reader.pending.is_empty()
				&& reader.chunks.at_frame_start()
				&& reader.records >= self.last_snapshot + self.spacing
			{
				self.last_snapshot = reader.records;
				replay.snapshots.push(Arc::new(reader.snapshot()));
				if replay.snapshots.len() > MAX_SNAPSHOTS {
					// the first one, at tick 0, always stays
					let mut index = 0;
					replay.snapshots.retain(|_| {
						index += 1;
						index % 2 == 1
					});
					self.spacing *= 2;
				}
			}
		}
		self.finished = true;
		if reader.chunks.truncated {
			replay.warnings.push(
				"the file ends in a chunk cut short; everything before it was read".to_owned(),
			);
		}
		if !reader.state.errors.is_empty() {
			replay.warnings.push(format!(
				"the file breaks {} of its rules; `replay-dump stats` lists them",
				reader.state.errors.len()
			));
		}
		Ok(chunks)
	}

	/// Whether `advance` has read to the end of the file.
	pub fn finished(&self) -> bool {
		self.finished
	}

	pub fn map_size(&self) -> (u16, u16, u16) {
		self.reader.state.map_size
	}

	/// A read-in that is over before it starts: a read-in cache already holds
	/// everything reading would learn.
	#[cfg(feature = "cache")]
	pub fn done(&mut self) {
		self.finished = true;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use replay_format::{Header, Platform, chunk::RecordWriter};
	use std::io::Cursor;

	fn header() -> Header {
		Header {
			version: replay_format::VERSION,
			byond_version: 516,
			byond_build: 1687,
			platform: Platform::Linux,
			start_unix_ns: 1,
			recorder_version: "test".to_owned(),
			recorder_commit: String::new(),
			recorder_build_id: String::new(),
			compiled_resources: 0,
			codebase: String::new(),
			map_format: None,
			icon_size: None,
			icon_pack: String::new(),
		}
	}

	/// Six pieces of five ticks, so ten records each, the frame ending after
	/// the pieces `ends` names.
	fn six_pieces(ends: &[usize]) -> Vec<u8> {
		let mut file = Vec::new();
		let mut writer = RecordWriter::new(&mut file, &header(), 3, None, usize::MAX).unwrap();
		for piece in 0..6 {
			for seq in piece as u32 * 5 + 1..=piece as u32 * 5 + 5 {
				writer.push(&Record::Tick {
					seq,
					unix_ns: 0,
					world_time: seq as f32,
				});
				writer.push(&Record::TickEnd { cost_ns: 0 });
			}
			writer.write_piece(ends.contains(&piece)).unwrap();
		}
		drop(writer);
		file
	}

	fn six_chunks() -> Cursor<Arc<[u8]>> {
		Cursor::new(six_pieces(&[0, 1, 2, 3, 4, 5]).into())
	}

	/// A file still being written: every clone sees the bytes added since.
	#[derive(Clone, Default)]
	struct Growing {
		bytes: Arc<std::sync::Mutex<Vec<u8>>>,
		at: u64,
	}

	impl Read for Growing {
		fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
			let bytes = self.bytes.lock().unwrap();
			let rest = bytes.get(self.at as usize..).unwrap_or_default();
			let len = rest.len().min(out.len());
			out[..len].copy_from_slice(&rest[..len]);
			self.at += len as u64;
			Ok(len)
		}
	}

	impl Seek for Growing {
		fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
			let end = self.bytes.lock().unwrap().len() as i64;
			self.at = match to {
				SeekFrom::Start(at) => at as i64,
				SeekFrom::End(by) => end + by,
				SeekFrom::Current(by) => self.at as i64 + by,
			} as u64;
			Ok(self.at)
		}
	}

	/// Live follow: the file read while it grows, a byte at a time, gives the
	/// ticks a whole read gives, and takes snapshots only where frames start.
	#[test]
	fn a_file_read_while_it_grows_reads_like_the_whole_file() {
		let file = six_pieces(&[2]);
		let whole = Cursor::new(Arc::<[u8]>::from(&file[..]));
		let (mut replay, mut scan) = Replay::start(&whole, 1).unwrap().unwrap();
		scan.advance(&mut replay, &whole, u64::MAX, true).unwrap();
		let ticks: Vec<_> = replay.ticks.iter().map(|tick| tick.seq).collect();
		assert_eq!(ticks.len(), 30);
		// the start and after the third piece, the only frame start past it
		assert_eq!(replay.snapshots.len(), 2);

		let source = Growing::default();
		let mut started = None;
		for &byte in &file {
			source.bytes.lock().unwrap().push(byte);
			if started.is_none() {
				started = Replay::start(&source, 1).unwrap();
			}
			if let Some((replay, scan)) = &mut started {
				scan.advance(replay, &source, u64::MAX, false).unwrap();
			}
		}
		let (mut grown, mut scan) = started.unwrap();
		scan.advance(&mut grown, &source, u64::MAX, true).unwrap();
		assert_eq!(
			grown.ticks.iter().map(|tick| tick.seq).collect::<Vec<_>>(),
			ticks
		);
		assert!(grown.warnings.is_empty(), "{:?}", grown.warnings);
		assert_eq!(grown.snapshot_infos(), replay.snapshot_infos());
	}

	#[test]
	fn advance_stops_at_the_first_chunk_boundary_past_its_record_budget() {
		let source = six_chunks();
		let (mut replay, mut scan) = Replay::start(&source, FIRST_SPACING).unwrap().unwrap();

		assert_eq!(scan.advance(&mut replay, &source, 1, false).unwrap(), 1);
		assert_eq!(replay.ticks.len(), 5);
		// exactly one chunk's worth is enough, so it does not read a second
		assert_eq!(scan.advance(&mut replay, &source, 10, false).unwrap(), 1);
		assert_eq!(replay.ticks.len(), 10);
		// one record over a chunk takes the next chunk too
		assert_eq!(scan.advance(&mut replay, &source, 11, false).unwrap(), 2);
		assert_eq!(replay.ticks.len(), 20);
		// the count at the very end includes the look past the last chunk, so
		// only the ticks say it read the rest
		scan.advance(&mut replay, &source, u64::MAX, true).unwrap();
		assert_eq!(replay.ticks.len(), 30);
	}
}
