//! A recording made with a ckey key names its players `anon1`, `anon2`, ...
//! and seals each real ckey under the key. This holds those sealed ckeys, the
//! key box that opens them, and the names it opens them to. The names are for
//! display only: following, the worker and the timelapse all keep the alias.
//!
//! With `--unseal <url>` (`?unseal=` on the page) a server that holds the key
//! opens them instead, so the viewer never sees it: each new batch of pairs
//! goes there as `{"pairs": [{"alias", "sealed"}]}`, sealed in base64, and the
//! answer is `{"<alias>": "<ckey>"}` for the ones it opened. In a browser the
//! request carries the page's cookies when the server is on the page's origin.

use base64::{Engine, engine::general_purpose::STANDARD};
use eframe::egui::{self, Key};
use replay_format::{FastMap, ckey_seal};
use std::sync::{
	Arc, Mutex,
	atomic::{AtomicBool, Ordering},
};

#[derive(Default)]
pub struct Aliases {
	/// Every `(alias, sealed ckey)` the file has said so far.
	pairs: Vec<(Vec<u8>, Vec<u8>)>,
	/// Alias to real ckey; empty until a key opens every pair.
	names: FastMap<String, String>,
	key_text: String,
	key_wrong: bool,
	unsealer: Option<Unsealer>,
}

struct Unsealer {
	url: String,
	wake: Arc<dyn Fn() + Send + Sync>,
	/// What the server opened so far, filled in as its answers come.
	opened: Arc<Mutex<FastMap<String, String>>>,
	/// An answer came back without some alias it was asked for, or never came: only then does
	/// the key box show, rather than every time new aliases wait on the server.
	failed: Arc<AtomicBool>,
}

impl Unsealer {
	/// Asks the server to open `pairs`. A failed request opens nothing, which
	/// leaves the key box up for those aliases.
	fn send(&self, pairs: &[(Vec<u8>, Vec<u8>)]) {
		let body = serde_json::json!({
			"pairs": pairs
				.iter()
				.map(|(alias, sealed)| serde_json::json!({
					"alias": String::from_utf8_lossy(alias),
					"sealed": STANDARD.encode(sealed),
				}))
				.collect::<Vec<_>>(),
		})
		.to_string();
		let (url, wake, opened, failed) = (
			self.url.clone(),
			self.wake.clone(),
			self.opened.clone(),
			self.failed.clone(),
		);
		let asked: Vec<String> = pairs
			.iter()
			.map(|(alias, _)| String::from_utf8_lossy(alias).into_owned())
			.collect();
		let finish = move |answer: Option<String>| {
			let names = answer.and_then(|text| {
				serde_json::from_str::<std::collections::HashMap<String, String>>(&text).ok()
			});
			match names {
				Some(names) => {
					if asked.iter().any(|alias| !names.contains_key(alias)) {
						failed.store(true, Ordering::Relaxed);
					}
					opened
						.lock()
						.unwrap_or_else(std::sync::PoisonError::into_inner)
						.extend(names);
				}
				None => failed.store(true, Ordering::Relaxed),
			}
			wake();
		};
		#[cfg(not(target_arch = "wasm32"))]
		std::thread::Builder::new()
			.name("unseal".to_owned())
			.spawn(move || finish(post_blocking(&url, body)))
			.expect("the unseal thread starts");
		#[cfg(target_arch = "wasm32")]
		wasm_bindgen_futures::spawn_local(async move { finish(post_wasm(&url, &body).await) });
	}
}

#[cfg(not(target_arch = "wasm32"))]
fn post_blocking(url: &str, body: String) -> Option<String> {
	use std::time::Duration;

	let agent = ureq::Agent::config_builder()
		.timeout_global(Some(Duration::from_secs(30)))
		.build()
		.new_agent();
	agent
		.post(url)
		.header("Content-Type", "application/json")
		.send(body)
		.ok()?
		.into_body()
		.read_to_string()
		.ok()
}

