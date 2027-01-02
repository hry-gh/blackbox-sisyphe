//! The window, the browser's `main.mjs`: asks the replay thread for the tick
//! the playback clock is on and the tiles the camera sees, and draws the last
//! World every frame so icon states animate and things glide between ticks.
//! The clock is unix ms, the clock the file's tick, flick and animation times
//! use.

use crate::{
	Args, TickPick,
	aliases::Aliases,
	anim::Looker,
	audio::{self, Audio},
	auth::{self, Credentials, SavedAuth},
	browse::{self, BrowseAction, BrowsePoll, BrowseState},
	camera::{self, Camera, MAX_ZOOM, MIN_ZOOM},
	chat::Chat,
	compose::{self, Composed, Env, Frame},
	download::{Net, NetState},
	drawlist::{self, DrawList, Entry},
	glide::{self, SEEK_GLIDE_TICKS},
	goto::{self, Goto},
	gpu::{
		BlitParams, Blitter, Gpu,
		atlas::{Atlas, Upload},
	},
	icons::Icons,
	maptext::Maptext,
	neko::Neko,
	parse_tick,
	particles::Systems,
	profile::Profile,
	sight::Sight,
	source::{FromSource, Open, Source, Want},
	stats::{Stats, process_memory},
	theme::{self, icon, labelled},
	types::AtomKind,
	world::{Member, World},
};
use eframe::{
	egui::{self, Key, PointerButton},
	egui_wgpu::{self, CallbackResources, CallbackTrait, ScreenDescriptor},
	wgpu,
};
use parking_lot::Mutex;
use replay_view::{Rect, TickInfo};
use std::{sync::Arc, time::Duration};
use web_time::Instant;

#[cfg(any(windows, target_os = "linux"))]
type ChatPanel = crate::chat_view::ChatView;
#[cfg(target_arch = "wasm32")]
type ChatPanel = crate::web::chat::ChatPanel;

/// Tiles asked for past each edge of the screen: a big sprite just outside
/// still draws, and a small pan or a glide needs no new World.
const MARGIN: f32 = 4.0;
/// Playback that fell this many ticks behind still carries the glides on from
/// what it showed, rather than counting as a seek.
const CATCH_UP_TICKS: usize = 10;
const SPEEDS: [f32; 6] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0];
/// How far behind the newest tick the Live button lands: the recorder writes
/// about once a second and the download polls about once a second, so a new
/// tick arrives up to about 2 s late.
const LIVE_BEHIND_MS: f64 = 3_000.0;
/// The jump buttons, and Shift or Ctrl with comma or period.
const SHORT_JUMP_MS: f64 = 10_000.0;
const LONG_JUMP_MS: f64 = 60_000.0;
/// The fine slider's length: on a 3 hour round the main slider moves about
/// 25 s a pixel.
const FINE_SPAN_MS: f64 = 120_000.0;
/// Zoom's log-step per scroll point: a 40 point notch is about 1.25x. egui
/// spreads a notch over several frames, so a fixed step per frame overshoots.
const ZOOM_SPEED: f32 = 1.0 / 180.0;
/// How long pixel perfect takes to ease from one zoom level to the next.
const ZOOM_GLIDE_SECONDS: f32 = 0.12;
/// How fast the arrow keys and WASD pan the free camera across the screen
const PAN_POINTS_PER_SECOND: f32 = 640.0;
/// Where the ckey key is saved; the browser viewer's own name for it, so the
/// two share one on the same origin.
const KEY_STORAGE: &str = "replay-ckey-key";
/// Where saved HTTP auth credentials are stored, keyed by domain.
const AUTH_STORAGE: &str = "replay-http-auth";
/// Whether the collapsible players sidebar is open.
const PLAYERS_STORAGE: &str = "replay-show-players";
/// "lock fit" and "pixel perfect", as two characters of 0 and 1.
const ZOOM_STORAGE: &str = "replay-zoom-modes";
/// Where the viewer's source is, as MPL 2.0 asks a copy of the program to say.
const SOURCE_URL: &str = "https://github.com/hry-gh/blackbox-sisyphe";
/// The sound volume from 0 to 1, then ",1" when muted.
const SOUND_STORAGE: &str = "replay-sound";
const MAX_SOUND_SPEED: f32 = 2.0;
/// The narrowest the chat gets while the zoom is locked to a followed player's
/// screen.
const LOCKED_MIN_CHAT: f32 = 240.0;
/// The last HTTP directory URL browsed for rounds.
const BROWSE_STORAGE: &str = "replay-browse-url";
/// User-saved HTTP directory bookmarks for the round browser.
const BROWSE_BOOKMARKS_STORAGE: &str = "replay-browse-bookmarks";

#[cfg(not(target_arch = "wasm32"))]
pub fn run(args: Args) -> Result<(), String> {
	let vsync = !args.no_vsync && !args.profile;
	let icon = Arc::new(
		eframe::icon_data::from_png_bytes(include_bytes!("../web/icon.png"))
			.expect("the icon is a PNG"),
	);
	let options = eframe::NativeOptions {
		viewport: egui::ViewportBuilder::default()
			.with_title("replay-native")
			.with_inner_size([1280.0, 860.0])
			.with_drag_and_drop(true)
			.with_icon(icon.clone()),
		wgpu_options: egui_wgpu::WgpuConfiguration {
			// the map is a lot of GPU work a frame, so smoothness over latency
			surface: egui_wgpu::SurfaceConfig {
				present_mode: if vsync {
					wgpu::PresentMode::AutoVsync
				} else {
					wgpu::PresentMode::AutoNoVsync
				},
				..egui_wgpu::SurfaceConfig::HIGH_THROUGHPUT
			},
			wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(egui_wgpu::WgpuSetupCreateNew {
				device_descriptor: Arc::new(crate::gpu::device_descriptor),
				..egui_wgpu::WgpuSetupCreateNew::without_display_handle()
			}),
			..egui_wgpu::WgpuConfiguration::default()
		},
		// the key is the only thing worth keeping between runs
		persist_window: false,
		..eframe::NativeOptions::default()
	};
	eframe::run_native(
		"replay-native",
		options,
		Box::new(move |cc| {
			#[cfg(target_os = "linux")]
			if let Some(window) = cc.winit_window() {
				crate::linux_icon::set(window, &icon);
			}
			Ok(Box::new(App::new(cc, args, None)?))
		}),
	)
	.map_err(|err| err.to_string())
}

/// Starts the viewer on `canvas`: on WebGPU, or on WebGL2 when `fallback`
/// says why WebGPU will not do (the page's top bar then says so). WebGL2 has
/// no storage buffers, so `gpu::table` keeps the compositor's arrays in
/// textures there.
#[cfg(target_arch = "wasm32")]
pub async fn run(
	canvas: web_sys::HtmlCanvasElement,
	args: Args,
	fallback: Option<String>,
) -> Result<(), String> {
	let backends = if fallback.is_some() {
		wgpu::Backends::GL
	} else {
		wgpu::Backends::BROWSER_WEBGPU
	};
	let options = eframe::WebOptions {
		wgpu_options: egui_wgpu::WgpuConfiguration {
			wgpu_setup: egui_wgpu::WgpuSetup::CreateNew(egui_wgpu::WgpuSetupCreateNew {
				instance_descriptor: wgpu::InstanceDescriptor {
					backends,
					..egui_wgpu::WgpuSetupCreateNew::without_display_handle().instance_descriptor
				},
				device_descriptor: Arc::new(crate::gpu::device_descriptor),
				..egui_wgpu::WgpuSetupCreateNew::without_display_handle()
			}),
			..egui_wgpu::WgpuConfiguration::default()
		},
		..eframe::WebOptions::default()
	};
	eframe::WebRunner::new()
		.start(
			canvas,
			options,
			Box::new(move |cc| Ok(Box::new(App::new(cc, args, fallback)?))),
		)
		.await
		.map_err(|err| format!("{err:?}"))
}

pub struct Player {
	pub ms: f64,
	pub playing: bool,
	pub speed: f32,
}

/// What is on screen now.
struct Shown {
	index: usize,
	world: World,
	list: Option<DrawList>,
	built_at: f64,
	/// Whether `list` was built with night vision on.
	night_vision: bool,
	/// An icon arrived since the list was built.
	stale: bool,
}

/// What the paint callback hands the GPU stage.
struct Job {
	composed: Composed,
	frame: Frame,
	uploads: Vec<Upload>,
}

struct MapCallback {
	job: Mutex<Option<Job>>,
	blit: BlitParams,
}

impl CallbackTrait for MapCallback {
	fn prepare(
		&self,
		device: &wgpu::Device,
		queue: &wgpu::Queue,
		_screen: &ScreenDescriptor,
		_egui_encoder: &mut wgpu::CommandEncoder,
		resources: &mut CallbackResources,
	) -> Vec<wgpu::CommandBuffer> {
		let Some(gpu) = resources.get_mut::<Gpu>() else {
			return Vec::new();
		};
		let mut buffers = Vec::new();
		if let Some(job) = self.job.lock().take() {
			let mut encoder = device
				.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("map") });
			gpu.run(
				device,
				queue,
				&mut encoder,
				&job.composed,
				job.frame,
				&job.uploads,
			);
			buffers.push(encoder.finish());
		}
		let out = gpu.output();
		if let (Some(out), Some(blitter)) = (out, resources.get_mut::<Blitter>()) {
			blitter.prepare(device, queue, &self.blit, &out.view);
		}
		buffers
	}

	fn paint(
		&self,
		_info: egui::PaintCallbackInfo,
		pass: &mut wgpu::RenderPass<'static>,
		resources: &CallbackResources,
	) {
		if let Some(blitter) = resources.get::<Blitter>() {
			blitter.paint(pass);
		}
	}
}

/// State of the From URL modal while open.
struct UrlPrompt {
	url: String,
	use_auth: bool,
	username: String,
	password: String,
	remember: bool,
	/// Domain whose saved credentials were last pre-filled into the inputs.
	loaded_domain: Option<String>,
	focus_url: bool,
}

impl UrlPrompt {
	fn new() -> Self {
		Self {
			url: String::new(),
			use_auth: false,
			username: String::new(),
			password: String::new(),
			remember: true,
			loaded_domain: None,
			focus_url: true,
		}
	}
}

enum AuthTarget {
	Replay(String),
	Browse(String),
}

impl AuthTarget {
	fn url(&self) -> &str {
		match self {
			Self::Replay(url) | Self::Browse(url) => url,
		}
	}
}

/// State of the 401 authentication modal while open.
struct AuthPrompt {
	target: AuthTarget,
	domain: Option<String>,
	username: String,
	password: String,
	remember: bool,
	/// True when credentials were already sent and rejected with 401.
	rejected: bool,
	focus_pending: bool,
}

/// State of an in-app export (browser WebGPU, or desktop URL recording) while
/// `Source` and `Icons` are temporarily lent out.
struct ActiveLiveExport {
	rx: std::sync::mpsc::Receiver<crate::live_export::LiveOutcome>,
	finished: std::sync::mpsc::Sender<Result<String, String>>,
	preview: crate::live_export::SharedPreview,
	was_playing: bool,
}

