//! Browsing a replay directory served by nginx `autoindex`: fetches the HTML
//! index page, extracts `.replay` files and subdirectories, and presents a
//! searchable picker modal that opens a round straight into the viewer.

use eframe::egui::{self, Key};
use std::{
	cmp::Ordering,
	collections::HashSet,
	sync::{Arc, mpsc},
};

/// Cap on the HTML directory listing body so pointing at a `.replay` by
/// mistake never pulls hundreds of megabytes into memory.
const MAX_INDEX_BYTES: usize = 4 << 20;

/// Built-in replay directory bookmarks always available in the dropdown.
pub const DEFAULT_BOOKMARKS: [&str; 2] = [
	"https://replays.monkestation.com/",
	"https://replays-grid.monkestation.com/",
];

pub fn parse_bookmarks(raw: &str) -> Vec<String> {
	let Ok(list) = serde_json::from_str::<Vec<String>>(raw) else {
		return Vec::new();
	};
	let mut out = Vec::new();
	for item in list {
		if let Ok(url) = normalize_dir_url(&item)
			&& !DEFAULT_BOOKMARKS.contains(&url.as_str())
			&& !out.contains(&url)
		{
			out.push(url);
		}
	}
	out
}

pub fn encode_bookmarks(bookmarks: &[String]) -> String {
	serde_json::to_string(bookmarks).expect("bookmarks encode as JSON")
}

