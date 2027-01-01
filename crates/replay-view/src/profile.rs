//! Where a real round's time goes: reading it in, seeking, and building one
//! frame answer. Prints a table, asserts nothing.
//!
//! ```text
//! REPLAY_PROFILE_FILE=<round.replay> cargo nextest run -p replay-view --release \
//!     --run-ignored only -E 'test(profile_a_real_round)' --no-capture
//! ```
//!
//! Native i686, which has wasm32's pointer size, so sizes match the browser's;
//! times do not, WebAssembly runs slower.

use crate::{
	Rect, Viewer, frame,
	replay::{FIRST_SPACING, MAX_SNAPSHOTS, Reader},
	sent::Sent,
};
use replay_format::{Record, chunk::ChunkReader, codec, state::State};
use serde_json::Value;
use std::{
	cmp::Reverse,
	collections::HashMap,
	env, fs,
	io::Cursor,
	sync::Arc,
	time::{Duration, Instant},
};

type Bytes = Cursor<Arc<[u8]>>;

fn ms(d: Duration) -> f64 {
	d.as_secs_f64() * 1e3
}

fn kind(record: &Record) -> &'static str {
	match record {
		Record::Tick { .. } => "Tick",
		Record::MapSize { .. } => "MapSize",
		Record::String { .. } => "String",
		Record::Appearance { .. } => "Appearance",
		Record::Release { .. } => "Release",
		Record::Atom { .. } => "Atom",
		Record::AtomGone { .. } => "AtomGone",
		Record::Turf { .. } => "Turf",
		Record::TurfArea { .. } => "TurfArea",
		Record::AreaAppearance { .. } => "AreaAppearance",
		Record::Marker { .. } => "Marker",
		Record::Chat { .. } => "Chat",
		Record::Client { .. } => "Client",
		Record::MobName { .. } => "MobName",
		Record::Sound { .. } => "Sound",
		Record::Alias { .. } => "Alias",
		Record::Flick { .. } => "Flick",
		Record::Particles { .. } => "Particles",
		Record::Animation { .. } => "Animation",
		Record::VisContents { .. } => "VisContents",
		Record::View { .. } => "View",
		Record::Screen { .. } => "Screen",
		Record::Images { .. } => "Images",
		Record::ImagesEdit { .. } => "ImagesEdit",
		Record::Image { .. } => "Image",
		Record::ImageGone { .. } => "ImageGone",
		Record::ViewGone { .. } => "ViewGone",
		Record::Resource { .. } => "Resource",
		Record::StoredResource { .. } => "StoredResource",
		Record::TickEnd { .. } => "TickEnd",
		Record::End { .. } => "End",
	}
}

