//! The icon worker: decodes the icons the World on screen lacks, through
//! replay-view's own decoder, visible icons first. Some icons made at run
//! time take seconds to rebuild; in a worker of their own they only hold up
//! their own sprites, never a seek or the reading in.
//!
//! A round whose compiled icons were moved into an icon pack names them in
//! `Stored` entries; the worker reads one out of the pack the first time an
//! icon needs it, so only icons that get drawn are read.

use crate::{
	icon_store::{self, IconStore},
	pack_url::{self, RangeReader, RangeSupport},
	sheets::{Sheet, icon_bytes},
	wire,
	worker::{Link, Worker},
};
use dmi::icon::Icon;
use replay_format::{FastMap, FastSet, ddmi, pack};
use replay_view::{IconCache, Stored, decode_icon};
use serde::{Deserialize, Serialize};
use std::{
	collections::VecDeque,
	sync::{
		Arc, Mutex, PoisonError,
		atomic::{AtomicUsize, Ordering},
	},
	time::Duration,
};
use web_time::Instant;

/// An icon as the UI holds it. One not in the map has not come yet.
pub enum IconSlot {
	Ready(Arc<Sheet>),
	Failed(String),
}

/// Decoded icons kept in the icon worker for rebuilding others from. Over
/// it, the ones asked for longest ago go, and are decoded again if needed.
const DECODED_BUDGET: usize = 1 << 30;

#[derive(Serialize, Deserialize)]
pub enum ToIcons {
	/// Resource bytes as reading in meets them, for the open file.
	Resources(
		u64,
		#[serde(with = "wire::resources")] Vec<(u32, Arc<[u8]>)>,
	),
	/// Where in the icon pack these resources' bytes are.
	Stored(u64, Vec<Stored>),
	/// Newly requested icons.
	Want(u64, Vec<u32>),
	/// Replace the priority set without requesting queued icons again.
	Visible(u64, Vec<u32>),
	/// Reading in is over, so an icon with no bytes yet never gets any.
	Finished(u64),
	/// The icon pack to read them from, replacing any before. In a browser it
	/// crosses as a raw message, since postcard cannot carry a `Blob`. Last:
	/// a skipped variant shifts the numbers postcard reads the ones after it by
	#[serde(skip)]
	Pack(u64, PackAt),
}

/// Where the icon pack is: a path or a URL on the desktop, and in a browser a
/// `Blob`, a URL string, or `[url, authorization]`.
#[cfg(not(target_arch = "wasm32"))]
pub enum PackAt {
	Path(std::path::PathBuf),
	Url { url: String, auth: Option<String> },
}
#[cfg(target_arch = "wasm32")]
pub type PackAt = wasm_bindgen::JsValue;

trait ReadSeek: std::io::Read + std::io::Seek {}
impl<T: std::io::Read + std::io::Seek> ReadSeek for T {}

type PackReader = Box<dyn ReadSeek>;

/// A pack read from a URL, for `Prefetch` to ask for ranges of.
struct Remote {
	url: String,
	auth: Option<String>,
	support: RangeSupport,
}

fn open_url(url: String, auth: Option<String>) -> (PackReader, Option<Remote>) {
	let reader = RangeReader::new(url.clone(), auth.clone());
	let support = reader.support();
	(Box::new(reader), Some(Remote { url, auth, support }))
}

#[cfg(not(target_arch = "wasm32"))]
fn open_pack(at: &PackAt) -> Result<(PackReader, Option<Remote>), String> {
	match at {
		PackAt::Path(path) => std::fs::File::open(path)
			.map(|file| (Box::new(file) as PackReader, None))
			.map_err(|err| format!("{}: {err}", path.display())),
		PackAt::Url { url, auth } => Ok(open_url(url.clone(), auth.clone())),
	}
}