fn bookmark_label(url: &str) -> &str {
	url.strip_prefix("https://")
		.unwrap_or(url)
		.trim_end_matches('/')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Modified {
	pub year: u16,
	pub month: u8,
	pub day: u8,
	pub hour: u8,
	pub minute: u8,
}

impl Modified {
	pub fn display(self) -> String {
		format!(
			"{:04}-{:02}-{:02} {:02}:{:02}",
			self.year, self.month, self.day, self.hour, self.minute
		)
	}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
	pub name: String,
	pub url: String,
	pub is_dir: bool,
	pub modified: Option<Modified>,
	pub size: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listing {
	pub url: String,
	pub parent: Option<String>,
	pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchError {
	AuthRequired,
	Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sort {
	Newest,
	Name,
}

/// Actions the browse modal hands back to `App`.
pub enum BrowseAction {
	None,
	Fetch(String),
	OpenReplay(String),
}

/// Result of polling an in-flight directory fetch.
pub enum BrowsePoll {
	Idle,
	Loaded(String),
	AuthRequired(String),
}

struct InFlight {
	url: String,
	rx: mpsc::Receiver<Result<Listing, FetchError>>,
}

/// Persistent UI state for the Browse URL modal.
pub struct BrowseState {
	pub open: bool,
	url_input: String,
	filter: String,
	sort: Sort,
	listing: Option<Listing>,
	error: Option<String>,
	in_flight: Option<InFlight>,
	last_root: Option<String>,
	/// User-saved directory URLs, in addition to `DEFAULT_BOOKMARKS`.
	bookmarks: Vec<String>,
	bookmarks_dirty: bool,
}

impl BrowseState {
	pub fn new(last_root: Option<String>, bookmarks: Vec<String>) -> Self {
		let url_input = last_root
			.clone()
			.unwrap_or_else(|| DEFAULT_BOOKMARKS[0].to_owned());
		Self {
			open: false,
			url_input,
			filter: String::new(),
			sort: Sort::Newest,
			listing: None,
			error: None,
			in_flight: None,
			last_root,
			bookmarks,
			bookmarks_dirty: false,
		}
	}

	/// Encoded custom bookmarks when changed since the last flush.
	pub fn take_bookmarks_to_save(&mut self) -> Option<String> {
		if !self.bookmarks_dirty {
			return None;
		}
		self.bookmarks_dirty = false;
		Some(encode_bookmarks(&self.bookmarks))
	}

	/// Opens the modal. Returns a URL to fetch immediately when nothing has
	/// been loaded yet in this session (remembered root, else the first default
	/// bookmark).
	pub fn open_modal(&mut self) -> Option<String> {
		self.open = true;
		if self.listing.is_none() && self.in_flight.is_none() {
			let root = self
				.last_root
				.clone()
				.unwrap_or_else(|| DEFAULT_BOOKMARKS[0].to_owned());
			self.url_input = root.clone();
			return Some(root);
		}
		None
	}

	/// Opens the modal pointed at `url`, returning `url` ready to fetch.
	pub fn open_url(&mut self, url: String) -> String {
		self.open = true;
		self.url_input = url.clone();
		url
	}

	pub fn set_error(&mut self, err: String) {
		self.in_flight = None;
		self.error = Some(err);
	}

	/// Starts fetching `raw_url` in the background.
	pub fn start_fetch(
		&mut self,
		raw_url: &str,
		auth: Option<String>,
		wake: Arc<dyn Fn() + Send + Sync>,
	) {
		let url = match normalize_dir_url(raw_url) {
			Ok(url) => url,
			Err(err) => {
				self.error = Some(err);
				self.in_flight = None;
				return;
			}
		};
		if self.listing.as_ref().is_some_and(|l| l.url != url) {
			self.listing = None;
		}
		self.url_input = url.clone();
		self.error = None;
		let rx = spawn_fetch(url.clone(), auth, wake);
		self.in_flight = Some(InFlight { url, rx });
	}

	/// Checks whether an in-flight directory fetch finished.
	pub fn poll(&mut self) -> BrowsePoll {
		let result = self
			.in_flight
			.as_ref()
			.and_then(|flight| flight.rx.try_recv().ok());
		let Some(result) = result else {
			return BrowsePoll::Idle;
		};
		let flight = self.in_flight.take().expect("received from in_flight");
		match result {
			Ok(listing) => {
				let url = listing.url.clone();
				self.url_input = url.clone();
				self.last_root = Some(url.clone());
				self.listing = Some(listing);
				self.error = None;
				BrowsePoll::Loaded(url)
			}
			Err(FetchError::AuthRequired) => BrowsePoll::AuthRequired(flight.url),
			Err(FetchError::Other(err)) => {
				self.error = Some(err);
				BrowsePoll::Idle
			}
		}
	}

	/// Renders the Browse URL modal when open.
	pub fn show(&mut self, ctx: &egui::Context, current_url: Option<&str>) -> BrowseAction {
		if !self.open {
			return BrowseAction::None;
		}
		let mut action = BrowseAction::None;
		let mut close = false;
		let loading = self.in_flight.is_some();

		let modal = egui::Modal::new(egui::Id::unique("browse replays")).show(ctx, |ui| {
			ui.set_width(580.0);

			let enter = ui.input(|i| i.key_pressed(Key::Enter));

			ui.horizontal(|ui| {
				ui.heading("Browse replays");
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.button("Close").clicked() {
						close = true;
					}
				});
			});
			ui.add_space(4.0);

			let normalized_input = normalize_dir_url(&self.url_input).ok();
			let is_default = normalized_input
				.as_deref()
				.is_some_and(|u| DEFAULT_BOOKMARKS.contains(&u));
			let is_saved = normalized_input
				.as_deref()
				.is_some_and(|u| self.bookmarks.iter().any(|b| b == u));
			let selected_label = normalized_input
				.as_deref()
				.filter(|_| is_default || is_saved)
				.map(bookmark_label)
				.unwrap_or("Bookmarks");

			ui.horizontal(|ui| {
				egui::ComboBox::from_id_salt("browse bookmarks")
					.width(360.0)
					.selected_text(selected_label)
					.show_ui(ui, |ui| {
						for &url in &DEFAULT_BOOKMARKS {
							let active = normalized_input.as_deref() == Some(url);
							if ui
								.selectable_label(active, bookmark_label(url))
								.on_hover_text(url)
								.clicked()
							{
								action = BrowseAction::Fetch(url.to_owned());
							}
						}
						if !self.bookmarks.is_empty() {
							ui.separator();
							for url in &self.bookmarks {
								let active = normalized_input.as_deref() == Some(url.as_str());
								if ui
									.selectable_label(active, bookmark_label(url))
									.on_hover_text(url)
									.clicked()
								{
									action = BrowseAction::Fetch(url.clone());
								}
							}
						}
					});
				if let Some(url) = normalized_input.as_ref() {
					if is_saved {
						if ui.button("Remove").clicked() {
							self.bookmarks.retain(|b| b != url);
							self.bookmarks_dirty = true;
						}
					} else if !is_default && ui.button("Save").clicked() {
						self.bookmarks.push(url.clone());
						self.bookmarks_dirty = true;
					}
				}
			});
			ui.add_space(2.0);

			ui.horizontal(|ui| {
				let edit = ui.add(
					egui::TextEdit::singleline(&mut self.url_input)
						.hint_text("https://replays.monkestation.com")
						.desired_width(450.0),
				);
				let same_url = self
					.listing
					.as_ref()
					.is_some_and(|l| l.url == self.url_input.trim());
				let submit_label = if same_url { "Refresh" } else { "Load" };
				if ((edit.lost_focus() && enter)
					|| ui
						.add_enabled(!loading, egui::Button::new(submit_label))
						.clicked())
					&& !self.url_input.trim().is_empty()
				{
					action = BrowseAction::Fetch(self.url_input.trim().to_owned());
				}
				if let Some(parent) = self
					.listing
					.as_ref()
					.and_then(|listing| listing.parent.clone())
					&& ui.add_enabled(!loading, egui::Button::new("Up")).clicked()
				{
					action = BrowseAction::Fetch(parent);
				}
			});

			if let Some(flight) = &self.in_flight {
				ui.add_space(6.0);
				ui.horizontal(|ui| {
					ui.spinner();
					ui.label(format!("Loading {}...", flight.url));
				});
			}

			if let Some(err) = &self.error {
				ui.add_space(6.0);
				ui.colored_label(crate::theme::ERROR, err);
			}

			if let Some(listing) = &self.listing {
				ui.add_space(6.0);
				let query = self.filter.trim().to_lowercase();
				let mut shown: Vec<&Entry> = listing
					.entries
					.iter()
					.filter(|entry| query.is_empty() || entry.name.to_lowercase().contains(&query))
					.collect();
				sort_entries(&mut shown, self.sort);

				let total_replays = listing.entries.iter().filter(|e| !e.is_dir).count();
				let shown_replays = shown.iter().filter(|e| !e.is_dir).count();

				ui.horizontal(|ui| {
					ui.add(
						egui::TextEdit::singleline(&mut self.filter)
							.hint_text(crate::theme::labelled(
								crate::theme::icon::MAGNIFYING_GLASS,
								"Filter rounds",
							))
							.desired_width(240.0),
					);
					ui.selectable_value(&mut self.sort, Sort::Newest, "Newest");
					ui.selectable_value(&mut self.sort, Sort::Name, "Name");
					ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
						let count = if query.is_empty() {
							format!("{total_replays} rounds")
						} else {
							format!("{shown_replays} / {total_replays} rounds")
						};
						ui.weak(count);
					});
				});
				ui.separator();

				if shown.is_empty() {
					ui.add_space(8.0);
					let msg = if listing.entries.is_empty() {
						"No .replay files found in this directory."
					} else {
						"No rounds match the filter."
					};
					ui.weak(msg);
				} else {
					egui::ScrollArea::vertical()
						.min_scrolled_height(360.0)
						.max_height(420.0)
						.auto_shrink([false, false])
						.show(ui, |ui| {
							egui::Grid::new("browse entries")
								.num_columns(3)
								.striped(true)
								.spacing([20.0, 4.0])
								.min_col_width(60.0)
								.show(ui, |ui| {
									for entry in shown {
										let is_current = current_url == Some(entry.url.as_str());
										let label = if entry.is_dir {
											egui::RichText::new(&entry.name).strong()
										} else {
											egui::RichText::new(&entry.name)
										};
										let clicked =
											ui.selectable_label(is_current, label).clicked();
										if clicked {
											if entry.is_dir {
												action = BrowseAction::Fetch(entry.url.clone());
											} else {
												action =
													BrowseAction::OpenReplay(entry.url.clone());
												close = true;
											}
										}
										let modified = entry
											.modified
											.map(Modified::display)
											.unwrap_or_default();
										ui.monospace(modified);
										let size = entry
											.size
											.as_deref()
											.unwrap_or(if entry.is_dir { "dir" } else { "" });
										ui.monospace(size);
										ui.end_row();
									}
								});
						});
				}
			}
		});

		if close || modal.should_close() {
			self.open = false;
		}
		action
	}
}

