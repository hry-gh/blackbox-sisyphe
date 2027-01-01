use crate::{
	sound::{self, Sound},
	source::NewSounds,
};
use replay_format::FastMap;
use replay_view::{SoundLine, Stored};
use std::sync::Arc;

/// A larger advance in one frame counts as a seek, and what it passed is skipped.
const CATCH_UP_TICKS: u32 = 10;
/// How many of the listener's sounds a seek searches for loops still running.
const LOOP_LOOKBACK: usize = 4000;

pub struct Listener<'a> {
	pub ckey: &'a str,
	pub shift: [f32; 2],
}

#[cfg(target_arch = "wasm32")]
enum Source {
	Inline(Arc<[u8]>),
	Pack {
		url: String,
		auth: Option<String>,
		stored: Stored,
	},
}

pub struct Audio {
	lines: Vec<SoundLine>,
	of: FastMap<String, Vec<usize>>,
	files: FastMap<u32, Arc<[u8]>>,
	stored: FastMap<u32, Stored>,
	pack: Option<(String, Option<String>)>,
	/// 0 to 1.
	pub volume: f32,
	pub muted: bool,
	/// The listener and the last tick played. None while silent.
	heard: Option<(String, u32)>,
	#[cfg(target_arch = "wasm32")]
	engine: Option<engine::Engine>,
}

impl Audio {
	pub fn new(volume: f32, muted: bool) -> Self {
		Self {
			lines: Vec::new(),
			of: FastMap::default(),
			files: FastMap::default(),
			stored: FastMap::default(),
			pack: None,
			volume,
			muted,
			heard: None,
			#[cfg(target_arch = "wasm32")]
			engine: None,
		}
	}

	pub fn open(&mut self) {
		self.silence();
		self.lines.clear();
		self.of.clear();
		self.files.clear();
		self.stored.clear();
		self.pack = None;
		#[cfg(target_arch = "wasm32")]
		if let Some(engine) = &mut self.engine {
			engine.forget();
		}
	}

	pub fn extend(&mut self, new: NewSounds, files: Vec<(u32, Arc<[u8]>)>) {
		self.lines.extend(new.lines);
		for (ckey, tail) in new.of {
			self.of.entry(ckey).or_default().extend(tail);
		}
		self.files.extend(files);
	}

	pub fn stored(&mut self, stored: &[Stored]) {
		self.stored
			.extend(stored.iter().map(|stored| (stored.id, *stored)));
	}

	#[cfg(target_arch = "wasm32")]
	pub fn pack(&mut self, url: String, auth: Option<String>) {
		self.pack = Some((url, auth));
	}

	pub fn any(&self) -> bool {
		!self.lines.is_empty()
	}

	#[cfg(target_arch = "wasm32")]
	fn source(&self, id: u32) -> Option<Source> {
		if let Some(bytes) = self.files.get(&id) {
			return Some(Source::Inline(bytes.clone()));
		}
		let (url, auth) = self.pack.clone()?;
		Some(Source::Pack {
			url,
			auth,
			stored: *self.stored.get(&id)?,
		})
	}

	/// Called once a frame. No `listener`, or `audible` false, stops every sound.
	pub fn update(&mut self, listener: Option<Listener>, seq: u32, audible: bool) {
		let Some(listener) =
			listener.filter(|_| audible && !self.muted && self.volume > 0.0 && self.any())
		else {
			self.silence();
			return;
		};
		let caught_up = matches!(
			&self.heard,
			Some((was, last)) if was == listener.ckey && seq >= *last && seq - *last <= CATCH_UP_TICKS
		);
		let played: Vec<Sound> = if caught_up {
			let last = self.heard.as_ref().map_or(seq, |(_, last)| *last);
			self.heard_between(listener.ckey, last, seq)
		} else {
			self.silence();
			self.running_loops(listener.ckey, seq)
		};
		self.heard = Some((listener.ckey.to_owned(), seq));
		#[cfg(target_arch = "wasm32")]
		{
			let sources: FastMap<u32, Source> = played
				.iter()
				.filter(|sound| sound::is_file(sound.file))
				.filter_map(|sound| Some((sound.file, self.source(sound.file)?)))
				.collect();
			let engine = match &mut self.engine {
				Some(engine) => engine,
				None => match engine::Engine::new() {
					Ok(engine) => self.engine.insert(engine),
					Err(err) => {
						web_sys::console::warn_1(&format!("no sound: {err}").into());
						self.muted = true;
						return;
					}
				},
			};
			engine.set_volume(self.volume);
			engine.take_arrived();
			if !caught_up {
				engine.clear_environment();
			}
			for sound in played {
				let source = sources.get(&sound.file);
				engine.play(sound, listener.shift, source);
			}
		}
		#[cfg(not(target_arch = "wasm32"))]
		let _ = (played, listener.shift);
	}

