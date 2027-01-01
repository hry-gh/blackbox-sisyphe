//! The replay worker, the browser's `worker.mjs`: owns the recording's
//! `Viewer`, reads it in a few chunks a step, and between steps answers the
//! newest request for Worlds. Only the newest request is kept, so dragging the
//! seek slider never queues up work. It never decodes icons: it hands each
//! icon file's bytes to the icon worker as reading in meets them.
//!
//! A URL is read while it downloads (`download.rs`), and a round still being
//! recorded keeps growing until its End record comes.
//!
//! On the desktop, a file opened before comes from the read-in cache instead
//! (`cache.rs`): no reading in, and its snapshots load on a thread of their
//! own, nearest to the tick last asked for first. A URL's cache is found by
//! the URL and what the host says the file is, and checked against the bytes
//! once they are all in. A browser has no cache.

#[cfg(not(target_arch = "wasm32"))]
use crate::{
	cache,
	download::{Growing, Validators},
};
use crate::{
	chat::{IconPicture, NewChat},
	download::{Download, Fail, Net, NetState},
	types::FastMap,
	wire,
	worker::{Link, Worker},
	world::{self, Looks, Request, World},
};
use replay_view::{ChatLine, SoundLine, Stored, TickInfo, Viewer};
#[cfg(not(target_arch = "wasm32"))]
use replay_view::{Snapshot, SnapshotInfo};
use serde::{Deserialize, Serialize};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::{
	fs,
	io::{self, Cursor, Read, Seek, SeekFrom},
	path::{Path, PathBuf},
	sync::{
		Arc,
		mpsc::{self, Receiver, Sender},
	},
	thread,
};
use web_time::Instant;

/// Records read in a step, before it stops at the next chunk boundary.
const RECORDS_A_STEP: u64 = 20_000;
/// How often reading in looks for downloaded bytes when it has nothing to do.
const DOWNLOAD_POLL: Duration = Duration::from_millis(50);

/// What to open: a path, a URL, or in a browser a file the page was given.
pub enum Open {
	#[cfg(not(target_arch = "wasm32"))]
	Path(PathBuf),
	#[cfg(target_arch = "wasm32")]
	File(web_sys::File),
	Url {
		url: String,
		auth: Option<String>,
	},
}

impl Open {
	pub fn name(&self) -> String {
		match self {
			#[cfg(not(target_arch = "wasm32"))]
			Self::Path(path) => path.display().to_string(),
			#[cfg(target_arch = "wasm32")]
			Self::File(file) => file.name(),
			Self::Url { url, .. } => url.clone(),
		}
	}
}

/// Worlds for these ticks, oldest first, all with the same rect and follow.
#[derive(Serialize, Deserialize)]
pub struct Want {
	pub id: u64,
	pub ticks: Vec<u32>,
	pub rect: replay_view::Rect,
	pub follow: Option<String>,
	pub player_planes: bool,
}

#[derive(Serialize, Deserialize)]
pub enum ToSource {
	Want(Want),
	/// A cached snapshot loaded, by its place in the cache.
	#[cfg(not(target_arch = "wasm32"))]
	#[serde(skip)]
	Loaded(Result<(usize, Box<Snapshot>), String>),
}

#[derive(Serialize, Deserialize)]
#[cfg_attr(
	not(target_arch = "wasm32"),
	expect(
		clippy::large_enum_variant,
		reason = "Progress goes out a few times a second; boxing it buys nothing"
	)
)]
pub enum FromSource {
	/// What reading in has learned since the last one.
	Progress {
		ticks: Vec<TickInfo>,
		tick_ms: f64,
		ckeys: Vec<String>,
		/// Each new alias with its ckey sealed under the recording's key.
		aliases: Vec<(Vec<u8>, Vec<u8>)>,
		map: (u32, u32, u32),
		#[serde(with = "wire::resources")]
		resources: Vec<(u32, std::sync::Arc<[u8]>)>,
		/// The game's font files, which maptext draws with; no icon is one.
		#[serde(with = "wire::resources")]
		fonts: Vec<(u32, std::sync::Arc<[u8]>)>,
		/// The game the header names, for its map style (`replay_view::game`).
		codebase: String,
		/// The icon pack the header names, empty for none.
		icon_pack: String,
		stored: Vec<Stored>,
		chat: Box<NewChat>,
		sounds: Box<NewSounds>,
		/// Only the files embedded in the replay; the rest are in the icon pack.
		#[serde(with = "wire::resources")]
		sound_files: Vec<(u32, std::sync::Arc<[u8]>)>,
		/// How the download is going, for a URL.
		net: Option<Net>,
		done: bool,
		warnings: Vec<String>,
		read_ms: f64,
	},
	Worlds {
		id: u64,
		worlds: Vec<World>,
		/// Moving the map to the last tick, then building its World.
		seek_ms: f64,
		world_ms: f64,
		/// Objs and mobs in the whole round at the last tick.
		atoms: usize,
		/// The UI's time to rebuild them from a Web Worker's bytes; 0 on the
		/// desktop.
		#[serde(skip)]
		decode_ms: f64,
	},
	/// How the download is going, before the header has arrived to read.
	Downloading(Net),
	/// Something worth saying that is not a failure: the cache was used, or
	/// was broken and is gone.
	Note(String),
	/// The host answered 401 Unauthorized.
	AuthRequired,
	Failed(String),
}