/// The startup read without the viewer around it, split by stage, with
/// `State::apply` split by record kind. Snapshot clones follow the scan's own
/// spacing, thinning included.
fn load_split(bytes: &Arc<[u8]>) {
	let (_, mut chunks) = ChunkReader::new(Cursor::new(bytes.clone())).unwrap();
	let version = chunks.version();
	let mut decoder = codec::Decoder::default();
	let mut state = State::default();
	let (mut unzip, mut decode) = (Duration::ZERO, Duration::ZERO);
	let mut apply: HashMap<&str, (u64, Duration)> = HashMap::new();
	let (mut clones, mut clone_time, mut kept) = (0, Duration::ZERO, 1);
	let (mut spacing, mut last_snapshot, mut records, mut chunk_count) =
		(FIRST_SPACING, 0, 0u64, 0);
	let started = Instant::now();
	loop {
		let starts_frame = chunks.at_frame_start();
		let t = Instant::now();
		let Some(raw) = chunks.next_raw().unwrap() else {
			break;
		};
		unzip += t.elapsed();
		chunk_count += 1;
		let t = Instant::now();
		if starts_frame {
			decoder = codec::Decoder::default();
		}
		let decoded = if version < codec::FIRST_VERSION {
			Record::decode_all(&raw, version).unwrap()
		} else {
			decoder.decode_all(&raw).unwrap()
		};
		decode += t.elapsed();
		for record in &decoded {
			let t = Instant::now();
			state.apply(record);
			let entry = apply.entry(kind(record)).or_default();
			entry.0 += 1;
			entry.1 += t.elapsed();
		}
		records += decoded.len() as u64;
		if chunks.at_frame_start() && records >= last_snapshot + spacing {
			last_snapshot = records;
			let t = Instant::now();
			let copy = state.clone();
			clone_time += t.elapsed();
			drop(copy);
			clones += 1;
			kept += 1;
			if kept > MAX_SNAPSHOTS {
				kept = kept.div_ceil(2);
				spacing *= 2;
			}
		}
	}
	let total_apply: Duration = apply.values().map(|(_, d)| *d).sum();
	println!("== load, split ({chunk_count} chunks, {records} records)");
	println!("total            {:>9.0} ms", ms(started.elapsed()));
	println!("zstd             {:>9.0} ms", ms(unzip));
	println!("decode           {:>9.0} ms", ms(decode));
	println!("apply            {:>9.0} ms", ms(total_apply));
	println!(
		"snapshot clones  {:>9.0} ms  ({clones} clones, {:.0} ms each at the end)",
		ms(clone_time),
		{
			let t = Instant::now();
			drop(state.clone());
			ms(t.elapsed())
		}
	);
	let mut kinds: Vec<_> = apply.into_iter().collect();
	kinds.sort_by_key(|(_, (_, time))| Reverse(*time));
	println!("apply by kind:");
	for (name, (count, time)) in kinds {
		println!(
			"  {name:<12} {count:>9} records {:>9.0} ms {:>8.2} us each",
			ms(time),
			time.as_secs_f64() * 1e6 / count as f64
		);
	}
}

fn seeks(viewer: &mut Viewer<Bytes>) {
	let ticks: Vec<u32> = viewer.replay.ticks.iter().map(|tick| tick.seq).collect();
	let last = *ticks.last().unwrap();
	println!("== seek, each from a cursor parked on the last tick");
	println!(
		"{} snapshots at ticks {:?}",
		viewer.replay.snapshots.len(),
		viewer
			.replay
			.snapshots
			.iter()
			.map(|s| s.tick)
			.collect::<Vec<_>>()
	);
	let targets = (1..=10)
		.map(|i| ticks[ticks.len() * i / 11])
		.chain([ticks[ticks.len() / 2]]);
	for n in targets {
		viewer.seek(last).unwrap();
		let t = Instant::now();
		let snapshot = viewer
			.replay
			.snapshots
			.iter()
			.rev()
			.find(|s| s.tick <= n)
			.unwrap();
		let from = snapshot.tick;
		viewer.cursor = Reader::restore(&viewer.source, snapshot).unwrap();
		let restore = t.elapsed();
		let t = Instant::now();
		let mut stepped = 0;
		while viewer.cursor.tick < n {
			viewer.cursor.step().unwrap().unwrap();
			stepped += 1;
		}
		let step = t.elapsed();
		let t = Instant::now();
		for k in 1..=4 {
			viewer.seek(n + k).unwrap();
		}
		let next = t.elapsed();
		println!(
			"tick {n:>6} from snapshot {from:>6}: restore {:>6.0} ms, {stepped:>8} records in \
			 {:>7.0} ms, 4 more ticks {:>5.0} ms",
			ms(restore),
			ms(step),
			ms(next)
		);
	}
}

fn sizes(frame: &Value) -> String {
	let mut keys: Vec<(String, usize)> = frame
		.as_object()
		.unwrap()
		.iter()
		.map(|(key, value)| (key.clone(), value.to_string().len()))
		.collect();
	keys.sort_by_key(|(_, len)| Reverse(*len));
	keys.iter()
		.take(8)
		.map(|(key, len)| format!("{key} {}k", len / 1024))
		.collect::<Vec<_>>()
		.join(", ")
}

