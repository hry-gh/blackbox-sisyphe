//! The page and its workers. `main` runs in the page and in each worker, since
//! every one loads the same WebAssembly; in a worker it does nothing, and
//! `worker.js` calls `worker_main` instead.

pub mod chat;
pub mod download;
pub mod export;
mod opfs;
pub mod worker;

use crate::{
	Args, icon_store,
	icons::{IconWorker, ToIcons},
	source,
};
use clap::Parser;
use js_sys::Array;
use std::cell::RefCell;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use web_sys::{HtmlCanvasElement, MessageEvent, Window};

/// The URL parameters the old page takes, as the command line's flags.
const FLAGS: [&str; 9] = [
	"browse", "tick", "ms", "rect", "z", "follow", "zoom", "tile", "unseal",
];
/// Parameters with no value: there or not.
const SWITCHES: [&str; 3] = ["paused", "stats", "night-vision"];

pub fn main() {
	let Ok(window) = js_sys::global().dyn_into::<Window>() else {
		return;
	};
	wasm_bindgen_futures::spawn_local(async move {
		if let Err(err) = start(&window).await {
			show_error(&window, &err);
		}
	});
}

async fn start(window: &Window) -> Result<(), String> {
	let search = window
		.location()
		.search()
		.map_err(|err| format!("{err:?}"))?;
	let args = args_of(&search)?;
	let forced = web_sys::UrlSearchParams::new_with_str(&search)
		.map_err(|err| format!("{err:?}"))?
		.has("webgl");
	let canvas = window
		.document()
		.and_then(|document| document.get_element_by_id("map"))
		.and_then(|element| element.dyn_into::<HtmlCanvasElement>().ok())
		.ok_or("the page has no canvas#map")?;
	let fallback = fallback_reason(window, forced).await?;
	crate::app::run(canvas, args, fallback).await
}

/// Why the page should draw with WebGL2, or `None` to use WebGPU: `?webgl` in
/// the address, no WebGPU, no graphics adapter in it, or an adapter that is a
/// software renderer. Without WebGL2 to fall back on, a software WebGPU is
/// still used and anything else is an error (eframe's own for these reads
/// "failed to create wgpu surface").
async fn fallback_reason(window: &Window, forced: bool) -> Result<Option<String>, String> {
	let (reason, software_webgpu) = if forced {
		("asked for with ?webgl", false)
	} else {
		match webgpu_shortfall(window).await? {
			Some(found) => found,
			None => return Ok(None),
		}
	};
	if has_webgl2(window) {
		return Ok(Some(reason.to_owned()));
	}
	if software_webgpu {
		return Ok(None);
	}
	Err(format!(
		"{reason}, and this browser has no WebGL2 to use instead"
	))
}

/// What is wrong with the browser's WebGPU, and whether it works anyway as a
/// software renderer.
async fn webgpu_shortfall(window: &Window) -> Result<Option<(&'static str, bool)>, String> {
	let failed = |err: JsValue| format!("{err:?}");
	let gpu = js_sys::Reflect::get(&window.navigator(), &"gpu".into()).map_err(failed)?;
	if gpu.is_undefined() {
		return Ok(Some(("this browser has no WebGPU", false)));
	}
	let request = js_sys::Reflect::get(&gpu, &"requestAdapter".into())
		.and_then(|request| request.unchecked_into::<js_sys::Function>().call0(&gpu))
		.map_err(failed)?;
	let adapter = wasm_bindgen_futures::JsFuture::from(request.unchecked_into::<js_sys::Promise>())
		.await
		.map_err(failed)?;
	if adapter.is_null() {
		return Ok(Some((
			"this browser's WebGPU offers no graphics adapter",
			false,
		)));
	}
	// an older browser has no `info` here, which reads as a real adapter
	let software = js_sys::Reflect::get(&adapter, &"info".into())
		.and_then(|info| js_sys::Reflect::get(&info, &"isFallbackAdapter".into()))
		.ok()
		.and_then(|flag| flag.as_bool())
		.unwrap_or(false);
	Ok(software.then_some(("this browser's WebGPU is a software renderer", true)))
}

/// Asks a canvas of its own, since `#map` could not give a WebGPU surface
/// after handing out a WebGL context.
fn has_webgl2(window: &Window) -> bool {
	window
		.document()
		.and_then(|document| document.create_element("canvas").ok())
		.and_then(|element| element.dyn_into::<HtmlCanvasElement>().ok())
		.is_some_and(|canvas| matches!(canvas.get_context("webgl2"), Ok(Some(_))))
}

/// `?replay=<url>&tick=...` as `Args`, through clap, so a bad value fails
/// the way the command line's does.
fn args_of(search: &str) -> Result<Args, String> {
	let params =
		web_sys::UrlSearchParams::new_with_str(search).map_err(|err| format!("{err:?}"))?;
	let mut argv = vec!["replay-native".to_owned()];
	for flag in FLAGS {
		if let Some(value) = params.get(flag) {
			argv.push(format!("--{flag}={value}"));
		}
	}
	for switch in SWITCHES {
		if params.has(switch) {
			argv.push(format!("--{switch}"));
		}
	}
	if let Some(replay) = params.get("replay") {
		argv.push(replay);
	}
	Args::try_parse_from(argv).map_err(|err| err.to_string())
}

/// The icon pack `name`, beside the recording at `recording`, which may be
/// relative to the page.
pub fn pack_url(recording: &str, name: &str) -> Result<String, String> {
	let failed = |err: JsValue| format!("{name} beside {recording}: {err:?}");
	let page = web_sys::window()
		.ok_or("no window")?
		.location()
		.href()
		.map_err(failed)?;
	let recording = web_sys::Url::new_with_base(recording, &page).map_err(failed)?;
	Ok(web_sys::Url::new_with_base(name, &recording.href())
		.map_err(failed)?
		.href())
}