pub struct Source {
	link: Link<ToSource, FromSource>,
	/// A URL's download, stopped when the UI lets go of this file.
	#[cfg(not(target_arch = "wasm32"))]
	download: Option<Download>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for Source {
	fn drop(&mut self) {
		if let Some(download) = &self.download {
			download.close();
		}
	}
}

impl Source {
	/// `use_cache`: open from the read-in cache when it holds the file, and
	/// save one when it does not.
	#[cfg(not(target_arch = "wasm32"))]
	pub fn open(open: Open, use_cache: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
		let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
		let download = match &open {
			Open::Url { url, auth } => Some(Download::start(url.clone(), auth.clone())),
			Open::Path(_) => None,
		};
		let (to, inbox) = mpsc::channel();
		let (outbox, from) = mpsc::channel();
		let loader = to.clone();
		let thread_download = download.clone();
		thread::Builder::new()
			.name("replay".to_owned())
			.spawn(move || {
				let mut thread = Thread {
					inbox: &inbox,
					loader: Some(loader),
					outbox: &outbox,
					wake: wake.clone(),
					said: Said::default(),
					looks: Looks::default(),
					opened: None,
					use_cache,
				};
				let run = match open {
					Open::Path(path) => thread.run(&path),
					Open::Url { url, .. } => thread.run_url(
						&url,
						thread_download.expect("a URL's download starts above"),
					),
				};
				if let Err(err) = run {
					let _ = outbox.send(FromSource::Failed(err));
					wake();
				}
			})
			.expect("the replay thread starts");
		Self {
			link: Link::new(to, from),
			download,
		}
	}

	/// A new replay worker for each file, so nothing the last one posts can
	/// land after the open. There is no read-in cache in a browser.
	#[cfg(target_arch = "wasm32")]
	pub fn open(open: Open, _use_cache: bool, wake: impl Fn() + Send + Sync + 'static) -> Self {
		let mut table = replay_format::FastMap::default();
		let link = Link::spawn(
			"replay",
			move |bytes| {
				let started = Instant::now();
				let mut message = wire::decode(bytes, &mut table);
				if let FromSource::Worlds { decode_ms, .. } = &mut message {
					*decode_ms = started.elapsed().as_secs_f64() * 1e3;
				}
				message
			},
			wake,
		);
		link.post(&match open {
			Open::File(file) => file.into(),
			Open::Url { url, auth } => match auth {
				Some(auth) => js_sys::Array::of2(&url.into(), &auth.into()).into(),
				None => url.into(),
			},
		});
		Self { link }
	}

	pub fn want(&self, want: Want) {
		self.link.send(ToSource::Want(want));
	}

	pub fn take(&self) -> Vec<FromSource> {
		self.link.from.try_iter().collect()
	}
}

/// A whole file, or a download's bytes so far. A whole file keeps the plain
/// reader, with no lock.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
enum Reader {
	Whole(Cursor<Arc<[u8]>>),
	Growing(Growing),
}

#[cfg(not(target_arch = "wasm32"))]
impl Read for Reader {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		match self {
			Self::Whole(reader) => reader.read(buf),
			Self::Growing(reader) => reader.read(buf),
		}
	}
}

#[cfg(not(target_arch = "wasm32"))]
impl Seek for Reader {
	fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
		match self {
			Self::Whole(reader) => reader.seek(to),
			Self::Growing(reader) => reader.seek(to),
		}
	}
}

