//! Unified clip and timelapse export panel for both desktop and browser
//! (WebGPU). Picks the time/tick range, camera mode (follow a player or watch
//! a fixed spot), speed, FPS, scale, quality, and visual toggles.

use crate::export::{
	self, CameraMode, ExportConfig, FPS_CHOICES, FrameSchedule, Progress, Quality, SCALE_CHOICES,
	SPEED_PRESETS, format_offset_ms, parse_range_point,
};
use eframe::egui;
use replay_view::TickInfo;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::{
	sync::{
		Arc,
		atomic::Ordering,
		mpsc::{self, Receiver, Sender},
	},
	time::Duration,
};

pub struct PlayerChoice {
	pub ckey: String,
	pub label: String,
	pub search: String,
}

/// Snapshot of the viewer's current state when drawing the export panel.
pub struct Now<'a> {
	pub file_number: u64,
	#[cfg(not(target_arch = "wasm32"))]
	pub file: Option<&'a PathBuf>,
	pub has_source: bool,
	pub live_busy: bool,
	pub webgl: bool,
	pub ticks: &'a [TickInfo],
	/// Current playback tick index in `ticks`.
	pub index: usize,
	/// Reading in has finished.
	pub done: bool,
	pub map: (u32, u32, u32),
	/// Viewer camera center `(x, y)` and 0-based `z`.
	pub cam_center: (f32, f32),
	pub cam_z: u32,
	/// Visible area in tiles `(w, h)` on the free camera.
	pub screen_tiles: (f32, f32),
	/// Default screen size `(w, h)` in tiles for the followed player.
	pub view_tiles: (u32, u32),
	pub follow: Option<String>,
	pub players: &'a [PlayerChoice],
	pub has_cube: bool,
	pub player_planes: bool,
	pub night_vision: bool,
	#[cfg(not(target_arch = "wasm32"))]
	pub use_cache: bool,
	/// Resolved icon size in pixels.
	pub tile: f32,
	#[cfg(not(target_arch = "wasm32"))]
	pub tile_flag: f32,
}

/// Returned to `App` when an in-app export (browser WebGPU, or desktop URL)
/// should start.
pub struct LiveStart {
	pub config: ExportConfig,
	pub suggested_name: String,
	pub progress: Arc<Progress>,
	pub finished: Sender<Result<String, String>>,
}

struct Running {
	progress: Arc<Progress>,
	finished: Receiver<Result<String, String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CamTab {
	Follow,
	Fixed,
}

pub struct TimelapseWindow {
	pub open: bool,
	synced_file: u64,
	from_text: String,
	until_text: String,
	speed: f64,
	fps: u32,
	scale: f32,
	quality: Quality,
	cam_tab: CamTab,
	follow_ckey: String,
	follow_search: Option<String>,
	follow_custom_size: bool,
	follow_size: (u32, u32),
	spot_center: (f32, f32),
	spot_z: u32,
	spot_size: (u32, u32),
	night_vision: bool,
	player_planes: bool,
	draw_text: bool,
	draw_particles: bool,
	running: Option<Running>,
	said: Option<Result<String, String>>,
}

impl Default for TimelapseWindow {
	fn default() -> Self {
		Self {
			open: false,
			synced_file: 0,
			from_text: "0:00".to_owned(),
			until_text: "0:30".to_owned(),
			speed: 1.0,
			fps: 30,
			scale: 1.0,
			quality: Quality::High,
			cam_tab: CamTab::Fixed,
			follow_ckey: String::new(),
			follow_search: None,
			follow_custom_size: false,
			follow_size: (19, 15),
			spot_center: (128.0, 128.0),
			spot_z: 1,
			spot_size: (24, 18),
			night_vision: false,
			player_planes: false,
			draw_text: true,
			draw_particles: true,
			running: None,
			said: None,
		}
	}
}

impl TimelapseWindow {
	pub fn show(
		&mut self,
		ctx: &egui::Context,
		now: &Now,
		wake: Arc<dyn Fn() + Send + Sync>,
	) -> Option<LiveStart> {
		if let Some(running) = &self.running {
			match running.finished.try_recv() {
				Ok(result) => {
					if result.as_deref() == Ok("cancelled") {
						self.said = None;
					} else {
						self.said = Some(result);
					}
					self.running = None;
				}
				Err(_) => ctx.request_repaint_after(Duration::from_millis(120)),
			}
		}

		let mut open = self.open;
		let mut started = None;
		egui::Window::new("Export clip or timelapse")
			.open(&mut open)
			.default_pos([16.0, 90.0])
			.resizable(false)
			.show(ctx, |ui| {
				if now.webgl {
					ui.colored_label(
						crate::theme::WARN,
						"Exporting video in the browser requires WebGPU (unavailable on the \
						 WebGL2 fallback).",
					);
					return;
				}
				#[cfg(target_arch = "wasm32")]
				if !crate::web::export::webcodecs_supported() {
					ui.colored_label(
						crate::theme::ERROR,
						"This browser does not support WebCodecs VideoEncoder.",
					);
					return;
				}
				if now.ticks.is_empty() || now.map.0 == 0 || now.map.1 == 0 {
					ui.label("open a recording first");
					return;
				}
				if !now.done && self.running.is_none() {
					ui.label("waiting for reading in to finish...");
					return;
				}
				if self.synced_file != now.file_number {
					self.sync_from_viewer(now, true);
					self.synced_file = now.file_number;
				}
				started = self.contents(ui, now, wake);
			});
		self.open = open;
		started
	}