/// Puts `?replay=<url>` in the address bar, or nothing for `None`, without a
/// reload: the old round's other parameters do not fit the new one. A
/// `?webgl` stays.
pub fn set_query(replay: Option<&str>) {
	let Some(window) = web_sys::window() else {
		return;
	};
	let Ok(path) = window.location().pathname() else {
		return;
	};
	let Ok(params) = web_sys::UrlSearchParams::new() else {
		return;
	};
	if let Some(url) = replay {
		params.set("replay", url);
	}
	// the renderer asked for is not part of the round
	let forced = window
		.location()
		.search()
		.ok()
		.and_then(|search| web_sys::UrlSearchParams::new_with_str(&search).ok())
		.is_some_and(|current| current.has("webgl"));
	if forced {
		params.set("webgl", "");
	}
	let query = String::from(params.to_string());
	let query = if query.is_empty() {
		query
	} else {
		format!("?{query}")
	};
	if let Ok(history) = window.history() {
		let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&format!("{path}{query}")));
	}
}

const MOMENT: [&str; 8] = [
	"tick", "ms", "rect", "z", "follow", "zoom", "paused", "webgl",
];

/// This page's address at `moment`, for someone else to open
pub fn share_url(moment: &[(&str, String)]) -> Option<String> {
	let location = web_sys::window()?.location();
	let params = web_sys::UrlSearchParams::new_with_str(&location.search().ok()?).ok()?;
	params.get("replay")?;
	for name in MOMENT {
		params.delete(name);
	}
	for (name, value) in moment {
		params.set(name, value);
	}
	let query = String::from(params.to_string());
	Some(format!(
		"{}{}?{query}",
		location.origin().ok()?,
		location.pathname().ok()?
	))
}

pub fn set_title(title: &str) {
	if let Some(document) = web_sys::window().and_then(|window| window.document()) {
		document.set_title(title);
	}
}

/// For a script driving the page: `data-renderer` on the body is `webgpu` or
/// `webgl2`, whichever drew.
pub fn set_renderer(name: &str) {
	if let Some(body) = web_sys::window()
		.and_then(|window| window.document())
		.and_then(|document| document.body())
	{
		let _ = body.set_attribute("data-renderer", name);
	}
}

/// For a script driving the page, on the body: `data-ready` says the picture
/// is complete, `data-read-in` that reading in is over, `data-map` where the
/// map is, in CSS pixels (x y w h).
pub fn mark(ready: bool, read_in: bool, map: eframe::egui::Rect) {
	thread_local! {
		static MARKED: RefCell<String> = RefCell::default();
	}
	let mark = format!(
		"{} {} {} {} {} {}",
		u8::from(ready),
		u8::from(read_in),
		map.min.x,
		map.min.y,
		map.width(),
		map.height()
	);
	MARKED.with_borrow_mut(|marked| {
		if *marked == mark {
			return;
		}
		let Some(body) = web_sys::window()
			.and_then(|window| window.document())
			.and_then(|document| document.body())
		else {
			return;
		};
		let _ = body.set_attribute("data-ready", if ready { "1" } else { "0" });
		let _ = body.set_attribute("data-read-in", if read_in { "1" } else { "0" });
		let _ = body.set_attribute(
			"data-map",
			&format!(
				"{} {} {} {}",
				map.min.x,
				map.min.y,
				map.width(),
				map.height()
			),
		);
		*marked = mark;
	});
}

fn show_error(window: &Window, err: &str) {
	if let Some(line) = window
		.document()
		.and_then(|document| document.get_element_by_id("message"))
	{
		line.set_text_content(Some(err));
	}
	web_sys::console::error_1(&err.into());
}

/// Runs this Web Worker as the `kind` worker. `early` holds what was posted
/// before the WebAssembly was ready.
#[wasm_bindgen]
pub fn worker_main(kind: &str, early: Array) {
	std::panic::set_hook(Box::new(|info| {
		web_sys::console::error_1(&info.to_string().into());
	}));
	match kind {
		"replay" => start_replay(early.iter().collect()),
		// `early` keeps filling while the cache opens, so it is read after
		"icons" => wasm_bindgen_futures::spawn_local(async move {
			let store = opfs::open_icon_store()
				.await
				.inspect_err(|err| {
					icon_store::warn(&format!("the icon cache was not opened: {err}"));
				})
				.ok();
			worker::host(
				IconWorker::with_store(store),
				early.iter().collect::<Vec<JsValue>>(),
				|data| match data.dyn_into::<Array>() {
					// `Icons::pack`: [file, Blob or URL]
					Ok(pack) => {
						ToIcons::Pack(pack.get(0).as_f64().unwrap_or(0.0) as u64, pack.get(1))
					}
					Err(data) => postcard::from_bytes(&worker::bytes_of(data))
						.expect("the UI posts what the icon worker reads"),
				},
				|decoded| worker::post(&postcard::to_allocvec(&decoded).expect("an icon encodes")),
			);
		}),
		_ => web_sys::console::error_1(&format!("no {kind} worker").into()),
	}
}

/// The replay worker starts with the file to open, the first message.
fn start_replay(early: Vec<JsValue>) {
	let mut messages = early.into_iter();
	let Some(open) = messages.next() else {
		let once = Closure::once_into_js(|event: MessageEvent| start_replay(vec![event.data()]));
		worker::scope().set_onmessage(Some(once.unchecked_ref()));
		return;
	};
	source::work(open, messages.collect());
}