#[cfg(target_arch = "wasm32")]
type Reader = replay_view::web::BlobReader;

/// What progress has said so far: a read-in that takes over from a broken
/// cache does not say it again.
#[derive(Default)]
pub(crate) struct Said {
	ticks: usize,
	ckeys: usize,
	aliases: usize,
	warnings: usize,
	stored: usize,
	chat: usize,
	global_chat: usize,
	chat_of: FastMap<String, usize>,
	pictures: usize,
	sounds: usize,
	sounds_of: FastMap<String, usize>,
}

/// `of` indexes every sound sent so far, not just `lines`.
#[derive(Default, Serialize, Deserialize)]
pub struct NewSounds {
	pub lines: Vec<SoundLine>,
	pub of: Vec<(String, Vec<usize>)>,
}

/// What the read-in cache gets once reading in finishes.
#[cfg(not(target_arch = "wasm32"))]
enum SaveAs {
	/// A file's key, worked out when it was opened.
	Key(String),
	/// A URL's: keyed by its bytes once the download is complete, with a
	/// pointer from the URL.
	Url(String),
}

/// Reading the file in, while it downloads for a URL.
pub struct Fresh {
	reader: Reader,
	/// None until the header has arrived.
	viewer: Option<Viewer<Reader>>,
	download: Option<Download>,
	/// A step read nothing after the first response had all arrived.
	caught_up: bool,
	/// The download was told to poll for appended bytes.
	tailing: bool,
	/// The download state the UI was last told.
	net: Option<Net>,
	said: Said,
	looks: Looks,
	started: Instant,
	want: Option<Want>,
	/// Reading in is over: it finished, or failed.
	done: bool,
	#[cfg(not(target_arch = "wasm32"))]
	save_as: Option<SaveAs>,
}

impl Fresh {
	fn new(
		reader: Reader,
		download: Option<Download>,
		said: Said,
		looks: Looks,
		started: Instant,
	) -> Self {
		Self {
			reader,
			viewer: None,
			download,
			caught_up: false,
			tailing: false,
			net: None,
			said,
			looks,
			started,
			want: None,
			done: false,
			#[cfg(not(target_arch = "wasm32"))]
			save_as: None,
		}
	}

	fn state(&self) -> Option<Net> {
		net_of(self.download.as_ref(), self.done, self.caught_up)
	}

	/// Stops the download and says why reading in ended.
	fn fail(&mut self, err: String, send: &mut dyn FnMut(FromSource)) {
		self.done = true;
		if let Some(download) = &self.download {
			download.finish();
		}
		send(FromSource::Failed(err));
	}

	/// Before the header has arrived there is nothing to read, only how far
	/// the download is.
	fn say_net(&mut self, send: &mut dyn FnMut(FromSource)) -> bool {
		let net = self.state();
		if net != self.net
			&& let Some(net) = &net
		{
			send(FromSource::Downloading(net.clone()));
		}
		self.net = net;
		false
	}

	#[cfg(not(target_arch = "wasm32"))]
	fn save(&self, send: &mut dyn FnMut(FromSource)) {
		let Some(viewer) = &self.viewer else {
			return;
		};
		let (key, url) = match &self.save_as {
			None => return,
			Some(SaveAs::Key(key)) => (key.clone(), None),
			Some(SaveAs::Url(url)) => {
				let Some(download) = self
					.download
					.as_ref()
					.filter(|download| download.complete())
				else {
					return;
				};
				let key = download.with_bytes(cache::key);
				let validators = Validators {
					length: Some(download.received()),
					..download.validators()
				};
				(key, Some((url.clone(), validators)))
			}
		};
		let resources = viewer
			.replay()
			.resources
			.iter()
			.map(|(&id, (kind, bytes))| (id, *kind, bytes.clone()))
			.collect();
		match cache::Save::new(key, viewer.replay(), viewer.map_size(), resources, url) {
			Ok(save) => {
				let _ = cache::writer().send(save);
			}
			Err(err) => send(FromSource::Note(format!(
				"the read-in cache was not saved: {err}"
			))),
		}
	}
}

impl Worker for Fresh {
	type From = FromSource;
	type To = ToSource;

