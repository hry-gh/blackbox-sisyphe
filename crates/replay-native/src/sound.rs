//! BYOND's sound message: file, `repeat`, `wait`, channel and volume (0 to
//! 255), then a flags byte saying which of the other fields follow. Positions
//! are relative to the player it was sent to.

use replay_format::NONE;

/// `status` bits.
#[cfg(target_arch = "wasm32")]
pub const SOUND_MUTE: u8 = 1;
#[cfg(target_arch = "wasm32")]
pub const SOUND_PAUSED: u8 = 2;
pub const SOUND_UPDATE: u8 = 16;

#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
	/// A resource id. `NONE` updates the channel if `status` has
	/// `SOUND_UPDATE`, and otherwise stops it, unless the message only sets the
	/// environment.
	pub file: u32,
	pub repeat: u8,
	pub channel: u16,
	/// 0 to 1.
	pub volume: f32,
	/// -1 to 1, for a sound with no position.
	pub pan: f32,
	/// BYOND's `frequency`: 0 plays as recorded, -100 to 100 is a speed and
	/// anything else a sample rate.
	pub frequency: f32,
	pub status: u8,
	/// `x`, `y`, `z`: east, up and north of the listener, in tiles.
	pub position: Option<[f32; 3]>,
	pub falloff: f32,
	/// Seconds into the file to start from.
	pub offset: f32,
	/// An index into `reverb::PRESETS` that stays in force after this sound.
	/// None (BYOND's -1) leaves the current one.
	pub environment: Option<u8>,
	/// Takes precedence over `environment`. Laid out as
	/// `reverb::Environment::custom` lists.
	pub custom_environment: Option<[f32; 23]>,
	/// Laid out as `reverb::Send::of` lists. None is full level both dry and
	/// into the reverb.
	pub echo: Option<[f32; 18]>,
}

impl Sound {
	pub fn update(&self) -> bool {
		self.status & SOUND_UPDATE != 0
	}

	pub fn sets_environment(&self) -> bool {
		self.environment.is_some() || self.custom_environment.is_some()
	}

	pub fn environment_only(&self) -> Sound {
		Sound {
			file: replay_format::NONE,
			repeat: 0,
			channel: 0,
			status: 0,
			echo: None,
			..self.clone()
		}
	}

	/// CM sends these when a player enters an area with another environment.
	/// They must not stop the channel, as other sounds without a file do.
	pub fn only_sets_environment(&self) -> bool {
		!is_file(self.file) && !self.update() && self.sets_environment()
	}

	#[cfg(target_arch = "wasm32")]
	pub fn speed(&self, sample_rate: f32) -> f32 {
		match self.frequency {
			0.0 => 1.0,
			speed if speed.abs() <= 100.0 => speed.abs(),
			rate => rate.abs() / sample_rate,
		}
	}
}

struct Input<'a>(&'a [u8]);

impl Input<'_> {
	fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
		let (taken, rest) = self.0.split_first_chunk::<N>()?;
		self.0 = rest;
		Some(*taken)
	}

	fn u8(&mut self) -> Option<u8> {
		self.take::<1>().map(|[b]| b)
	}

	fn u16(&mut self) -> Option<u16> {
		self.take().map(u16::from_le_bytes)
	}

	fn u32(&mut self) -> Option<u32> {
		self.take().map(u32::from_le_bytes)
	}

	fn f32(&mut self) -> Option<f32> {
		self.take().map(f32::from_le_bytes)
	}

	fn floats<const N: usize>(&mut self) -> Option<[f32; N]> {
		let mut out = [0.0; N];
		for value in &mut out {
			*value = self.f32()?;
		}
		Some(out)
	}

	fn skip(&mut self, n: usize) -> Option<()> {
		self.0 = self.0.get(n..)?;
		Some(())
	}
}

/// None when the message is cut short. Anything after the pitch is ignored.
pub fn parse(message: &[u8]) -> Option<Sound> {
	let mut input = Input(message);
	let mut sound = Sound {
		file: input.u32()?,
		repeat: input.u8()?,
		channel: 0,
		volume: 1.0,
		pan: 0.0,
		frequency: 0.0,
		status: 0,
		position: None,
		falloff: 1.0,
		offset: 0.0,
		environment: None,
		custom_environment: None,
		echo: None,
	};
	if input.0.is_empty() {
		return Some(sound);
	}
	let _wait = input.u8()?;
	sound.channel = u16::from(input.u8()?);
	sound.volume = f32::from(input.u16()?.min(255)) / 255.0;
	let Some(mut flags) = input.u8().map(u32::from) else {
		return Some(sound);
	};
	if flags & 0x1 != 0 {
		let pan = input.u16()?;
		sound.pan = if pan <= 255 {
			(f32::from(pan) - 128.0) / 127.0
		} else {
			0.0
		};
		sound.frequency = input.f32()?;
		let _priority = input.u8()?;
		sound.status = input.u8()?;
		sound.environment = Some(input.u8()?).filter(|&preset| preset != 255);
	}
	if flags & 0x2 != 0 {
		sound.position = Some([input.f32()?, input.f32()?, input.f32()?]);
		sound.falloff = input.f32()?;
	}
	if flags & 0x4 != 0 {
		sound.echo = Some(input.floats()?);
	}
	if flags & 0x8 != 0 {
		sound.custom_environment = Some(input.floats()?);
	}
	if flags & 0x10 != 0 {
		sound.channel = input.u16()?;
	}
	if flags & 0x20 != 0 {
		let count = usize::from(input.u8()?);
		input.skip(count * 4)?;
	}
	if flags & 0x40 != 0 {
		sound.offset = input.f32()?.max(0.0);
	}
	if flags & 0x80 != 0 {
		flags = input.u32()?;
	}
	if flags & 0x100 != 0 {
		let _pitch = input.f32()?;
	}
	Some(sound)
}

pub fn is_file(id: u32) -> bool {
	id != NONE
}

#[cfg(test)]
mod tests {
	use super::*;

	// captured from a 516.1694 server by crates/replay-recorder's sound test
	#[test]
	fn reads_what_a_server_sent() {
		let positional = [
			1, 0, 0, 0, 0, 0, 5, 38, 0, 3, 128, 0, 0, 0, 160, 63, 0, 0, 255, 0, 0, 128, 64, 0, 0,
			0, 0, 0, 0, 0, 64, 0, 0, 0, 64,
		];
		let sound = parse(&positional).unwrap();
		assert_eq!(
			(sound.file, sound.channel, sound.frequency, sound.falloff),
			(1, 5, 1.25, 2.0)
		);
		assert_eq!(sound.position, Some([4.0, 0.0, 2.0]));
		assert!((sound.volume - 38.0 / 255.0).abs() < 1e-6);

		let update = [
			255, 255, 0, 0, 0, 0, 10, 13, 0, 1, 128, 0, 0, 0, 0, 0, 0, 16, 255,
		];
		let sound = parse(&update).unwrap();
		assert!(!is_file(sound.file) && sound.update() && sound.channel == 10);

		let looping = [0, 0, 0, 0, 1, 0, 10, 26, 0];
		assert_eq!(parse(&looping).unwrap().repeat, 1);

		let mut atom = vec![
			0, 0, 0, 0, 0, 0, 7, 38, 0, 128, 128, 4, 0, 0, 2, 0, 0, 0, 0, 2, 0,
		];
		assert_eq!(parse(&atom).unwrap().channel, 7);
		atom.truncate(12);
		assert_eq!(parse(&atom), None);
	}
}