	/// `after` is exclusive, `seq` inclusive.
	fn heard_between(&self, ckey: &str, after: u32, seq: u32) -> Vec<Sound> {
		let Some(feed) = self.of.get(ckey) else {
			return Vec::new();
		};
		let from = feed.partition_point(|&at| self.lines[at].tick <= after);
		let to = feed.partition_point(|&at| self.lines[at].tick <= seq);
		feed[from..to.max(from)]
			.iter()
			.filter_map(|&at| sound::parse(&self.lines[at].message))
			.collect()
	}

	/// The loops still running at `seq`, with later updates applied, and the
	/// environment then in force.
	fn running_loops(&self, ckey: &str, seq: u32) -> Vec<Sound> {
		let Some(feed) = self.of.get(ckey) else {
			return Vec::new();
		};
		let to = feed.partition_point(|&at| self.lines[at].tick <= seq);
		let mut channels: FastMap<u16, Sound> = FastMap::default();
		for &at in &feed[to.saturating_sub(LOOP_LOOKBACK)..to] {
			let Some(sound) = sound::parse(&self.lines[at].message) else {
				continue;
			};
			let status = sound.status & !sound::SOUND_UPDATE;
			if sound.update() && sound.channel == 0 {
				channels
					.values_mut()
					.for_each(|running| running.status = status);
			} else if sound.update() {
				if let Some(running) = channels.get_mut(&sound.channel) {
					running.volume = sound.volume;
					running.status = status;
				}
			} else if sound.only_sets_environment() {
				// unlike other sounds without a file, this leaves channels playing
			} else if !sound::is_file(sound.file) {
				if sound.channel == 0 {
					channels.clear();
				} else {
					channels.remove(&sound.channel);
				}
			} else if sound.channel != 0 {
				channels.insert(sound.channel, sound);
			}
		}
		// the environment persists until changed, so it may have been set
		// before LOOP_LOOKBACK
		let environment = feed[..to]
			.iter()
			.rev()
			.filter_map(|&at| sound::parse(&self.lines[at].message))
			.find(Sound::sets_environment)
			.map(|sound| sound.environment_only());
		environment
			.into_iter()
			.chain(channels.into_values().filter(|sound| sound.repeat > 0))
			.collect()
	}

	fn silence(&mut self) {
		if self.heard.take().is_some() {
			#[cfg(target_arch = "wasm32")]
			if let Some(engine) = &mut self.engine {
				engine.stop_all();
			}
		}
	}
}

#[cfg(target_arch = "wasm32")]
mod engine {
	use super::Source;
	use crate::{
		reverb::{Environment, Send, db_gain},
		sound::{self, SOUND_MUTE, SOUND_PAUSED, Sound},
	};
	use js_sys::{ArrayBuffer, Uint8Array};
	use replay_format::{FastMap, pack};
	use std::{cell::RefCell, rc::Rc};
	use wasm_bindgen::JsCast;
	use wasm_bindgen_futures::JsFuture;
	use web_sys::{
		AudioBuffer, AudioBufferSourceNode, AudioContext, AudioContextState, AudioNode,
		AudioScheduledSourceNode, BiquadFilterType, DistanceModelType, GainNode, OscillatorNode,
		PanningModelType,
	};

