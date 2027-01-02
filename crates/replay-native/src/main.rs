//! A native replay viewer: plays a replay recording back in a desktop window,
//! or a browser page on WebGPU, drawn with wgpu, the controls in egui. It
//! reads the recording with replay-view and draws it with a port of seeker's
//! draw list and compositor; the README says what it draws and how it is
//! checked.

#![cfg_attr(feature = "no-console", windows_subsystem = "windows")]

mod aliases;
mod anim;
mod app;
mod audio;
mod auth;
mod browse;
#[cfg(not(target_arch = "wasm32"))]
mod cache;
mod camera;
mod chat;
#[cfg(any(windows, target_os = "linux"))]
mod chat_view;
#[allow(dead_code)]
mod compose;
mod download;
#[allow(dead_code)]
mod drawlist;
mod export;
mod filterargs;
mod glide;
mod goto;
mod gpu;
mod icon_store;
mod icons;
#[cfg(target_os = "linux")]
mod linux_icon;
mod live_export;
#[allow(dead_code)]
mod map_types;
mod maptext;
#[cfg(any(target_arch = "wasm32", test))]
mod mp4;
mod neko;
#[cfg(not(target_arch = "wasm32"))]
mod offscreen;
mod pack_url;
mod particles;
mod planecube;
mod profile;
#[cfg(any(target_arch = "wasm32", test))]
mod reverb;
#[allow(dead_code)]
mod sheets;
mod sight;
mod sound;
mod source;
mod stats;
#[cfg(not(target_arch = "wasm32"))]
mod still;
mod theme;
#[cfg(not(target_arch = "wasm32"))]
mod timelapse;
mod timelapse_window;
mod types;
#[cfg(target_arch = "wasm32")]
mod web;
mod wire;
mod worker;
#[allow(dead_code)]
mod world;

use clap::Parser;
use replay_view::TickInfo;
use std::path::PathBuf;

/// Each flag means what the browser viewer's URL parameter of the same name
/// means.
#[derive(Parser)]
#[command(version, about)]
pub struct Args {
	/// The .replay to open, a path or an http(s) URL; without one, drop a file
	/// on the window.
	pub file: Option<PathBuf>,
	/// Opens the round browser at this HTTP(S) directory URL (nginx autoindex).
	#[arg(long)]
	pub browse: Option<String>,
	/// The tick to start on: its number, or "last".
	#[arg(long)]
	pub tick: Option<String>,
	/// Milliseconds past the tick's time.
	#[arg(long, default_value_t = 0.0)]
	pub ms: f64,
	/// Tiles x0,y0,x1,y1 from 0, both corners in.
	#[arg(long, value_parser = parse_rect)]
	pub rect: Option<[u32; 4]>,
	/// The level, from 0.
	#[arg(long, default_value_t = 0)]
	pub z: u32,
	/// The ckey to follow or its alias
	#[arg(long)]
	pub follow: Option<String>,
	/// A server that opens a hidden-ckey recording's aliases with the key it
	/// holds, so the viewer never has the key (`aliases.rs`).
	#[arg(long)]
	pub unseal: Option<String>,
	/// The free camera draws through a player's own plane masters instead of
	/// the game's built-in ones, as the page's player planes box does: for a
	/// recording the built-in ones no longer match, and for compare.ps1.
	#[arg(long)]
	pub player_planes: bool,
	/// Lifts dark areas with partial night vision, on both the free camera and
	/// followed players.
	#[arg(long)]
	pub night_vision: bool,
	/// Screen pixels a map pixel.
	#[arg(long)]
	pub zoom: Option<f32>,
	/// Draws one picture into this PNG with no window, and exits.
	#[arg(long)]
	pub still: Option<PathBuf>,
	/// Runs the timed phases profile.py runs, and prints what they cost.
	#[arg(long)]
	pub profile: bool,
	#[arg(long)]
	pub no_vsync: bool,
	/// Starts paused on --tick.
	#[arg(long)]
	pub paused: bool,
	/// Opens the stats window.
	#[arg(long)]
	pub stats: bool,
	/// The world's icon_size, for a recording whose header does not hold it
	/// (before v4).
	#[arg(long, default_value_t = 32)]
	pub tile: u32,
	/// With --still, leaves out the icons the browser leaves out (a sheet over
	/// 4096 px), for comparing with its picture.
	#[arg(long)]
	pub browser_sheet_limit: bool,
	/// With --still, leaves maptext out, as the page's `?maptext=0` does.
	#[arg(long)]
	pub no_maptext: bool,
	/// With --still, leaves particles out; the browser viewer draws none.
	#[arg(long)]
	pub no_particles: bool,
	/// Reads the file in even when the read-in cache holds it, and saves
	/// nothing.
	#[arg(long)]
	pub no_cache: bool,
	/// Draws a timelapse video into this file (ffmpeg on PATH encodes it) with
	/// no window, from --tick to --until, and exits.
	#[arg(long)]
	pub timelapse: Option<PathBuf>,
	/// With --timelapse, the tick to end on: its number, or "last".
	#[arg(long)]
	pub until: Option<String>,
	/// With --timelapse, game seconds a second of video.
	#[arg(long, default_value_t = 60.0)]
	pub timelapse_speed: f64,
	/// With --timelapse, frames a second of video.
	#[arg(long, default_value_t = 30)]
	pub fps: u32,
}