#[cfg(target_arch = "wasm32")]
fn open_pack(at: &PackAt) -> Result<(PackReader, Option<Remote>), String> {
	use wasm_bindgen::JsCast;
	if let Some(url) = at.as_string() {
		return Ok(open_url(url, None));
	}
	if let Ok(pair) = at.clone().dyn_into::<js_sys::Array>() {
		let url = pair.get(0).as_string().unwrap_or_default();
		let auth = pair.get(1).as_string();
		return Ok(open_url(url, auth));
	}
	replay_view::web::BlobReader::new(at.clone().unchecked_into())
		.map(|reader| (Box::new(reader) as PackReader, None))
}

/// Requests a remote pack may have running at once.
const PREFETCH_REQUESTS: usize = 6;
/// How far down the queue icons are asked for ahead of their turn.
const PREFETCH_AHEAD: usize = 48;
/// Icons this close in the pack share a request, the bytes between them thrown
/// away.
const PREFETCH_GAP: u64 = 64 << 10;
/// The most one request asks for.
const PREFETCH_SPAN: u64 = 1 << 20;

type Fetched = FastMap<u32, Result<Vec<u8>, String>>;

/// Icons asked of a remote pack ahead of their turn, a few requests at a time,
/// so their round trips overlap instead of each waiting on the last. It starts
/// once the reader has seen the host answer a range, since a host that sends
/// the whole pack is read from that.
#[derive(Default)]
struct Prefetch {
	/// What came back, by resource id, until `read` takes it.
	done: Arc<Mutex<Fetched>>,
	/// Asked for and not taken yet.
	asked: FastSet<u32>,
	running: Arc<AtomicUsize>,
}

/// Only a URL's icons are kept on disk: a pack file or a dropped `Blob` is
/// already on this machine.
#[cfg(not(target_arch = "wasm32"))]
fn is_url(at: &PackAt) -> bool {
	matches!(at, PackAt::Url { .. })
}

#[cfg(target_arch = "wasm32")]
fn is_url(at: &PackAt) -> bool {
	use wasm_bindgen::JsCast;
	at.as_string().is_some() || at.is_instance_of::<js_sys::Array>()
}

#[derive(Serialize, Deserialize)]
pub struct Decoded {
	file: u64,
	id: u32,
	#[serde(with = "wire::icon")]
	made: Result<Arc<Icon>, String>,
	ms: f64,
	/// How many packs the worker had been handed: a failure made before the
	/// newest one may be what that pack fixes.
	packs: u32,
	/// The failure was reading the pack, not decoding the icon.
	pack_failed: bool,
}

/// The UI's end of the icon worker.
pub struct Icons {
	link: Option<Link<ToIcons, Decoded>>,
	/// The open file's number: an answer about another one is dropped.
	pub file: u64,
	pub slots: FastMap<u32, IconSlot>,
	asked: FastMap<u32, ()>,
	visible: FastSet<u32>,
	pub decode_ms: f64,
	pub decoded: u64,
	/// Packs handed to the worker for this file.
	packs: u32,
	/// Why the newest pack could not be read, for the UI to say.
	pub pack_error: Option<String>,
}

impl Icons {
	/// `cache` has the desktop's icon worker keep URL pack icons on disk. A
	/// browser's always does, from the worker itself.
	pub fn start(wake: impl Fn() + Send + 'static, cache: bool) -> Self {
		Self {
			link: Some(spawn(wake, cache)),
			file: 0,
			slots: FastMap::default(),
			asked: FastMap::default(),
			visible: FastSet::default(),
			decode_ms: 0.0,
			decoded: 0,
			packs: 0,
			pack_error: None,
		}
	}

	/// Inert stand-in while the real `Icons` handle is lent to an in-app
	/// export.
	pub fn empty() -> Self {
		Self {
			link: None,
			file: 0,
			slots: FastMap::default(),
			asked: FastMap::default(),
			visible: FastSet::default(),
			decode_ms: 0.0,
			decoded: 0,
			packs: 0,
			pack_error: None,
		}
	}

	/// A new file: everything held belongs to the old one.
	pub fn open(&mut self, file: u64) {
		self.file = file;
		self.slots.clear();
		self.asked.clear();
		self.visible.clear();
		self.packs = 0;
		self.pack_error = None;
	}

