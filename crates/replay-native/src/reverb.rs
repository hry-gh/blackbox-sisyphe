//! Approximates BYOND's EAX 2 style reverb for WebAudio. The listener's
//! environment (a preset, or 23 custom values) becomes an impulse response, and
//! a sound's `echo` list sets its dry level and its send into that response.
//!
//! Levels are millibels unless named `_db`: -10000 is silence.

/// EAX 2's presets, in BYOND's `SOUND_ENVIRONMENT_*` order: size in metres,
/// diffusion, room and room HF levels, decay time and its HF ratio,
/// reflections level and delay, reverb level and delay, echo time and depth,
/// modulation time and depth.
#[rustfmt::skip]
const PRESETS: [[f32; 14]; 26] = [
	[7.5, 1.00, -1000., -100., 1.49, 0.83, -2602., 0.007, 200., 0.011, 0.25, 0.00, 0.25, 0.000], // generic
	[1.4, 1.00, -1000., -6000., 0.17, 0.10, -1204., 0.001, 207., 0.002, 0.25, 0.00, 0.25, 0.000], // padded cell
	[1.9, 1.00, -1000., -454., 0.40, 0.83, -1646., 0.002, 53., 0.003, 0.25, 0.00, 0.25, 0.000], // room
	[1.4, 1.00, -1000., -1200., 1.49, 0.54, -370., 0.007, 1030., 0.011, 0.25, 0.00, 0.25, 0.000], // bathroom
	[2.5, 1.00, -1000., -6000., 0.50, 0.10, -1376., 0.003, -1104., 0.004, 0.25, 0.00, 0.25, 0.000], // living room
	[11.6, 1.00, -1000., -300., 2.31, 0.64, -711., 0.012, 83., 0.017, 0.25, 0.00, 0.25, 0.000], // stone room
	[21.6, 1.00, -1000., -476., 4.32, 0.59, -789., 0.020, -289., 0.030, 0.25, 0.00, 0.25, 0.000], // auditorium
	[19.6, 1.00, -1000., -500., 3.92, 0.70, -1230., 0.020, -2., 0.029, 0.25, 0.00, 0.25, 0.000], // concert hall
	[14.6, 1.00, -1000., 0., 2.91, 1.30, -602., 0.015, -302., 0.022, 0.25, 0.00, 0.25, 0.000], // cave
	[36.2, 1.00, -1000., -698., 7.24, 0.33, -1166., 0.020, 16., 0.030, 0.25, 0.00, 0.25, 0.000], // arena
	[50.3, 1.00, -1000., -1000., 10.05, 0.23, -602., 0.020, 198., 0.030, 0.25, 0.00, 0.25, 0.000], // hangar
	[1.9, 1.00, -1000., -4000., 0.30, 0.10, -1831., 0.002, -1630., 0.030, 0.25, 0.00, 0.25, 0.000], // carpeted hallway
	[1.8, 1.00, -1000., -300., 1.49, 0.59, -1219., 0.007, 441., 0.011, 0.25, 0.00, 0.25, 0.000], // hallway
	[13.5, 1.00, -1000., -237., 2.70, 0.79, -1214., 0.013, 395., 0.020, 0.25, 0.00, 0.25, 0.000], // stone corridor
	[7.5, 0.30, -1000., -270., 1.49, 0.86, -1204., 0.007, -4., 0.011, 0.125, 0.95, 0.25, 0.000], // alley
	[38.0, 0.30, -1000., -3300., 1.49, 0.54, -2560., 0.162, -229., 0.088, 0.125, 1.00, 0.25, 0.000], // forest
	[7.5, 0.50, -1000., -800., 1.49, 0.67, -2273., 0.007, -1691., 0.011, 0.25, 0.00, 0.25, 0.000], // city
	[100.0, 0.27, -1000., -2500., 1.49, 0.21, -2780., 0.300, -1434., 0.100, 0.25, 1.00, 0.25, 0.000], // mountains
	[17.5, 1.00, -1000., -1000., 1.49, 0.83, -10000., 0.061, 500., 0.025, 0.125, 0.70, 0.25, 0.000], // quarry
	[42.5, 0.21, -1000., -2000., 1.49, 0.50, -2466., 0.179, -1926., 0.100, 0.25, 1.00, 0.25, 0.000], // plain
	[8.3, 1.00, -1000., 0., 1.65, 1.50, -1363., 0.008, -1153., 0.012, 0.25, 0.00, 0.25, 0.000], // parking lot
	[1.7, 0.80, -1000., -1000., 2.81, 0.14, 429., 0.014, 1023., 0.021, 0.25, 0.00, 0.25, 0.000], // sewer pipe
	[1.8, 1.00, -1000., -4000., 1.49, 0.10, -449., 0.007, 1700., 0.011, 0.25, 0.00, 1.18, 0.348], // underwater
	[1.9, 0.50, -1000., 0., 8.39, 1.39, -115., 0.002, 985., 0.030, 0.25, 0.00, 0.25, 1.000], // drugged
	[1.8, 0.60, -1000., -400., 17.23, 0.56, -1713., 0.020, -613., 0.030, 0.25, 1.00, 0.81, 0.310], // dizzy
	[1.0, 0.50, -1000., -151., 7.56, 0.91, -626., 0.020, 774., 0.030, 0.25, 0.00, 4.00, 1.000], // psychotic
];

