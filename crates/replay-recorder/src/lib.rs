// Linked for its detours, its init and its exports, so the profiler runs when
// DM calls `auxtools_init` on this library. Nothing else keeps the crate in.
extern crate byond_tracy;

mod animation;
mod anon;
mod appearance;
mod areas;
mod atom_notes;
#[cfg(unix)]
mod atom_sites;
mod chat_images;
mod clients;
mod control;
mod flick;
mod icon_swap;
mod install;
mod memory;
mod pack_worker;
mod particles;
mod recording;
mod releases;
mod resource;
mod scan;
mod sound;
mod symbols;
mod tracy;
mod vis;
mod writer;

use std::{
	cell::RefCell,
	ffi::{CStr, CString, c_char, c_int},
};

static EMPTY: &[u8] = b"\0";

thread_local! {
	static RETURN: RefCell<CString> = RefCell::new(CString::default());
}

fn empty_return() -> *const c_char {
	EMPTY.as_ptr().cast()
}

fn byond_return(text: String) -> *const c_char {
	if text.is_empty() {
		return empty_return();
	}
	RETURN.with(|cell| {
		*cell.borrow_mut() = CString::new(text).unwrap_or_default();
		cell.borrow().as_ptr()
	})
}

fn arg_bytes<'a>(argc: c_int, argv: *const *const c_char, index: usize) -> &'a [u8] {
	if index >= argc as usize {
		return &[];
	}
	unsafe { CStr::from_ptr(*argv.add(index)) }.to_bytes()
}

fn arg(argc: c_int, argv: *const *const c_char, index: usize) -> String {
	String::from_utf8_lossy(arg_bytes(argc, argv, index)).into_owned()
}