fn sort_entries(entries: &mut [&Entry], sort: Sort) {
	entries.sort_by(|a, b| {
		// directories stay grouped at the top
		b.is_dir
			.cmp(&a.is_dir)
			.then_with(|| match (a.is_dir, sort) {
				(true, _) => natural_cmp(&a.name, &b.name),
				(false, Sort::Newest) => b
					.modified
					.cmp(&a.modified)
					.then_with(|| natural_cmp(&b.name, &a.name)),
				(false, Sort::Name) => natural_cmp(&a.name, &b.name),
			})
	});
}

/// Natural case-insensitive comparison so `round-10000.replay` sorts after
/// `round-9999.replay`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
	let (mut ai, mut bi) = (0, 0);
	let (ab, bb) = (a.as_bytes(), b.as_bytes());
	while ai < ab.len() && bi < bb.len() {
		if ab[ai].is_ascii_digit() && bb[bi].is_ascii_digit() {
			let a_start = ai;
			while ai < ab.len() && ab[ai].is_ascii_digit() {
				ai += 1;
			}
			let b_start = bi;
			while bi < bb.len() && bb[bi].is_ascii_digit() {
				bi += 1;
			}
			let a_num = trim_leading_zeros(&ab[a_start..ai]);
			let b_num = trim_leading_zeros(&bb[b_start..bi]);
			match a_num.len().cmp(&b_num.len()).then_with(|| a_num.cmp(b_num)) {
				Ordering::Equal => {}
				ord => return ord,
			}
		} else {
			match ab[ai]
				.to_ascii_lowercase()
				.cmp(&bb[bi].to_ascii_lowercase())
			{
				Ordering::Equal => {
					ai += 1;
					bi += 1;
				}
				ord => return ord,
			}
		}
	}
	ab.len().cmp(&bb.len())
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
	let first = digits
		.iter()
		.position(|&b| b != b'0')
		.unwrap_or(digits.len());
	&digits[first..]
}