struct App {
	/// `--tile`, for a recording whose header does not hold the icon size.
	tile_flag: f32,
	/// The open file's name.
	file: Option<String>,
	/// Files the Open button's dialog picked; it answers after the frame.
	#[cfg(target_arch = "wasm32")]
	picked: (
		std::sync::mpsc::Sender<web_sys::File>,
		std::sync::mpsc::Receiver<web_sys::File>,
	),
	file_number: u64,
	source: Option<Source>,
	ticks: Vec<TickInfo>,
	tick_ms: f64,
	ckeys: Vec<String>,
	/// The file's hidden ckeys and what the key box has opened.
	aliases: Aliases,
	/// `--unseal`: the server that opens the aliases.
	unseal: Option<String>,
	/// The last ckey key that worked, tried first on every anonymized file.
	saved_key: Option<String>,
	/// A key that just worked, written to storage on the next frame.
	key_to_save: Option<String>,
	/// Saved HTTP auth credentials keyed by domain.
	saved_auth: SavedAuth,
	/// `saved_auth` changed and needs flushing to storage.
	auth_dirty: bool,
	/// Credentials sent for the current URL, reused for its icon pack.
	url_auth: Option<Credentials>,
	/// Credentials to save once the host accepts the current URL request.
	pending_auth_save: Option<(String, Credentials)>,
	/// Round browser modal backed by an nginx autoindex URL.
	browse: BrowseState,
	/// Last successfully loaded browse URL, written to storage on the next
	/// frame.
	browse_to_save: Option<String>,
	/// Credentials used for the active browse host, reused when opening a round
	/// from it without re-prompting.
	browse_auth: Option<(String, Credentials)>,
	/// Credentials to save once the host accepts the current browse request.
	pending_browse_auth_save: Option<(String, Credentials)>,
	map: (u32, u32, u32),
	done: bool,
	/// How a URL's download is going.
	net: Option<Net>,
	/// The From URL modal while open.
	url_prompt: Option<UrlPrompt>,
	/// The 401 auth modal while open.
	auth_prompt: Option<AuthPrompt>,
	read_ms: f64,
	failed: Option<String>,
	start: TickPick,
	start_ms: f64,
	started: bool,
	player: Player,
	cam: Camera,
	icons: Icons,
	atlas: Atlas,
	maptext: Maptext,
	particles: Systems,
	shown: Option<Shown>,
	/// The request in flight: its id, its tick, and whether it steps on from
	/// what shows.
	busy: Option<(u64, usize, bool)>,
	next_id: u64,
	/// Tiles the zoom fits in the window, until the wheel picks a zoom.
	view_tiles: (f32, f32),
	last_frame: Instant,
	stats: Stats,
	show_stats: bool,
	show_chat: bool,
	show_players: bool,
	players_dirty: bool,
	chat: Chat,
	audio: Audio,
	sound_dirty: bool,
	#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
	chat_panel: Option<ChatPanel>,
	profile: Option<Profile>,
	srgb: bool,
	wake: Arc<dyn Fn() + Send + Sync>,
	title: String,
	/// The GPU stage's measured time for the last frame it timed.
	gpu_ms: Arc<Mutex<Option<f64>>>,
	/// What the replay thread had to say about the open file.
	notes: Vec<String>,
	/// The camera has been put somewhere: on the map's middle, or by --rect.
	placed: bool,
	use_cache: bool,
	/// What the last frame drew, for finding what the cursor is over, and the
	/// map box (pixels) it covered.
	picks: Vec<compose::Pick>,
	pick_box: [f32; 4],
	/// The player's mob under the cursor, and its ckey.
	hovered: Option<(u32, String)>,
	/// `--follow` until a client matches it: an alias, or the ckey an alias opens to.
	follow_wanted: Option<String>,
	/// The follow menu's search text while the menu is open.
	follow_search: Option<String>,
	/// The players sidebar's search text.
	players_search: String,
	/// Whether the follow menu shows the in-game name beside a name game code
	/// gave a mob.
	show_game_names: bool,
	/// The free camera draws through a borrowed player's plane masters instead
	/// of the game's built-in ones.
	player_planes: bool,
	/// Lifts dark areas with partial night vision on lighting plates.
	night_vision: bool,
	/// While following, the zoom stays fitted to the player's screen and the
	/// chat takes the rest of the width.
	lock_fit: bool,
	/// Zooms only to a whole number of device pixels per map pixel (or a whole
	/// fraction of one, zoomed out past 1).
	pixel_perfect: bool,
	/// The zoom the wheel asked for, which pixel perfect rounds down from.
	zoom_wish: f32,
	zoom_modes_dirty: bool,
	/// The way each axis was panning last frame, -1, 0 or 1.
	pan_dirs: [f32; 2],
	/// The tile centre each axis glides on to once its key is let go.
	pan_targets: [Option<f32>; 2],
	/// The speed the glide finishes at, tiles a second.
	pan_speed: f32,
	/// Pixel perfect easing to a new zoom level.
	zoom_glide: Option<ZoomGlide>,
	/// What lock fit had to fit into last frame, a change is the window resizing, which snaps.
	lock_room: egui::Vec2,
	/// The recording's game has built-in planes (`planecube.rs`).
	has_cube: bool,
	/// The fine slider's middle, held while the pointer is down on it so the
	/// range does not run off under a drag.
	fine_center: Option<f64>,
	/// The seek box's text, and why it was refused.
	goto: String,
	goto_failed: Option<String>,
	/// The icon pack the open file names, empty for none.
	icon_pack: String,
	/// Why its pack is not at hand, shown until one is.
	pack_missing: Option<String>,
	/// In a browser, why this page draws with WebGL2 and not WebGPU.
	fallback: Option<String>,
	webgl: bool,
	device: wgpu::Device,
	queue: wgpu::Queue,
	renderer: Arc<egui::mutex::RwLock<egui_wgpu::Renderer>>,
	export_signal: Arc<crate::live_export::Signal>,
	live_export: Option<ActiveLiveExport>,
	/// The open file's URL, to find its icon pack beside.
	url: Option<String>,
	/// When the share button last copied a link, to say so for a moment.
	#[cfg(target_arch = "wasm32")]
	shared: Option<Instant>,
	/// The open file, for the timelapse to open again.
	#[cfg(not(target_arch = "wasm32"))]
	path: Option<std::path::PathBuf>,
	/// Tiles the map area showed last frame.
	screen: (f32, f32),
	timelapse: crate::timelapse_window::TimelapseWindow,
	neko: Neko,
}