	pub fn resources(&self, resources: Vec<(u32, Arc<[u8]>)>) {
		if !resources.is_empty()
			&& let Some(link) = &self.link
		{
			link.send(ToIcons::Resources(self.file, resources));
		}
	}

	pub fn stored(&self, stored: Vec<Stored>) {
		if !stored.is_empty()
			&& let Some(link) = &self.link
		{
			link.send(ToIcons::Stored(self.file, stored));
		}
	}

	/// Hands over the icon pack, and forgets every icon that failed so the
	/// ones it holds are asked for again.
	pub fn pack(&mut self, at: PackAt) {
		let Some(link) = &self.link else {
			return;
		};
		self.packs += 1;
		self.pack_error = None;
		self.slots
			.retain(|_, slot| !matches!(slot, IconSlot::Failed(_)));
		#[cfg(not(target_arch = "wasm32"))]
		link.send(ToIcons::Pack(self.file, at));
		#[cfg(target_arch = "wasm32")]
		link.post(&js_sys::Array::of2(&(self.file as f64).into(), &at));
	}

	pub fn finished(&self) {
		if let Some(link) = &self.link {
			link.send(ToIcons::Finished(self.file));
		}
	}

	// A pan inside the buffered map can change priority without a single new
	// request.
	pub fn prioritize(&mut self, visible: FastSet<u32>) {
		if visible == self.visible {
			return;
		}
		if let Some(link) = &self.link {
			link.send(ToIcons::Visible(
				self.file,
				visible.iter().copied().collect(),
			));
		}
		self.visible = visible;
	}

	/// Asks for every icon in `wanted` not held or asked for already.
	pub fn want(&mut self, wanted: impl IntoIterator<Item = u32>) {
		let Some(link) = &self.link else {
			return;
		};
		let new: Vec<u32> = wanted
			.into_iter()
			.filter(|id| !self.slots.contains_key(id) && !self.asked.contains_key(id))
			.collect();
		if new.is_empty() {
			return;
		}
		for &id in &new {
			self.asked.insert(id, ());
		}
		link.send(ToIcons::Want(self.file, new));
	}

	/// Takes in what the worker finished. Returns whether anything came.
	pub fn take(&mut self) -> bool {
		let Some(link) = &self.link else {
			return false;
		};
		let rx = &link.from;
		let mut finished = Vec::new();
		while let Ok(done) = rx.try_recv() {
			finished.push(done);
		}
		let mut any = false;
		for done in finished {
			any |= self.accept(done);
		}
		any
	}

	/// Blocks until the worker finishes one more icon, then takes in the rest.
	#[cfg(not(target_arch = "wasm32"))]
	pub fn wait(&mut self) {
		let Some(link) = &self.link else {
			return;
		};
		if let Ok(done) = link.from.recv() {
			self.accept(done);
		}
		self.take();
	}

	fn accept(&mut self, done: Decoded) -> bool {
		if done.file != self.file {
			return false;
		}
		self.asked.remove(&done.id);
		self.visible.remove(&done.id);
		// asked again by the next `want`, now the newer pack is there
		if done.made.is_err() && done.packs < self.packs {
			return true;
		}
		if done.pack_failed
			&& let Err(err) = &done.made
		{
			self.pack_error = Some(err.clone());
		}
		self.decode_ms += done.ms;
		self.decoded += 1;
		let slot = match done.made {
			Ok(icon) => IconSlot::Ready(Arc::new(Sheet::new(icon))),
			Err(err) => IconSlot::Failed(err),
		};
		self.slots.insert(done.id, slot);
		true
	}

	/// Keeps only the icons `used` names. The rest are asked for again if a
	/// later World needs them.
	pub fn keep(&mut self, used: impl Fn(u32) -> bool) {
		self.slots.retain(|&id, _| used(id));
	}

	pub fn waiting(&self) -> usize {
		self.asked.len()
	}