/// Normalizes a user-supplied root URL into an `http://` or `https://`
/// directory URL ending in `/`.
#[cfg(not(target_arch = "wasm32"))]
pub fn normalize_dir_url(raw: &str) -> Result<String, String> {
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return Err("enter a URL to browse".to_owned());
	}
	let candidate = if trimmed.contains("://") {
		trimmed.to_owned()
	} else {
		format!("https://{trimmed}")
	};
	let mut parsed =
		url::Url::parse(&candidate).map_err(|err| format!("invalid URL {trimmed}: {err}"))?;
	if parsed.scheme() != "http" && parsed.scheme() != "https" {
		return Err(format!("unsupported URL scheme: {}", parsed.scheme()));
	}
	if !parsed.path().ends_with('/') {
		let path = format!("{}/", parsed.path());
		parsed.set_path(&path);
	}
	parsed.set_fragment(None);
	Ok(parsed.into())
}

#[cfg(target_arch = "wasm32")]
pub fn normalize_dir_url(raw: &str) -> Result<String, String> {
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return Err("enter a URL to browse".to_owned());
	}
	let candidate =
		if trimmed.contains("://") || trimmed.starts_with('/') || trimmed.starts_with('.') {
			trimmed.to_owned()
		} else {
			format!("https://{trimmed}")
		};
	let page = web_sys::window()
		.and_then(|window| window.location().href().ok())
		.ok_or_else(|| "no window location".to_owned())?;
	let parsed = web_sys::Url::new_with_base(&candidate, &page)
		.map_err(|_| format!("invalid URL: {trimmed}"))?;
	let proto = parsed.protocol();
	if proto != "http:" && proto != "https:" {
		return Err(format!("unsupported URL scheme: {proto}"));
	}
	let path = parsed.pathname();
	if !path.ends_with('/') {
		parsed.set_pathname(&format!("{path}/"));
	}
	parsed.set_hash("");
	Ok(parsed.href())
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_href(base: &str, href: &str) -> Option<String> {
	let resolved = url::Url::parse(base).ok()?.join(href).ok()?;
	if resolved.scheme() != "http" && resolved.scheme() != "https" {
		return None;
	}
	Some(resolved.into())
}

#[cfg(target_arch = "wasm32")]
fn resolve_href(base: &str, href: &str) -> Option<String> {
	let resolved = web_sys::Url::new_with_base(href, base).ok()?;
	let proto = resolved.protocol();
	if proto != "http:" && proto != "https:" {
		return None;
	}
	Some(resolved.href())
}

#[cfg(not(target_arch = "wasm32"))]
fn parent_dir_url(dir_url: &str) -> Option<String> {
	let parsed = url::Url::parse(dir_url).ok()?;
	if parsed.path() == "/" {
		return None;
	}
	let parent = parsed.join("../").ok()?;
	let parent_str: String = parent.into();
	(parent_str != dir_url).then_some(parent_str)
}

#[cfg(target_arch = "wasm32")]
fn parent_dir_url(dir_url: &str) -> Option<String> {
	let parsed = web_sys::Url::new(dir_url).ok()?;
	if parsed.pathname() == "/" {
		return None;
	}
	let parent = web_sys::Url::new_with_base("../", dir_url).ok()?.href();
	(parent != dir_url).then_some(parent)
}

/// Parses an nginx `autoindex` HTML page into subdirectories and `.replay`
/// entries resolved against `base_url`.
pub fn parse_autoindex(base_url: &str, html: &str) -> Listing {
	let mut entries = Vec::new();
	let mut seen = HashSet::new();

	for line in html.lines() {
		let mut rest = line;
		while let Some((href_raw, after_close)) = next_anchor(rest) {
			rest = after_close;
			let href = unescape_html(href_raw.trim());
			if href.is_empty()
				|| href == "../"
				|| href == "./"
				|| href == "/"
				|| href.starts_with('?')
				|| href.starts_with('#')
			{
				continue;
			}
			let href_path = href.split(['?', '#']).next().unwrap_or("");
			let is_dir = href_path.ends_with('/');
			if !is_dir && !href_path.to_ascii_lowercase().ends_with(".replay") {
				continue;
			}
			let segment = href_path
				.trim_end_matches('/')
				.rsplit('/')
				.next()
				.unwrap_or("");
			if segment.is_empty() || segment == "." || segment == ".." {
				continue;
			}
			let Some(resolved) = resolve_href(base_url, &href) else {
				continue;
			};
			if !seen.insert(resolved.clone()) {
				continue;
			}
			let mut name = percent_decode(segment);
			if is_dir {
				name.push('/');
			}
			let trailing = after_close.split('<').next().unwrap_or("");
			let (modified, size) = parse_nginx_meta(trailing, is_dir);
			entries.push(Entry {
				name,
				url: resolved,
				is_dir,
				modified,
				size,
			});
		}
	}

	Listing {
		url: base_url.to_owned(),
		parent: parent_dir_url(base_url),
		entries,
	}
}

