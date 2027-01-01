//! An icon pack read from a URL: one `Range` request for each icon read, so
//! only the icons that get drawn are downloaded. A host that answers with the
//! whole pack instead (a plain static server) has its answer kept and read
//! from from then on, and so does one that refuses the first ranged request
//! outright (a cross-origin host that will not take the header), with one
//! plain download.

#[cfg(not(target_arch = "wasm32"))]
use std::io::Cursor;
use std::{
	io::{self, Read, Seek, SeekFrom},
	sync::{
		Arc,
		atomic::{AtomicU8, Ordering},
	},
};

/// What a pack's host has done with a ranged request, 0 until it answers one,
/// which `Prefetch` (`icons.rs`) waits to see before asking for ranges of its
/// own.
pub type RangeSupport = Arc<AtomicU8>;
pub const RANGES: u8 = 1;
pub const NO_RANGES: u8 = 2;

/// The whole pack: in memory on the desktop, a `Blob` outside WebAssembly's
/// memory in a browser.
#[cfg(not(target_arch = "wasm32"))]
type Whole = Cursor<Vec<u8>>;
#[cfg(target_arch = "wasm32")]
type Whole = replay_view::web::BlobReader;

/// What the host sent back.
enum Answer {
	/// A 206: the `Content-Range`, and the bytes.
	Range(Option<String>, Vec<u8>),
	/// A 200: the whole pack.
	Whole(Whole),
	Status(u16),
}

/// A ranged answer's bytes, refused unless the host sent exactly that range.
fn checked(pos: u64, len: usize, range: Option<String>, body: Vec<u8>) -> io::Result<Vec<u8>> {
	if range.is_some_and(|range| !range.starts_with(&format!("bytes {pos}-"))) {
		return Err(io::Error::other(format!(
			"asked for bytes from {pos}, got another range"
		)));
	}
	if body.len() != len {
		return Err(io::Error::other(format!(
			"asked for {len} bytes at {pos}, got {}",
			body.len()
		)));
	}
	Ok(body)
}

pub struct RangeReader {
	url: String,
	auth: Option<String>,
	position: u64,
	/// A ranged request has come back as one.
	ranges: bool,
	support: RangeSupport,
	whole: Option<Whole>,
	#[cfg(not(target_arch = "wasm32"))]
	agent: ureq::Agent,
}

impl RangeReader {
	pub fn new(url: String, auth: Option<String>) -> Self {
		Self {
			url,
			auth,
			position: 0,
			ranges: false,
			support: RangeSupport::default(),
			whole: None,
			#[cfg(not(target_arch = "wasm32"))]
			agent: ureq::Agent::config_builder()
				.http_status_as_error(false)
				.timeout_connect(Some(std::time::Duration::from_secs(15)))
				.timeout_per_read(Some(std::time::Duration::from_secs(30)))
				.build()
				.new_agent(),
		}
	}

	pub fn support(&self) -> RangeSupport {
		self.support.clone()
	}

	fn failed(&self, err: impl std::fmt::Display) -> io::Error {
		io::Error::other(format!("{}: {err}", self.url))
	}

	/// `len` bytes at `pos`, or the whole pack for `None`.
	#[cfg(not(target_arch = "wasm32"))]
	fn ask(&self, range: Option<(u64, usize)>) -> io::Result<Answer> {
		let mut request = self.agent.get(&self.url);
		if let Some(auth) = &self.auth {
			request = request.header("Authorization", auth);
		}
		if let Some((pos, len)) = range {
			request = request.header("Range", &format!("bytes={pos}-{}", pos + len as u64 - 1));
		}
		let response = request.call().map_err(|err| self.failed(err))?;
		let status = response.status().as_u16();
		let content_range = response
			.headers()
			.get("content-range")
			.and_then(|value| value.to_str().ok())
			.map(str::to_owned);
		if status != 200 && status != 206 {
			return Ok(Answer::Status(status));
		}
		let mut body = Vec::new();
		response.into_body().into_reader().read_to_end(&mut body)?;
		Ok(match status {
			206 => Answer::Range(content_range, body),
			_ => Answer::Whole(Cursor::new(body)),
		})
	}

	/// A synchronous request: the icon worker is a Web Worker, where one may
	/// block. The answer stays a `Blob`, so a whole pack never enters
	/// WebAssembly's memory.
	#[cfg(target_arch = "wasm32")]
	fn ask(&self, range: Option<(u64, usize)>) -> io::Result<Answer> {
		use wasm_bindgen::JsCast;
		let failed = |err: wasm_bindgen::JsValue| self.failed(format!("{err:?}"));
		let request = web_sys::XmlHttpRequest::new().map_err(failed)?;
		request
			.open_with_async("GET", &self.url, false)
			.map_err(failed)?;
		request.set_response_type(web_sys::XmlHttpRequestResponseType::Blob);
		if let Some(auth) = &self.auth {
			request
				.set_request_header("Authorization", auth)
				.map_err(failed)?;
		}
		if let Some((pos, len)) = range {
			request
				.set_request_header("Range", &format!("bytes={pos}-{}", pos + len as u64 - 1))
				.map_err(failed)?;
		}
		request.send().map_err(failed)?;
		let status = request.status().map_err(failed)?;
		if status != 200 && status != 206 {
			return Ok(Answer::Status(status));
		}
		let content_range = request
			.get_response_header("content-range")
			.map_err(failed)?;
		let blob =
			replay_view::web::BlobReader::new(request.response().map_err(failed)?.unchecked_into())
				.map_err(io::Error::other)?;
		Ok(match status {
			206 => {
				let mut body = Vec::new();
				let mut blob = blob;
				blob.read_to_end(&mut body)?;
				Answer::Range(content_range, body)
			}
			_ => Answer::Whole(blob),
		})
	}
}