	fn take(&mut self, message: ToSource) {
		match message {
			ToSource::Want(want) => self.want = Some(want),
			#[cfg(not(target_arch = "wasm32"))]
			ToSource::Loaded(_) => unreachable!("only the cache's snapshot loader sends these"),
		}
	}

	/// Answers the newest request, else reads a few chunks more of what has
	/// arrived.
	fn step(&mut self, send: &mut dyn FnMut(FromSource)) -> bool {
		if let Some(viewer) = &mut self.viewer
			&& let Some(want) = self.want.take()
		{
			send(answer(viewer, &want, &mut self.looks));
			return true;
		}
		if self.done {
			return false;
		}
		if let Some(fail) = self.download.as_ref().and_then(Download::failed) {
			self.done = true;
			if let Some(download) = &self.download {
				download.finish();
			}
			match fail {
				Fail::AuthRequired => send(FromSource::AuthRequired),
				Fail::Other(err) => send(FromSource::Failed(err)),
			}
			return false;
		}
		// before the bytes: every byte is in by the time it says nothing more
		// will come
		let last = self.download.as_ref().is_none_or(Download::last);
		if self.viewer.is_none() {
			match Viewer::start(self.reader.clone()) {
				Ok(Some(viewer)) => self.viewer = Some(viewer),
				Ok(None) if last => {
					self.fail("the file ends inside its header".to_owned(), send);
					return false;
				}
				Ok(None) => {
					// a round that has only just begun: its header comes with a
					// poll
					if let Some(download) = &self.download
						&& download.first_done()
						&& !self.tailing
					{
						self.tailing = true;
						download.tail();
					}
					return self.say_net(send);
				}
				Err(err) => {
					self.fail(err, send);
					return false;
				}
			}
		}
		let viewer = self.viewer.as_mut().expect("started above");
		let chunks = match viewer.advance(RECORDS_A_STEP, last) {
			Ok(chunks) => chunks,
			Err(err) => {
				self.fail(err, send);
				return false;
			}
		};
		let mut warnings = Vec::new();
		if let Some(download) = &self.download {
			warnings = download.take_warnings();
			if viewer.ended() || viewer.finished() {
				download.finish();
			} else if chunks == 0 && download.first_done() {
				self.caught_up = true;
				if !self.tailing {
					self.tailing = true;
					download.tail();
				}
			}
		}
		let finished = viewer.finished();
		if finished {
			self.done = true;
			self.caught_up = true;
		}
		let net = net_of(self.download.as_ref(), self.done, self.caught_up);
		if chunks == 0 && !finished && warnings.is_empty() && net == self.net {
			return false;
		}
		self.net = net.clone();
		let mut message = progress(viewer, &mut self.said, self.started, None, net);
		if let FromSource::Progress { warnings: all, .. } = &mut message {
			all.extend(warnings);
		}
		send(message);
		#[cfg(not(target_arch = "wasm32"))]
		if finished {
			self.save(send);
		}
		chunks > 0
	}

	fn idle(&self) -> Option<Duration> {
		(self.download.is_some() && !self.done).then_some(DOWNLOAD_POLL)
	}
}

/// The old page's states: loading until reading in has caught up with the
/// first response, then checking for more, live once more came.
fn net_of(download: Option<&Download>, done: bool, caught_up: bool) -> Option<Net> {
	let download = download?;
	let state = if done {
		NetState::Done
	} else if !caught_up {
		NetState::Loading
	} else if download.stalled() {
		NetState::Stalled
	} else if download.live() {
		NetState::Live
	} else {
		NetState::Checking
	};
	Some(Net {
		received: download.received(),
		total: download.total(),
		state,
	})
}