/// Finds the next `<a ... href="..." ...>...</a>` on `line`, returning the raw
/// `href` value and the slice immediately after `</a>`.
fn next_anchor(line: &str) -> Option<(&str, &str)> {
	let lower = line.to_ascii_lowercase();
	let mut search = 0;
	while let Some(rel) = lower[search..].find("<a") {
		let start = search + rel;
		let after_tag_name = start + 2;
		// avoid matching `<abbr>` or `<article>`
		let next_byte = line.as_bytes().get(after_tag_name).copied();
		if !matches!(next_byte, Some(b' ' | b'\t' | b'\r' | b'\n')) {
			search = after_tag_name;
			continue;
		}
		let tag_end_rel = line[after_tag_name..].find('>')?;
		let open_attrs = &line[after_tag_name..after_tag_name + tag_end_rel];
		let after_open = after_tag_name + tag_end_rel + 1;
		let close_rel = lower[after_open..].find("</a>")?;
		let after_close = &line[after_open + close_rel + 4..];
		if let Some(href) = extract_href(open_attrs) {
			return Some((href, after_close));
		}
		search = after_open + close_rel + 4;
	}
	None
}

fn extract_href(attrs: &str) -> Option<&str> {
	let lower = attrs.to_ascii_lowercase();
	let mut pos = 0;
	while let Some(rel) = lower[pos..].find("href") {
		let idx = pos + rel;
		if idx > 0
			&& !matches!(
				attrs.as_bytes()[idx - 1],
				b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\''
			) {
			pos = idx + 4;
			continue;
		}
		let after = attrs[idx + 4..].trim_start();
		let Some(after_eq) = after.strip_prefix('=') else {
			pos = idx + 4;
			continue;
		};
		let value = after_eq.trim_start();
		if let Some(quoted) = value.strip_prefix('"') {
			let end = quoted.find('"')?;
			return Some(&quoted[..end]);
		}
		if let Some(quoted) = value.strip_prefix('\'') {
			let end = quoted.find('\'')?;
			return Some(&quoted[..end]);
		}
		let end = value
			.find(|c: char| c.is_ascii_whitespace() || c == '>')
			.unwrap_or(value.len());
		return Some(&value[..end]);
	}
	None
}

fn unescape_html(input: &str) -> String {
	if !input.contains('&') {
		return input.to_owned();
	}
	input
		.replace("&amp;", "&")
		.replace("&lt;", "<")
		.replace("&gt;", ">")
		.replace("&quot;", "\"")
		.replace("&#39;", "'")
		.replace("&#x27;", "'")
}

fn percent_decode(input: &str) -> String {
	let bytes = input.as_bytes();
	let mut out = Vec::with_capacity(bytes.len());
	let mut i = 0;
	while i < bytes.len() {
		if bytes[i] == b'%'
			&& i + 2 < bytes.len()
			&& let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
		{
			out.push((hi << 4) | lo);
			i += 3;
			continue;
		}
		out.push(bytes[i]);
		i += 1;
	}
	String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
	match b {
		b'0'..=b'9' => Some(b - b'0'),
		b'a'..=b'f' => Some(b - b'a' + 10),
		b'A'..=b'F' => Some(b - b'A' + 10),
		_ => None,
	}
}

/// Parses nginx's trailing `DD-Mon-YYYY HH:MM   SIZE` columns.
fn parse_nginx_meta(trailing: &str, is_dir: bool) -> (Option<Modified>, Option<String>) {
	let tokens: Vec<&str> = trailing.split_ascii_whitespace().collect();
	if tokens.len() < 2 {
		return (None, None);
	}
	let modified = parse_nginx_date(tokens[0], tokens[1]);
	let size = if is_dir {
		None
	} else {
		tokens.get(2).and_then(|tok| parse_nginx_size(tok))
	};
	(modified, size)
}