	pub fn bytes(&self) -> usize {
		self.slots
			.values()
			.map(|slot| match slot {
				IconSlot::Ready(sheet) => sheet.bytes(),
				IconSlot::Failed(_) => 0,
			})
			.sum()
	}
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn(wake: impl Fn() + Send + 'static, cache: bool) -> Link<ToIcons, Decoded> {
	let (to, inbox) = std::sync::mpsc::channel();
	let (outbox, from) = std::sync::mpsc::channel();
	std::thread::Builder::new()
		.name("icons".to_owned())
		.spawn(move || {
			let store = cache
				.then(|| {
					icon_store::open_file()
						.inspect_err(|err| {
							icon_store::warn(&format!("the icon cache was not opened: {err}"));
						})
						.ok()
				})
				.flatten();
			crate::worker::run(&mut IconWorker::with_store(store), &inbox, &outbox, &wake)
		})
		.expect("the icon thread starts");
	Link::new(to, from)
}

#[cfg(target_arch = "wasm32")]
fn spawn(wake: impl Fn() + Send + 'static, _cache: bool) -> Link<ToIcons, Decoded> {
	Link::spawn(
		"icons",
		|bytes| postcard::from_bytes(bytes).expect("the icon worker posts what the UI reads"),
		wake,
	)
}

#[derive(Default)]
pub struct IconWorker {
	file: u64,
	resources: FastMap<u32, Arc<[u8]>>,
	cache: IconCache,
	asked_at: FastMap<u32, u64>,
	clock: u64,
	queue: VecDeque<u32>,
	visible: FastSet<u32>,
	finished: bool,
	stored: FastMap<u32, Stored>,
	pack: Option<PackAt>,
	/// Opened the first time an icon needs it.
	reader: Option<Result<PackReader, String>>,
	remote: Option<Remote>,
	prefetch: Prefetch,
	packs: u32,
	/// Kept across files: it is the machine's, not the recording's.
	store: Option<IconStore>,
}

impl IconWorker {
	pub fn with_store(store: Option<IconStore>) -> Self {
		Self {
			store,
			..Self::default()
		}
	}

	fn can_decode(&self, id: u32) -> bool {
		// a stored icon waits for its prefetch rather than blocking on a request of its
		// own
		if self.prefetching()
			&& let Some(stored) = self.stored.get(&id)
			&& !self.resources.contains_key(&id)
			&& !self
				.store
				.as_ref()
				.is_some_and(|store| store.has(&stored.hash))
		{
			return self.prefetch_done().contains_key(&id);
		}
		self.finished || self.resources.contains_key(&id) || self.stored.contains_key(&id)
	}

	fn prefetching(&self) -> bool {
		self.remote
			.as_ref()
			.is_some_and(|remote| remote.support.load(Ordering::Relaxed) == pack_url::RANGES)
	}

	fn prefetch_done(&self) -> std::sync::MutexGuard<'_, Fetched> {
		self.prefetch
			.done
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
	}