/// `map` is the map's size when no snapshot holds it yet, from a cache.
fn progress(
	viewer: &mut Viewer<Reader>,
	said: &mut Said,
	started: Instant,
	map: Option<(u16, u16, u16)>,
	net: Option<Net>,
) -> FromSource {
	let replay = viewer.replay();
	let ticks = replay.ticks.get(said.ticks..).unwrap_or_default().to_vec();
	said.ticks = said.ticks.max(replay.ticks.len());
	let ckeys = replay.ckeys.get(said.ckeys..).unwrap_or_default().to_vec();
	said.ckeys = said.ckeys.max(replay.ckeys.len());
	let aliases = replay
		.aliases
		.get(said.aliases..)
		.unwrap_or_default()
		.to_vec();
	said.aliases = said.aliases.max(replay.aliases.len());
	let warnings = replay
		.warnings
		.get(said.warnings..)
		.unwrap_or_default()
		.to_vec();
	said.warnings = said.warnings.max(replay.warnings.len());
	let stored = replay
		.stored
		.get(said.stored..)
		.unwrap_or_default()
		.to_vec();
	said.stored = said.stored.max(replay.stored.len());
	let chat = new_chat(
		&replay.chat,
		&replay.global_chat,
		&replay.chat_of,
		&replay.pictures,
		said,
	);
	let sounds = new_sounds(&replay.sounds, &replay.sounds_of, said);
	let icon_pack = replay.icon_pack.clone();
	let tick_ms = replay.tick_ms();
	// the newest snapshot's: the cursor's map is wherever the last seek
	// left it, the empty one from the header before any
	let (maxx, maxy, maxz) = map.unwrap_or_else(|| viewer.map_size());
	let done = viewer.finished();
	let codebase = viewer.replay().codebase.clone();
	let (fonts, resources) = viewer
		.take_new_resources()
		.into_iter()
		.partition::<Vec<_>, _>(|&(_, kind, _)| kind == replay_format::RESOURCE_FONT);
	let (sound_files, resources) = resources
		.into_iter()
		.partition::<Vec<_>, _>(|&(_, kind, _)| kind == replay_format::RESOURCE_SOUND);
	let without_kind = |list: Vec<(u32, u8, std::sync::Arc<[u8]>)>| {
		list.into_iter().map(|(id, _, bytes)| (id, bytes)).collect()
	};
	FromSource::Progress {
		ticks,
		tick_ms,
		ckeys,
		aliases,
		map: (u32::from(maxx), u32::from(maxy), u32::from(maxz)),
		resources: without_kind(resources),
		fonts: without_kind(fonts),
		codebase,
		icon_pack,
		stored,
		chat: Box::new(chat),
		sounds: Box::new(sounds),
		sound_files: without_kind(sound_files),
		net,
		done,
		warnings,
		read_ms: started.elapsed().as_secs_f64() * 1e3,
	}
}

/// The chat `said` has not carried yet: `Replay`'s chat fields, as they are.
pub(crate) fn new_chat(
	chat: &[ChatLine],
	global_chat: &[usize],
	chat_of: &FastMap<String, Vec<usize>>,
	pictures: &[serde_json::Value],
	said: &mut Said,
) -> NewChat {
	let lines = chat.get(said.chat..).unwrap_or_default().to_vec();
	said.chat = said.chat.max(chat.len());
	let global = global_chat
		.get(said.global_chat..)
		.unwrap_or_default()
		.to_vec();
	said.global_chat = said.global_chat.max(global_chat.len());
	let mut of = Vec::new();
	for (ckey, feed) in chat_of {
		let from = said.chat_of.get(ckey).copied().unwrap_or(0);
		if feed.len() > from {
			of.push((ckey.clone(), feed[from..].to_vec()));
			said.chat_of.insert(ckey.clone(), feed.len());
		}
	}
	let icons = pictures
		.get(said.pictures..)
		.unwrap_or_default()
		.iter()
		.map(|picture| {
			Some(IconPicture {
				icon: picture.get("icon")?.as_u64()?.try_into().ok()?,
				state: picture.get("state")?.as_str()?.to_owned(),
				dir: picture.get("dir")?.as_u64()?.try_into().ok()?,
				frame: picture.get("frame")?.as_u64()?.try_into().ok()?,
			})
		})
		.collect();
	said.pictures = said.pictures.max(pictures.len());
	NewChat {
		lines,
		global,
		of,
		pictures: icons,
	}
}

fn new_sounds(
	sounds: &[SoundLine],
	sounds_of: &FastMap<String, Vec<usize>>,
	said: &mut Said,
) -> NewSounds {
	let lines = sounds.get(said.sounds..).unwrap_or_default().to_vec();
	said.sounds = said.sounds.max(sounds.len());
	let mut of = Vec::new();
	for (ckey, feed) in sounds_of {
		let from = said.sounds_of.get(ckey).copied().unwrap_or(0);
		if feed.len() > from {
			of.push((ckey.clone(), feed[from..].to_vec()));
			said.sounds_of.insert(ckey.clone(), feed.len());
		}
	}
	NewSounds { lines, of }
}

