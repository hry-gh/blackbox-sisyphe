//! A disk cache of icon pack icons read from a URL, so the next visit or run
//! takes them from disk instead of asking the host again. One file, entries
//! only ever appended, each found by the SHA-256 of its bytes: a pack that
//! grows or is rebuilt cannot make an entry stale, and a flipped bit shows as
//! a hash mismatch and a miss, never as a wrong icon.
//!
//! The file is a magic and a format version, then entries of a 32-byte hash,
//! a `u32` length and that many bytes.

use replay_format::{FastMap, pack};
use std::io;

const MAGIC: [u8; 8] = *b"byondicc";
const VERSION: u32 = 1;
/// Where the first entry starts.
const START: u64 = 12;
/// An entry's hash and length, in front of its bytes.
const ENTRY_HEAD: u64 = 36;
/// Past this the whole file starts over. Dropping single entries would mean
/// rewriting the file, and what is drawn is asked for again anyway.
const CAP: u64 = 512 << 20;

/// What the store needs of a file. The desktop's is a `std::fs::File`, the
/// browser's an OPFS sync access handle, which has no seek.
pub trait StoreFile {
	fn len(&self) -> io::Result<u64>;
	/// Fills `buf` from `pos` or fails.
	fn read_at(&self, pos: u64, buf: &mut [u8]) -> io::Result<()>;
	/// Writes `bytes` at `pos`, and has them stay if the page closes.
	fn write_at(&self, pos: u64, bytes: &[u8]) -> io::Result<()>;
	fn truncate(&self, len: u64) -> io::Result<()>;
}

#[cfg(not(target_arch = "wasm32"))]
impl StoreFile for std::fs::File {
	fn len(&self) -> io::Result<u64> {
		Ok(self.metadata()?.len())
	}

	fn read_at(&self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
		use io::{Read, Seek, SeekFrom};
		let mut file = self;
		file.seek(SeekFrom::Start(pos))?;
		file.read_exact(buf)
	}

	// no fsync: a write a crash loses is a torn end `open` cuts off
	fn write_at(&self, pos: u64, bytes: &[u8]) -> io::Result<()> {
		use io::{Seek, SeekFrom, Write};
		let mut file = self;
		file.seek(SeekFrom::Start(pos))?;
		file.write_all(bytes)
	}

	fn truncate(&self, len: u64) -> io::Result<()> {
		self.set_len(len)
	}
}

pub struct IconStore {
	file: Box<dyn StoreFile>,
	/// Where each icon's bytes start, and how many there are.
	entries: FastMap<[u8; 32], (u64, u32)>,
	/// Where the next entry goes.
	end: u64,
}

impl IconStore {
	/// Reads the file's entries in. A file of another format is emptied, and a
	/// last entry cut short by a closed page is cut off.
	pub fn open(file: Box<dyn StoreFile>) -> io::Result<Self> {
		let size = file.len()?;
		let mut head = [0; START as usize];
		let known = size >= START && {
			file.read_at(0, &mut head)?;
			head[..8] == MAGIC && head[8..] == VERSION.to_le_bytes()
		};
		if !known {
			let mut store = Self {
				file,
				entries: FastMap::default(),
				end: START,
			};
			store.start_over()?;
			return Ok(store);
		}
		let mut entries = FastMap::default();
		let mut end = START;
		while end + ENTRY_HEAD <= size {
			let mut head = [0; ENTRY_HEAD as usize];
			file.read_at(end, &mut head)?;
			let len = u32::from_le_bytes(head[32..].try_into().expect("four bytes"));
			let next = end + ENTRY_HEAD + u64::from(len);
			if next > size {
				break;
			}
			let hash = head[..32].try_into().expect("thirty-two bytes");
			entries.insert(hash, (end + ENTRY_HEAD, len));
			end = next;
		}
		if end < size {
			file.truncate(end)?;
		}
		Ok(Self { file, entries, end })
	}

	fn start_over(&mut self) -> io::Result<()> {
		self.file.truncate(0)?;
		let mut head = Vec::from(MAGIC);
		head.extend(VERSION.to_le_bytes());
		self.file.write_at(0, &head)?;
		self.entries.clear();
		self.end = START;
		Ok(())
	}

	/// The icon with this hash, if kept and still intact.
	pub fn has(&self, hash: &[u8; 32]) -> bool {
		self.entries.contains_key(hash)
	}

	pub fn get(&mut self, hash: &[u8; 32]) -> Option<Vec<u8>> {
		let &(pos, len) = self.entries.get(hash)?;
		let mut bytes = vec![0; len as usize];
		if self.file.read_at(pos, &mut bytes).is_err() || pack::hash(&bytes) != *hash {
			self.entries.remove(hash);
			return None;
		}
		Some(bytes)
	}

	/// Keeps an icon whose hash the caller has already checked.
	pub fn put(&mut self, hash: &[u8; 32], bytes: &[u8]) -> io::Result<()> {
		if self.entries.contains_key(hash) {
			return Ok(());
		}
		let size = ENTRY_HEAD + bytes.len() as u64;
		if self.end + size > CAP {
			self.start_over()?;
		}
		let mut entry = Vec::with_capacity(size as usize);
		entry.extend(hash);
		entry.extend((bytes.len() as u32).to_le_bytes());
		entry.extend(bytes);
		self.file.write_at(self.end, &entry)?;
		self.entries
			.insert(*hash, (self.end + ENTRY_HEAD, bytes.len() as u32));
		self.end += size;
		Ok(())
	}
}