impl App {
	fn new(
		cc: &eframe::CreationContext,
		args: Args,
		fallback: Option<String>,
	) -> Result<Self, String> {
		let state = cc
			.wgpu_render_state
			.as_ref()
			.ok_or("eframe started without wgpu")?;
		let gpu_ms: Arc<Mutex<Option<f64>>> = Arc::default();
		let webgl = crate::gpu::is_webgl(&state.adapter);
		#[cfg(target_arch = "wasm32")]
		crate::web::set_renderer(if webgl { "webgl2" } else { "webgpu" });
		let gpu = Gpu::new(&state.device, &state.queue, gpu_ms.clone(), webgl);
		let blitter = Blitter::new(&state.device, state.target_format);
		let device = state.device.clone();
		let queue = state.queue.clone();
		let renderer = state.renderer.clone();
		{
			let resources = &mut state.renderer.write().callback_resources;
			resources.insert(gpu);
			resources.insert(blitter);
		}
		crate::theme::apply(&cc.egui_ctx);
		let ctx = cc.egui_ctx.clone();
		let export_signal: Arc<crate::live_export::Signal> = Arc::default();
		let wake_signal = export_signal.clone();
		let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
			wake_signal.notify();
			ctx.request_repaint();
		});
		let icon_wake = wake.clone();
		let zoom_modes = cc
			.storage
			.and_then(|storage| storage.get_string(ZOOM_STORAGE))
			.unwrap_or_default();
		let sound = cc
			.storage
			.and_then(|storage| storage.get_string(SOUND_STORAGE))
			.unwrap_or_default();
		let (volume, muted) = sound.split_once(',').unwrap_or((&sound, ""));
		let volume = volume
			.parse()
			.map_or(0.6, |volume: f32| volume.clamp(0.0, 1.0));
		let muted = muted == "1";
		let mut app = Self {
			tile_flag: args.tile as f32,
			file: None,
			#[cfg(target_arch = "wasm32")]
			picked: std::sync::mpsc::channel(),
			file_number: 0,
			source: None,
			ticks: Vec::new(),
			tick_ms: 100.0,
			ckeys: Vec::new(),
			aliases: Aliases::new(args.unseal.clone(), wake.clone()),
			unseal: args.unseal.clone(),
			saved_key: cc
				.storage
				.and_then(|storage| storage.get_string(KEY_STORAGE)),
			key_to_save: None,
			saved_auth: cc
				.storage
				.and_then(|storage| storage.get_string(AUTH_STORAGE))
				.map(|raw| SavedAuth::parse(&raw))
				.unwrap_or_default(),
			auth_dirty: false,
			url_auth: None,
			pending_auth_save: None,
			browse: BrowseState::new(
				cc.storage
					.and_then(|storage| storage.get_string(BROWSE_STORAGE)),
				cc.storage
					.and_then(|storage| storage.get_string(BROWSE_BOOKMARKS_STORAGE))
					.map(|raw| browse::parse_bookmarks(&raw))
					.unwrap_or_default(),
			),
			browse_to_save: None,
			browse_auth: None,
			pending_browse_auth_save: None,
			map: (1, 1, 1),
			done: false,
			net: None,
			url_prompt: None,
			auth_prompt: None,
			read_ms: 0.0,
			failed: None,
			start: parse_tick(args.tick.as_deref())?,
			start_ms: args.ms,
			started: false,
			player: Player {
				ms: 0.0,
				playing: !args.profile && !args.paused,
				speed: 1.0,
			},
			cam: Camera {
				x: 0.0,
				y: 0.0,
				z: args.z,
				zoom: args.zoom.unwrap_or(1.0),
				zoomed: args.zoom.is_some(),
				follow: None,
			},
			icons: Icons::start(move || icon_wake(), !args.no_cache),
			atlas: Atlas::default(),
			maptext: Maptext::default(),
			particles: Systems::default(),
			shown: None,
			busy: None,
			next_id: 0,
			view_tiles: (19.0, 15.0),
			last_frame: Instant::now(),
			stats: Stats::default(),
			show_stats: args.profile || args.stats,
			show_chat: !args.profile
				&& cfg!(any(windows, target_os = "linux", target_arch = "wasm32")),
			show_players: !args.profile
				&& cc
					.storage
					.and_then(|storage| storage.get_string(PLAYERS_STORAGE))
					.is_some_and(|raw| raw == "1"),
			players_dirty: false,
			chat: Chat::default(),
			audio: Audio::new(volume, muted),
			sound_dirty: false,
			#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
			chat_panel: None,
			profile: args.profile.then(Profile::default),
			srgb: state.target_format.is_srgb(),
			wake,
			title: String::new(),
			gpu_ms,
			notes: Vec::new(),
			placed: args.rect.is_some(),
			use_cache: !args.no_cache,
			picks: Vec::new(),
			pick_box: [0.0; 4],
			hovered: None,
			follow_wanted: args.follow.clone(),
			follow_search: None,
			players_search: String::new(),
			show_game_names: false,
			player_planes: args.player_planes,
			night_vision: args.night_vision,
			lock_fit: zoom_modes.as_bytes().first() == Some(&b'1'),
			pixel_perfect: zoom_modes.as_bytes().get(1) == Some(&b'1'),
			zoom_wish: args.zoom.unwrap_or(1.0),
			zoom_modes_dirty: false,
			pan_dirs: [0.0; 2],
			pan_targets: [None; 2],
			pan_speed: 0.0,
			zoom_glide: None,
			lock_room: egui::Vec2::ZERO,
			has_cube: false,
			fine_center: None,
			goto: String::new(),
			goto_failed: None,
			icon_pack: String::new(),
			pack_missing: None,
			fallback,
			webgl,
			device,
			queue,
			renderer,
			export_signal,
			live_export: None,
			url: None,
			#[cfg(target_arch = "wasm32")]
			shared: None,
			#[cfg(not(target_arch = "wasm32"))]
			path: None,
			screen: (0.0, 0.0),
			timelapse: Default::default(),
			neko: Neko::default(),
		};
		if let Some([x0, y0, x1, y1]) = args.rect {
			app.cam.x = (x0 + x1 + 1) as f32 / 2.0;
			app.cam.y = (y0 + y1 + 1) as f32 / 2.0;
			app.view_tiles = ((x1 - x0 + 1) as f32, (y1 - y0 + 1) as f32);
		}
		if let Some(file) = args.file {
			cfg_select! {
				target_arch = "wasm32" => {
					app.open_url(file.to_string_lossy().into_owned(), None, false)
				}
				// a local path stays as it was given, UTF-8 or not
				_ => match file.to_str() {
					Some(url) if crate::is_url(url) => app.open_url(url.to_owned(), None, false),
					_ => app.open(Open::Path(file)),
				},
			}
			app.placed = args.rect.is_some();
		}
		if let Some(url) = args.browse {
			let url = app.browse.open_url(url);
			app.start_browse(url, None, false);
		}
		Ok(app)
	}

	/// Opens a URL, using `creds` if given or saved credentials for its domain
	/// otherwise. When `remember` is set, `creds` are saved once the host
	/// accepts the request.
	fn open_url(&mut self, url: String, creds: Option<Credentials>, remember: bool) {
		let domain = auth::domain_of(&url);
		let (effective, pending_save) = match creds {
			Some(creds) => {
				let save = remember
					.then(|| domain.map(|domain| (domain, creds.clone())))
					.flatten();
				(Some(creds), save)
			}
			None => {
				let saved = domain
					.as_deref()
					.and_then(|domain| self.saved_auth.get(domain))
					.cloned();
				(saved, None)
			}
		};
		let header = effective.as_ref().map(Credentials::header_value);
		self.open(Open::Url { url, auth: header });
		self.url_auth = effective;
		self.pending_auth_save = pending_save;
	}

	fn commit_pending_auth(&mut self) {
		if let Some((domain, creds)) = self.pending_auth_save.take() {
			self.saved_auth.set(domain, creds);
			self.auth_dirty = true;
		}
	}

	fn start_browse(&mut self, raw_url: String, creds: Option<Credentials>, remember: bool) {
		let url = match browse::normalize_dir_url(&raw_url) {
			Ok(url) => url,
			Err(err) => {
				self.browse.set_error(err);
				return;
			}
		};
		let domain = auth::domain_of(&url);
		let (effective, pending_save) = match creds {
			Some(creds) => {
				let save = remember
					.then(|| domain.clone().map(|domain| (domain, creds.clone())))
					.flatten();
				(Some(creds), save)
			}
			None => {
				let reused = domain.as_deref().and_then(|domain| {
					self.browse_auth
						.as_ref()
						.filter(|(saved_domain, _)| saved_domain == domain)
						.map(|(_, creds)| creds)
						.or_else(|| self.saved_auth.get(domain))
						.cloned()
				});
				(reused, None)
			}
		};
		let header = effective.as_ref().map(Credentials::header_value);
		self.browse_auth = domain.zip(effective);
		self.pending_browse_auth_save = pending_save;
		self.browse.start_fetch(&url, header, self.wake.clone());
	}

	fn poll_browse(&mut self) {
		match self.browse.poll() {
			BrowsePoll::Idle => {}
			BrowsePoll::Loaded(url) => {
				if let Some((domain, creds)) = self.pending_browse_auth_save.take() {
					self.saved_auth.set(domain, creds);
					self.auth_dirty = true;
				}
				self.browse_to_save = Some(url);
			}
			BrowsePoll::AuthRequired(url) => {
				self.pending_browse_auth_save = None;
				let domain = auth::domain_of(&url);
				let matching = self
					.browse_auth
					.as_ref()
					.filter(|(saved_domain, _)| domain.as_deref() == Some(saved_domain.as_str()));
				let rejected = matching.is_some();
				let username = matching
					.map(|(_, creds)| creds.username.clone())
					.unwrap_or_default();
				self.auth_prompt = Some(AuthPrompt {
					target: AuthTarget::Browse(url),
					domain,
					username,
					password: String::new(),
					remember: true,
					rejected,
					focus_pending: true,
				});
			}
		}
	}

	fn open(&mut self, open: Open) {
		self.file_number += 1;
		let wake = self.wake.clone();
		self.file = Some(open.name());
		self.url = match &open {
			Open::Url { url, .. } => Some(url.clone()),
			_ => None,
		};
		self.url_auth = None;
		self.pending_auth_save = None;
		self.auth_prompt = None;
		// a reload would open the old round again
		#[cfg(target_arch = "wasm32")]
		if let Open::File(_) = &open {
			crate::web::set_query(None);
		}
		#[cfg(not(target_arch = "wasm32"))]
		{
			self.path = match &open {
				Open::Path(path) => Some(path.clone()),
				Open::Url { .. } => None,
			};
		}
		self.net = None;
		self.icon_pack.clear();
		self.pack_missing = None;
		// the old one goes first: in a browser that ends its worker
		self.source = None;
		self.source = Some(Source::open(open, self.use_cache, move || wake()));
		self.icons.open(self.file_number);
		self.chat.open(self.file_number);
		self.audio.open();
		self.atlas.clear();
		self.maptext = Maptext::default();
		self.ticks.clear();
		self.ckeys.clear();
		self.aliases = Aliases::new(self.unseal.clone(), self.wake.clone());
		self.done = false;
		self.failed = None;
		self.notes.clear();
		self.placed = false;
		self.started = false;
		self.shown = None;
		self.busy = None;
		self.neko.reset();
	}

	/// Hands the icon pack the open file names to the icon worker: beside the
	/// file on the desktop, beside its URL in a browser. A file the page was
	/// given has no folder to look in, so its pack has to be dropped too.
	fn find_pack(&mut self) {
		let missing = format!(
			"this round's icons are in {}; drop that file here",
			self.icon_pack
		);
		#[cfg(not(target_arch = "wasm32"))]
		{
			use crate::icons::PackAt;
			if let Some(url) = &self.url {
				let auth = self.url_auth.as_ref().map(Credentials::header_value);
				match url::Url::parse(url).and_then(|url| url.join(&self.icon_pack)) {
					Ok(pack) => self.icons.pack(PackAt::Url {
						url: pack.into(),
						auth,
					}),
					Err(err) => {
						self.pack_missing = Some(format!("{} beside {url}: {err}", self.icon_pack));
					}
				}
				return;
			}
			let Some(path) = self
				.path
				.as_ref()
				.map(|path| path.with_file_name(&self.icon_pack))
			else {
				return;
			};
			if path.is_file() {
				self.icons.pack(PackAt::Path(path));
			} else {
				self.pack_missing = Some(missing);
			}
		}
		#[cfg(target_arch = "wasm32")]
		{
			let auth = self.url_auth.as_ref().map(Credentials::header_value);
			match self
				.url
				.as_deref()
				.map(|url| crate::web::pack_url(url, &self.icon_pack))
			{
				// fetched by the icon worker the first time an icon needs it
				Some(Ok(url)) => {
					self.audio.pack(url.clone(), auth.clone());
					let at = match auth {
						Some(auth) => js_sys::Array::of2(&url.into(), &auth.into()).into(),
						None => url.into(),
					};
					self.icons.pack(at);
				}
				Some(Err(err)) => self.pack_missing = Some(err),
				None => self.pack_missing = Some(missing),
			}
		}
	}

	/// A dropped file that is no recording, while the open one names a pack:
	/// that pack.
	fn drop_pack(&mut self, at: crate::icons::PackAt) {
		self.pack_missing = None;
		self.icons.pack(at);
		if let Some(shown) = &mut self.shown {
			shown.stale = true;
		}
	}

	/// The last tick at or before `ms`, as `main.mjs`'s `tickAt`.
	fn tick_at(&self, ms: f64) -> usize {
		self.ticks
			.partition_point(|tick| tick.time_ms <= ms)
			.saturating_sub(1)
	}

	fn first_ms(&self) -> f64 {
		self.ticks.first().map_or(0.0, |tick| tick.time_ms)
	}

	fn last_ms(&self) -> f64 {
		self.ticks.last().map_or(0.0, |tick| tick.time_ms)
	}

	fn take_source(&mut self) {
		let Some(source) = &self.source else {
			return;
		};
		for message in source.take() {
			match message {
				FromSource::Progress {
					ticks,
					tick_ms,
					ckeys,
					aliases,
					map,
					resources,
					fonts,
					codebase,
					icon_pack,
					stored,
					chat,
					sounds,
					sound_files,
					net,
					done,
					warnings,
					read_ms,
				} => {
					self.commit_pending_auth();
					if net.is_some() {
						self.net = net;
					}
					self.chat.extend(*chat);
					self.audio.extend(*sounds, sound_files);
					if let Some(game) = replay_view::game(&codebase) {
						self.maptext.set_stylesheet(game.map_style);
					}
					self.has_cube = crate::planecube::cube(&codebase).is_some();
					for (_, bytes) in fonts {
						self.maptext.add_font(&bytes);
					}
					if self.icon_pack.is_empty() && !icon_pack.is_empty() {
						self.icon_pack = icon_pack;
						self.find_pack();
					}
					self.ticks.extend(ticks);
					self.tick_ms = tick_ms;
					self.ckeys.extend(ckeys);
					self.aliases.add(aliases, self.saved_key.as_deref());
					// the camera starts on the middle of the map, once the map
					// has a size, unless --rect put it somewhere
					if !self.placed && map.0 > 0 {
						self.cam.x = map.0 as f32 / 2.0;
						self.cam.y = map.1 as f32 / 2.0;
						self.placed = true;
					}
					self.map = map;
					self.read_ms = read_ms;
					self.audio.stored(&stored);
					// an op list may name a stored icon
					self.icons.stored(stored);
					self.icons.resources(resources);
					for warning in warnings {
						eprintln!("{warning}");
					}
					if done {
						self.done = true;
						self.icons.finished();
						if let Some(profile) = &mut self.profile {
							profile.read_in(read_ms);
						}
					}
					self.start_playing();
				}
				FromSource::Worlds {
					id,
					worlds,
					seek_ms,
					world_ms,
					atoms,
					decode_ms,
				} => {
					self.stats.time("seek", seek_ms);
					self.stats.time("world", world_ms);
					if cfg!(target_arch = "wasm32") {
						self.stats.time("world decode", decode_ms);
					}
					self.stats.count("state atoms", atoms as f64);
					self.show(id, worlds);
				}
				FromSource::Downloading(net) => {
					// on wasm, Downloading(0, None, Loading) fires while fetch
					// is still in flight
					if net.received > 0 || net.total.is_some() || net.state != NetState::Loading {
						self.commit_pending_auth();
					}
					self.net = Some(net);
					self.start_playing();
				}
				FromSource::Note(note) => {
					eprintln!("{note}");
					self.notes.push(note);
				}
				FromSource::AuthRequired => {
					self.pending_auth_save = None;
					self.busy = None;
					if let Some(url) = self.url.clone() {
						let domain = auth::domain_of(&url);
						let rejected = self.url_auth.is_some();
						let username = self
							.url_auth
							.as_ref()
							.map(|creds| creds.username.clone())
							.unwrap_or_default();
						self.auth_prompt = Some(AuthPrompt {
							target: AuthTarget::Replay(url),
							domain,
							username,
							password: String::new(),
							remember: true,
							rejected,
							focus_pending: true,
						});
					}
				}
				FromSource::Failed(err) => {
					self.pending_auth_save = None;
					eprintln!("{err}");
					self.failed = Some(err);
					self.busy = None;
				}
			}
		}
	}

	/// Sets the clock once the tick it starts on has been read.
	fn start_playing(&mut self) {
		if self.started || self.ticks.is_empty() {
			return;
		}
		// a live round is never done, so the last tick is the newest once
		// reading in has caught up with the download
		let caught_up = self.net.as_ref().is_some_and(|net| {
			matches!(
				net.state,
				NetState::Checking | NetState::Live | NetState::Stalled
			)
		});
		let index = match self.start {
			TickPick::First => 0,
			TickPick::Last if !self.done && !caught_up => return,
			TickPick::Last => self.ticks.len() - 1,
			TickPick::Seq(seq) => match self.ticks.iter().position(|tick| tick.seq == seq) {
				Some(index) => index,
				None if self.done => 0,
				None => return,
			},
		};
		self.player.ms = self.ticks[index].time_ms + self.start_ms;
		self.started = true;
	}

	fn screen_tiles(&self, size: egui::Vec2) -> (f32, f32) {
		(
			size.x / (self.cam.zoom * self.tile()),
			size.y / (self.cam.zoom * self.tile()),
		)
	}

	/// The tiles the camera sees, plus the margin, on the map.
	fn wanted_rect(&self, screen: (f32, f32)) -> Rect {
		let clamp_x = |x: f32| (x.max(0.0) as u32).min(self.map.0.saturating_sub(1));
		let clamp_y = |y: f32| (y.max(0.0) as u32).min(self.map.1.saturating_sub(1));
		Rect {
			x0: clamp_x((self.cam.x - screen.0 / 2.0).floor() - MARGIN),
			y0: clamp_y((self.cam.y - screen.1 / 2.0).floor() - MARGIN),
			x1: clamp_x((self.cam.x + screen.0 / 2.0).ceil() - 1.0 + MARGIN),
			y1: clamp_y((self.cam.y + screen.1 / 2.0).ceil() - 1.0 + MARGIN),
			z: self.cam.z,
		}
	}

	/// Whether the World on screen does not cover what is wanted. Asked for
	/// with the margin, refetched only once the screen leaves what came.
	fn needs_world(&self, index: usize, screen: (f32, f32)) -> bool {
		let Some(shown) = &self.shown else {
			return true;
		};
		if shown.index != index
			|| shown.world.follow != self.cam.follow
			|| shown.world.player_planes != self.player_planes
		{
			return true;
		}
		if self.cam.follow.is_none() && shown.world.rect.z != self.cam.z {
			return true;
		}
		let rect = shown.world.rect;
		let (w, h) = (self.map.0 as f32, self.map.1 as f32);
		(self.cam.x - screen.0 / 2.0).max(0.0) < rect.x0 as f32
			|| (self.cam.y - screen.1 / 2.0).max(0.0) < rect.y0 as f32
			|| (self.cam.x + screen.0 / 2.0).min(w) > (rect.x1 + 1) as f32
			|| (self.cam.y + screen.1 / 2.0).min(h) > (rect.y1 + 1) as f32
	}

	fn pump(&mut self, screen: (f32, f32)) {
		if !self.started || self.busy.is_some() {
			return;
		}
		let index = self.tick_at(self.player.ms);
		if !self.needs_world(index, screen) {
			return;
		}
		// a glide needs the ticks before: the last one shown when playback just
		// stepped on, else the last few, so a seek lands with things mid-glide
		let stepped = self.shown.as_ref().is_some_and(|shown| {
			shown.world.follow == self.cam.follow
				&& shown.world.player_planes == self.player_planes
				&& if index == shown.index {
					shown.world.rect.z == self.cam.z || self.cam.follow.is_some()
				} else {
					index > shown.index && index - shown.index <= CATCH_UP_TICKS
				}
		});
		// a step fetches only the tick, carrying the glides on from what shows
		let first = if stepped {
			index
		} else {
			index.saturating_sub(SEEK_GLIDE_TICKS)
		};
		self.next_id += 1;
		let id = self.next_id;
		let rect = self.wanted_rect(screen);
		if let Some(source) = &self.source {
			source.want(Want {
				id,
				ticks: self.ticks[first..=index]
					.iter()
					.map(|tick| tick.seq)
					.collect(),
				rect,
				follow: self.cam.follow.clone(),
				player_planes: self.player_planes,
			});
		}
		self.busy = Some((id, index, stepped));
	}

	fn show(&mut self, id: u64, worlds: Vec<World>) {
		let Some((wanted, index, stepped)) = self.busy else {
			return;
		};
		if wanted != id {
			return;
		}
		self.busy = None;
		// a seek starts its glides from the ticks it fetched, not from what
		// showed
		let mut last: Option<World> = self
			.shown
			.take()
			.map(|shown| shown.world)
			.filter(|_| stepped);
		for mut next in worlds {
			if let Some(last) = &last
				&& last.rect.z == next.rect.z
			{
				let at = self
					.ticks
					.iter()
					.find(|tick| tick.seq == next.tick)
					.map_or(next.time_ms, |tick| tick.time_ms);
				let tile = next.tile(self.tile_flag).unwrap_or(self.tile_flag);
				glide::carry(last, &mut next, at, tile, self.tick_ms);
			}
			last = Some(next);
		}
		let world = last.expect("a request names at least one tick");
		// a world that is not square is refused, not drawn wrong
		let tile = match world.tile(self.tile_flag) {
			Ok(tile) => tile,
			Err(err) => {
				self.failed = Some(err);
				return;
			}
		};
		let screen = camera::screen_of(&world, &self.icons.slots, tile);
		if let Some([x0, y0, x1, y1]) = screen {
			self.view_tiles = ((x1 - x0) as f32, (y1 - y0) as f32);
		}
		if world.map.0 > 0 {
			if !self.placed {
				self.cam.x = world.map.0 as f32 / 2.0;
				self.cam.y = world.map.1 as f32 / 2.0;
				self.placed = true;
			}
			self.map = world.map;
		}
		self.cam.z = world.rect.z;
		let used = world.icons.clone();
		let chat = &self.chat;
		self.icons.keep(|id| used.contains(&id) || chat.holds(id));
		if let Some(profile) = &mut self.profile {
			profile.world_arrived(index);
		}
		self.particles.retain(|owner| world.has_particles(owner));
		self.shown = Some(Shown {
			index,
			world,
			list: None,
			built_at: f64::NAN,
			night_vision: false,
			stale: true,
		});
	}

	/// The tile size of what is on screen: its header's icon size, else
	/// `--tile`.
	fn tile(&self) -> f32 {
		self.shown
			.as_ref()
			.and_then(|shown| shown.world.tile(self.tile_flag).ok())
			.unwrap_or(self.tile_flag)
	}

	/// The player whose mob the cursor is on, by what the last frame drew.
	/// Sprites above it do not block it, so a player under a cloud still
	/// counts.
	fn player_under(&self, response: &egui::Response) -> Option<(u32, String)> {
		let at = response.hover_pos().filter(|_| response.hovered())?;
		let shown = self.shown.as_ref()?;
		let rect = response.rect;
		let [x0, y0, x1, y1] = self.pick_box;
		let point = [
			x0 + (at.x - rect.min.x) / rect.width() * (x1 - x0),
			y0 + (rect.max.y - at.y) / rect.height() * (y1 - y0),
		];
		self.picks.iter().rev().find_map(|pick| {
			let Member::Atom(AtomKind::Mob, mob) = pick.atom else {
				return None;
			};
			let client = shown
				.world
				.clients
				.iter()
				.find(|client| client.mob == Some(mob))?;
			pick.hit(point).map(|_| (mob, client.ckey.clone()))
		})
	}

	/// Eases the zoom to `to`, keeping the map point `anchor` (screen points from the map's
	/// middle, y up) where it is. A new target takes over from wherever the last one had got to.
	fn glide_zoom_to(&mut self, to: f32, anchor: Option<egui::Vec2>) {
		if self.zoom_glide.as_ref().is_some_and(|glide| glide.to == to)
			|| (self.zoom_glide.is_none() && self.cam.zoom == to)
		{
			return;
		}
		self.zoom_glide = Some(ZoomGlide {
			from: self.cam.zoom,
			to,
			elapsed: 0.0,
			anchor,
		});
	}

	/// Moves a zoom glide on by `dt` seconds; whether one is still running.
	fn step_zoom_glide(&mut self, dt: f32, tile: f32) -> bool {
		let Some(glide) = &mut self.zoom_glide else {
			return false;
		};
		glide.elapsed += dt;
		let t = (glide.elapsed / ZOOM_GLIDE_SECONDS).min(1.0);
		let eased = 1.0 - (1.0 - t).powi(3);
		let zoom = glide.from * (glide.to / glide.from).powf(eased);
		if let Some(a) = glide.anchor
			&& self.cam.follow.is_none()
		{
			self.cam.x += a.x / (self.cam.zoom * tile) - a.x / (zoom * tile);
			self.cam.y += a.y / (self.cam.zoom * tile) - a.y / (zoom * tile);
		}
		self.cam.zoom = zoom;
		if t >= 1.0 {
			self.cam.zoom = glide.to;
			self.zoom_glide = None;
		}
		true
	}

	/// "lock fit" holds the zoom: someone is followed.
	fn zoom_locked(&self) -> bool {
		self.lock_fit && self.cam.follow.is_some()
	}

	/// With the zoom locked, sets it to fit the followed player's screen into
	/// what is left of the window, leaving the chat at least
	/// `LOCKED_MIN_CHAT`, and returns the width the chat then takes.
	fn lock_zoom_to_follow(&mut self, ui: &egui::Ui) -> Option<f32> {
		if !self.zoom_locked() {
			return None;
		}
		let room = ui.available_rect_before_wrap();
		let (view_w, view_h) = (
			self.view_tiles.0 * self.tile(),
			self.view_tiles.1 * self.tile(),
		);
		let chat = self.show_chat;
		let map_room = if chat {
			(room.width() - LOCKED_MIN_CHAT).max(view_w * 0.01)
		} else {
			room.width()
		};
		let fit = (map_room / view_w).min(room.height() / view_h).max(0.01);
		self.zoom_wish = fit;
		self.cam.zoomed = false;
		let zoom = if self.pixel_perfect {
			pixel_perfect(fit, ui.ctx().pixels_per_point())
		} else {
			fit
		};
		let resized = std::mem::replace(&mut self.lock_room, room.size()) != room.size();
		if self.pixel_perfect && !resized {
			self.glide_zoom_to(zoom, None);
		} else {
			self.zoom_glide = None;
			self.cam.zoom = zoom;
		}
		chat.then(|| (room.width() - view_w * self.cam.zoom).max(LOCKED_MIN_CHAT))
	}

	fn input(&mut self, ui: &egui::Ui, response: &egui::Response) {
		let tile = self.tile();
		if self.step_zoom_glide(ui.input(|i| i.stable_dt.min(0.1)), tile) {
			ui.ctx().request_repaint();
		}
		if response.dragged_by(PointerButton::Primary) {
			let delta = response.drag_delta();
			if delta != egui::Vec2::ZERO {
				self.cam.follow = None;
				self.pan_targets = [None; 2];
				self.cam.x -= delta.x / (self.cam.zoom * tile);
				self.cam.y += delta.y / (self.cam.zoom * tile);
			}
		}
		if response.hovered() {
			let scroll = ui.input(|i| i.smooth_scroll_delta.y);
			if scroll != 0.0 && !self.zoom_locked() {
				let from = if self.pixel_perfect {
					self.zoom_wish
				} else {
					self.cam.zoom
				};
				let wish = (from * (scroll * ZOOM_SPEED).exp()).clamp(MIN_ZOOM, MAX_ZOOM);
				self.zoom_wish = wish;
				// the map point under the cursor stays under it (following, the
				// mob stays centred instead)
				let anchor = response
					.hover_pos()
					.filter(|_| self.cam.follow.is_none())
					.map(|at| {
						egui::vec2(
							at.x - response.rect.center().x,
							response.rect.center().y - at.y,
						)
					});
				if self.pixel_perfect {
					self.glide_zoom_to(pixel_perfect(wish, ui.ctx().pixels_per_point()), anchor);
				} else {
					if let Some(a) = anchor {
						self.cam.x += a.x / (self.cam.zoom * tile) - a.x / (wish * tile);
						self.cam.y += a.y / (self.cam.zoom * tile) - a.y / (wish * tile);
					}
					self.zoom_glide = None;
					self.cam.zoom = wish;
				}
				self.cam.zoomed = true;
			}
		}
		let hovered = self.player_under(response);
		if hovered != self.hovered {
			self.hovered = hovered;
			if let Some(shown) = &mut self.shown {
				shown.stale = true;
			}
		}
		if let Some((_, ckey)) = &self.hovered
			&& let Some(shown) = &self.shown
			&& let Some(client) = shown.world.clients.iter().find(|c| &c.ckey == ckey)
		{
			let alias = self.aliases.label(&client.ckey);
			let game_name = client.game_name.as_ref().filter(|_| self.show_game_names);
			let label = match (&client.name, game_name) {
				(Some(name), Some(game)) => format!("{alias} - {name} ({game})"),
				(Some(name), None) => format!("{alias} - {name}"),
				(None, _) => alias.to_owned(),
			};
			egui::Tooltip::for_widget(response).at_pointer().show(|ui| {
				ui.set_max_width(ui.spacing().tooltip_width);
				ui.label(label);
			});
		}
		if response.clicked_by(PointerButton::Primary)
			&& let Some((_, ckey)) = &self.hovered
		{
			self.cam.follow = Some(ckey.clone());
		}
		let typing = ui.ctx().egui_wants_keyboard_input();
		if typing {
			return;
		}
		let pans = [
			([Key::ArrowLeft, Key::A], (-1.0, 0.0)),
			([Key::ArrowRight, Key::D], (1.0, 0.0)),
			([Key::ArrowUp, Key::W], (0.0, 1.0)),
			([Key::ArrowDown, Key::S], (0.0, -1.0)),
		];
		let mut panned = false;
		let points_per_tile = self.cam.zoom * tile;
		ui.input(|i| {
			let mut pan = egui::Vec2::ZERO;
			for (keys, (dx, dy)) in pans {
				if keys.iter().any(|&key| i.key_down(key)) {
					pan += egui::vec2(dx, dy);
				}
			}
			let dt = i.stable_dt.min(0.1);
			if pan != egui::Vec2::ZERO {
				let speed = PAN_POINTS_PER_SECOND / points_per_tile
					* if i.modifiers.shift { 3.0 } else { 1.0 };
				let step = pan.normalized() * speed * dt;
				self.cam.follow = None;
				self.cam.x += step.x;
				self.cam.y += step.y;
				self.pan_speed = speed;
				panned = true;
			}
			// an axis let go glides on to the next tile centre ahead, as a ghost's step finishes
			let (dirs, pos) = ([pan.x, pan.y], [&mut self.cam.x, &mut self.cam.y]);
			for (axis, pos) in pos.into_iter().enumerate() {
				let was = self.pan_dirs[axis];
				if dirs[axis] != 0.0 {
					self.pan_targets[axis] = None;
				} else if was != 0.0 && self.cam.follow.is_none() {
					self.pan_targets[axis] = Some(tile_centre_ahead(*pos, was));
				}
				if let Some(target) = self.pan_targets[axis] {
					let left = target - *pos;
					let step = self.pan_speed * dt;
					if left.abs() <= step {
						*pos = target;
						self.pan_targets[axis] = None;
					} else {
						*pos += step.copysign(left);
						panned = true;
					}
				}
			}
			self.pan_dirs = dirs;
			if self.cam.follow.is_some() {
				self.pan_targets = [None; 2];
			}
			if i.key_pressed(Key::PageUp) {
				self.cam.follow = None;
				self.cam.z = (self.cam.z + 1).min(self.map.2.saturating_sub(1));
			}
			if i.key_pressed(Key::PageDown) {
				self.cam.follow = None;
				self.cam.z = self.cam.z.saturating_sub(1);
			}
			if i.key_pressed(Key::Space) {
				self.player.playing = !self.player.playing;
			}
			if i.key_pressed(Key::N) && !i.modifiers.any() {
				self.night_vision = !self.night_vision;
			}
			if i.key_pressed(Key::P) && !i.modifiers.any() {
				self.show_players = !self.show_players;
				self.players_dirty = true;
			}
			// egui has no key for < or >, so Shift with comma still reads as
			// comma
			let jump = if i.modifiers.command {
				Some(LONG_JUMP_MS)
			} else if i.modifiers.shift {
				Some(SHORT_JUMP_MS)
			} else {
				None
			};
			if i.key_pressed(Key::Comma) {
				match jump {
					Some(ms) => self.jump(-ms),
					None => self.step_to(self.tick_at(self.player.ms).saturating_sub(1)),
				}
			}
			if i.key_pressed(Key::Period) {
				match jump {
					Some(ms) => self.jump(ms),
					None => self.step_to(self.tick_at(self.player.ms) + 1),
				}
			}
		});
		if panned {
			ui.ctx().request_repaint();
		}
	}

	#[cfg(not(target_arch = "wasm32"))]
	fn pick_file(&mut self) {
		if let Some(file) = rfd::FileDialog::new()
			.add_filter("replay", &["replay"])
			.pick_file()
		{
			self.open(Open::Path(file));
		}
	}

	/// A browser's dialog answers later, through `picked`.
	#[cfg(target_arch = "wasm32")]
	fn pick_file(&mut self) {
		let picked = self.picked.0.clone();
		let wake = self.wake.clone();
		wasm_bindgen_futures::spawn_local(async move {
			if let Some(file) = rfd::AsyncFileDialog::new()
				.add_filter("replay", &["replay"])
				.pick_file()
				.await
			{
				let _ = picked.send(file.inner().clone());
				wake();
			}
		});
	}

	fn step_to(&mut self, index: usize) {
		if self.ticks.is_empty() {
			return;
		}
		self.player.playing = false;
		self.player.ms = self.ticks[index.min(self.ticks.len() - 1)].time_ms;
	}

	/// Moves the clock by `ms`, inside the recording, playing or not.
	fn jump(&mut self, ms: f64) {
		if self.ticks.is_empty() {
			return;
		}
		self.player.ms = (self.player.ms + ms).clamp(self.first_ms(), self.last_ms());
	}

	/// Lands on what the seek box says.
	fn go_to(&mut self) {
		let landed = match goto::parse(&self.goto) {
			Ok(Goto::Ms(ms)) if ms <= self.last_ms() - self.first_ms() => Ok(self.first_ms() + ms),
			Ok(Goto::Ms(_)) => Err(format!("{} is past the end", self.goto.trim())),
			Ok(Goto::Tick(seq)) => self
				.ticks
				.iter()
				.find(|tick| tick.seq >= seq)
				.map(|tick| tick.time_ms)
				.ok_or_else(|| format!("no tick {seq} has been read")),
			Err(err) => Err(err),
		};
		match landed {
			Ok(ms) => self.player.ms = ms,
			Err(err) => self.goto_failed = Some(err),
		}
	}

	/// Draws the free-camera and filtered player rows, returning true if one
	/// was clicked. Shared by the top-bar follow dropdown and the left players
	/// sidebar.
	fn follow_entries(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
		let query = query.to_lowercase();
		let mut picked = ui
			.selectable_value(&mut self.cam.follow, None, "Free camera")
			.clicked();
		let mut clients = self
			.shown
			.as_ref()
			.map(|shown| shown.world.clients.clone())
			.unwrap_or_default();
		clients.sort_by_cached_key(|client| self.aliases.label(&client.ckey).to_lowercase());
		for client in clients {
			let game_name = client.game_name.as_ref().filter(|_| self.show_game_names);
			let shown = self.aliases.label(&client.ckey);
			let matches = client.ckey.to_lowercase().contains(&query)
				|| shown.to_lowercase().contains(&query)
				|| client
					.name
					.iter()
					.chain(game_name)
					.any(|name| name.to_lowercase().contains(&query));
			if !matches {
				continue;
			}
			let name = match (&client.name, game_name) {
				(Some(name), Some(game)) => format!("{shown} - {name} ({game})"),
				(Some(name), None) => format!("{shown} - {name}"),
				(None, _) => shown.to_owned(),
			};
			let label = if client.online {
				egui::RichText::new(name)
			} else {
				egui::RichText::new(format!("{name} (offline)")).weak()
			};
			picked |= ui
				.selectable_value(&mut self.cam.follow, Some(client.ckey.clone()), label)
				.clicked();
		}
		picked
	}

	/// Top utility bar: file menu, camera/follow controls on the left, view and
	/// panel toggles on the right.
	fn top_bar(&mut self, ui: &mut egui::Ui) {
		ui.horizontal(|ui| {
			if ui
				.toggle_value(&mut self.show_players, labelled(icon::USERS, "Players"))
				.on_hover_text("Toggle players sidebar (P)")
				.changed()
			{
				self.players_dirty = true;
			}
			ui.add_enabled_ui(self.live_export.is_none(), |ui| {
				if cfg!(feature = "no-file-menu") {
					return;
				}
				ui.menu_button(labelled(icon::FOLDER_OPEN, "File"), |ui| {
					if ui.button("Open file...").clicked() {
						self.pick_file();
						ui.close();
					}
					if ui.button("From URL...").clicked() {
						self.url_prompt = Some(UrlPrompt::new());
						ui.close();
					}
					if ui.button("Browse URL...").clicked() {
						if let Some(url) = self.browse.open_modal() {
							self.start_browse(url, None, false);
						}
						ui.close();
					}
				});
			});
			ui.separator();
			if !self.show_players {
				let following = self.cam.follow.clone().map_or_else(
					|| "Free camera".to_owned(),
					|ckey| self.aliases.label(&ckey),
				);
				let following = labelled(icon::EYE, &following);
				// clicking the search box or checkbox must not count as picking
				// an entry
				let follow_menu = egui::ComboBox::from_id_salt("follow")
					.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
					.selected_text(following)
					.show_ui(ui, |ui| {
						let fresh = self.follow_search.is_none();
						let search = self.follow_search.get_or_insert_default();
						let edit = ui.add(
							egui::TextEdit::singleline(search)
								.hint_text(labelled(icon::MAGNIFYING_GLASS, "Search")),
						);
						if fresh {
							edit.request_focus();
						}
						let query = search.clone();
						ui.checkbox(&mut self.show_game_names, "In-game names");
						ui.separator();
						if self.follow_entries(ui, &query) {
							ui.close();
						}
					});
				if follow_menu.inner.is_none() {
					self.follow_search = None;
				}
			}
			if let Some(key) = self.aliases.key_box(ui) {
				self.saved_key = Some(key.clone());
				self.key_to_save = Some(key);
			}
			let mut z = self.cam.z;
			egui::ComboBox::from_id_salt("level")
				.width(92.0)
				.selected_text(labelled(icon::STACK, &format!("Level {}", z + 1)))
				.show_ui(ui, |ui| {
					for level in 0..self.map.2 {
						ui.selectable_value(&mut z, level, format!("Level {}", level + 1));
					}
				});
			if z != self.cam.z {
				self.cam.follow = None;
				self.cam.z = z;
			}
			let fit = egui::Button::new(icon::CORNERS_OUT);
			if ui
				.add_enabled(self.cam.zoomed && !self.zoom_locked(), fit)
				.on_hover_text("Fit the map to the window")
				.on_disabled_hover_text("Fit the map to the window")
				.clicked()
			{
				self.cam.zoomed = false;
				self.zoom_glide = None;
			}
			let lock = ui
				.toggle_value(&mut self.lock_fit, labelled(icon::LOCK_SIMPLE, "Lock fit"))
				.on_hover_text(
					"While following, keep the zoom fitted to the player's screen, with the chat \
					 taking the rest of the width",
				);
			let pixels = ui
				.toggle_value(
					&mut self.pixel_perfect,
					labelled(icon::GRID_NINE, "Pixel perfect"),
				)
				.on_hover_text("Zoom only to whole screen pixels per map pixel");
			if lock.changed() || pixels.changed() {
				self.zoom_modes_dirty = true;
				if self.lock_fit {
					self.cam.zoomed = false;
				}
			}

			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
				ui.toggle_value(&mut self.show_chat, labelled(icon::CHAT_TEXT, "Chat"));
				ui.toggle_value(&mut self.show_stats, icon::CHART_BAR)
					.on_hover_text("Stats");
				ui.toggle_value(
					&mut self.timelapse.open,
					labelled(icon::FILM_STRIP, "Export"),
				);
				#[cfg(target_arch = "wasm32")]
				self.share_button(ui);
				#[cfg(target_arch = "wasm32")]
				self.sound_control(ui);
				ui.separator();
				ui.toggle_value(&mut self.night_vision, labelled(icon::MOON, "Night vision"))
					.on_hover_text("Toggle night vision (N)");
			});
		});
	}

	#[cfg(target_arch = "wasm32")]
	fn sound_control(&mut self, ui: &mut egui::Ui) {
		if !self.audio.any() {
			return;
		}
		let mut volume = self.audio.volume;
		ui.spacing_mut().slider_width = 70.0;
		let slider = ui
			.add(egui::Slider::new(&mut volume, 0.0..=1.0).show_value(false))
			.on_hover_text("Volume");
		if slider.changed() {
			self.audio.volume = volume;
			self.audio.muted = volume == 0.0;
			self.sound_dirty = true;
		}
		let icon = if self.audio.muted {
			icon::SPEAKER_SLASH
		} else {
			icon::SPEAKER_HIGH
		};
		if ui
			.button(icon)
			.on_hover_text(if self.audio.muted { "Unmute" } else { "Mute" })
			.clicked()
		{
			self.audio.muted = !self.audio.muted;
			if !self.audio.muted && self.audio.volume == 0.0 {
				self.audio.volume = 0.6;
			}
			self.sound_dirty = true;
		}
	}

	fn resolve_follow(&mut self) {
		if self.cam.follow.is_some() {
			self.follow_wanted = None;
		}
		let (Some(wanted), Some(shown)) = (&self.follow_wanted, &self.shown) else {
			return;
		};
		let clients = &shown.world.clients;
		let found = clients
			.iter()
			.find(|client| client.ckey == *wanted)
			.or_else(|| {
				clients
					.iter()
					.find(|client| self.aliases.label(&client.ckey).eq_ignore_ascii_case(wanted))
			})
			.map(|client| client.ckey.clone());
		if found.is_some() || self.aliases.settled() {
			self.cam.follow = found;
			self.follow_wanted = None;
		}
	}

	/// With the free camera, plays the nearest player's sounds, shifted to be
	/// heard from the middle of the screen.
	fn hear(&mut self) {
		let seq = self
			.ticks
			.get(self.tick_at(self.player.ms))
			.map_or(0, |tick| tick.seq);
		let audible = self.player.playing
			&& self.player.speed <= MAX_SOUND_SPEED
			&& self.live_export.is_none();
		let listener = match &self.cam.follow {
			Some(ckey) => Some((ckey.clone(), [0.0; 2])),
			None => self.shown.as_ref().and_then(|shown| {
				shown
					.world
					.clients
					.iter()
					.filter_map(|client| {
						let (x, y, z) = client.tile.filter(|_| client.online)?;
						let shift = [x as f32 + 0.5 - self.cam.x, y as f32 + 0.5 - self.cam.y];
						(z == self.cam.z).then_some((client.ckey.clone(), shift))
					})
					.min_by(|(_, a), (_, b)| {
						let far = |[x, y]: [f32; 2]| x * x + y * y;
						far(*a).total_cmp(&far(*b))
					})
			}),
		};
		let listener = listener.as_ref().map(|(ckey, shift)| audio::Listener {
			ckey,
			shift: *shift,
		});
		self.audio.update(listener, seq, audible);
	}

	/// Copies a link to this moment: the tick, and the player followed or the
	/// tiles the free camera shows.
	#[cfg(target_arch = "wasm32")]
	fn share_button(&mut self, ui: &mut egui::Ui) {
		const COPIED_FOR: Duration = Duration::from_secs(2);
		let copied = self.shared.is_some_and(|at| at.elapsed() < COPIED_FOR);
		let label = if copied {
			labelled(icon::CHECK, "Copied")
		} else {
			labelled(icon::LINK, "Share")
		};
		let button = ui
			.add_enabled(
				self.url.is_some() && !self.ticks.is_empty(),
				egui::Button::new(label),
			)
			.on_hover_text(match &self.cam.follow {
				Some(_) => "Copy a link to this moment, following this player",
				None => "Copy a link to this moment and this part of the map",
			})
			.on_disabled_hover_text("Only a recording opened from a link can be shared");
		if copied {
			ui.ctx().request_repaint_after(COPIED_FOR);
		}
		if button.clicked()
			&& let Some(url) = crate::web::share_url(&self.share_moment())
		{
			ui.ctx().copy_text(url);
			self.shared = Some(Instant::now());
		}
	}

	#[cfg(target_arch = "wasm32")]
	fn share_moment(&self) -> Vec<(&'static str, String)> {
		let index = self.tick_at(self.player.ms);
		let tick = &self.ticks[index];
		let mut moment = vec![("tick", tick.seq.to_string()), ("paused", String::new())];
		let ms = (self.player.ms - tick.time_ms).round();
		if ms >= 1.0 {
			moment.push(("ms", ms.to_string()));
		}
		match &self.cam.follow {
			Some(ckey) => moment.push(("follow", ckey.clone())),
			None => {
				let last = |len: u32| len.saturating_sub(1) as f32;
				let (w, h) = self.screen;
				let x0 = (self.cam.x - w / 2.0).floor().clamp(0.0, last(self.map.0));
				let y0 = (self.cam.y - h / 2.0).floor().clamp(0.0, last(self.map.1));
				let x1 = ((self.cam.x + w / 2.0).ceil() - 1.0).clamp(x0, last(self.map.0));
				let y1 = ((self.cam.y + h / 2.0).ceil() - 1.0).clamp(y0, last(self.map.1));
				moment.push(("rect", format!("{x0},{y0},{x1},{y1}")));
				moment.push(("z", self.cam.z.to_string()));
			}
		}
		moment
	}

	/// Collapsible left sidebar with an always-visible searchable player list.
	fn players_sidebar(&mut self, ui: &mut egui::Ui) {
		ui.add(
			egui::TextEdit::singleline(&mut self.players_search)
				.hint_text(labelled(icon::MAGNIFYING_GLASS, "Search players"))
				.desired_width(f32::INFINITY),
		);
		ui.checkbox(&mut self.show_game_names, "In-game names");
		ui.separator();
		let query = self.players_search.clone();
		egui::ScrollArea::vertical()
			.auto_shrink([false, false])
			.show(ui, |ui| {
				self.follow_entries(ui, &query);
			});
	}

	/// Bottom timeline dock: full-width main and fine scrubbers on row 1,
	/// transport, time readout, live/download status, go-to, and speed on row
	/// 2.
	fn timeline_bar(&mut self, ui: &mut egui::Ui) {
		let (first, last) = (self.first_ms(), self.last_ms());
		ui.horizontal(|ui| {
			let mut at = self.player.ms - first;
			let span = (last - first).max(1.0);
			let avail = ui.available_width();
			let gap = ui.spacing().item_spacing.x;
			let fine_label_w = 30.0;
			let has_fine = last > first;
			let fine_w = if has_fine {
				(avail * 0.24).clamp(120.0, 280.0)
			} else {
				0.0
			};
			let main_w = if has_fine {
				(avail - fine_w - fine_label_w - gap * 2.0).max(80.0)
			} else {
				avail.max(80.0)
			};
			// a slider draws slider_width wide whatever space it is given
			ui.spacing_mut().slider_width = main_w;
			if ui
				.add(egui::Slider::new(&mut at, 0.0..=span).show_value(false))
				.changed()
			{
				self.player.ms = first + at;
			}
			if has_fine {
				ui.weak("±1m");
				let center = self.fine_center.unwrap_or(self.player.ms);
				let lo = (center - FINE_SPAN_MS / 2.0)
					.min(last - FINE_SPAN_MS)
					.max(first);
				let hi = (lo + FINE_SPAN_MS).min(last);
				let mut fine_at = self.player.ms.clamp(lo, hi);
				ui.spacing_mut().slider_width = fine_w;
				let response = ui
					.add(egui::Slider::new(&mut fine_at, lo..=hi).show_value(false))
					.on_hover_text("2 minutes around now");
				if response.changed() {
					self.player.ms = fine_at;
				}
				self.fine_center = response.is_pointer_button_down_on().then_some(center);
			}
		});
		ui.horizontal(|ui| {
			let (play_icon, play_tip) = if self.player.playing {
				(icon::PAUSE, "Pause (Space)")
			} else {
				(icon::PLAY, "Play (Space)")
			};
			let play = egui::Button::new(egui::RichText::new(play_icon).size(15.0))
				.fill(theme::ACCENT)
				.min_size(egui::vec2(40.0, 24.0));
			if ui.add(play).on_hover_text(play_tip).clicked() {
				if self.done && self.player.ms >= last {
					self.player.ms = first;
				}
				self.player.playing = !self.player.playing;
			}
			for (label, ms) in [("-1m", -LONG_JUMP_MS), ("-10s", -SHORT_JUMP_MS)] {
				if ui.button(label).clicked() {
					self.jump(ms);
				}
			}
			if ui
				.button(icon::CARET_LEFT)
				.on_hover_text("Previous tick")
				.clicked()
			{
				self.step_to(self.tick_at(self.player.ms).saturating_sub(1));
			}
			if ui
				.button(icon::CARET_RIGHT)
				.on_hover_text("Next tick")
				.clicked()
			{
				self.step_to(self.tick_at(self.player.ms) + 1);
			}
			for (label, ms) in [("+10s", SHORT_JUMP_MS), ("+1m", LONG_JUMP_MS)] {
				if ui.button(label).clicked() {
					self.jump(ms);
				}
			}
			ui.separator();
			let mmss = |ms: f64| {
				let s = (ms / 1000.0).max(0.0) as u64;
				format!("{}:{:02}", s / 60, s % 60)
			};
			let tick = self
				.ticks
				.get(self.tick_at(self.player.ms))
				.map_or(0, |tick| tick.seq);
			ui.label(
				egui::RichText::new(format!(
					"{} / {}",
					mmss(self.player.ms - first),
					mmss(last - first)
				))
				.monospace()
				.strong(),
			);
			ui.label(
				egui::RichText::new(format!("tick {tick}"))
					.monospace()
					.weak(),
			);
			match self.net.as_ref().map(|net| (net.state, net)) {
				Some((NetState::Loading, net)) => {
					ui.weak(match net.total {
						Some(total) if total > 0 => {
							format!("downloading {}%", (net.received * 100 / total).min(100))
						}
						_ => format!("downloading {:.1} MB", net.received as f64 / 1048576.0),
					});
				}
				Some((NetState::Live | NetState::Stalled, net)) => {
					if net.state != NetState::Live {
						ui.weak("waiting for the server");
					}
					let live = egui::Button::new(labelled(icon::BROADCAST, "Live")).fill(
						if net.state == NetState::Live {
							theme::LIVE
						} else {
							ui.visuals().widgets.inactive.bg_fill
						},
					);
					if ui
						.add(live)
						.on_hover_text("Jump to the live edge")
						.clicked()
					{
						self.player.ms = (last - LIVE_BEHIND_MS).max(first);
						self.player.playing = true;
					}
				}
				Some((NetState::Checking | NetState::Done, _)) => {}
				None if !self.done && self.file.is_some() => {
					ui.weak(format!("reading in: {} ticks", self.ticks.len()));
				}
				None => {}
			}

			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				egui::ComboBox::from_id_salt("speed")
					.width(58.0)
					.selected_text(format!("{}×", self.player.speed))
					.show_ui(ui, |ui| {
						for speed in SPEEDS {
							ui.selectable_value(&mut self.player.speed, speed, format!("{speed}×"));
						}
					});
				let edit = ui.add(
					egui::TextEdit::singleline(&mut self.goto)
						.hint_text(labelled(icon::CLOCK, "Go to time or tick"))
						.desired_width(170.0),
				);
				if edit.changed() {
					self.goto_failed = None;
				}
				// Enter also takes the focus away, so Space plays again
				if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
					self.go_to();
				}
				if let Some(err) = &self.goto_failed {
					ui.colored_label(theme::ERROR, err);
				}
			});
		});
	}

	/// The clip and timelapse export panel, on both desktop and browser.
	fn timelapse_window(&mut self, ctx: &egui::Context) {
		let mut client_names: crate::types::FastMap<
			&str,
			(&Option<String>, &Option<String>, bool),
		> = crate::types::FastMap::default();
		if let Some(shown) = &self.shown {
			for client in &shown.world.clients {
				client_names.insert(
					client.ckey.as_str(),
					(&client.name, &client.game_name, client.online),
				);
			}
		}
		let mut players: Vec<crate::timelapse_window::PlayerChoice> = self
			.ckeys
			.iter()
			.map(|ckey| {
				let shown_ckey = self.aliases.label(ckey);
				let label = match client_names.get(ckey.as_str()) {
					Some((Some(name), Some(game), _)) if self.show_game_names => {
						format!("{shown_ckey} - {name} ({game})")
					}
					Some((Some(name), _, _)) => format!("{shown_ckey} - {name}"),
					_ => shown_ckey.to_owned(),
				};
				let mut search = format!("{} {} {}", ckey, shown_ckey, label).to_lowercase();
				if let Some((_, Some(game), _)) = client_names.get(ckey.as_str()) {
					search.push(' ');
					search.push_str(&game.to_lowercase());
				}
				crate::timelapse_window::PlayerChoice {
					ckey: ckey.clone(),
					label,
					search,
				}
			})
			.collect();
		players.sort_by_cached_key(|a| a.label.to_lowercase());
		players.dedup_by(|a, b| a.ckey == b.ckey);

		let view_tiles = (
			(self.view_tiles.0.round() as u32).max(1),
			(self.view_tiles.1.round() as u32).max(1),
		);
		let index = if self.ticks.is_empty() {
			0
		} else {
			self.tick_at(self.player.ms).min(self.ticks.len() - 1)
		};
		let now = crate::timelapse_window::Now {
			file_number: self.file_number,
			#[cfg(not(target_arch = "wasm32"))]
			file: self.path.as_ref(),
			has_source: self.source.is_some() || self.live_export.is_some(),
			live_busy: self.live_export.is_some(),
			webgl: self.webgl,
			ticks: &self.ticks,
			index,
			done: self.done,
			map: self.map,
			cam_center: (self.cam.x, self.cam.y),
			cam_z: self.cam.z,
			screen_tiles: (self.screen.0.max(3.0), self.screen.1.max(3.0)),
			view_tiles,
			follow: self.cam.follow.clone(),
			players: &players,
			has_cube: self.has_cube,
			player_planes: self.player_planes,
			night_vision: self.night_vision,
			#[cfg(not(target_arch = "wasm32"))]
			use_cache: self.use_cache,
			tile: self.tile(),
			#[cfg(not(target_arch = "wasm32"))]
			tile_flag: self.tile_flag,
		};
		if let Some(start) = self.timelapse.show(ctx, &now, self.wake.clone()) {
			self.start_live_export(start);
		}
	}

	fn start_live_export(&mut self, start: crate::timelapse_window::LiveStart) {
		#[cfg(not(target_arch = "wasm32"))]
		let Some(out_path) = rfd::FileDialog::new()
			.add_filter("mp4 video", &["mp4"])
			.set_file_name(&start.suggested_name)
			.save_file()
		else {
			let _ = start.finished.send(Ok("cancelled".to_owned()));
			return;
		};

		let Some(source) = self.source.take() else {
			let _ = start
				.finished
				.send(Err("no open recording source".to_owned()));
			return;
		};
		let was_playing = self.player.playing;
		self.player.playing = false;
		self.busy = None;

		let borrowed = crate::live_export::BorrowedViewer {
			source,
			icons: std::mem::replace(&mut self.icons, Icons::empty()),
			atlas: std::mem::take(&mut self.atlas),
			maptext: std::mem::take(&mut self.maptext),
			particles: std::mem::take(&mut self.particles),
			next_id: self.next_id,
		};
		let preview: crate::live_export::SharedPreview = Arc::default();
		let params = crate::live_export::LiveParams {
			config: start.config,
			ticks: self.ticks.clone().into(),
			tick_ms: self.tick_ms,
			tile: self.tile(),
			map: (self.map.0, self.map.1),
			default_follow_tiles: (
				(self.view_tiles.0.round() as u32).max(1),
				(self.view_tiles.1.round() as u32).max(1),
			),
			srgb: self.srgb,
			device: self.device.clone(),
			queue: self.queue.clone(),
			renderer: self.renderer.clone(),
			progress: start.progress,
			preview: preview.clone(),
			signal: self.export_signal.clone(),
			wake_ui: self.wake.clone(),
		};
		#[cfg(target_arch = "wasm32")]
		let rx = crate::live_export::spawn_wasm(borrowed, params, start.suggested_name);
		#[cfg(not(target_arch = "wasm32"))]
		let rx = crate::live_export::spawn_desktop_url(borrowed, params, out_path);

		self.live_export = Some(ActiveLiveExport {
			rx,
			finished: start.finished,
			preview,
			was_playing,
		});
	}

	fn poll_live_export(&mut self) {
		let finished = self
			.live_export
			.as_ref()
			.and_then(|active| active.rx.try_recv().ok());
		let Some(outcome) = finished else {
			return;
		};
		let active = self.live_export.take().expect("received from active");
		self.source = Some(outcome.borrowed.source);
		self.icons = outcome.borrowed.icons;
		self.atlas = outcome.borrowed.atlas;
		self.maptext = outcome.borrowed.maptext;
		self.particles = outcome.borrowed.particles;
		self.next_id = outcome.borrowed.next_id;
		self.notes.extend(outcome.notes);
		self.shown = None;
		self.busy = None;
		self.player.playing = active.was_playing;
		let _ = active.finished.send(outcome.result);
	}

	/// The draw list for the World on screen at `now`: built for each new
	/// World, and again every frame while something animates.
	// debt: rebuilt whole every frame an animate() chain or a flick runs on
	// screen. Port incremental.mjs if the draw list passes 4 ms at p95 a frame
	// following a busy player (README, Speed)
	fn update_list(&mut self, now: f64) {
		let tile = self.tile();
		let clock0 = self.first_ms();
		let Some(shown) = &mut self.shown else {
			return;
		};
		let animated = shown.list.as_ref().is_some_and(|list| list.animated > 0);
		if shown.list.is_some()
			&& !shown.stale
			&& shown.night_vision == self.night_vision
			&& !(animated && now != shown.built_at)
		{
			return;
		}
		let started = Instant::now();
		let looker = Looker { now, clock0 };
		let sight = Sight::new(&shown.world);
		let mut setup = camera::setup(&shown.world, tile);
		if self.night_vision {
			setup.light_cutoff = crate::planecube::NIGHT_VISION_CUTOFF;
		}
		setup.highlight = self.hovered.as_ref().map(|(mob, _)| *mob);
		let list = drawlist::build(
			&shown.world,
			&self.icons.slots,
			&looker,
			sight.as_ref(),
			&setup,
			(tile, tile),
		);
		self.stats
			.time("draw list", started.elapsed().as_secs_f64() * 1e3);
		self.stats.count("entries", list.arena.len() as f64);
		self.stats.count("animated", list.animated as f64);
		shown.list = Some(list);
		shown.built_at = now;
		shown.night_vision = self.night_vision;
		shown.stale = false;
	}

	fn draw_map(&mut self, ui: &mut egui::Ui) {
		let size = ui.available_size();
		let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
		if let Some(active) = &self.live_export {
			ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
			if let Some((blit, (vw, vh))) = *active.preview.lock()
				&& vw > 0.0 && vh > 0.0
			{
				let scale = (rect.width() / vw).min(rect.height() / vh).max(0.01);
				let fitted = egui::Vec2::new(vw * scale, vh * scale);
				let preview_rect = egui::Rect::from_center_size(rect.center(), fitted);
				ui.painter().add(egui_wgpu::Callback::new_paint_callback(
					preview_rect,
					MapCallback {
						job: Mutex::new(None),
						blit,
					},
				));
			} else {
				ui.painter().text(
					rect.center(),
					egui::Align2::CENTER_CENTER,
					"preparing export...",
					egui::FontId::proportional(18.0),
					egui::Color32::GRAY,
				);
			}
			return;
		}
		// a key or a drag that lands on the window would change what the
		// profile measures
		if self.profile.is_none() {
			self.input(ui, &response);
		}
		if !self.zoom_locked() && !self.cam.zoomed {
			let fit = (rect.width() / (self.view_tiles.0 * self.tile()))
				.min(rect.height() / (self.view_tiles.1 * self.tile()))
				.max(0.01);
			self.zoom_wish = fit;
			self.cam.zoom = if self.pixel_perfect {
				pixel_perfect(fit, ui.ctx().pixels_per_point())
			} else {
				fit
			};
		} else if self.pixel_perfect && !self.zoom_locked() && self.zoom_glide.is_none() {
			self.cam.zoom = pixel_perfect(self.cam.zoom, ui.ctx().pixels_per_point());
		}
		let screen = self.screen_tiles(rect.size());
		self.screen = screen;
		self.pump(screen);
		let now = self.player.ms;
		let new_world = self
			.shown
			.as_ref()
			.is_some_and(|shown| shown.list.is_none());
		self.update_list(now);
		let tile = self.tile();
		let tick_ms = self.tick_ms;
		#[cfg(target_arch = "wasm32")]
		if self.shown.as_ref().is_none_or(|shown| shown.list.is_none()) {
			crate::web::mark(false, self.done, rect);
		}
		let Some(shown) = &self.shown else {
			ui.painter().text(
				rect.center(),
				egui::Align2::CENTER_CENTER,
				if self.file.is_some() {
					"reading in"
				} else {
					"drop a .replay here"
				},
				egui::FontId::proportional(18.0),
				egui::Color32::GRAY,
			);
			return;
		};
		let Some(list) = &shown.list else {
			return;
		};
		let world = &shown.world;
		let mut cam_glide = None;
		if self.cam.follow.is_some()
			&& let Some((x, y, glide)) =
				camera::follow(world, &self.icons.slots, now, tile, tick_ms)
		{
			self.cam.x = x;
			self.cam.y = y;
			cam_glide = glide;
		}
		let view = camera::view_box(world, self.cam.x, self.cam.y, screen, tile);
		let (frame, shown_box) = compose::frame_of(&view, tile);
		let pinned = camera::screen_shift(world, self.cam.x, self.cam.y, tile);
		let offset = |e: &Entry| {
			if e.src.screen {
				// plane masters and relays carry the map, which stays put
				let carries_map = e.pm || e.rs.is_some();
				return if carries_map {
					cam_glide
				} else {
					pinned.or(cam_glide)
				};
			}
			let (kind, id) = e.src.mover?;
			glide::offset(world, world.get(kind, id)?, now, tile, tick_ms)
		};
		let started = Instant::now();
		self.icons
			.prioritize(list.visible_icons(shown_box, tile, offset));
		self.icons.want(list.need.iter().copied());
		if new_world {
			self.icons.want(world.icons.iter().copied());
		}
		self.maptext.prepare(list, &self.icons.slots);
		self.atlas.begin_frame();
		let mut composed = compose::walk(
			list,
			Env {
				frame,
				view: shown_box,
				icons: &self.icons.slots,
				atlas: &mut self.atlas,
				world,
				maptext: &self.maptext,
				particles: &mut self.particles,
				now,
				background: [0.0, 0.0, 0.0, 1.0],
				tile: (tile, tile),
				offset: &offset,
			},
		);
		self.picks = std::mem::take(&mut composed.picks);
		self.pick_box = shown_box;
		self.stats
			.time("compose", started.elapsed().as_secs_f64() * 1e3);
		self.stats.count("sprites", composed.sprites.len() as f64);
		self.stats.count("runs", composed.runs as f64);
		self.stats.count("surfaces", composed.surfaces as f64);
		self.stats.count("waiting", composed.waiting as f64);
		self.stats
			.count("uploaded KiB", self.atlas.uploaded_bytes as f64 / 1024.0);
		self.stats
			.count("atlas layers", self.atlas.layers_in_use() as f64);
		self.stats.count("atlas resets", self.atlas.resets as f64);
		let ready = composed.waiting == 0
			&& list.need.is_empty()
			&& self.busy.is_none()
			&& shown.index == self.tick_at(now);
		#[cfg(target_arch = "wasm32")]
		crate::web::mark(ready, self.done, rect);
		if let Some(profile) = &mut self.profile {
			profile.picture(ready);
		}
		let blit = BlitParams {
			origin: [shown_box[0] - frame.x0, shown_box[1] - frame.y0],
			size: [view.w, view.h],
			height: frame.h as f32,
			srgb: u32::from(self.srgb),
			pad: [0; 2],
		};
		let job = Job {
			composed,
			frame,
			uploads: std::mem::take(&mut self.atlas.uploads),
		};
		ui.painter().add(egui_wgpu::Callback::new_paint_callback(
			rect,
			MapCallback {
				job: Mutex::new(Some(job)),
				blit,
			},
		));
		let hovered = self.player_under(&response);
		if hovered != self.hovered {
			self.hovered = hovered;
			if let Some(shown) = &mut self.shown {
				shown.stale = true;
			}
			ui.ctx().request_repaint();
		}
	}

	/// A closed panel gets no updates and catches up when it opens.
	#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
	fn chat_panel(
		&mut self,
		frame: &eframe::Frame,
		response: Option<egui::Response>,
		ctx: &egui::Context,
	) {
		let rect = response.as_ref().map(|r| r.rect);
		if self.chat_panel.is_none() && rect.is_some() {
			#[cfg(any(windows, target_os = "linux"))]
			match ChatPanel::new(frame, ctx) {
				Ok(panel) => self.chat_panel = Some(panel),
				Err(err) => {
					eprintln!("{err}");
					self.notes.push(err);
					self.show_chat = false;
					return;
				}
			}
			#[cfg(target_arch = "wasm32")]
			{
				let _ = frame;
				self.chat_panel = Some(ChatPanel::default());
			}
		}
		let calls = match rect {
			Some(_) => {
				let tick = self
					.shown
					.as_ref()
					.and_then(|shown| self.ticks.get(shown.index))
					.map_or(0, |tick| tick.seq);
				let ckey = self.cam.follow.as_deref();
				let title =
					ckey.map_or_else(|| "everyone".to_owned(), |ckey| self.aliases.label(ckey));
				self.chat
					.update(tick, ckey, &title, &self.ticks, &mut self.icons)
			}
			None => Vec::new(),
		};
		let Some(panel) = &mut self.chat_panel else {
			return;
		};
		#[cfg(target_os = "linux")]
		panel.paint(response, ctx);
		#[cfg(not(target_os = "linux"))]
		{
			// both the Windows WebView2 child window and the browser chat
			// <aside> sit above the egui canvas, so step aside while a menu or
			// modal is open
			let popup = ctx.any_popup_open()
				|| self.url_prompt.is_some()
				|| self.auth_prompt.is_some()
				|| self.browse.open;
			panel.place(rect.filter(|_| !popup), ctx);
		}
		for call in calls {
			panel.call(call);
		}
	}

	/// The From URL prompt: Enter opens what it holds, Escape or a click
	/// outside closes it.
	fn url_window(&mut self, ctx: &egui::Context) {
		let Some(prompt) = &mut self.url_prompt else {
			return;
		};
		let mut submit = false;
		let mut forget: Option<String> = None;
		let saved_auth = &self.saved_auth;
		let modal = egui::Modal::new(egui::Id::unique("from url")).show(ctx, |ui| {
			let domain = auth::domain_of(prompt.url.trim());
			let saved_for_domain = domain.as_deref().and_then(|d| saved_auth.get(d));
			let enter = ui.input(|i| i.key_pressed(Key::Enter));

			ui.horizontal(|ui| {
				let edit = ui.add(
					egui::TextEdit::singleline(&mut prompt.url)
						.hint_text("https://...")
						.desired_width(480.0),
				);
				if prompt.focus_url {
					edit.request_focus();
					prompt.focus_url = false;
				}
				if ((edit.lost_focus() && enter) || ui.button("Open").clicked())
					&& !prompt.url.trim().is_empty()
				{
					submit = true;
				}
			});

			ui.horizontal(|ui| {
				let toggled = ui.checkbox(&mut prompt.use_auth, "HTTP auth").changed();
				if toggled
					&& prompt.use_auth
					&& prompt.username.is_empty()
					&& prompt.password.is_empty()
					&& let Some(saved) = saved_for_domain
				{
					prompt.username = saved.username.clone();
					prompt.password = saved.password.clone();
					prompt.loaded_domain = domain.clone();
				}
				if let (Some(domain), Some(_)) = (&domain, saved_for_domain) {
					if !prompt.use_auth {
						ui.label(format!("Saved login for {domain}"));
					}
					if ui.button("Forget").clicked() {
						forget = Some(domain.clone());
					}
				}
			});

			if prompt.use_auth {
				if domain != prompt.loaded_domain
					&& prompt.username.is_empty()
					&& prompt.password.is_empty()
					&& let Some(saved) = saved_for_domain
				{
					prompt.username = saved.username.clone();
					prompt.password = saved.password.clone();
					prompt.loaded_domain = domain.clone();
				}
				egui::Grid::new("url auth").num_columns(2).show(ui, |ui| {
					ui.label("Username");
					let user = ui
						.add(egui::TextEdit::singleline(&mut prompt.username).desired_width(240.0));
					ui.end_row();
					ui.label("Password");
					let pass = ui.add(
						egui::TextEdit::singleline(&mut prompt.password)
							.password(true)
							.desired_width(240.0),
					);
					ui.end_row();
					if (user.lost_focus() || pass.lost_focus())
						&& enter && !prompt.url.trim().is_empty()
					{
						submit = true;
					}
				});
				if let Some(domain) = &domain {
					ui.checkbox(&mut prompt.remember, format!("Remember for {domain}"));
				}
			}
		});
		if let Some(domain) = forget {
			if self.saved_auth.remove(&domain) {
				self.auth_dirty = true;
			}
			if let Some(prompt) = &mut self.url_prompt
				&& prompt.loaded_domain.as_deref() == Some(domain.as_str())
			{
				prompt.username.clear();
				prompt.password.clear();
				prompt.loaded_domain = None;
			}
		}
		if submit {
			let prompt = self.url_prompt.take().expect("open above");
			let url = prompt.url.trim().to_owned();
			let creds = prompt.use_auth.then_some(Credentials {
				username: prompt.username,
				password: prompt.password,
			});
			#[cfg(target_arch = "wasm32")]
			crate::web::set_query(Some(&url));
			self.open_url(url, creds, prompt.remember);
		} else if modal.should_close() {
			self.url_prompt = None;
		}
	}

	/// Prompt shown when a URL responds with 401 Unauthorized.
	fn auth_window(&mut self, ctx: &egui::Context) {
		let Some(prompt) = &mut self.auth_prompt else {
			return;
		};
		let mut submit = false;
		let mut cancel = false;
		let modal = egui::Modal::new(egui::Id::unique("http auth")).show(ctx, |ui| {
			let target = prompt.domain.as_deref().unwrap_or(prompt.target.url());
			ui.label(format!("Authentication required for {target}"));
			if prompt.rejected {
				ui.colored_label(theme::ERROR, "Invalid username or password");
			}
			let enter = ui.input(|i| i.key_pressed(Key::Enter));
			egui::Grid::new("auth prompt")
				.num_columns(2)
				.show(ui, |ui| {
					ui.label("Username");
					let user = ui
						.add(egui::TextEdit::singleline(&mut prompt.username).desired_width(240.0));
					ui.end_row();
					ui.label("Password");
					let pass = ui.add(
						egui::TextEdit::singleline(&mut prompt.password)
							.password(true)
							.desired_width(240.0),
					);
					ui.end_row();
					if prompt.focus_pending {
						if prompt.username.is_empty() {
							user.request_focus();
						} else {
							pass.request_focus();
						}
						prompt.focus_pending = false;
					}
					if (user.lost_focus() || pass.lost_focus()) && enter {
						submit = true;
					}
				});
			if let Some(domain) = &prompt.domain {
				ui.checkbox(&mut prompt.remember, format!("Remember for {domain}"));
			}
			ui.horizontal(|ui| {
				if ui.button("Open").clicked() {
					submit = true;
				}
				if ui.button("Cancel").clicked() {
					cancel = true;
				}
			});
		});
		if submit {
			let prompt = self.auth_prompt.take().expect("open above");
			let creds = Credentials {
				username: prompt.username,
				password: prompt.password,
			};
			match prompt.target {
				AuthTarget::Replay(url) => self.open_url(url, Some(creds), prompt.remember),
				AuthTarget::Browse(url) => self.start_browse(url, Some(creds), prompt.remember),
			}
		} else if cancel || modal.should_close() {
			let prompt = self.auth_prompt.take().expect("open above");
			match prompt.target {
				AuthTarget::Replay(url) => self.failed = Some(format!("{url}: HTTP 401")),
				AuthTarget::Browse(url) => self.browse.set_error(format!("{url}: HTTP 401")),
			}
		}
	}

	fn stats_window(&mut self, ctx: &egui::Context) {
		let mut open = self.show_stats;
		egui::Window::new("Stats").open(&mut open).show(ctx, |ui| {
			egui::Grid::new("timings").striped(true).show(ui, |ui| {
				ui.label("ms");
				ui.label("last");
				ui.label("p50");
				ui.label("p95");
				ui.end_row();
				for (name, series) in &self.stats.series {
					ui.label(*name);
					ui.label(format!("{:.2}", series.last()));
					ui.label(format!("{:.2}", series.quantile(0.5)));
					ui.label(format!("{:.2}", series.quantile(0.95)));
					ui.end_row();
				}
			});
			ui.separator();
			for (name, value) in &self.stats.counts {
				ui.label(format!("{name}: {value:.0}"));
			}
			ui.label(format!(
				"icons: {} held, {} waiting, {} decoded in {:.0} ms, {:.0} MiB",
				self.icons.slots.len(),
				self.icons.waiting(),
				self.icons.decoded,
				self.icons.decode_ms,
				self.icons.bytes() as f64 / 1048576.0
			));
			if let Some(memory) = process_memory() {
				ui.label(format!(
					"process memory: {:.0} MiB",
					memory as f64 / 1048576.0
				));
			}
			ui.label(format!("read in: {:.0} ms", self.read_ms));
			for note in &self.notes {
				ui.label(note);
			}
			ui.separator();
			ui.horizontal(|ui| {
				let link = |label, url| {
					egui::Hyperlink::from_label_and_url(label, url).open_in_new_tab(true)
				};
				ui.add(link("Source code", SOURCE_URL));
				// beside the page, put there by the Pages build
				#[cfg(target_arch = "wasm32")]
				ui.add(link("Licenses", "THIRD-PARTY-LICENSES.txt"));
			});
		});
		self.show_stats = open;
	}

	fn check_neko(&mut self, ctx: &egui::Context) {
		if self.neko.is_active() || self.profile.is_some() {
			return;
		}
		let (Some(follow), Some(shown)) = (self.cam.follow.as_deref(), self.shown.as_ref()) else {
			return;
		};
		let Some(client) = shown.world.clients.iter().find(|c| c.ckey == follow) else {
			return;
		};
		self.neko.check_trigger(
			client,
			&self.aliases.label(&client.ckey),
			ctx.content_rect(),
		);
	}
}