fn answer(viewer: &mut Viewer<Reader>, want: &Want, looks: &mut Looks) -> FromSource {
	let mut worlds = Vec::with_capacity(want.ticks.len());
	let (mut seek_ms, mut world_ms) = (0.0, 0.0);
	for &tick in &want.ticks {
		let started = Instant::now();
		if let Err(err) = viewer.seek(tick) {
			return FromSource::Failed(err);
		}
		let sought = Instant::now();
		let request = Request {
			tick,
			rect: want.rect,
			follow: want.follow.clone(),
			player_planes: want.player_planes,
		};
		worlds.push(world::build(
			viewer.state(),
			viewer.replay(),
			viewer.players(),
			&request,
			looks,
		));
		seek_ms = (sought - started).as_secs_f64() * 1e3;
		world_ms = sought.elapsed().as_secs_f64() * 1e3;
	}
	FromSource::Worlds {
		id: want.id,
		worlds,
		seek_ms,
		world_ms,
		atoms: viewer.state().atoms.len(),
		decode_ms: 0.0,
	}
}

/// The replay worker's start in a browser: `open` is the `File`, or the URL,
/// the UI posted first.
#[cfg(target_arch = "wasm32")]
pub fn work(open: wasm_bindgen::JsValue, early: Vec<wasm_bindgen::JsValue>) {
	use crate::web::worker::{bytes_of, host, post};
	use wasm_bindgen::JsCast;
	let mut sent = replay_format::FastMap::default();
	let mut send = move |message: FromSource| post(&wire::encode(&message, &mut sent));
	let started = Instant::now();
	let fresh = if let Some(url) = open.as_string() {
		Download::start(url, None).map(|download| {
			Fresh::new(
				download.reader(),
				Some(download),
				Said::default(),
				Looks::default(),
				started,
			)
		})
	} else if let Ok(pair) = open.clone().dyn_into::<js_sys::Array>() {
		let url = pair.get(0).as_string().unwrap_or_default();
		let auth = pair.get(1).as_string();
		Download::start(url, auth).map(|download| {
			Fresh::new(
				download.reader(),
				Some(download),
				Said::default(),
				Looks::default(),
				started,
			)
		})
	} else {
		replay_view::web::BlobReader::new(open.unchecked_into())
			.map(|reader| Fresh::new(reader, None, Said::default(), Looks::default(), started))
	};
	match fresh {
		Ok(fresh) => host(
			fresh,
			early,
			|data| {
				postcard::from_bytes(&bytes_of(data))
					.expect("the UI posts what the replay worker reads")
			},
			send,
		),
		Err(err) => send(FromSource::Failed(err)),
	}
}

/// Checks a URL opened from its read-in cache against its bytes once they are
/// all in, and meanwhile tells the UI how far the download is. Bytes that are
/// not what the cache was made from delete it: the host said the file was the
/// same, and it was not.
#[cfg(not(target_arch = "wasm32"))]
fn watch(
	url: String,
	key: String,
	download: Download,
	outbox: Sender<FromSource>,
	wake: Arc<dyn Fn() + Send + Sync>,
) {
	thread::Builder::new()
		.name("cache check".to_owned())
		.spawn(move || {
			let send = |message| {
				let sent = outbox.send(message).is_ok();
				wake();
				sent
			};
			let mut said = None;
			loop {
				if download.closed() {
					return;
				}
				let last = download.last();
				let net = net_of(Some(&download), last, download.first_done());
				if net != said {
					if !send(FromSource::Downloading(net.clone().expect("a download"))) {
						return;
					}
					said = net;
				}
				if last {
					break;
				}
				download.wait_change(Duration::from_millis(250));
			}
			for warning in download.take_warnings() {
				send(FromSource::Note(warning));
			}
			if !download.complete() || download.with_bytes(cache::key) == key {
				return;
			}
			cache::forget_url(&url, &key);
			send(FromSource::Failed(format!(
				"{url} is not the file its read-in cache was made from, though the host says it \
				 is; the cache is gone, so open it again"
			)));
		})
		.expect("the cache check starts");
}