	/// Asks for the stored icons nearest their turn, visible ones first, in as
	/// few requests as their places in the pack allow.
	fn plan(&mut self) {
		if !self.prefetching() || self.prefetch.running.load(Ordering::Relaxed) >= PREFETCH_REQUESTS
		{
			return;
		}
		let picks: Vec<Stored> = {
			let done = self.prefetch_done();
			let wanted = |id: &u32| {
				let stored = self.stored.get(id)?;
				(!self.resources.contains_key(id)
					&& !self.prefetch.asked.contains(id)
					&& !done.contains_key(id)
					&& !self
						.store
						.as_ref()
						.is_some_and(|store| store.has(&stored.hash)))
				.then_some(*stored)
			};
			let visible = self.queue.iter().filter(|id| self.visible.contains(id));
			let rest = self.queue.iter().filter(|id| !self.visible.contains(id));
			let mut seen = FastSet::default();
			visible
				.chain(rest)
				.filter(|id| seen.insert(**id))
				.filter_map(wanted)
				.take(PREFETCH_AHEAD)
				.collect()
		};
		let mut by_offset = picks.clone();
		by_offset.sort_by_key(|stored| stored.offset);
		let end = |stored: &Stored| stored.offset + u64::from(stored.len);
		let mut taken = FastSet::default();
		for first in &picks {
			if self.prefetch.running.load(Ordering::Relaxed) >= PREFETCH_REQUESTS {
				break;
			}
			if taken.contains(&first.id) {
				continue;
			}
			let at = by_offset
				.iter()
				.position(|stored| stored.id == first.id)
				.expect("picked above");
			let (mut lo, mut hi) = (at, at);
			let (mut start, mut stop) = (by_offset[at].offset, end(&by_offset[at]));
			while let Some(next) = by_offset.get(hi + 1)
				&& !taken.contains(&next.id)
				&& next.offset <= stop + PREFETCH_GAP
				&& end(next).max(stop) - start <= PREFETCH_SPAN
			{
				hi += 1;
				stop = stop.max(end(next));
			}
			while lo > 0
				&& let Some(prev) = by_offset.get(lo - 1)
				&& !taken.contains(&prev.id)
				&& end(prev) + PREFETCH_GAP >= start
				&& stop.max(end(prev)) - prev.offset <= PREFETCH_SPAN
			{
				lo -= 1;
				start = prev.offset;
				stop = stop.max(end(prev));
			}
			let group: Vec<Stored> = by_offset[lo..=hi].to_vec();
			for stored in &group {
				taken.insert(stored.id);
				self.prefetch.asked.insert(stored.id);
			}
			let Some(remote) = &self.remote else {
				return;
			};
			let (done, running) = (self.prefetch.done.clone(), self.prefetch.running.clone());
			running.fetch_add(1, Ordering::Relaxed);
			pack_url::fetch_range(
				remote.url.clone(),
				remote.auth.clone(),
				start,
				(stop - start) as usize,
				move |result| {
					let mut done = done.lock().unwrap_or_else(PoisonError::into_inner);
					for stored in &group {
						let at = (stored.offset - start) as usize;
						let piece = match &result {
							Ok(bytes) => Ok(bytes[at..at + stored.len as usize].to_vec()),
							Err(err) => Err(err.clone()),
						};
						done.insert(stored.id, piece);
					}
					running.fetch_sub(1, Ordering::Relaxed);
				},
			);
		}
	}

	/// The bytes a prefetch brought for `stored`, if they came and are the icon
	/// it names. A failed or wrong one is read again the slow way, which says
	/// what went wrong.
	fn take_prefetched(&mut self, stored: &Stored) -> Option<Vec<u8>> {
		let fetched = self.prefetch_done().remove(&stored.id)?;
		self.prefetch.asked.remove(&stored.id);
		fetched
			.ok()
			.filter(|bytes| pack::hash(bytes) == stored.hash)
	}

	/// Reads out of the pack every stored icon decoding `id` needs: `id`
	/// itself, and each icon an op list it reaches names. `decode_icon` only
	/// borrows bytes, so it cannot fetch part-way.
	fn load(&mut self, id: u32) -> Result<(), String> {
		if self.stored.is_empty() {
			return Ok(());
		}
		let mut todo = vec![id];
		let mut seen = FastSet::default();
		while let Some(id) = todo.pop() {
			if !seen.insert(id) {
				continue;
			}
			let bytes = match (self.resources.get(&id), self.stored.get(&id)) {
				(Some(bytes), _) => bytes.clone(),
				(None, Some(&stored)) => {
					let bytes: Arc<[u8]> = self.read(&stored)?.into();
					self.resources.insert(id, bytes.clone());
					bytes
				}
				// decode_icon says which one is missing
				(None, None) => continue,
			};
			if ddmi::is_ddmi(&bytes)
				&& let Ok(ops) = ddmi::parse(&bytes)
			{
				todo.extend(ddmi::refs(&ops));
			}
		}
		Ok(())
	}