impl eframe::App for App {
	fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
		let real = Instant::now();
		let dt = (real - self.last_frame).as_secs_f64() * 1e3;
		self.last_frame = real;
		self.stats.time("frame", dt);
		if let Some(ms) = self.gpu_ms.lock().take() {
			self.stats.time("gpu", ms);
		}
		self.poll_live_export();
		self.poll_browse();
		let dropped = (self.live_export.is_none())
			.then(|| {
				ctx.input(|i| {
					i.raw.dropped_files.iter().find_map(|file| {
						cfg_select! {
							target_arch = "wasm32" => file.web_file().cloned().map(Open::File),
							_ => Some(file.path())
								.filter(|path| !path.as_os_str().is_empty())
								.map(|path| Open::Path(path.to_path_buf())),
						}
					})
				})
			})
			.flatten();
		if let Some(open) = dropped {
			let is_recording = open.name().ends_with(".replay");
			match open {
				_ if is_recording || self.icon_pack.is_empty() => self.open(open),
				#[cfg(not(target_arch = "wasm32"))]
				Open::Path(path) => self.drop_pack(crate::icons::PackAt::Path(path)),
				#[cfg(target_arch = "wasm32")]
				Open::File(file) => self.drop_pack(file.into()),
				Open::Url { .. } => unreachable!("a dropped file is never a URL"),
			}
		}
		#[cfg(target_arch = "wasm32")]
		if let Ok(file) = self.picked.1.try_recv() {
			self.open(Open::File(file));
		}
		self.take_source();
		if self.icons.take() {
			// text drawn before its inline icons came draws again
			self.maptext.retry();
			if let Some(shown) = &mut self.shown {
				shown.stale = true;
			}
		}
		if let Some(err) = self.icons.pack_error.take() {
			// the whole error is long (a URL), so the stats panel has it
			eprintln!("{err}");
			self.notes.push(err);
			self.pack_missing = Some(format!(
				"{} did not load; drop that file here",
				self.icon_pack
			));
		}
		if let Some(profile) = &mut self.profile {
			profile.drive(
				&mut self.player,
				&mut self.cam,
				&self.ticks,
				self.ckeys.first(),
				self.done,
				&mut self.stats,
				self.map.2,
			);
			// the window takes a frame or two to close, and the report is said
			// once
			if profile.finished() {
				profile.report();
				self.profile = None;
				ctx.send_viewport_cmd(egui::ViewportCommand::Close);
			}
		}
		if self.player.playing && self.started {
			let last = self.last_ms();
			self.player.ms = (self.player.ms + dt * f64::from(self.player.speed)).min(last);
			if self.player.ms >= last && self.done {
				self.player.playing = false;
			}
		}
		self.resolve_follow();
		self.hear();
		self.check_neko(ctx);
		self.neko.update(
			dt,
			ctx.input(|i| i.pointer.latest_pos()),
			ctx.content_rect(),
		);
		let busy = self.player.playing
			|| !self.done
			|| self.busy.is_some()
			|| self.icons.waiting() > 0
			|| self.profile.is_some()
			|| self.live_export.is_some();
		if busy {
			ctx.request_repaint();
		} else if self.neko.is_active() {
			ctx.request_repaint_after(Duration::from_millis(20));
		}
		let title = match (&self.file, self.failed.is_some()) {
			(_, true) => "replay-native: failed".to_owned(),
			(Some(file), false) => format!("replay-native: {file}"),
			(None, false) => "replay-native".to_owned(),
		};
		if title != self.title {
			ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
			// eframe's web runner leaves the tab's title alone
			#[cfg(target_arch = "wasm32")]
			crate::web::set_title(&title);
			self.title = title;
		}
	}

	fn persist_egui_memory(&self) -> bool {
		false
	}

	fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
		// saved now rather than at eframe's next autosave, so closing the
		// console window right after typing the key does not lose it
		if let Some(key) = self.key_to_save.take()
			&& let Some(storage) = frame.storage_mut()
		{
			storage.set_string(KEY_STORAGE, key);
			storage.flush();
		}
		if self.auth_dirty
			&& let Some(storage) = frame.storage_mut()
		{
			storage.set_string(AUTH_STORAGE, self.saved_auth.encode());
			storage.flush();
			self.auth_dirty = false;
		}
		if self.zoom_modes_dirty
			&& let Some(storage) = frame.storage_mut()
		{
			let bit = |on: bool| if on { '1' } else { '0' };
			storage.set_string(
				ZOOM_STORAGE,
				[bit(self.lock_fit), bit(self.pixel_perfect)]
					.iter()
					.collect(),
			);
			storage.flush();
			self.zoom_modes_dirty = false;
		}
		if self.sound_dirty
			&& let Some(storage) = frame.storage_mut()
		{
			let muted = if self.audio.muted { ",1" } else { "" };
			storage.set_string(SOUND_STORAGE, format!("{}{muted}", self.audio.volume));
			storage.flush();
			self.sound_dirty = false;
		}
		if self.players_dirty
			&& let Some(storage) = frame.storage_mut()
		{
			storage.set_string(
				PLAYERS_STORAGE,
				if self.show_players { "1" } else { "0" }.to_owned(),
			);
			storage.flush();
			self.players_dirty = false;
		}
		if let Some(url) = self.browse_to_save.take()
			&& let Some(storage) = frame.storage_mut()
		{
			storage.set_string(BROWSE_STORAGE, url);
			storage.flush();
		}
		if let Some(bookmarks) = self.browse.take_bookmarks_to_save()
			&& let Some(storage) = frame.storage_mut()
		{
			storage.set_string(BROWSE_BOOKMARKS_STORAGE, bookmarks);
			storage.flush();
		}
		egui::Panel::top("controls")
			.frame(theme::bar_frame())
			.show(ui, |ui| self.top_bar(ui));
		if self.fallback.is_some() || self.failed.is_some() || self.pack_missing.is_some() {
			egui::Panel::top("banners").show(ui, |ui| {
				if let Some(reason) = &self.fallback {
					ui.colored_label(theme::WARN, format!("WebGL2 fallback renderer: {reason}"));
				}
				if let Some(err) = &self.failed {
					ui.colored_label(theme::ERROR, err);
				}
				if let Some(missing) = &self.pack_missing {
					ui.colored_label(theme::ERROR, missing);
				}
			});
		}
		egui::Panel::bottom("timeline")
			.frame(theme::bar_frame())
			.show(ui, |ui| self.timeline_bar(ui));
		if self.show_players {
			egui::Panel::left("players")
				.resizable(true)
				.default_size(220.0)
				.min_size(170.0)
				.max_size(420.0)
				.show(ui, |ui| self.players_sidebar(ui));
		}
		let locked_chat = self.lock_zoom_to_follow(ui);
		let chat_response = self.show_chat.then(|| {
			let panel = egui::Panel::right("chat").default_size(420.0);
			let panel = match locked_chat {
				Some(width) => panel.resizable(false).exact_size(width),
				None => panel.resizable(true),
			};
			panel
				.show(ui, |ui| {
					// the panel shrinks to what it holds; the margin around
					// this stays egui's, so the resize handle still takes the
					// mouse
					let rect = ui.available_rect_before_wrap();
					let sense = if cfg!(target_os = "linux") {
						egui::Sense::click_and_drag()
					} else {
						egui::Sense::hover()
					};
					ui.allocate_rect(rect, sense)
				})
				.inner
		});
		#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
		self.chat_panel(frame, chat_response, ui.ctx());
		#[cfg(not(any(windows, target_os = "linux", target_arch = "wasm32")))]
		let _ = chat_response;
		egui::CentralPanel::default()
			.frame(egui::Frame::NONE)
			.show(ui, |ui| self.draw_map(ui));
		let ctx = ui.ctx().clone();
		if self.show_stats {
			self.stats_window(&ctx);
		}
		self.url_window(&ctx);
		if self.auth_prompt.is_none() {
			match self.browse.show(&ctx, self.url.as_deref()) {
				BrowseAction::None => {}
				BrowseAction::Fetch(url) => self.start_browse(url, None, false),
				BrowseAction::OpenReplay(url) => {
					let creds = auth::domain_of(&url).and_then(|domain| {
						self.browse_auth
							.as_ref()
							.filter(|(saved_domain, _)| saved_domain == &domain)
							.map(|(_, creds)| creds.clone())
					});
					#[cfg(target_arch = "wasm32")]
					crate::web::set_query(Some(&url));
					self.open_url(url, creds, false);
				}
			}
		}
		self.auth_window(&ctx);
		// runs while closed too: a run in flight still has to be heard back
		// from
		self.timelapse_window(&ctx);
		self.check_neko(&ctx);
		self.neko.draw(&ctx);
		if self.neko.is_active() {
			ctx.request_repaint_after(Duration::from_millis(20));
		}
	}
}