fn parse_nginx_date(date: &str, time: &str) -> Option<Modified> {
	let mut parts = date.split('-');
	let day: u8 = parts.next()?.parse().ok()?;
	let month = match parts.next()? {
		"Jan" => 1,
		"Feb" => 2,
		"Mar" => 3,
		"Apr" => 4,
		"May" => 5,
		"Jun" => 6,
		"Jul" => 7,
		"Aug" => 8,
		"Sep" => 9,
		"Oct" => 10,
		"Nov" => 11,
		"Dec" => 12,
		_ => return None,
	};
	let year: u16 = parts.next()?.parse().ok()?;
	if parts.next().is_some() {
		return None;
	}
	let (hour, minute) = time.split_once(':')?;
	let hour: u8 = hour.parse().ok()?;
	let minute: u8 = minute.parse().ok()?;
	if day == 0 || day > 31 || hour > 23 || minute > 59 {
		return None;
	}
	Some(Modified {
		year,
		month,
		day,
		hour,
		minute,
	})
}

fn parse_nginx_size(token: &str) -> Option<String> {
	if token == "-" || token.is_empty() {
		return None;
	}
	if let Ok(bytes) = token.parse::<u64>() {
		return Some(format_bytes(bytes));
	}
	let split = token
		.find(|c: char| !c.is_ascii_digit() && c != '.')
		.unwrap_or(token.len());
	let (num_str, unit) = token.split_at(split);
	num_str.parse::<f64>().ok()?;
	match unit.to_ascii_uppercase().as_str() {
		"B" | "K" | "KB" | "KIB" | "M" | "MB" | "MIB" | "G" | "GB" | "GIB" | "T" | "TB" | "TIB" => {
			Some(token.to_owned())
		}
		_ => None,
	}
}

fn format_bytes(bytes: u64) -> String {
	const KIB: f64 = 1024.0;
	const MIB: f64 = 1024.0 * 1024.0;
	const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
	let b = bytes as f64;
	if b >= GIB {
		format!("{:.1}G", b / GIB)
	} else if b >= MIB {
		format!("{:.1}M", b / MIB)
	} else if b >= KIB {
		format!("{:.0}K", b / KIB)
	} else {
		format!("{bytes}B")
	}
}