	fn read(&mut self, stored: &Stored) -> Result<Vec<u8>, String> {
		// before the pack is looked for, so a kept icon draws without it
		if let Some(bytes) = self
			.store
			.as_mut()
			.and_then(|store| store.get(&stored.hash))
		{
			return Ok(bytes);
		}
		let Some(at) = &self.pack else {
			return Err("its icon pack is not here".to_owned());
		};
		let url = is_url(at);
		let bytes = match self.take_prefetched(stored) {
			Some(bytes) => bytes,
			None => {
				if self.reader.is_none() {
					let Some(at) = &self.pack else {
						return Err("its icon pack is not here".to_owned());
					};
					self.reader = Some(open_pack(at).map(|(reader, remote)| {
						self.remote = remote;
						reader
					}));
				}
				let reader = self
					.reader
					.as_mut()
					.expect("opened above")
					.as_mut()
					.map_err(|err| err.clone())?;
				pack::read_verified(reader, stored.offset, stored.len, &stored.hash)
					.map_err(|err| format!("icon {}: {err}", stored.id))?
			}
		};
		if url
			&& let Some(store) = &mut self.store
			&& let Err(err) = store.put(&stored.hash, &bytes)
		{
			icon_store::warn(&format!("the icon cache stopped working: {err}"));
			self.store = None;
		}
		Ok(bytes)
	}
}

impl Worker for IconWorker {
	type From = Decoded;
	type To = ToIcons;

	/// While a prefetch is out, look again soon: nothing announces its bytes
	/// arriving.
	fn idle(&self) -> Option<Duration> {
		(!self.prefetch.asked.is_empty()).then_some(Duration::from_millis(10))
	}

	fn take(&mut self, message: ToIcons) {
		let of = match &message {
			ToIcons::Resources(of, _)
			| ToIcons::Stored(of, _)
			| ToIcons::Pack(of, _)
			| ToIcons::Visible(of, _)
			| ToIcons::Want(of, _)
			| ToIcons::Finished(of) => *of,
		};
		if of != self.file {
			*self = Self {
				file: of,
				store: self.store.take(),
				..Self::default()
			};
		}
		match message {
			ToIcons::Resources(_, list) => self.resources.extend(list),
			ToIcons::Stored(_, list) => self
				.stored
				.extend(list.into_iter().map(|stored| (stored.id, stored))),
			ToIcons::Pack(_, at) => {
				self.pack = Some(at);
				self.reader = None;
				self.remote = None;
				self.prefetch = Prefetch::default();
				self.packs += 1;
			}
			ToIcons::Visible(_, ids) => {
				self.visible.clear();
				self.visible.extend(ids);
			}
			ToIcons::Want(_, ids) => {
				for &id in ids.iter().rev() {
					self.queue.push_front(id);
				}
			}
			ToIcons::Finished(_) => self.finished = true,
		}
	}

	/// Decodes one icon. One asked for before its Resource record was read
	/// waits for its bytes.
	fn step(&mut self, send: &mut dyn FnMut(Decoded)) -> bool {
		self.plan();
		let priority = self.queue.iter().position(|&id| {
			(self.visible.is_empty() || self.visible.contains(&id)) && self.can_decode(id)
		});
		let Some(at) = priority.or_else(|| self.queue.iter().position(|&id| self.can_decode(id)))
		else {
			return false;
		};
		let id = self.queue.remove(at).expect("found above");
		self.visible.remove(&id);
		self.clock += 1;
		self.asked_at.insert(id, self.clock);
		let started = Instant::now();
		// not through decode_icon, whose cache would keep the failure after a
		// pack that fixes it arrives
		let loaded = self.load(id);
		let pack_failed = loaded.is_err();
		let made = loaded.and_then(|()| {
			let resources = &self.resources;
			decode_icon(
				id,
				&|id| resources.get(&id).map(|bytes| &bytes[..]),
				&mut self.cache,
			)
		});
		let ms = started.elapsed().as_secs_f64() * 1e3;
		trim(&mut self.cache, &self.asked_at);
		send(Decoded {
			file: self.file,
			id,
			made,
			ms,
			packs: self.packs,
			pack_failed,
		});
		true
	}
}