/// The largest zoom at or below `zoom` that makes each map pixel a whole number
/// of device pixels, or a whole fraction of one when zoomed out past 1.
fn pixel_perfect(zoom: f32, pixels_per_point: f32) -> f32 {
	let device = zoom * pixels_per_point;
	let snapped = if device >= 1.0 {
		device.floor()
	} else {
		1.0 / (1.0 / device).ceil()
	};
	snapped / pixels_per_point
}

#[cfg(test)]
mod zoom_tests {
	use super::pixel_perfect;

	#[test]
	fn tile_centre_ahead_goes_the_way_it_moved() {
		use super::tile_centre_ahead;
		assert_eq!(tile_centre_ahead(10.6, 1.0), 11.5);
		assert_eq!(tile_centre_ahead(10.6, -1.0), 10.5);
		assert_eq!(tile_centre_ahead(10.5, 1.0), 10.5);
		assert_eq!(tile_centre_ahead(10.4, -1.0), 9.5);
	}

	#[test]
	fn pixel_perfect_rounds_down_to_whole_device_pixels() {
		assert_eq!(pixel_perfect(2.7, 1.0), 2.0);
		assert_eq!(pixel_perfect(1.6, 2.0), 1.5);
		assert_eq!(pixel_perfect(3.0, 1.0), 3.0);
		assert_eq!(pixel_perfect(0.7, 1.0), 0.5);
		assert_eq!(pixel_perfect(0.3, 1.0), 0.25);
	}
}

/// The first tile centre at or past `pos` going the way `dir` points (centres sit at `n + 0.5`).
fn tile_centre_ahead(pos: f32, dir: f32) -> f32 {
	if dir > 0.0 {
		(pos - 0.5).ceil() + 0.5
	} else {
		(pos - 0.5).floor() + 0.5
	}
}

struct ZoomGlide {
	from: f32,
	to: f32,
	elapsed: f32,
	anchor: Option<egui::Vec2>,
}