/// The file argument names a URL to download rather than a path.
#[cfg(not(target_arch = "wasm32"))]
fn is_url(file: &str) -> bool {
	file.starts_with("http://") || file.starts_with("https://")
}

fn parse_rect(text: &str) -> Result<[u32; 4], String> {
	let numbers: Vec<u32> = text
		.split(',')
		.map(|n| n.trim().parse::<u32>().map_err(|err| format!("{n}: {err}")))
		.collect::<Result<_, _>>()?;
	let [x0, y0, x1, y1] = numbers[..] else {
		return Err("four numbers: x0,y0,x1,y1".to_owned());
	};
	if x1 < x0 || y1 < y0 {
		return Err("x1 and y1 have to be at least x0 and y0".to_owned());
	}
	Ok([x0, y0, x1, y1])
}

/// Which tick to start on. Without --tick it is the first, as the page has it.
#[derive(Clone, Copy, Debug)]
pub enum TickPick {
	First,
	Last,
	Seq(u32),
}

impl TickPick {
	/// Its place in `ticks`.
	pub fn index(self, ticks: &[TickInfo]) -> Result<usize, String> {
		if ticks.is_empty() {
			return Err("the recording has no ticks".to_owned());
		}
		match self {
			Self::First => Ok(0),
			Self::Last => Ok(ticks.len() - 1),
			Self::Seq(seq) => ticks
				.iter()
				.position(|tick| tick.seq == seq)
				.ok_or_else(|| format!("the recording has no tick {seq}")),
		}
	}
}

fn parse_tick(tick: Option<&str>) -> Result<TickPick, String> {
	match tick {
		None => Ok(TickPick::First),
		Some("last") => Ok(TickPick::Last),
		Some(n) => n
			.parse()
			.map(TickPick::Seq)
			.map_err(|err| format!("--tick {n}: {err}")),
	}
}

#[cfg(target_arch = "wasm32")]
fn main() {
	web::main();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), String> {
	let args = Args::parse();
	if (args.still.is_some() || args.timelapse.is_some())
		&& args
			.file
			.as_ref()
			.and_then(|file| file.to_str())
			.is_some_and(is_url)
	{
		return Err("--still and --timelapse take a file on disk, not a URL".to_owned());
	}
	if let Some(out) = &args.still {
		let file = args.file.as_deref().ok_or("--still needs a file")?;
		return still::run(&still::Still {
			file,
			tick: parse_tick(args.tick.as_deref())?,
			ms: args.ms,
			rect: args.rect,
			z: args.z,
			follow: args.follow.clone(),
			player_planes: args.player_planes,
			night_vision: args.night_vision,
			out,
			tile: args.tile as f32,
			browser_sheet_limit: args.browser_sheet_limit,
			no_maptext: args.no_maptext,
			no_particles: args.no_particles,
			cache: !args.no_cache,
		});
	}
	if let Some(out) = &args.timelapse {
		let file = args.file.clone().ok_or("--timelapse needs a file")?;
		let lapse = timelapse::Timelapse {
			file,
			out: out.clone(),
			from: parse_tick(args.tick.as_deref())?,
			until: match args.until.as_deref() {
				None => TickPick::Last,
				until => parse_tick(until)?,
			},
			speed: args.timelapse_speed,
			fps: args.fps,
			scale: 1.0,
			quality: export::Quality::High,
			camera: None,
			rect: args.rect,
			z: args.z,
			follow: args.follow.clone(),
			player_planes: args.player_planes,
			night_vision: args.night_vision,
			draw_text: !args.no_maptext,
			draw_particles: !args.no_particles,
			tile: args.tile as f32,
			cache: if args.no_cache {
				offscreen::Cache::Off
			} else {
				offscreen::Cache::ReadAndSave
			},
		};
		let made = timelapse::run(&lapse, &export::Progress::default())?;
		eprintln!("{made}");
		return Ok(());
	}
	app::run(args)
}