/// One answer, timed and sized.
fn answer(
	viewer: &mut Viewer<Bytes>,
	label: &str,
	tick: u32,
	rect: Rect,
	follow: Option<&str>,
) -> Value {
	let t = Instant::now();
	let frame = viewer.frame(tick, rect, follow, None).unwrap();
	let build = t.elapsed();
	let t = Instant::now();
	let text = frame.to_string();
	let stringify = t.elapsed();
	println!(
		"{label}: build {:.1} ms, to_string {:.1} ms, {} KB: {}",
		ms(build),
		ms(stringify),
		text.len() / 1024,
		sizes(&frame)
	);
	frame
}

fn frames(viewer: &mut Viewer<Bytes>) {
	let ticks: Vec<u32> = viewer.replay.ticks.iter().map(|tick| tick.seq).collect();
	let mid = ticks[ticks.len() / 2];
	let rect = Rect {
		x0: 0,
		y0: 0,
		x1: 26,
		y1: 22,
		z: 0,
	};
	viewer.seek(mid - 1).unwrap();
	// the busiest player: the most atoms around them
	let ckeys = viewer.replay.ckeys.clone();
	let busiest = ckeys
		.iter()
		.filter_map(|ckey| {
			let frame = viewer.frame(mid - 1, rect, Some(ckey), None).ok()?;
			frame["view"]
				.is_object()
				.then(|| (frame["atoms"].as_array().unwrap().len(), ckey.clone()))
		})
		.max()
		.map(|(_, ckey)| ckey)
		.expect("nobody online mid-round");
	println!("== frame at tick {mid}, following {busiest}");
	viewer.sent = Sent::default();
	let followed = answer(viewer, "whole", mid, rect, Some(&busiest));
	answer(viewer, "next tick", mid + 1, rect, Some(&busiest));

	let corner = |i: usize| followed["rect"][i].as_u64().unwrap() as u32;
	let (x0, y0) = (corner(0), corner(1));
	let z = followed["z"].as_u64().unwrap() as u32;
	let free = Rect {
		x0,
		y0,
		x1: x0 + 26,
		y1: y0 + 22,
		z,
	};
	let t = Instant::now();
	let selection = frame::select(&viewer.cursor.state, free, &[]);
	let select = t.elapsed();
	let t = Instant::now();
	frame::reachable(&viewer.cursor.state, &selection, &[]);
	println!("== free camera on the same rect, tick {}", mid + 1);
	println!(
		"select {:.1} ms ({} atoms in the whole state), reachable {:.1} ms",
		ms(select),
		viewer.cursor.state.atoms.len(),
		ms(t.elapsed())
	);
	viewer.sent = Sent::default();
	answer(viewer, "whole", mid + 1, free, None);
	answer(viewer, "next tick", mid + 2, free, None);

	let icons: Vec<u32> = followed["icons"]
		.as_array()
		.unwrap()
		.iter()
		.map(|id| id.as_u64().unwrap() as u32)
		.collect();
	let mut times: Vec<(Duration, u32, u8)> = icons
		.iter()
		.map(|&id| {
			let t = Instant::now();
			let _ = viewer.icon_table(id);
			let _ = viewer.icon_png(id);
			let kind = viewer
				.replay
				.resources
				.get(&id)
				.map_or(0, |(kind, _)| *kind);
			(t.elapsed(), id, kind)
		})
		.collect();
	times.sort_by_key(|(time, ..)| Reverse(*time));
	let total: Duration = times.iter().map(|(d, ..)| *d).sum();
	println!(
		"== icons that frame names, cold: {} in {:.0} ms",
		times.len(),
		ms(total)
	);
	for (time, id, kind) in times.iter().take(5) {
		println!("  icon {id} (resource type {kind}): {:.1} ms", ms(*time));
	}
}

#[test]
#[ignore = "needs REPLAY_PROFILE_FILE, a real round; minutes"]
fn profile_a_real_round() {
	let path = env::var("REPLAY_PROFILE_FILE").expect("REPLAY_PROFILE_FILE is not set");
	let bytes: Arc<[u8]> = fs::read(path).unwrap().into();
	load_split(&bytes);
	let t = Instant::now();
	let mut viewer = Viewer::open(Cursor::new(bytes)).unwrap();
	println!("== Viewer::open {:.0} ms", ms(t.elapsed()));
	seeks(&mut viewer);
	frames(&mut viewer);
}