	fn sync_from_viewer(&mut self, now: &Now, include_time: bool) {
		if include_time && !now.ticks.is_empty() {
			let clock0 = now.ticks[0].time_ms;
			let here_ms = now.ticks[now.index].time_ms - clock0;
			let end_ms = (now.ticks[now.ticks.len() - 1].time_ms - clock0).min(here_ms + 30_000.0);
			self.from_text = format_offset_ms(here_ms);
			self.until_text = format_offset_ms(end_ms);
		}
		self.night_vision = now.night_vision;
		self.player_planes = now.player_planes;
		self.follow_size = (now.view_tiles.0.max(3), now.view_tiles.1.max(3));
		if let Some(ckey) = &now.follow {
			self.cam_tab = CamTab::Follow;
			self.follow_ckey = ckey.clone();
		} else {
			self.cam_tab = CamTab::Fixed;
			self.copy_spot_from_viewer(now);
			if self.follow_ckey.is_empty()
				&& let Some(first) = now.players.first()
			{
				self.follow_ckey = first.ckey.clone();
			}
		}
	}

	fn copy_spot_from_viewer(&mut self, now: &Now) {
		self.spot_center = (
			(now.cam_center.0 * 2.0).round() / 2.0,
			(now.cam_center.1 * 2.0).round() / 2.0,
		);
		self.spot_z = (now.cam_z + 1).clamp(1, now.map.2.max(1));
		let w = (now.screen_tiles.0.round() as u32).clamp(3, now.map.0.max(3));
		let h = (now.screen_tiles.1.round() as u32).clamp(3, now.map.1.max(3));
		self.spot_size = (w, h);
	}