impl Read for RangeReader {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		if buf.is_empty() {
			return Ok(0);
		}
		if self.whole.is_none() {
			let (pos, len) = (self.position, buf.len());
			match self.ask(Some((pos, len))) {
				Ok(Answer::Range(range, body)) => {
					buf.copy_from_slice(&checked(pos, len, range, body)?);
					self.ranges = true;
					self.support.store(RANGES, Ordering::Relaxed);
					self.position += len as u64;
					return Ok(len);
				}
				Ok(Answer::Whole(whole)) => {
					self.support.store(NO_RANGES, Ordering::Relaxed);
					self.whole = Some(whole);
				}
				Ok(Answer::Status(status)) if self.ranges => {
					return Err(self.failed(format!("HTTP {status}")));
				}
				Err(err) if self.ranges => return Err(err),
				Ok(Answer::Status(_)) | Err(_) => match self.ask(None)? {
					Answer::Whole(whole) => {
						self.support.store(NO_RANGES, Ordering::Relaxed);
						self.whole = Some(whole);
					}
					Answer::Status(status) => return Err(self.failed(format!("HTTP {status}"))),
					Answer::Range(..) => return Err(self.failed("a range nobody asked for")),
				},
			}
		}
		let whole = self.whole.as_mut().expect("kept above");
		whole.seek(SeekFrom::Start(self.position))?;
		let n = whole.read(buf)?;
		self.position += n as u64;
		Ok(n)
	}
}

impl Seek for RangeReader {
	fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
		self.position = match to {
			SeekFrom::Start(at) => at,
			SeekFrom::Current(by) => self.position.checked_add_signed(by).ok_or_else(|| {
				io::Error::new(io::ErrorKind::InvalidInput, "seek before the start")
			})?,
			// read_verified seeks only from the start
			SeekFrom::End(_) => {
				return Err(io::Error::new(
					io::ErrorKind::Unsupported,
					"an icon pack from a URL has no known end",
				));
			}
		};
		Ok(self.position)
	}
}

/// `len` bytes at `pos` without blocking: on a thread of its own on the
/// desktop, and as a `fetch` in a browser. `done` gets them, checked as `read`
/// checks its own.
#[cfg(not(target_arch = "wasm32"))]
pub fn fetch_range(
	url: String,
	auth: Option<String>,
	pos: u64,
	len: usize,
	done: impl FnOnce(Result<Vec<u8>, String>) + Send + 'static,
) {
	std::thread::Builder::new()
		.name("icon fetch".to_owned())
		.spawn(move || {
			let result = match RangeReader::new(url, auth).ask(Some((pos, len))) {
				Ok(Answer::Range(range, body)) => {
					checked(pos, len, range, body).map_err(|err| err.to_string())
				}
				Ok(Answer::Whole(_)) => Err("the host sent the whole pack".to_owned()),
				Ok(Answer::Status(status)) => Err(format!("HTTP {status}")),
				Err(err) => Err(err.to_string()),
			};
			done(result);
		})
		.expect("an icon fetch thread starts");
}

#[cfg(target_arch = "wasm32")]
pub fn fetch_range(
	url: String,
	auth: Option<String>,
	pos: u64,
	len: usize,
	done: impl FnOnce(Result<Vec<u8>, String>) + 'static,
) {
	wasm_bindgen_futures::spawn_local(async move {
		done(fetch_range_async(&url, auth.as_deref(), pos, len).await);
	});
}

#[cfg(target_arch = "wasm32")]
async fn fetch_range_async(
	url: &str,
	auth: Option<&str>,
	pos: u64,
	len: usize,
) -> Result<Vec<u8>, String> {
	use wasm_bindgen::JsCast;
	use wasm_bindgen_futures::JsFuture;
	let failed = |err: wasm_bindgen::JsValue| format!("{url}: {err:?}");
	let headers = web_sys::Headers::new().map_err(failed)?;
	headers
		.set("Range", &format!("bytes={pos}-{}", pos + len as u64 - 1))
		.map_err(failed)?;
	if let Some(auth) = auth {
		headers.set("Authorization", auth).map_err(failed)?;
	}
	let init = web_sys::RequestInit::new();
	init.set_headers(&headers);
	// the HTTP cache lets one request at a time through to a URL, and every icon
	// shares the pack's
	init.set_cache(web_sys::RequestCache::NoStore);
	let response: web_sys::Response =
		JsFuture::from(crate::web::worker::scope().fetch_with_str_and_init(url, &init))
			.await
			.map_err(failed)?
			.unchecked_into();
	if response.status() != 206 {
		return Err(format!("{url}: HTTP {}", response.status()));
	}
	let range = response.headers().get("content-range").ok().flatten();
	let buffer = JsFuture::from(response.array_buffer().map_err(failed)?)
		.await
		.map_err(failed)?;
	checked(pos, len, range, js_sys::Uint8Array::new(&buffer).to_vec())
		.map_err(|err| err.to_string())
}