#[cfg(not(target_arch = "wasm32"))]
struct Thread<'a> {
	inbox: &'a Receiver<ToSource>,
	/// Where the snapshot loader sends what it loads: handed to it on the
	/// cached path, dropped before reading in.
	loader: Option<Sender<ToSource>>,
	outbox: &'a Sender<FromSource>,
	wake: Arc<dyn Fn() + Send + Sync>,
	said: Said,
	looks: Looks,
	/// When the file was opened from the cache.
	opened: Option<Instant>,
	use_cache: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl Thread<'_> {
	fn send(&self, message: FromSource) -> bool {
		let sent = self.outbox.send(message).is_ok();
		(self.wake)();
		sent
	}

	fn run(&mut self, path: &Path) -> Result<(), String> {
		let started = Instant::now();
		let bytes: Arc<[u8]> = fs::read(path)
			.map_err(|err| format!("{}: {err}", path.display()))?
			.into();
		let key = cache::key(&bytes);
		let hash_ms = started.elapsed().as_secs_f64() * 1e3;
		let found = if self.use_cache {
			cache::find(&key)
		} else {
			Ok(None)
		};
		let reader = Reader::Whole(Cursor::new(bytes));
		if self.try_cache(&reader, found, started) {
			return Ok(());
		}
		self.send(FromSource::Note(format!(
			"the file's key took {hash_ms:.0} ms"
		)));
		let mut fresh = Fresh::new(
			reader,
			None,
			std::mem::take(&mut self.said),
			std::mem::take(&mut self.looks),
			started,
		);
		fresh.save_as = self.use_cache.then_some(SaveAs::Key(key));
		self.read_in(&mut fresh);
		Ok(())
	}

	/// Reads the download in as it arrives, or opens it from the read-in cache
	/// when the URL's pointer matches what the host says the file is.
	fn run_url(&mut self, url: &str, download: Download) -> Result<(), String> {
		let started = Instant::now();
		let validators = match download.answered() {
			Ok(validators) => validators,
			Err(Fail::AuthRequired) => {
				self.send(FromSource::AuthRequired);
				return Ok(());
			}
			Err(Fail::Other(err)) => return Err(err),
		};
		if self.use_cache
			&& let Some(key) = cache::url_key(url, &validators)
		{
			let found = cache::find(&key);
			// a seek from the cache waits for its bytes, where reading in only
			// ever reads what has arrived
			let waiting = Reader::Growing(download.waiting_reader());
			if let Ok(Some(_)) = &found {
				// the bytes still download, for seeks, but no poll asks for
				// more: only a finished round is cached
				download.finish();
				// the cache's read-in starts from the header, so it has to be
				// in; its length is in its first 16 bytes
				let mut fixed = [0; 16];
				waiting
					.clone()
					.read_exact(&mut fixed)
					.map_err(|err| format!("{url}: {err}"))?;
				download.wait_for(
					u32::from_le_bytes(fixed[12..16].try_into().expect("4 bytes")).into(),
				);
				watch(
					url.to_owned(),
					key.clone(),
					download.clone(),
					self.outbox.clone(),
					self.wake.clone(),
				);
			}
			if self.try_cache(&waiting, found, started) {
				return Ok(());
			}
		}
		let mut fresh = Fresh::new(
			Reader::Growing(download.reader()),
			Some(download),
			std::mem::take(&mut self.said),
			std::mem::take(&mut self.looks),
			started,
		);
		fresh.save_as = self.use_cache.then(|| SaveAs::Url(url.to_owned()));
		self.read_in(&mut fresh);
		Ok(())
	}

	/// Opens from the read-in cache when `found` holds one. False when the file
	/// has to be read in: there is none, or it was broken and is gone.
	fn try_cache(
		&mut self,
		reader: &Reader,
		found: Result<Option<cache::Found>, String>,
		started: Instant,
	) -> bool {
		let err = match found {
			Ok(Some(found)) => {
				let folder = found.folder.clone();
				match self.cached(reader.clone(), found, started) {
					Ok(()) => return true,
					Err(err) => {
						cache::remove(&folder);
						err
					}
				}
			}
			Ok(None) => return false,
			Err(err) => err,
		};
		self.send(FromSource::Note(format!(
			"the read-in cache was broken and is gone, so the file is read in again: {err}"
		)));
		false
	}

	fn read_in(&mut self, fresh: &mut Fresh) {
		// only the cache's snapshot loader sends through this, and a sender
		// left here would keep the inbox open after the UI lets go
		self.loader = None;
		crate::worker::run(fresh, self.inbox, self.outbox, &*self.wake);
	}

	/// Waits for the newest request, taking in the snapshots that load
	/// meanwhile. None when the UI hung up.
	fn take(&mut self, viewer: &mut Viewer<Reader>) -> Result<Option<Want>, String> {
		let mut want = None;
		loop {
			let message = if want.is_none() {
				match self.inbox.recv() {
					Ok(message) => message,
					Err(_) => return Ok(None),
				}
			} else {
				match self.inbox.try_recv() {
					Ok(message) => message,
					Err(_) => break,
				}
			};
			match message {
				ToSource::Want(next) => want = Some(next),
				ToSource::Loaded(loaded) => self.add(viewer, loaded)?,
			}
		}
		Ok(want)
	}

	fn add(
		&mut self,
		viewer: &mut Viewer<Reader>,
		loaded: Result<(usize, Box<Snapshot>), String>,
	) -> Result<(), String> {
		let (_, snapshot) = loaded?;
		viewer.add_snapshot(*snapshot);
		if viewer.pending().next().is_none() {
			let ms = self
				.opened
				.map_or(0.0, |at| at.elapsed().as_secs_f64() * 1e3);
			self.send(FromSource::Note(format!(
				"every cached snapshot loaded {ms:.0} ms after the open"
			)));
		}
		Ok(())
	}

	fn cached(
		&mut self,
		reader: Reader,
		found: cache::Found,
		started: Instant,
	) -> Result<(), String> {
		let mut viewer =
			Viewer::from_cache(reader, found.replay, &found.snapshots, found.resources)?;
		self.opened = Some(started);
		let progress = progress(&mut viewer, &mut self.said, started, Some(found.map), None);
		let read_ms = started.elapsed().as_secs_f64() * 1e3;
		if !self.send(progress) {
			return Ok(());
		}
		self.send(FromSource::Note(format!(
			"opened from the read-in cache in {read_ms:.0} ms; {} snapshots to load",
			found.snapshots.len().saturating_sub(1)
		)));
		let focus = load_snapshots(
			found.folder,
			viewer.pending().collect(),
			// handed over, not copied: once every snapshot has loaded nothing
			// but the UI holds the inbox open, so it closes when the UI lets go
			self.loader
				.take()
				.expect("the loader goes only once reading in starts"),
		);
		loop {
			let Some(mut want) = self.take(&mut viewer)? else {
				return Ok(());
			};
			// a seek whose snapshot is still loading waits for it: one loads in
			// a fraction of a second, reading forward from a farther one can
			// take the whole read-in again. A newer request replaces the one
			// waiting
			loop {
				let last = *want.ticks.last().expect("a request names a tick");
				let _ = focus.send(last);
				if viewer.pending_before(last).is_none() {
					break;
				}
				match self.inbox.recv() {
					Ok(ToSource::Loaded(loaded)) => self.add(&mut viewer, loaded)?,
					Ok(ToSource::Want(next)) => want = next,
					Err(_) => return Ok(()),
				}
			}
			let answer = answer(&mut viewer, &want, &mut self.looks);
			if !self.send(answer) {
				return Ok(());
			}
		}
	}
}