	fn contents(
		&mut self,
		ui: &mut egui::Ui,
		now: &Now,
		wake: Arc<dyn Fn() + Send + Sync>,
	) -> Option<LiveStart> {
		let clock0 = now.ticks[0].time_ms;
		let total_ms = now.ticks[now.ticks.len() - 1].time_ms - clock0;
		let here_ms = now.ticks[now.index].time_ms - clock0;
		let controls_enabled = self.running.is_none();

		ui.add_enabled_ui(controls_enabled, |ui| {
			egui::Grid::new("export_grid")
				.num_columns(2)
				.spacing([10.0, 6.0])
				.show(ui, |ui| {
					ui.label("from");
					ui.horizontal(|ui| {
						ui.add(
							egui::TextEdit::singleline(&mut self.from_text)
								.desired_width(72.0)
								.hint_text("0:00 or t100"),
						);
						if ui.small_button("here").clicked() {
							self.from_text = format_offset_ms(here_ms);
						}
						if ui.small_button("start").clicked() {
							self.from_text = "0:00".to_owned();
						}
						if ui
							.small_button("last 30s")
							.on_hover_text("30 seconds ending at current time")
							.clicked()
						{
							self.from_text = format_offset_ms((here_ms - 30_000.0).max(0.0));
							self.until_text = format_offset_ms(here_ms);
							self.speed = 1.0;
						}
						if ui
							.small_button("last 1m")
							.on_hover_text("1 minute ending at current time")
							.clicked()
						{
							self.from_text = format_offset_ms((here_ms - 60_000.0).max(0.0));
							self.until_text = format_offset_ms(here_ms);
							self.speed = 1.0;
						}
					});
					ui.end_row();

					ui.label("to");
					ui.horizontal(|ui| {
						ui.add(
							egui::TextEdit::singleline(&mut self.until_text)
								.desired_width(72.0)
								.hint_text("1:00 or t700"),
						);
						if ui.small_button("here").clicked() {
							self.until_text = format_offset_ms(here_ms);
						}
						if ui.small_button("end").clicked() {
							self.until_text = format_offset_ms(total_ms);
						}
						for (add_ms, label) in
							[(30_000.0, "+30s"), (60_000.0, "+1m"), (300_000.0, "+5m")]
						{
							if ui.small_button(label).clicked()
								&& let Ok(from_idx) = parse_range_point(&self.from_text, now.ticks)
							{
								let base = now.ticks[from_idx].time_ms - clock0;
								self.until_text = format_offset_ms((base + add_ms).min(total_ms));
							}
						}
					});
					ui.end_row();

					ui.label("camera");
					ui.horizontal(|ui| {
						ui.selectable_value(&mut self.cam_tab, CamTab::Follow, "follow player");
						ui.selectable_value(&mut self.cam_tab, CamTab::Fixed, "watch spot");
						if ui
							.small_button("match view")
							.on_hover_text(
								"Copy camera mode, target, and visual toggles from the main window",
							)
							.clicked()
						{
							self.sync_from_viewer(now, false);
						}
					});
					ui.end_row();

					match self.cam_tab {
						CamTab::Follow => {
							ui.label("player");
							ui.vertical(|ui| {
								let selected_label = now
									.players
									.iter()
									.find(|p| p.ckey == self.follow_ckey)
									.map_or_else(
										|| {
											if self.follow_ckey.is_empty() {
												"pick a player...".to_owned()
											} else {
												self.follow_ckey.clone()
											}
										},
										|p| p.label.clone(),
									);
								let menu = egui::ComboBox::from_id_salt("export_follow_player")
									.width(250.0)
									.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
									.selected_text(selected_label)
									.show_ui(ui, |ui| {
										let fresh = self.follow_search.is_none();
										let search = self.follow_search.get_or_insert_default();
										let edit =
											ui.add(egui::TextEdit::singleline(search).hint_text(
												crate::theme::labelled(
													crate::theme::icon::MAGNIFYING_GLASS,
													"Search ckey or character",
												),
											));
										if fresh {
											edit.request_focus();
										}
										let q = search.trim().to_lowercase();
										ui.separator();
										egui::ScrollArea::vertical().max_height(220.0).show(
											ui,
											|ui| {
												for p in now.players {
													if !q.is_empty() && !p.search.contains(&q) {
														continue;
													}
													if ui
														.selectable_value(
															&mut self.follow_ckey,
															p.ckey.clone(),
															&p.label,
														)
														.clicked()
													{
														ui.close();
													}
												}
											},
										);
									});
								if menu.inner.is_none() {
									self.follow_search = None;
								}
								ui.horizontal(|ui| {
									ui.checkbox(&mut self.follow_custom_size, "custom area");
									if self.follow_custom_size {
										ui.add(
											egui::DragValue::new(&mut self.follow_size.0)
												.range(3..=128)
												.suffix("w"),
										);
										ui.label("x");
										ui.add(
											egui::DragValue::new(&mut self.follow_size.1)
												.range(3..=128)
												.suffix("h tiles"),
										);
									} else {
										ui.weak(format!(
											"({}x{} player screen)",
											now.view_tiles.0, now.view_tiles.1
										));
									}
								});
							});
							ui.end_row();
						}
						CamTab::Fixed => {
							ui.label("spot");
							ui.vertical(|ui| {
								let max_x = now.map.0.max(1) as f32;
								let max_y = now.map.1.max(1) as f32;
								let max_z = now.map.2.max(1);
								self.spot_z = self.spot_z.clamp(1, max_z);
								ui.horizontal(|ui| {
									ui.label("x");
									ui.add(
										egui::DragValue::new(&mut self.spot_center.0)
											.range(0.5..=max_x)
											.speed(0.5)
											.max_decimals(1),
									);
									ui.label("y");
									ui.add(
										egui::DragValue::new(&mut self.spot_center.1)
											.range(0.5..=max_y)
											.speed(0.5)
											.max_decimals(1),
									);
									ui.label("level");
									ui.add(egui::DragValue::new(&mut self.spot_z).range(1..=max_z));
									if ui.small_button("current view").clicked() {
										self.copy_spot_from_viewer(now);
									}
								});
								ui.horizontal(|ui| {
									ui.label("area");
									ui.add(
										egui::DragValue::new(&mut self.spot_size.0)
											.range(3..=now.map.0.clamp(3, 128))
											.suffix("w"),
									);
									ui.label("x");
									ui.add(
										egui::DragValue::new(&mut self.spot_size.1)
											.range(3..=now.map.1.clamp(3, 128))
											.suffix("h tiles"),
									);
								});
							});
							ui.end_row();
						}
					}

					ui.label("speed");
					ui.horizontal(|ui| {
						ui.add(
							egui::DragValue::new(&mut self.speed)
								.range(0.25..=3600.0)
								.speed(0.25)
								.max_decimals(2)
								.suffix("x"),
						);
						for (preset, label) in SPEED_PRESETS {
							if ui
								.selectable_label((self.speed - preset).abs() < 1e-3, label)
								.clicked()
							{
								self.speed = preset;
							}
						}
					});
					ui.end_row();

					ui.label("fps & scale");
					ui.horizontal(|ui| {
						for fps in FPS_CHOICES {
							if ui
								.selectable_label(self.fps == fps, format!("{fps} fps"))
								.clicked()
							{
								self.fps = fps;
							}
						}
						ui.separator();
						for scale in SCALE_CHOICES {
							let label = if (scale - 0.5).abs() < 1e-3 {
								"0.5x"
							} else if (scale - 2.0).abs() < 1e-3 {
								"2x"
							} else {
								"1x"
							};
							if ui
								.selectable_label((self.scale - scale).abs() < 1e-3, label)
								.clicked()
							{
								self.scale = scale;
							}
						}
					});
					ui.end_row();

					ui.label("quality");
					ui.horizontal(|ui| {
						for q in Quality::ALL {
							ui.selectable_value(&mut self.quality, q, q.label());
						}
					});
					ui.end_row();

					ui.label("visuals");
					ui.horizontal(|ui| {
						ui.checkbox(&mut self.night_vision, "night vision");
						ui.checkbox(&mut self.draw_text, "maptext");
						ui.checkbox(&mut self.draw_particles, "particles");
						if now.has_cube && self.cam_tab == CamTab::Fixed {
							ui.checkbox(&mut self.player_planes, "player planes");
						}
					});
					ui.end_row();
				});
		});

		ui.separator();

		let built = self.validate_config(now);
		let mut launch = None;
		match &built {
			Ok((config, summary, suggested_name)) => {
				ui.label(summary);
				if let Some(running) = &self.running {
					let (frac, text) = running.progress.summary();
					ui.add(egui::ProgressBar::new(frac).text(text));
					ui.horizontal(|ui| {
						if ui
							.button("Stop & save")
							.on_hover_text("Finish now and save the frames rendered so far")
							.clicked()
						{
							running
								.progress
								.stop_and_save
								.store(true, Ordering::Relaxed);
						}
						if ui.button("Cancel").clicked() {
							running.progress.cancel.store(true, Ordering::Relaxed);
						}
					});
				} else {
					let can_start = now.done && !now.live_busy && self.can_export(now);
					if ui
						.add_enabled(
							can_start,
							egui::Button::new(crate::theme::labelled(
								crate::theme::icon::DOWNLOAD_SIMPLE,
								"Export MP4…",
							))
							.fill(crate::theme::ACCENT),
						)
						.clicked()
					{
						launch = self.start(now, config.clone(), suggested_name.clone(), wake);
					}
				}
			}
			Err(err) => {
				ui.colored_label(crate::theme::ERROR, err);
				ui.add_enabled(
					false,
					egui::Button::new(crate::theme::labelled(
						crate::theme::icon::DOWNLOAD_SIMPLE,
						"Export MP4…",
					)),
				);
			}
		}

		if let Some(result) = &self.said
			&& self.running.is_none()
		{
			match result {
				Ok(made) => {
					ui.label(made);
				}
				Err(err) => {
					ui.colored_label(crate::theme::ERROR, err);
				}
			}
		}

		launch
	}