/// Shorter than some presets' decay (hangar's is 10 seconds), which is cut off.
const MAX_TAIL_SECONDS: f32 = 6.0;
/// The frequency EAX's HF levels apply at by default, in Hz.
const HF_REFERENCE: f32 = 5000.0;
const SILENT_DB: f32 = -60.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
	pub size: f32,
	pub diffusion: f32,
	pub room: f32,
	pub room_hf: f32,
	pub decay: f32,
	pub decay_hf_ratio: f32,
	pub reflections: f32,
	pub reflections_delay: f32,
	pub reverb: f32,
	pub reverb_delay: f32,
	pub echo_time: f32,
	pub echo_depth: f32,
	pub modulation_time: f32,
	pub modulation_depth: f32,
	pub hf_reference: f32,
}

impl Environment {
	pub fn preset(index: u8) -> Option<Self> {
		let [
			size,
			diffusion,
			room,
			room_hf,
			decay,
			decay_hf_ratio,
			reflections,
			reflections_delay,
			reverb,
			reverb_delay,
			echo_time,
			echo_depth,
			modulation_time,
			modulation_depth,
		] = *PRESETS.get(usize::from(index))?;
		Some(Self {
			size,
			diffusion,
			room,
			room_hf,
			decay,
			decay_hf_ratio,
			reflections,
			reflections_delay,
			reverb,
			reverb_delay,
			echo_time,
			echo_depth,
			modulation_time,
			modulation_depth,
			hf_reference: HF_REFERENCE,
		})
	}

	/// BYOND's list of 23: EnvSize, EnvDiffusion, Room, RoomHF, RoomLF,
	/// DecayTime, DecayHFRatio, DecayLFRatio, Reflections, ReflectionsDelay,
	/// Reverb, ReverbDelay, EchoTime, EchoDepth, ModulationTime,
	/// ModulationDepth, AirAbsorptionHF, HFReference, LFReference,
	/// RoomRolloffFactor, Diffusion, Density, Flags.
	pub fn custom(values: &[f32; 23]) -> Self {
		Self {
			size: values[0],
			diffusion: (values[1] * values[20] / 100.0).clamp(0.0, 1.0),
			room: values[2],
			room_hf: values[3],
			decay: values[5].max(0.1),
			decay_hf_ratio: values[6].max(0.1),
			reflections: values[8],
			reflections_delay: values[9].max(0.0),
			reverb: values[10],
			reverb_delay: values[11].max(0.0),
			echo_time: values[12].max(0.075),
			echo_depth: values[13].clamp(0.0, 1.0),
			modulation_time: values[14].max(0.04),
			modulation_depth: values[15].clamp(0.0, 1.0),
			hf_reference: if values[17] > 0.0 {
				values[17]
			} else {
				HF_REFERENCE
			},
		}
	}

	/// Left and right: early reflections, then a noise tail, each scaled so its
	/// energy matches its EAX level. `room` and `room_hf` are not included; the
	/// caller applies them.
	pub fn impulse(&self, rate: f32) -> [Vec<f32>; 2] {
		let late_start = self.reflections_delay + self.reverb_delay;
		let tail = (self.decay * 1.2).clamp(0.05, MAX_TAIL_SECONDS);
		let len = ((late_start + tail) * rate).ceil() as usize + 1;
		let early_spread = (self.size / 343.0).clamp(0.002, 0.05);
		let chance = (self.diffusion * self.diffusion).clamp(0.02, 1.0);
		let low_pass = 1.0 - (-std::f32::consts::TAU * self.hf_reference / rate).exp();
		let treble_decay = (self.decay * self.decay_hf_ratio).max(0.02);
		std::array::from_fn(|channel| {
			let mut random = Random(0x9E37_79B9 ^ (channel as u32 + 1).wrapping_mul(0x85EB_CA6B));
			let mut out = vec![0.0; len];
			const TAPS: usize = 6;
			let tap = db_gain(self.reflections / 100.0) / (TAPS as f32).sqrt();
			for _ in 0..TAPS {
				let at = ((self.reflections_delay + early_spread * random.unit()) * rate) as usize;
				out[at.min(len - 1)] += tap * random.sign();
			}
			let start = (late_start * rate) as usize;
			let mut low = 0.0;
			let mut energy = 0.0;
			let mut late = vec![0.0; len - start.min(len)];
			for (i, sample) in late.iter_mut().enumerate() {
				let noise = if random.unit() < chance {
					random.sign() * random.unit()
				} else {
					0.0
				};
				low += low_pass * (noise - low);
				let t = i as f32 / rate;
				let value = low * decayed(t, self.decay) + (noise - low) * decayed(t, treble_decay);
				energy += value * value;
				*sample = value;
			}
			let scale = if energy > 0.0 {
				db_gain(self.reverb / 100.0) / energy.sqrt()
			} else {
				0.0
			};
			for (out, late) in out[start.min(len)..].iter_mut().zip(late) {
				*out += late * scale;
			}
			out
		})
	}
}