/// The snapshot loader: one thread, loading every pending snapshot, nearest
/// to the tick last asked for first. Returns where to send that tick.
#[cfg(not(target_arch = "wasm32"))]
fn load_snapshots(
	folder: PathBuf,
	mut pending: Vec<(usize, SnapshotInfo)>,
	to: Sender<ToSource>,
) -> Sender<u32> {
	let (focus, ticks) = mpsc::channel::<u32>();
	thread::Builder::new()
		.name("snapshot loader".to_owned())
		.spawn(move || {
			let mut at = 0;
			while !pending.is_empty() {
				while let Ok(tick) = ticks.try_recv() {
					at = tick;
				}
				// the one a seek to `at` restores from first, then outward
				let next = pending
					.iter()
					.enumerate()
					.min_by_key(|(_, (_, info))| (info.tick > at, info.tick.abs_diff(at)))
					.map(|(i, _)| i)
					.expect("not empty");
				let (index, _) = pending.swap_remove(next);
				let loaded = cache::load_snapshot(&folder, index)
					.map(|snapshot| (index, Box::new(snapshot)));
				let failed = loaded.is_err();
				if to.send(ToSource::Loaded(loaded)).is_err() || failed {
					return;
				}
			}
		})
		.expect("the snapshot loader starts");
	focus
}