/// Drops the decoded icons asked for longest ago until the cache fits its
/// budget.
fn trim(cache: &mut IconCache, asked_at: &FastMap<u32, u64>) {
	let size = |cache: &IconCache| -> usize {
		cache
			.values()
			.filter_map(|made| made.as_ref().ok())
			.map(|icon| icon_bytes(icon))
			.sum()
	};
	let mut total = size(cache);
	if total <= DECODED_BUDGET {
		return;
	}
	let mut oldest: Vec<(u64, u32)> = cache
		.keys()
		.map(|&id| (asked_at.get(&id).copied().unwrap_or(0), id))
		.collect();
	oldest.sort_unstable();
	for (_, id) in oldest {
		if total <= DECODED_BUDGET {
			break;
		}
		if let Some(Ok(icon)) = cache.remove(&id) {
			total -= icon_bytes(&icon);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use replay_format::{Record, chunk::ChunkReader};
	use std::{fs::File, io::BufReader, process};

	#[test]
	fn panning_promotes_pending_icons_and_skips_missing_bytes() {
		let mut worker = IconWorker::default();
		worker.take(ToIcons::Want(0, vec![1, 2, 3]));
		worker.take(ToIcons::Visible(0, vec![1, 2]));
		worker.take(ToIcons::Visible(0, vec![3, 4]));
		worker.take(ToIcons::Want(0, vec![4, 5]));
		worker.take(ToIcons::Resources(
			0,
			[1, 2, 3, 5].map(|id| (id, Arc::from([]))).into(),
		));
		let mut order = Vec::new();
		while worker.step(&mut |decoded| order.push(decoded.id)) {}
		assert_eq!(order, [3, 5, 1, 2]);
		assert_eq!(worker.queue, [4]);
	}

	/// The filters fixture's compiled icon 0, and its run-time icon 2: an op
	/// list built from icon 0.
	fn fixture() -> (Vec<u8>, Vec<u8>) {
		let path = concat!(
			env!("CARGO_MANIFEST_DIR"),
			"/../replay-recorder/test/filters/filters.replay"
		);
		let (_, mut reader) = ChunkReader::new(BufReader::new(File::open(path).unwrap())).unwrap();
		let mut found = FastMap::default();
		while let Some(chunk) = reader.next_chunk().unwrap() {
			for record in chunk {
				if let Record::Resource { id, bytes, .. } = record {
					found.insert(id, bytes);
				}
			}
		}
		(found.remove(&0).unwrap(), found.remove(&2).unwrap())
	}

	/// Asked for before anything drew its source, so nothing loaded that yet.
	#[test]
	#[ignore = "needs a recording from tools/replay-viewer/check_demo.ps1 -Scene filters"]
	fn an_op_list_asked_for_first_reads_its_stored_source_out_of_the_pack() {
		let (compiled, op_list) = fixture();
		assert!(ddmi::is_ddmi(&op_list));
		let mut bytes = Vec::new();
		pack::write_start(&mut bytes).unwrap();
		let at = bytes.len() as u64;
		let offset = pack::append(&mut bytes, at, &compiled).unwrap();
		let path = std::env::temp_dir().join(format!("icons-test-{}.pack", process::id()));
		std::fs::write(&path, &bytes).unwrap();

		let mut worker = IconWorker::default();
		worker.take(ToIcons::Stored(0, vec![Stored {
			id: 0,
			hash: pack::hash(&compiled),
			offset,
			len: compiled.len() as u32,
		}]));
		worker.take(ToIcons::Pack(0, PackAt::Path(path.clone())));
		worker.take(ToIcons::Resources(0, vec![(2, op_list.into())]));
		worker.take(ToIcons::Want(0, vec![2]));
		let mut made = Vec::new();
		assert!(worker.step(&mut |decoded| made.push(decoded)));
		std::fs::remove_file(&path).unwrap();
		assert_eq!(made[0].id, 2);
		assert!(made[0].made.is_ok(), "{:?}", made[0].made.as_ref().err());
	}
}
