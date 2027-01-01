//! Every icon file an appearance, filter or flick names: the ones compiled
//! into the world (`<world>.rsc`) and the ones the game made at run time
//! (generated clothing, hair, anything from `icon()`, in `<world>.dyn.rsc`).
//! Each goes into the file, bytes and all, the first time something uses it,
//! so a recording plays back without the world's files.
//!
//! Layout: reference/structs/resource_cache.md.

use crate::{appearance::Written, memory::read, symbols};
use replay_format::{NONE, RESOURCE_DMI, RESOURCE_SOUND, Record, ddmi};
use std::ffi::{c_int, c_long, c_void};

/// Off the appearance manager, which `value_is_icon` reaches it through.
const TABLE: usize = 0x0C;
/// How many resources the world was compiled with. An id at or past it lives
/// in `<world>.dyn.rsc`.
const COMPILED_COUNT: usize = 0x318;
/// List entry fields.
const ENTRY_UID: usize = 0x20;
const ENTRY_TYPE: usize = 0x24;
/// The file object's `FILE*`.
const FILE_STREAM: usize = 4;
/// Record fields: the data's length, and where it starts in the file.
#[cfg(target_os = "windows")]
const RECORD_LENGTH: usize = 44;
#[cfg(target_os = "windows")]
const RECORD_DATA_AT: usize = 56;
#[cfg(not(target_os = "windows"))]
const RECORD_LENGTH: usize = 40;
#[cfg(not(target_os = "windows"))]
const RECORD_DATA_AT: usize = 52;

const SEEK_SET: c_int = 0;

// BYOND's own C runtime: the stream is BYOND's, so these have to be the ones
// it imports (ucrt's api-ms-win-crt-stdio on Windows, glibc on Linux)
unsafe extern "C" {
	fn ftell(stream: *mut c_void) -> c_long;
	fn fseek(stream: *mut c_void, offset: c_long, origin: c_int) -> c_int;
	fn fread(buffer: *mut c_void, size: usize, count: usize, stream: *mut c_void) -> usize;
}

fn table() -> usize {
	unsafe { read(read::<usize>(symbols::get().appearance_manager) + TABLE) }
}

pub fn compiled_count() -> u32 {
	unsafe { read(table() + COMPILED_COUNT) }
}

/// Writes resource `id`, and first every resource its op list names, once.
/// False when it could not be read: nothing is written then, and the id goes
/// on `written.unread` for `retry`.
pub unsafe fn ensure(id: u32, written: &mut Written, out: &mut Vec<u8>) -> bool {
	if id == NONE || written.resources.contains(id) {
		return true;
	}
	let Some((kind, bytes)) = (unsafe { read_resource(id) }) else {
		note_unread(id, written);
		return false;
	};
	// a DDMI names only resources made before it, so this ends
	if let Ok(ops) = ddmi::parse(&bytes) {
		for used in ddmi::refs(&ops) {
			if !unsafe { ensure(used, written, out) } {
				// the outer id too, or nothing asks for it once `used` reads
				note_unread(id, written);
				return false;
			}
		}
	}
	written.resources.insert(id);
	// lets the writer thread skip decoding every tick that wrote nothing the
	// pack could take
	if matches!(kind, RESOURCE_DMI | RESOURCE_SOUND) && id < compiled_count() {
		written.compiled_icon = true;
	}
	Record::Resource { id, kind, bytes }.encode(out);
	true
}

fn note_unread(id: u32, written: &mut Written) {
	if !written.unread.contains(&id) {
		written.unread.push(id);
	}
}

/// Tries every resource that failed to read again. The Appearance or Flick
/// that named one is already in the file; the Resource record just lands late.
pub unsafe fn retry(written: &mut Written, out: &mut Vec<u8>) {
	for id in std::mem::take(&mut written.unread) {
		unsafe { ensure(id, written, out) };
	}
}

/// Resource `id`'s list entry and the file object it lives in.
fn entry_of(id: u32) -> Option<(usize, usize)> {
	let mut file = 0;
	let entry = (symbols::get().resource_by_id)(table(), id, &mut file);
	(entry != 0 && file != 0).then_some((entry, file))
}

/// Writes every compiled font file. Nothing an appearance, filter or flick
/// names is a font, so `ensure` never reaches them; maptext draws with them.
pub unsafe fn write_fonts(written: &mut Written, out: &mut Vec<u8>) {
	for id in 0..compiled_count() {
		let Some((entry, _)) = entry_of(id) else {
			continue;
		};
		let kind: u8 = unsafe { read(entry + ENTRY_TYPE) };
		if kind == replay_format::RESOURCE_FONT {
			unsafe { ensure(id, written, out) };
		}
	}
}

/// What `value_is_icon` does to peek at a resource, then puts the stream back
/// where it was.
unsafe fn read_resource(id: u32) -> Option<(u8, Vec<u8>)> {
	let symbols = symbols::get();
	let (entry, file) = entry_of(id)?;
	let (uid, kind): (u32, u8) = unsafe { (read(entry + ENTRY_UID), read(entry + ENTRY_TYPE)) };
	let record = (symbols.resource_record_by_uid)(file, uid);
	let stream: *mut c_void = unsafe { read(file + FILE_STREAM) };
	if record == 0 || stream.is_null() {
		return None;
	}
	let (len, at): (u32, u32) =
		unsafe { (read(record + RECORD_LENGTH), read(record + RECORD_DATA_AT)) };
	let mut bytes = vec![0u8; len as usize];
	unsafe {
		let back = ftell(stream);
		let read_all = fseek(stream, at as c_long, SEEK_SET) == 0
			&& fread(bytes.as_mut_ptr().cast(), 1, bytes.len(), stream) == bytes.len();
		fseek(stream, back, SEEK_SET);
		read_all.then_some((kind, bytes))
	}
}