#[cfg(target_arch = "wasm32")]
async fn post_wasm(url: &str, body: &str) -> Option<String> {
	use wasm_bindgen::{JsCast, JsValue};
	use wasm_bindgen_futures::JsFuture;
	use web_sys::{Headers, RequestCache, RequestInit, Response};

	let init = RequestInit::new();
	init.set_method("POST");
	init.set_cache(RequestCache::NoStore);
	init.set_body(&JsValue::from_str(body));
	let headers = Headers::new().ok()?;
	headers.set("Content-Type", "application/json").ok()?;
	init.set_headers(&headers);
	let response: Response = JsFuture::from(web_sys::window()?.fetch_with_str_and_init(url, &init))
		.await
		.ok()?
		.unchecked_into();
	if !response.ok() {
		return None;
	}
	JsFuture::from(response.text().ok()?)
		.await
		.ok()?
		.as_string()
}

/// None unless `key` opens every pair, same rule as the browser viewer's
/// unlock.
fn open_all(pairs: &[(Vec<u8>, Vec<u8>)], key: &str) -> Option<FastMap<String, String>> {
	pairs
		.iter()
		.map(|(alias, sealed)| {
			let ckey = ckey_seal::open(key, alias, sealed)?;
			Some((String::from_utf8_lossy(alias).into_owned(), ckey))
		})
		.collect()
}

impl Aliases {
	/// Aliases that a server at `unseal` opens, when given.
	pub fn new(unseal: Option<String>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
		Self {
			unsealer: unseal.map(|url| Unsealer {
				url,
				wake,
				opened: Arc::default(),
				failed: Arc::default(),
			}),
			..Self::default()
		}
	}

	/// Takes in the aliases that came since the last call and tries `saved_key`
	/// on all of them. Rebuilt from every pair each time, so one that does not
	/// open puts the key box back instead of leaving half the names open.
	pub fn add(&mut self, new: Vec<(Vec<u8>, Vec<u8>)>, saved_key: Option<&str>) {
		if new.is_empty() {
			return;
		}
		if let Some(unsealer) = &self.unsealer {
			unsealer.send(&new);
		}
		self.pairs.extend(new);
		self.names = saved_key
			.and_then(|key| open_all(&self.pairs, key))
			.unwrap_or_default();
	}

	/// What to show for a ckey the file holds: the real one when a key opened
	/// it.
	pub fn label(&self, ckey: &str) -> String {
		if let Some(name) = self.names.get(ckey) {
			return name.clone();
		}
		self.unsealer
			.as_ref()
			.and_then(|unsealer| {
				unsealer
					.opened
					.lock()
					.unwrap_or_else(std::sync::PoisonError::into_inner)
					.get(ckey)
					.cloned()
			})
			.unwrap_or_else(|| ckey.to_owned())
	}

	/// Whether the server opened every alias so far.
	fn all_unsealed(&self) -> bool {
		self.unsealer.as_ref().is_some_and(|unsealer| {
			let opened = unsealer
				.opened
				.lock()
				.unwrap_or_else(std::sync::PoisonError::into_inner);
			self.pairs
				.iter()
				.all(|(alias, _)| opened.contains_key(&*String::from_utf8_lossy(alias)))
		})
	}

	pub fn settled(&self) -> bool {
		!self.names.is_empty()
			|| (!self.pairs.is_empty() && self.all_unsealed())
			|| self
				.unsealer
				.as_ref()
				.is_none_or(|unsealer| unsealer.failed.load(Ordering::Relaxed))
	}

	/// The key box, drawn only while there are aliases nothing has opened.
	/// Returns the key the moment it works, for the caller to save.
	pub fn key_box(&mut self, ui: &mut egui::Ui) -> Option<String> {
		let waiting_on_server = self
			.unsealer
			.as_ref()
			.is_some_and(|unsealer| !unsealer.failed.load(Ordering::Relaxed));
		if self.pairs.is_empty()
			|| !self.names.is_empty()
			|| self.all_unsealed()
			|| waiting_on_server
		{
			return None;
		}
		let edit = ui.add(
			egui::TextEdit::singleline(&mut self.key_text)
				.password(true)
				.hint_text(crate::theme::labelled(crate::theme::icon::KEY, "ckey key"))
				.desired_width(110.0),
		);
		if edit.changed() {
			self.key_wrong = false;
		}
		let mut worked = None;
		// Enter also takes the focus away, same as the seek box
		if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
			match open_all(&self.pairs, &self.key_text) {
				Some(names) => {
					self.names = names;
					worked = Some(std::mem::take(&mut self.key_text));
				}
				None => self.key_wrong = true,
			}
		}
		if self.key_wrong {
			ui.colored_label(crate::theme::ERROR, "Wrong key");
		}
		worked
	}
}