	const LATE_SECONDS: f64 = 0.75;

	enum Buffer {
		Loading,
		Ready(AudioBuffer),
		Failed,
	}

	struct Voice {
		source: AudioBufferSourceNode,
		gain: GainNode,
		sound_volume: f32,
	}

	type Arrived = Rc<RefCell<Vec<(u32, Result<AudioBuffer, String>)>>>;

	const CROSSFADE_SECONDS: f64 = 0.3;

	#[derive(Clone, PartialEq, Eq, Hash)]
	enum EnvironmentKey {
		Preset(u8),
		Custom([u32; 23]),
	}

	struct Chain {
		key: EnvironmentKey,
		input: AudioNode,
		out: GainNode,
		wobble: Option<OscillatorNode>,
	}

	pub struct Engine {
		context: AudioContext,
		master: GainNode,
		buffers: FastMap<u32, Buffer>,
		/// Never holds channel 0, which means any free channel: those sounds are
		/// in `loose`, with when they end.
		channels: FastMap<u16, Voice>,
		loose: Vec<(AudioBufferSourceNode, f64)>,
		/// Sounds whose file is still loading, with when they were due.
		waiting: Vec<(Sound, [f32; 2], f64)>,
		arrived: Arrived,
		reverb_bus: GainNode,
		reverb: Option<Chain>,
		fading: Vec<Chain>,
		impulses: FastMap<EnvironmentKey, AudioBuffer>,
	}

	impl Engine {
		pub fn new() -> Result<Self, String> {
			let context = AudioContext::new().map_err(|err| format!("{err:?}"))?;
			let master = context.create_gain().map_err(|err| format!("{err:?}"))?;
			master
				.connect_with_audio_node(&context.destination())
				.map_err(|err| format!("{err:?}"))?;
			let reverb_bus = context.create_gain().map_err(|err| format!("{err:?}"))?;
			Ok(Self {
				context,
				master,
				buffers: FastMap::default(),
				channels: FastMap::default(),
				loose: Vec::new(),
				waiting: Vec::new(),
				arrived: Rc::default(),
				reverb_bus,
				reverb: None,
				fading: Vec::new(),
				impulses: FastMap::default(),
			})
		}

		pub fn clear_environment(&mut self) {
			if let Some(chain) = self.reverb.take() {
				self.fade(chain);
			}
		}

		fn fade(&mut self, chain: Chain) {
			for old in self.fading.drain(..) {
				let _ = old.out.disconnect();
				if let Some(wobble) = &old.wobble {
					let _ = AudioScheduledSourceNode::stop(wobble);
				}
			}
			let _ = self.reverb_bus.disconnect_with_audio_node(&chain.input);
			let now = self.context.current_time();
			let gain = chain.out.gain();
			let _ = gain.cancel_scheduled_values(now);
			let _ = gain.set_value_at_time(gain.value(), now);
			let _ = gain.linear_ramp_to_value_at_time(0.0, now + CROSSFADE_SECONDS);
			self.fading.push(chain);
		}

		fn set_environment(&mut self, sound: &Sound) {
			let (key, environment) = match (&sound.custom_environment, sound.environment) {
				(Some(values), _) => (
					EnvironmentKey::Custom(values.map(f32::to_bits)),
					Environment::custom(values),
				),
				(None, Some(preset)) => match Environment::preset(preset) {
					Some(environment) => (EnvironmentKey::Preset(preset), environment),
					None => return,
				},
				(None, None) => return,
			};
			if self.reverb.as_ref().is_some_and(|chain| chain.key == key) {
				return;
			}
			match self.chain(key, &environment) {
				Ok(chain) => {
					self.clear_environment();
					self.reverb = Some(chain);
				}
				Err(err) => web_sys::console::warn_1(&format!("no reverb: {err:?}").into()),
			}
		}