	fn can_export(&self, now: &Now) -> bool {
		#[cfg(not(target_arch = "wasm32"))]
		{
			now.file.is_some() || now.has_source
		}
		#[cfg(target_arch = "wasm32")]
		{
			now.has_source
		}
	}

	fn validate_config(&self, now: &Now) -> Result<(ExportConfig, String, String), String> {
		let from =
			parse_range_point(&self.from_text, now.ticks).map_err(|err| format!("from: {err}"))?;
		let until =
			parse_range_point(&self.until_text, now.ticks).map_err(|err| format!("to: {err}"))?;
		let schedule = FrameSchedule::new(now.ticks, from, until, self.speed, self.fps)?;
		let camera = match self.cam_tab {
			CamTab::Follow => {
				if self.follow_ckey.trim().is_empty() {
					return Err("pick a player to follow".to_owned());
				}
				CameraMode::Follow {
					ckey: self.follow_ckey.clone(),
					size: self.follow_custom_size.then_some(self.follow_size),
				}
			}
			CamTab::Fixed => CameraMode::Fixed {
				center: self.spot_center,
				size: self.spot_size,
				z: self.spot_z.saturating_sub(1),
			},
		};
		let (screen, _, _) = camera.resolve(now.view_tiles, (now.map.0, now.map.1));
		let dims = export::dimensions(screen, now.tile, self.scale)?;

		let clock0 = now.ticks[0].time_ms;
		let range_label = format!(
			"{}..{} (t{}..t{})",
			format_offset_ms(now.ticks[from].time_ms - clock0),
			format_offset_ms(now.ticks[until].time_ms - clock0),
			now.ticks[from].seq,
			now.ticks[until].seq,
		);
		let (what, slug) = match &camera {
			CameraMode::Follow { ckey, .. } => {
				let display = now
					.players
					.iter()
					.find(|p| p.ckey == *ckey)
					.map_or(ckey.as_str(), |p| {
						p.label.split(" - ").next().unwrap_or(ckey.as_str())
					});
				(format!("following {display}"), sanitize_slug(display))
			}
			CameraMode::Fixed { center, z, .. } => (
				format!("spot ({:.1}, {:.1}) level {}", center.0, center.1, z + 1),
				format!("level{}-x{:.0}-y{:.0}", z + 1, center.0, center.1),
			),
		};
		let prefix = if self.speed <= 2.0 {
			"clip"
		} else {
			"timelapse"
		};
		let suggested_name = format!("{prefix}-{slug}.mp4");
		let summary = format!(
			"{what} | {range_label} | {}x{} px, {} frames, {:.1} s video",
			dims.out_w,
			dims.out_h,
			schedule.frames,
			schedule.video_seconds()
		);
		let config = ExportConfig {
			from,
			until,
			speed: self.speed,
			fps: self.fps,
			scale: self.scale,
			quality: self.quality,
			camera,
			player_planes: self.player_planes,
			night_vision: self.night_vision,
			draw_text: self.draw_text,
			draw_particles: self.draw_particles,
		};
		Ok((config, summary, suggested_name))
	}