/// Opens the desktop's icon cache, `icons.bin` beside the read-in cache's
/// folder (not in it, so its trimming never sees the file). One viewer holds
/// it at a time: a second gets an error and runs without a cache.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_file() -> Result<IconStore, String> {
	use std::fs::{self, OpenOptions, TryLockError};
	let path = crate::cache::root()
		.ok_or("there is no cache folder")?
		.with_file_name("icons.bin");
	let failed = |err: &dyn std::fmt::Display| format!("{}: {err}", path.display());
	if let Some(folder) = path.parent() {
		fs::create_dir_all(folder).map_err(|err| failed(&err))?;
	}
	let file = OpenOptions::new()
		.read(true)
		.write(true)
		.create(true)
		.truncate(false)
		.open(&path)
		.map_err(|err| failed(&err))?;
	file.try_lock().map_err(|err| match err {
		TryLockError::WouldBlock => failed(&"another viewer has it open"),
		TryLockError::Error(err) => failed(&err),
	})?;
	IconStore::open(Box::new(file)).map_err(|err| failed(&err))
}

/// Says the cache is not working, where a person can see it.
pub fn warn(message: &str) {
	#[cfg(target_arch = "wasm32")]
	web_sys::console::warn_1(&message.into());
	#[cfg(not(target_arch = "wasm32"))]
	eprintln!("{message}");
}

#[cfg(test)]
mod tests {
	use super::{CAP, ENTRY_HEAD, IconStore, START};
	use replay_format::pack;
	use std::{fs, path::PathBuf};

	/// A cache file that is deleted when the test is done.
	struct Scratch(PathBuf);

	impl Scratch {
		fn new(name: &str) -> Self {
			let path =
				std::env::temp_dir().join(format!("icon-store-{}-{name}", std::process::id()));
			let _ = fs::remove_file(&path);
			Self(path)
		}

		fn open(&self) -> IconStore {
			let file = fs::OpenOptions::new()
				.read(true)
				.write(true)
				.create(true)
				.truncate(false)
				.open(&self.0)
				.expect("the scratch file opens");
			IconStore::open(Box::new(file)).expect("the store opens")
		}
	}

	impl Drop for Scratch {
		fn drop(&mut self) {
			let _ = fs::remove_file(&self.0);
		}
	}

	#[test]
	fn what_was_put_is_there_after_a_reopen() {
		let scratch = Scratch::new("reopen");
		let (a, b) = (b"first icon".to_vec(), b"second".to_vec());
		let mut store = scratch.open();
		store.put(&pack::hash(&a), &a).unwrap();
		store.put(&pack::hash(&b), &b).unwrap();
		drop(store);
		let mut store = scratch.open();
		assert_eq!(store.get(&pack::hash(&a)), Some(a));
		assert_eq!(store.get(&pack::hash(&b)), Some(b));
		assert_eq!(store.get(&pack::hash(b"never put")), None);
	}

	#[test]
	fn a_last_entry_cut_short_is_dropped_and_the_rest_kept() {
		let scratch = Scratch::new("torn");
		let (a, b) = (b"kept".to_vec(), b"cut off".to_vec());
		let kept_len = START + ENTRY_HEAD + a.len() as u64;
		let mut store = scratch.open();
		store.put(&pack::hash(&a), &a).unwrap();
		store.put(&pack::hash(&b), &b).unwrap();
		drop(store);
		let size = fs::metadata(&scratch.0).unwrap().len();
		fs::OpenOptions::new()
			.write(true)
			.open(&scratch.0)
			.unwrap()
			.set_len(size - 3)
			.unwrap();
		let mut store = scratch.open();
		assert_eq!(store.get(&pack::hash(&a)), Some(a));
		assert_eq!(store.get(&pack::hash(&b)), None);
		// left in place, the stub would be read as the start of an entry once a
		// later put wrote less over it
		assert_eq!(fs::metadata(&scratch.0).unwrap().len(), kept_len);
	}

	#[test]
	fn a_flipped_byte_is_a_miss() {
		let scratch = Scratch::new("flipped");
		let icon = b"a compiled icon".to_vec();
		let mut store = scratch.open();
		store.put(&pack::hash(&icon), &icon).unwrap();
		drop(store);
		let mut bytes = fs::read(&scratch.0).unwrap();
		bytes[(START + ENTRY_HEAD) as usize] ^= 1;
		fs::write(&scratch.0, bytes).unwrap();
		assert_eq!(scratch.open().get(&pack::hash(&icon)), None);
	}

	#[test]
	fn a_file_of_another_format_is_emptied() {
		let scratch = Scratch::new("format");
		fs::write(&scratch.0, b"not an icon cache at all").unwrap();
		let mut store = scratch.open();
		assert_eq!(fs::metadata(&scratch.0).unwrap().len(), START);
		let icon = b"fresh".to_vec();
		store.put(&pack::hash(&icon), &icon).unwrap();
		assert_eq!(store.get(&pack::hash(&icon)), Some(icon));
	}

	#[test]
	fn going_over_the_cap_starts_the_file_over() {
		let scratch = Scratch::new("cap");
		let old = b"old".to_vec();
		let mut store = scratch.open();
		store.put(&pack::hash(&old), &old).unwrap();
		// pretend the file is nearly full instead of writing 512 MiB
		store.end = CAP - 10;
		let new = b"the one that does not fit".to_vec();
		store.put(&pack::hash(&new), &new).unwrap();
		assert_eq!(store.get(&pack::hash(&old)), None);
		assert_eq!(store.get(&pack::hash(&new)), Some(new));
		assert_eq!(
			fs::metadata(&scratch.0).unwrap().len(),
			START + ENTRY_HEAD + 25
		);
	}
}