		/// Bus -> pitch wobble (if any) -> impulse response -> treble shelf ->
		/// feedback echo (if any) -> room level -> master.
		fn chain(
			&mut self,
			key: EnvironmentKey,
			environment: &Environment,
		) -> Result<Chain, wasm_bindgen::JsValue> {
			let context = &self.context;
			let buffer = match self.impulses.get(&key) {
				Some(buffer) => buffer.clone(),
				None => {
					let rate = context.sample_rate();
					let [left, right] = environment.impulse(rate);
					let buffer = context.create_buffer(2, left.len() as u32, rate)?;
					buffer.copy_to_channel(&left, 0)?;
					buffer.copy_to_channel(&right, 1)?;
					self.impulses.insert(key.clone(), buffer.clone());
					buffer
				}
			};
			let convolver = context.create_convolver()?;
			convolver.set_normalize(false);
			convolver.set_buffer(Some(&buffer));
			let (input, wobble): (AudioNode, _) = if environment.modulation_depth > 0.01 {
				let delay = context.create_delay_with_max_delay_time(0.05)?;
				delay.delay_time().set_value(0.01);
				let oscillator = context.create_oscillator()?;
				oscillator
					.frequency()
					.set_value(1.0 / environment.modulation_time);
				let depth = context.create_gain()?;
				depth.gain().set_value(0.004 * environment.modulation_depth);
				oscillator.connect_with_audio_node(&depth)?;
				depth.connect_with_audio_param(&delay.delay_time())?;
				oscillator.start()?;
				delay.connect_with_audio_node(&convolver)?;
				(delay.unchecked_into(), Some(oscillator))
			} else {
				(convolver.clone().unchecked_into(), None)
			};
			let treble = context.create_biquad_filter()?;
			treble.set_type(BiquadFilterType::Highshelf);
			treble.frequency().set_value(environment.hf_reference);
			treble.gain().set_value(environment.room_hf / 100.0);
			convolver.connect_with_audio_node(&treble)?;
			let out = context.create_gain()?;
			treble.connect_with_audio_node(&out)?;
			if environment.echo_depth > 0.01 {
				let delay = context.create_delay_with_max_delay_time(1.0)?;
				delay.delay_time().set_value(environment.echo_time);
				let feedback = context.create_gain()?;
				feedback.gain().set_value(0.5 * environment.echo_depth);
				let echo = context.create_gain()?;
				echo.gain().set_value(0.5 * environment.echo_depth);
				treble.connect_with_audio_node(&delay)?;
				delay.connect_with_audio_node(&feedback)?;
				feedback.connect_with_audio_node(&delay)?;
				delay.connect_with_audio_node(&echo)?;
				echo.connect_with_audio_node(&out)?;
			}
			let now = context.current_time();
			out.gain().set_value_at_time(0.0, now)?;
			out.gain().linear_ramp_to_value_at_time(
				db_gain(environment.room / 100.0),
				now + CROSSFADE_SECONDS,
			)?;
			out.connect_with_audio_node(&self.master)?;
			self.reverb_bus.connect_with_audio_node(&input)?;
			Ok(Chain {
				key,
				input,
				out,
				wobble,
			})
		}

		/// Resource ids are per replay, so buffers cannot outlive one.
		pub fn forget(&mut self) {
			self.stop_all();
			self.buffers.clear();
			self.arrived.borrow_mut().clear();
		}

		pub fn set_volume(&mut self, volume: f32) {
			self.master.gain().set_value(volume);
			// browsers suspend the context until the user interacts with the page
			if self.context.state() == AudioContextState::Suspended {
				let _ = self.context.resume();
			}
		}

		pub fn take_arrived(&mut self) {
			let arrived = std::mem::take(&mut *self.arrived.borrow_mut());
			if arrived.is_empty() {
				return;
			}
			for (id, buffer) in arrived {
				let buffer = match buffer {
					Ok(buffer) => Buffer::Ready(buffer),
					Err(err) => {
						web_sys::console::warn_1(&format!("sound {id}: {err}").into());
						Buffer::Failed
					}
				};
				self.buffers.insert(id, buffer);
			}
			let now = self.context.current_time();
			for (sound, shift, due) in std::mem::take(&mut self.waiting) {
				match self.buffers.get(&sound.file) {
					Some(Buffer::Ready(buffer)) => {
						if sound.repeat > 0 || now - due < LATE_SECONDS {
							let buffer = buffer.clone();
							self.start(&sound, shift, &buffer);
						}
					}
					Some(Buffer::Loading) => self.waiting.push((sound, shift, due)),
					Some(Buffer::Failed) | None => {}
				}
			}
		}