	fn start(
		&mut self,
		now: &Now,
		config: ExportConfig,
		suggested_name: String,
		wake: Arc<dyn Fn() + Send + Sync>,
	) -> Option<LiveStart> {
		#[cfg(not(target_arch = "wasm32"))]
		if let Some(file) = now.file {
			let out = rfd::FileDialog::new()
				.add_filter("mp4 video", &["mp4"])
				.set_file_name(&suggested_name)
				.save_file()?;
			let lapse = crate::timelapse::Timelapse {
				file: file.clone(),
				out,
				from: crate::TickPick::Seq(now.ticks[config.from].seq),
				until: crate::TickPick::Seq(now.ticks[config.until].seq),
				speed: config.speed,
				fps: config.fps,
				scale: config.scale,
				quality: config.quality,
				camera: Some(config.camera),
				rect: None,
				z: 0,
				follow: None,
				player_planes: config.player_planes,
				night_vision: config.night_vision,
				draw_text: config.draw_text,
				draw_particles: config.draw_particles,
				tile: now.tile_flag,
				cache: if now.use_cache {
					crate::offscreen::Cache::Read
				} else {
					crate::offscreen::Cache::Off
				},
			};
			let progress = Arc::new(Progress::default());
			let (send, finished) = mpsc::channel();
			let shared = progress.clone();
			std::thread::Builder::new()
				.name("export".to_owned())
				.spawn(move || {
					let _ = send.send(crate::timelapse::run(&lapse, &shared));
					wake();
				})
				.expect("the export thread starts");
			self.said = None;
			self.running = Some(Running { progress, finished });
			return None;
		}
		#[cfg(target_arch = "wasm32")]
		let _ = (now, wake);

		let progress = Arc::new(Progress::default());
		let (send, finished) = mpsc::channel();
		self.said = None;
		self.running = Some(Running {
			progress: progress.clone(),
			finished,
		});
		Some(LiveStart {
			config,
			suggested_name,
			progress,
			finished: send,
		})
	}
}

fn sanitize_slug(s: &str) -> String {
	let out: String = s
		.chars()
		.map(|c| {
			if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
				c.to_ascii_lowercase()
			} else {
				'-'
			}
		})
		.collect();
	let trimmed = out.trim_matches('-');
	if trimmed.is_empty() {
		"export".to_owned()
	} else {
		trimmed.to_owned()
	}
}