fn check_content_type(url: &str, content_type: Option<&str>) -> Result<(), FetchError> {
	let Some(ct) = content_type else {
		return Ok(());
	};
	let lower = ct.to_ascii_lowercase();
	if lower.contains("html") || lower.starts_with("text/") {
		return Ok(());
	}
	Err(FetchError::Other(format!(
		"{url}: expected an HTML directory listing, got {ct}"
	)))
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_fetch(
	url: String,
	auth: Option<String>,
	wake: Arc<dyn Fn() + Send + Sync>,
) -> mpsc::Receiver<Result<Listing, FetchError>> {
	let (tx, rx) = mpsc::channel();
	std::thread::Builder::new()
		.name("browse".to_owned())
		.spawn(move || {
			let result = fetch_blocking(&url, auth.as_deref());
			let _ = tx.send(result);
			wake();
		})
		.expect("the browse thread starts");
	rx
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_blocking(url: &str, auth: Option<&str>) -> Result<Listing, FetchError> {
	use std::{io::Read, time::Duration};
	use ureq::ResponseExt;

	let agent = ureq::Agent::config_builder()
		.http_status_as_error(false)
		.timeout_connect(Some(Duration::from_secs(15)))
		.timeout_global(Some(Duration::from_secs(30)))
		.build()
		.new_agent();
	let mut request = agent.get(url).header("Cache-Control", "no-cache");
	if let Some(auth) = auth {
		request = request.header("Authorization", auth);
	}
	let response = request
		.call()
		.map_err(|err| FetchError::Other(format!("{url}: {err}")))?;
	let status = response.status().as_u16();
	if status == 401 {
		return Err(FetchError::AuthRequired);
	}
	if status != 200 {
		return Err(FetchError::Other(format!("{url}: HTTP {status}")));
	}
	let content_type = response
		.headers()
		.get("content-type")
		.and_then(|v| v.to_str().ok())
		.map(str::to_owned);
	check_content_type(url, content_type.as_deref())?;
	let final_url =
		normalize_dir_url(&response.get_uri().to_string()).unwrap_or_else(|_| url.to_owned());
	let mut buf = Vec::new();
	response
		.into_body()
		.into_reader()
		.take((MAX_INDEX_BYTES + 1) as u64)
		.read_to_end(&mut buf)
		.map_err(|err| FetchError::Other(format!("{url}: {err}")))?;
	if buf.len() > MAX_INDEX_BYTES {
		return Err(FetchError::Other(format!(
			"{url}: directory page is larger than {} MiB",
			MAX_INDEX_BYTES >> 20
		)));
	}
	let html = String::from_utf8_lossy(&buf);
	Ok(parse_autoindex(&final_url, &html))
}

#[cfg(target_arch = "wasm32")]
fn spawn_fetch(
	url: String,
	auth: Option<String>,
	wake: Arc<dyn Fn() + Send + Sync>,
) -> mpsc::Receiver<Result<Listing, FetchError>> {
	let (tx, rx) = mpsc::channel();
	wasm_bindgen_futures::spawn_local(async move {
		let result = fetch_wasm(&url, auth.as_deref()).await;
		let _ = tx.send(result);
		wake();
	});
	rx
}

#[cfg(target_arch = "wasm32")]
async fn fetch_wasm(url: &str, auth: Option<&str>) -> Result<Listing, FetchError> {
	use wasm_bindgen::{JsCast, JsValue};
	use wasm_bindgen_futures::JsFuture;
	use web_sys::{Headers, RequestCache, RequestInit, Response};

	let js_err = |err: JsValue| FetchError::Other(format!("{url}: {err:?}"));
	let window = web_sys::window().ok_or_else(|| FetchError::Other("no window".to_owned()))?;
	let init = RequestInit::new();
	init.set_cache(RequestCache::NoStore);
	if let Some(auth) = auth {
		let headers = Headers::new().map_err(js_err)?;
		headers.set("Authorization", auth).map_err(js_err)?;
		init.set_headers(&headers);
	}
	let response: Response = JsFuture::from(window.fetch_with_str_and_init(url, &init))
		.await
		.map_err(js_err)?
		.unchecked_into();
	let status = response.status();
	if status == 401 {
		return Err(FetchError::AuthRequired);
	}
	if status != 200 {
		return Err(FetchError::Other(format!("{url}: HTTP {status}")));
	}
	let content_type = response.headers().get("content-type").ok().flatten();
	check_content_type(url, content_type.as_deref())?;
	if let Some(len) = response
		.headers()
		.get("content-length")
		.ok()
		.flatten()
		.and_then(|s| s.parse::<usize>().ok())
		&& len > MAX_INDEX_BYTES
	{
		return Err(FetchError::Other(format!(
			"{url}: directory page is larger than {} MiB",
			MAX_INDEX_BYTES >> 20
		)));
	}
	let response_url = response.url();
	let final_url = if response_url.is_empty() {
		url.to_owned()
	} else {
		normalize_dir_url(&response_url).unwrap_or_else(|_| url.to_owned())
	};
	let text_promise = response.text().map_err(js_err)?;
	let html = JsFuture::from(text_promise)
		.await
		.map_err(js_err)?
		.as_string()
		.ok_or_else(|| FetchError::Other(format!("{url}: response was not text")))?;
	Ok(parse_autoindex(&final_url, &html))
}

#[cfg(test)]
mod tests {
	use super::{
		DEFAULT_BOOKMARKS, Entry, FetchError, Modified, Sort, bookmark_label, encode_bookmarks,
		fetch_blocking, normalize_dir_url, parse_autoindex, parse_bookmarks, sort_entries,
	};

	const MONKE_SAMPLE: &str = r#"<html>
<head><title>Index of /</title></head>
<body>
<h1>Index of /</h1><hr><pre><a href="../">../</a>
<a href="archive/">archive/</a>                                           08-Dec-2026 10:00       -
<a href="icons.pack">icons.pack</a>                                         11-Dec-2026 18:11     64M
<a href="round-9999.replay">round-9999.replay</a>                                  09-Dec-2026 15:26    177M
<a href="round-10000.replay">round-10000.replay</a>                                 09-Dec-2026 15:26   185600000
<a href="round%20special.replay">round special..&gt;</a>                                  11-Dec-2026 18:13     14M
</pre><hr></body>
</html>"#;

	#[test]
	fn normalizes_roots_with_trailing_slash_and_default_scheme() {
		assert_eq!(
			normalize_dir_url("replays.monkestation.com").unwrap(),
			"https://replays.monkestation.com/"
		);
		assert_eq!(
			normalize_dir_url("https://replays.monkestation.com/sub").unwrap(),
			"https://replays.monkestation.com/sub/"
		);
		assert_eq!(
			normalize_dir_url("http://127.0.0.1:8080/replays/#frag").unwrap(),
			"http://127.0.0.1:8080/replays/"
		);
		assert!(normalize_dir_url("ftp://example.com/").is_err());
	}

	#[test]
	fn parses_nginx_autoindex_and_filters_non_replays() {
		let listing = parse_autoindex("https://replays.monkestation.com/", MONKE_SAMPLE);
		assert_eq!(listing.parent, None);
		assert_eq!(listing.entries.len(), 4);

		assert_eq!(listing.entries[0], Entry {
			name: "archive/".to_owned(),
			url: "https://replays.monkestation.com/archive/".to_owned(),
			is_dir: true,
			modified: Some(Modified {
				year: 2026,
				month: 12,
				day: 8,
				hour: 10,
				minute: 0,
			}),
			size: None,
		});
		assert_eq!(listing.entries[1].name, "round-9999.replay");
		assert_eq!(listing.entries[1].size.as_deref(), Some("177M"));
		// exact byte size from `autoindex_exact_size on` is formatted cleanly
		assert_eq!(listing.entries[2].name, "round-10000.replay");
		assert_eq!(listing.entries[2].size.as_deref(), Some("177.0M"));
		// percent-decoded name uses href instead of nginx's truncated link text
		assert_eq!(listing.entries[3].name, "round special.replay");
		assert_eq!(
			listing.entries[3].url,
			"https://replays.monkestation.com/round%20special.replay"
		);
	}

	#[test]
	fn sorts_dirs_first_then_newest_with_natural_tiebreak() {
		let listing = parse_autoindex("https://replays.monkestation.com/2026/", MONKE_SAMPLE);
		assert_eq!(
			listing.parent.as_deref(),
			Some("https://replays.monkestation.com/")
		);

		let mut newest: Vec<&Entry> = listing.entries.iter().collect();
		sort_entries(&mut newest, Sort::Newest);
		let newest_names: Vec<&str> = newest.iter().map(|e| e.name.as_str()).collect();
		assert_eq!(newest_names, vec![
			"archive/",
			"round special.replay",
			"round-10000.replay",
			"round-9999.replay",
		]);

		let mut by_name: Vec<&Entry> = listing.entries.iter().collect();
		sort_entries(&mut by_name, Sort::Name);
		let by_name_names: Vec<&str> = by_name.iter().map(|e| e.name.as_str()).collect();
		assert_eq!(by_name_names, vec![
			"archive/",
			"round special.replay",
			"round-9999.replay",
			"round-10000.replay",
		]);
	}

	#[test]
	fn loopback_fetch_handles_auth_and_rejects_binary_content() {
		use std::{
			io::{Read, Write},
			net::TcpListener,
			thread,
		};

		let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
		let addr = listener.local_addr().expect("local addr");
		let server = thread::spawn(move || {
			for _ in 0..3 {
				let (mut stream, _) = listener.accept().expect("accept");
				let mut buf = [0u8; 4096];
				let n = stream.read(&mut buf).unwrap_or(0);
				let req = String::from_utf8_lossy(&buf[..n]);
				let first_line = req.lines().next().unwrap_or("");
				if first_line.contains("/binary/") {
					let _ = stream.write_all(
						b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 4\r\nConnection: close\r\n\r\nRPLY",
					);
					continue;
				}
				let authed = req.lines().any(|line| {
					line.split_once(':').is_some_and(|(k, v)| {
						k.eq_ignore_ascii_case("authorization") && v.trim() == "Basic dGVzdDp0ZXN0"
					})
				});
				if authed {
					let header = format!(
						"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: \
						 {}\r\nConnection: close\r\n\r\n",
						MONKE_SAMPLE.len()
					);
					let _ = stream.write_all(header.as_bytes());
					let _ = stream.write_all(MONKE_SAMPLE.as_bytes());
				} else {
					let _ = stream.write_all(
						b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
					);
				}
			}
		});

		let root = format!("http://{addr}/");
		assert_eq!(fetch_blocking(&root, None), Err(FetchError::AuthRequired));

		let listing =
			fetch_blocking(&root, Some("Basic dGVzdDp0ZXN0")).expect("authorized listing");
		assert_eq!(listing.entries.len(), 4);

		let binary = format!("http://{addr}/binary/");
		let err = fetch_blocking(&binary, None).expect_err("binary response rejected");
		assert!(matches!(err, FetchError::Other(msg) if msg.contains("application/octet-stream")));

		server.join().expect("server thread");
	}

	#[test]
	fn bookmarks_round_trip_and_skip_defaults_and_duplicates() {
		let raw = encode_bookmarks(&[
			"https://replays.monkestation.com".to_owned(),
			"https://replays-grid.monkestation.com/".to_owned(),
			"example.com/replays".to_owned(),
			"https://example.com/replays/".to_owned(),
			"http://127.0.0.1:8080/r".to_owned(),
		]);
		let parsed = parse_bookmarks(&raw);
		assert_eq!(parsed, vec![
			"https://example.com/replays/".to_owned(),
			"http://127.0.0.1:8080/r/".to_owned(),
		]);
		assert_eq!(
			bookmark_label(DEFAULT_BOOKMARKS[0]),
			"replays.monkestation.com"
		);
		assert_eq!(
			bookmark_label(DEFAULT_BOOKMARKS[1]),
			"replays-grid.monkestation.com"
		);
		assert_eq!(
			bookmark_label("http://127.0.0.1:8080/r/"),
			"http://127.0.0.1:8080/r"
		);
	}
}