		pub fn play(&mut self, sound: Sound, shift: [f32; 2], source: Option<&Source>) {
			if sound.sets_environment() {
				self.set_environment(&sound);
			}
			// an update on channel 0 applies to every channel; its volume is
			// ignored because CM leaves it at the default
			if sound.update() && sound.channel == 0 {
				for voice in self.channels.values() {
					let volume = voice.sound_volume;
					voice.gain.gain().set_value(gain_of(&Sound {
						volume,
						..sound.clone()
					}));
				}
				return;
			}
			if sound.update() {
				if let Some(voice) = self.channels.get_mut(&sound.channel) {
					voice.sound_volume = sound.volume;
					voice.gain.gain().set_value(gain_of(&sound));
				}
				return;
			}
			if sound.only_sets_environment() {
				return;
			}
			if !sound::is_file(sound.file) {
				if sound.channel == 0 {
					self.stop_all();
				} else if let Some(voice) = self.channels.remove(&sound.channel) {
					let _ = AudioScheduledSourceNode::stop(&voice.source);
				}
				return;
			}
			match self.buffers.get(&sound.file) {
				Some(Buffer::Ready(buffer)) => {
					let buffer = buffer.clone();
					self.start(&sound, shift, &buffer);
				}
				Some(Buffer::Loading) => {
					self.waiting
						.push((sound, shift, self.context.current_time()));
				}
				Some(Buffer::Failed) => {}
				None => {
					let Some(source) = source else {
						return;
					};
					self.buffers.insert(sound.file, Buffer::Loading);
					self.load(sound.file, source);
					self.waiting
						.push((sound, shift, self.context.current_time()));
				}
			}
		}

		fn load(&self, id: u32, source: &Source) {
			let arrived = self.arrived.clone();
			let context = self.context.clone();
			let decode = move |bytes: Result<Vec<u8>, String>| {
				wasm_bindgen_futures::spawn_local(async move {
					let buffer = match bytes {
						Ok(bytes) => decode(&context, &bytes).await,
						Err(err) => Err(err),
					};
					arrived.borrow_mut().push((id, buffer));
				});
			};
			match source {
				Source::Inline(bytes) => decode(Ok(bytes.to_vec())),
				Source::Pack { url, auth, stored } => {
					let stored = *stored;
					crate::pack_url::fetch_range(
						url.clone(),
						auth.clone(),
						stored.offset,
						stored.len as usize,
						move |bytes| {
							decode(bytes.and_then(|bytes| {
								if pack::hash(&bytes) == stored.hash {
									Ok(bytes)
								} else {
									Err("the icon pack's bytes do not match".to_owned())
								}
							}))
						},
					);
				}
			}
		}

		fn start(&mut self, sound: &Sound, shift: [f32; 2], buffer: &AudioBuffer) {
			if let Err(err) = self.try_start(sound, shift, buffer) {
				web_sys::console::warn_1(&format!("sound {}: {err:?}", sound.file).into());
			}
		}