/// 60 dB down at `decay` seconds: 6.9078 is ln(1000).
fn decayed(t: f32, decay: f32) -> f32 {
	(-6.9078 * t / decay).exp()
}

pub fn db_gain(db: f32) -> f32 {
	10f32.powf(db / 20.0)
}

/// Each treble level is relative to its path's level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Send {
	pub dry_db: f32,
	pub dry_treble_db: f32,
	pub wet_db: f32,
	pub wet_treble_db: f32,
}

impl Send {
	/// BYOND's list of 18: Direct, DirectHF, Room, RoomHF, Obstruction,
	/// ObstructionLFRatio, Occlusion, OcclusionLFRatio, OcclusionRoomRatio,
	/// OcclusionDirectRatio, Exclusion, ExclusionLFRatio, OutsideVolumeHF,
	/// DopplerFactor, RolloffFactor, RoomRolloffFactor, AirAbsorptionFactor,
	/// Flags. None uses EAX's defaults.
	pub fn of(echo: Option<&[f32; 18]>) -> Self {
		let defaults = [
			0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.25, 1.5, 1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
			0.0,
		];
		let e = echo.unwrap_or(&defaults);
		let [
			direct,
			direct_hf,
			room,
			room_hf,
			obstruction,
			obstruction_lf,
		] = [e[0], e[1], e[2], e[3], e[4], e[5]];
		let [occlusion, occlusion_lf, occlusion_room, occlusion_direct] = [e[6], e[7], e[8], e[9]];
		let [exclusion, exclusion_lf] = [e[10], e[11]];
		let dry_low =
			direct + obstruction * obstruction_lf + occlusion * occlusion_direct * occlusion_lf;
		let dry_high = direct + direct_hf + obstruction + occlusion * occlusion_direct;
		let wet_low = room + occlusion * occlusion_room * occlusion_lf + exclusion * exclusion_lf;
		let wet_high = room + room_hf + occlusion * occlusion_room + exclusion;
		Self {
			dry_db: dry_low / 100.0,
			dry_treble_db: (dry_high - dry_low) / 100.0,
			wet_db: wet_low / 100.0,
			wet_treble_db: (wet_high - wet_low) / 100.0,
		}
	}

	pub fn wet(&self) -> bool {
		self.wet_db > SILENT_DB
	}
}

/// xorshift32. The state must never be 0, which it cannot leave.
struct Random(u32);

impl Random {
	fn next(&mut self) -> u32 {
		self.0 ^= self.0 << 13;
		self.0 ^= self.0 >> 17;
		self.0 ^= self.0 << 5;
		self.0
	}

	fn unit(&mut self) -> f32 {
		(self.next() >> 8) as f32 / (1u32 << 24) as f32
	}

	fn sign(&mut self) -> f32 {
		if self.next() & 1 == 0 { 1.0 } else { -1.0 }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn energy(samples: &[f32]) -> f32 {
		samples.iter().map(|s| s * s).sum()
	}

	#[test]
	fn a_response_holds_its_levels_and_lasts_its_decay() {
		let room = Environment::preset(2).unwrap();
		let [left, right] = room.impulse(48_000.0);
		assert_eq!(left.len(), right.len());
		assert_ne!(left, right);
		let expected =
			db_gain(room.reflections / 100.0).powi(2) + db_gain(room.reverb / 100.0).powi(2);
		assert!(
			(energy(&left) / expected - 1.0).abs() < 0.1,
			"{}",
			energy(&left) / expected
		);
		let hangar = Environment::preset(10).unwrap();
		assert!(hangar.impulse(48_000.0)[0].len() > 10 * left.len());
	}

	#[test]
	fn a_custom_environment_reads_byond_s_list_of_23() {
		let room = Environment::preset(2).unwrap();
		let values = [
			1.9, 1.0, -1000., -454., 0., 0.40, 0.83, 1.0, -1646., 0.002, 53., 0.003, 0.25, 0.0,
			0.25, 0.0, -5.0, 5000., 250., 0.0, 100., 100., 63.,
		];
		assert_eq!(Environment::custom(&values), room);
	}

	#[test]
	fn cm_echo_lists_send_positional_sounds_to_the_reverb_and_others_not() {
		let on = [
			0., 0., 0., 0., 0., 0., 0., 0.25, 1.5, 1.0, 0., 1.0, 0., 0., 0., 0., 1.0, 0.,
		];
		let mut off = on;
		off[2] = -10000.;
		off[3] = -10000.;
		assert!(Send::of(Some(&on)).wet() && Send::of(Some(&on)).dry_db == 0.0);
		assert!(!Send::of(Some(&off)).wet());
		let mut obstructed = on;
		obstructed[4] = -2500.;
		let send = Send::of(Some(&obstructed));
		assert_eq!((send.dry_db, send.dry_treble_db), (0.0, -25.0));
	}
}