		fn try_start(
			&mut self,
			sound: &Sound,
			shift: [f32; 2],
			buffer: &AudioBuffer,
		) -> Result<(), wasm_bindgen::JsValue> {
			let context = &self.context;
			let source = context.create_buffer_source()?;
			source.set_buffer(Some(buffer));
			source.set_loop(sound.repeat > 0);
			source
				.playback_rate()
				.set_value(sound.speed(buffer.sample_rate()));
			let gain = context.create_gain()?;
			gain.gain().set_value(gain_of(sound));
			source.connect_with_audio_node(&gain)?;
			let out: AudioNode = match sound.position {
				Some([x, y, z]) => {
					let panner = context.create_panner()?;
					panner.set_panning_model(PanningModelType::Equalpower);
					panner.set_distance_model(DistanceModelType::Inverse);
					panner.set_ref_distance(f64::from(sound.falloff.max(1.0)));
					panner.set_rolloff_factor(1.0);
					// BYOND's +z (north) is ahead; WebAudio's ahead is -z
					panner.position_x().set_value(x + shift[0]);
					panner.position_y().set_value(y);
					panner.position_z().set_value(-(z + shift[1]));
					gain.connect_with_audio_node(&panner)?;
					panner.unchecked_into()
				}
				None if sound.pan != 0.0 => {
					let panner = context.create_stereo_panner()?;
					panner.pan().set_value(sound.pan.clamp(-1.0, 1.0));
					gain.connect_with_audio_node(&panner)?;
					panner.unchecked_into()
				}
				None => gain.clone().unchecked_into(),
			};
			let send = Send::of(sound.echo.as_ref());
			self.path(
				&out,
				send.dry_db,
				send.dry_treble_db,
				&self.master.clone().unchecked_into(),
			)?;
			if send.wet() && self.reverb.is_some() {
				self.path(
					&out,
					send.wet_db,
					send.wet_treble_db,
					&self.reverb_bus.clone().unchecked_into(),
				)?;
			}
			let duration = buffer.duration();
			let offset = if duration > 0.0 {
				f64::from(sound.offset) % duration
			} else {
				0.0
			};
			source.start_with_when_and_grain_offset(0.0, offset)?;
			if sound.channel == 0 {
				let ends = context.current_time() + duration;
				let now = context.current_time();
				self.loose.retain(|(_, ends)| *ends > now);
				self.loose.push((
					source,
					if sound.repeat > 0 {
						f64::INFINITY
					} else {
						ends
					},
				));
			} else if let Some(old) = self.channels.insert(
				sound.channel,
				Voice {
					source,
					gain,
					sound_volume: sound.volume,
				},
			) {
				let _ = AudioScheduledSourceNode::stop(&old.source);
			}
			Ok(())
		}

		/// `treble_db` is relative to `db`.
		fn path(
			&self,
			from: &AudioNode,
			db: f32,
			treble_db: f32,
			to: &AudioNode,
		) -> Result<(), wasm_bindgen::JsValue> {
			let level = self.context.create_gain()?;
			level.gain().set_value(db_gain(db));
			from.connect_with_audio_node(&level)?;
			if treble_db < -0.5 {
				let treble = self.context.create_biquad_filter()?;
				treble.set_type(BiquadFilterType::Highshelf);
				treble.frequency().set_value(5000.0);
				treble.gain().set_value(treble_db.max(-60.0));
				level.connect_with_audio_node(&treble)?;
				treble.connect_with_audio_node(to)?;
			} else {
				level.connect_with_audio_node(to)?;
			}
			Ok(())
		}

		pub fn stop_all(&mut self) {
			for (_, voice) in self.channels.drain() {
				let _ = AudioScheduledSourceNode::stop(&voice.source);
			}
			for (source, _) in self.loose.drain(..) {
				let _ = AudioScheduledSourceNode::stop(&source);
			}
			self.waiting.clear();
		}
	}

	fn gain_of(sound: &Sound) -> f32 {
		if sound.status & (SOUND_MUTE | SOUND_PAUSED) != 0 {
			0.0
		} else {
			sound.volume
		}
	}

	async fn decode(context: &AudioContext, bytes: &[u8]) -> Result<AudioBuffer, String> {
		let array: ArrayBuffer = Uint8Array::from(bytes).buffer();
		let promise = context
			.decode_audio_data(&array)
			.map_err(|err| format!("{err:?}"))?;
		JsFuture::from(promise)
			.await
			.map(|buffer| buffer.unchecked_into())
			.map_err(|err| format!("could not decode it: {err:?}"))
	}
}
