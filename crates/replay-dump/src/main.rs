use std::{
	collections::{BTreeMap, HashMap},
	fs::File,
	io::BufReader,
	path::{Path, PathBuf},
	process::ExitCode,
	time::Instant,
};

mod repack;

use clap::{Parser, Subcommand, ValueEnum};
use replay_format::{
	AtomKind, Header, NO_MOB, NONE, Record, Ref, chunk::ChunkReader, ckey_seal, ddmi, state::State,
};

#[derive(Parser)]
#[command(about = "Prints and checks a replay file from the replay recorder")]
struct Args {
	#[command(subcommand)]
	command: Command,
}

#[derive(Subcommand)]
enum Command {
	/// One line per record
	Records {
		file: PathBuf,
		/// Only this tick
		#[arg(long)]
		tick: Option<u32>,
		/// Only records of this kind
		#[arg(long)]
		kind: Option<Kind>,
		/// The recording's ckey key: prints each ckey instead of its alias
		#[arg(long)]
		key: Option<String>,
	},
	/// Counts, sizes and tick costs, then every rule the file breaks. Exits
	/// non-zero when it breaks any
	Stats { file: PathBuf },
	/// Writes a finished recording again as v8 in 16 MiB frames, in place,
	/// whatever version it was. Refuses a file with no End record. A v8 file
	/// is left alone unless --share-icons has icons to move
	Repack {
		file: PathBuf,
		/// zstd level
		#[arg(long, default_value_t = 12)]
		level: i32,
		/// Repack a file with no End record (a round that crashed), leaving out
		/// a cut-short last chunk
		#[arg(long)]
		unfinished: bool,
		/// Move the compiled icons into this icon pack, a file beside the
		/// recording that other rounds share. Never rewrite or trim a pack:
		/// converted rounds point into it
		#[arg(long, value_name = "NAME")]
		share_icons: Option<String>,
	},
}

/// How many bytes of records a repacked frame aims to hold.
const REPACK_FRAME: usize = 16 << 20;

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Kind {
	Tick,
	Map,
	String,
	Appearance,
	Release,
	Atom,
	Gone,
	Turf,
	/// TurfArea and AreaAppearance
	Area,
	Marker,
	Chat,
	Client,
	MobName,
	Sound,
	Alias,
	Flick,
	Particles,
	Animation,
	Vis,
	/// View, Screen, Images, ImagesEdit and ViewGone
	View,
	/// Image and ImageGone
	Image,
	Resource,
	End,
}

fn kind_of(record: &Record) -> Kind {
	match record {
		Record::Tick { .. } | Record::TickEnd { .. } => Kind::Tick,
		Record::MapSize { .. } => Kind::Map,
		Record::String { .. } => Kind::String,
		Record::Appearance { .. } => Kind::Appearance,
		Record::Release { .. } => Kind::Release,
		Record::Atom(_) => Kind::Atom,
		Record::AtomGone { .. } => Kind::Gone,
		Record::Turf { .. } => Kind::Turf,
		Record::TurfArea { .. } | Record::AreaAppearance { .. } => Kind::Area,
		Record::Marker(_) => Kind::Marker,
		Record::Chat(_) => Kind::Chat,
		Record::Client { .. } => Kind::Client,
		Record::MobName { .. } => Kind::MobName,
		Record::Sound { .. } => Kind::Sound,
		Record::Alias { .. } => Kind::Alias,
		Record::Flick(_) => Kind::Flick,
		Record::Particles { .. } => Kind::Particles,
		Record::Animation { .. } => Kind::Animation,
		Record::VisContents { .. } => Kind::Vis,
		Record::View(_)
		| Record::Screen { .. }
		| Record::Images { .. }
		| Record::ImagesEdit { .. }
		| Record::ViewGone { .. } => Kind::View,
		Record::Image(_) | Record::ImageGone { .. } => Kind::Image,
		Record::Resource { .. } | Record::StoredResource { .. } => Kind::Resource,
		Record::End { .. } => Kind::End,
	}
}

/// Calls `each` with the header, every record and the tick it sits in.
fn read(path: &Path, mut each: impl FnMut(&Header, Option<u32>, &Record)) -> Result<bool, String> {
	let file = File::open(path).map_err(|err| format!("{}: {err}", path.display()))?;
	let (header, mut reader) = ChunkReader::new(BufReader::new(file))
		.map_err(|err| format!("{}: {err}", path.display()))?;
	eprintln!(
		"BYOND {}.{} {:?}, recorder {} commit {} build {}, codebase {:?}, map_format {:?}, \
		 icon_size {:?}, icon_pack {:?}",
		header.byond_version,
		header.byond_build,
		header.platform,
		header.recorder_version,
		header.recorder_commit,
		header.recorder_build_id,
		header.codebase,
		header.map_format,
		header.icon_size,
		header.icon_pack
	);
	let mut tick = None;
	while let Some(chunk) = reader.next_chunk().map_err(|err| err.to_string())? {
		for record in &chunk {
			match record {
				Record::Tick { seq, .. } => tick = Some(*seq),
				Record::End { .. } => tick = None,
				_ => {}
			}
			each(&header, tick, record);
		}
	}
	if reader.truncated {
		eprintln!("the file ends in a chunk cut short; everything before it was read");
	}
	Ok(reader.truncated)
}

fn records(
	file: &Path,
	only_tick: Option<u32>,
	only_kind: Option<Kind>,
	key: Option<&str>,
) -> Result<(), String> {
	// alias -> ckey, learned from the Alias records even when `--kind` hides
	// them
	let mut ckeys: HashMap<Vec<u8>, String> = HashMap::new();
	let mut wrong_key = false;
	read(file, |_, tick, record| {
		if let (Some(key), Record::Alias { alias, sealed }) = (key, record) {
			match ckey_seal::open(key, alias, sealed) {
				Some(ckey) => {
					ckeys.insert(alias.clone(), ckey);
				}
				None => wrong_key = true,
			}
		}
		if only_tick.is_some_and(|only| tick != Some(only)) {
			return;
		}
		if only_kind.is_some_and(|only| kind_of(record) != only) {
			return;
		}
		let who = |ckey: &[u8]| {
			ckeys
				.get(ckey)
				.cloned()
				.unwrap_or_else(|| String::from_utf8_lossy(ckey).into_owned())
		};
		match record {
			Record::Alias { alias, .. } => match ckeys.get(alias) {
				Some(ckey) => println!("Alias {} = {ckey}", String::from_utf8_lossy(alias)),
				None => println!("Alias {}", String::from_utf8_lossy(alias)),
			},
			Record::String { id, bytes } => {
				println!("String {id} {:?}", String::from_utf8_lossy(bytes));
			}
			Record::Marker(text) => println!("Marker {:?}", String::from_utf8_lossy(text)),
			Record::Chat(chat) => {
				let recipients: Vec<_> = chat.recipients.iter().map(|ckey| who(ckey)).collect();
				println!(
					"Chat global={} to [{}] type={:?} text={:?} html={:?}",
					u8::from(chat.global),
					recipients.join(", "),
					String::from_utf8_lossy(&chat.message_type),
					String::from_utf8_lossy(&chat.text),
					String::from_utf8_lossy(&chat.html)
				);
				for image in &chat.images {
					println!(
						"  image src={:?} {:?}",
						String::from_utf8_lossy(&image.src),
						image.picture
					);
				}
			}
			Record::Client {
				event,
				ckey,
				mob_slot,
			} => {
				let mob = if *mob_slot == NO_MOB {
					"none".to_owned()
				} else {
					mob_slot.to_string()
				};
				println!("Client {event:?} {} mob={mob}", who(ckey));
			}
			Record::MobName { mob_slot, name } => {
				println!("MobName mob={mob_slot} {:?}", String::from_utf8_lossy(name));
			}
			Record::Flick(flick) => {
				let icon = if flick.icon == NONE {
					"none".to_owned()
				} else {
					flick.icon.to_string()
				};
				println!(
					"Flick {} {:?} icon={icon}",
					ref_text(flick.target),
					String::from_utf8_lossy(&flick.icon_state)
				);
			}
			Record::Particles { owner, set, bytes } => {
				let vars = replay_format::particle_parts(bytes).map(|(_, vars)| vars.len());
				println!(
					"Particles {} set={set} {} bytes vars={vars:?} icons={:?}",
					ref_text(*owner),
					bytes.len(),
					replay_format::particle_icons(bytes)
				);
			}
			Record::Animation { target, steps } => {
				println!("Animation {} {} steps", ref_text(*target), steps.len());
				for step in steps {
					println!(
						"  {} -> {} time={} loop={} start={} slice_delay={} flags={:#x} \
						 sequence={} easing={:#x}",
						step.from,
						step.to,
						step.time,
						step.loop_count,
						step.start,
						step.slice_delay,
						step.flags,
						step.sequence_id,
						step.easing
					);
				}
			}
			Record::VisContents { holder, members } => {
				let members: Vec<_> = members.iter().map(|&member| ref_text(member)).collect();
				println!("VisContents {} [{}]", ref_text(*holder), members.join(", "));
			}
			Record::View(view) => {
				println!(
					"View mob {} {} eye={} virtual_eye={} view={:?} pixel={:?} perspective={} \
					 sight={:#x} see_invisible={} see_in_dark={} see_infrared={}",
					view.mob,
					who(&view.ckey),
					ref_text(view.eye),
					ref_text(view.virtual_eye),
					view.view,
					view.pixel,
					view.perspective,
					view.sight,
					view.see_invisible,
					view.see_in_dark,
					u8::from(view.see_infrared)
				);
			}
			Record::Screen { mob, members } => {
				let members: Vec<_> = members.iter().map(|&member| ref_text(member)).collect();
				println!("Screen mob {mob} [{}]", members.join(", "));
			}
			Record::Image(image) => {
				let vis: Vec<_> = image.vis.iter().map(|&member| ref_text(member)).collect();
				println!(
					"Image {} appearance={} loc={} vis=[{}]",
					image.id,
					image.appearance,
					ref_text(image.loc),
					vis.join(", ")
				);
			}
			Record::Resource { id, kind, bytes } => {
				let ops = ddmi::is_ddmi(bytes).then(|| ddmi::parse(bytes));
				println!("Resource {id} type={kind} {} bytes {ops:?}", bytes.len());
			}
			Record::StoredResource {
				id,
				kind,
				hash,
				offset,
				len,
			} => {
				let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
				println!(
					"StoredResource {id} type={kind} {len} bytes at {offset} in the pack, sha256 \
					 {hash}"
				);
			}
			other => println!("{other:?}"),
		}
	})?;
	if wrong_key {
		return Err("wrong key: an Alias record did not open with it".to_owned());
	}
	Ok(())
}

fn ref_text(thing: Ref) -> String {
	match thing.atom_kind() {
		Some(AtomKind::Obj) => format!("obj {}", thing.id),
		Some(AtomKind::Mob) => format!("mob {}", thing.id),
		None if thing.tag == Ref::TURF => format!("cell {}", thing.id),
		None if thing.tag == 0 => "null".to_owned(),
		None if thing.tag == 0x0D => format!("image {}", thing.id),
		None => format!("tag {} id {}", thing.tag, thing.id),
	}
}

fn percentile(sorted: &[u32], fraction: f64) -> u32 {
	sorted[((sorted.len() - 1) as f64 * fraction).round() as usize]
}

fn stats(file: &Path) -> Result<bool, String> {
	let mut state = None;
	let mut by_kind: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
	let mut resources: BTreeMap<u8, (u64, u64)> = BTreeMap::new();
	let mut stored: BTreeMap<u8, (u64, u64)> = BTreeMap::new();
	let mut costs = Vec::new();
	let mut bytes = Vec::new();
	read(file, |_, _, record| {
		bytes.clear();
		record.encode(&mut bytes);
		let name = match record {
			Record::Tick { .. } => "Tick",
			Record::MapSize { .. } => "MapSize",
			Record::String { .. } => "String",
			Record::Appearance { .. } => "Appearance",
			Record::Release { .. } => "Release",
			Record::Atom(_) => "Atom",
			Record::AtomGone { .. } => "AtomGone",
			Record::Turf { .. } => "Turf",
			Record::TurfArea { .. } => "TurfArea",
			Record::AreaAppearance { .. } => "AreaAppearance",
			Record::Marker(_) => "Marker",
			Record::Chat(_) => "Chat",
			Record::Client { .. } => "Client",
			Record::MobName { .. } => "MobName",
			Record::Sound { .. } => "Sound",
			Record::Alias { .. } => "Alias",
			Record::Flick(_) => "Flick",
			Record::Particles { .. } => "Particles",
			Record::Animation { .. } => "Animation",
			Record::VisContents { .. } => "VisContents",
			Record::View(_) => "View",
			Record::Screen { .. } => "Screen",
			Record::Images { .. } => "Images",
			Record::ImagesEdit { .. } => "ImagesEdit",
			Record::Image(_) => "Image",
			Record::ImageGone { .. } => "ImageGone",
			Record::ViewGone { .. } => "ViewGone",
			Record::Resource { kind, bytes, .. } => {
				let entry = resources.entry(*kind).or_default();
				entry.0 += 1;
				entry.1 += bytes.len() as u64;
				"Resource"
			}
			Record::StoredResource { kind, len, .. } => {
				let entry = stored.entry(*kind).or_default();
				entry.0 += 1;
				entry.1 += u64::from(*len);
				"StoredResource"
			}
			Record::TickEnd { cost_ns } => {
				costs.push(*cost_ns);
				"TickEnd"
			}
			Record::End { .. } => "End",
		};
		let entry = by_kind.entry(name).or_default();
		entry.0 += 1;
		entry.1 += bytes.len() as u64;
		state.get_or_insert_with(State::default).apply(record);
	})?;
	let state = state.unwrap_or_default();

	println!("ticks: {}", state.ticks);
	println!("{:<12} {:>10} {:>14}", "record", "count", "raw bytes");
	for (name, (count, bytes)) in &by_kind {
		println!("{name:<12} {count:>10} {bytes:>14}");
	}
	for (kind, (count, bytes)) in &resources {
		println!("resources of type {kind}: {count}, {bytes} bytes");
	}
	for (kind, (count, bytes)) in &stored {
		println!("resources of type {kind} in the icon pack: {count}, {bytes} bytes");
	}
	if let Some((&first, rest)) = costs.split_first() {
		println!("first tick: {:.3} ms", first as f64 / 1e6);
		if !rest.is_empty() {
			let mut sorted = rest.to_vec();
			sorted.sort_unstable();
			println!(
				"other ticks: median {:.3} ms, p90 {:.3} ms, max {:.3} ms",
				percentile(&sorted, 0.5) as f64 / 1e6,
				percentile(&sorted, 0.9) as f64 / 1e6,
				sorted[sorted.len() - 1] as f64 / 1e6,
			);
		}
	}
	match state.end {
		Some((reason, off_thread)) => {
			println!("ended: {reason:?}, {off_thread} releases on another thread")
		}
		None => println!("ended: no End record"),
	}
	for error in &state.errors {
		println!("ERROR {error}");
	}
	println!("{} errors", state.errors.len());
	Ok(state.errors.is_empty())
}

fn main() -> ExitCode {
	let result = match Args::parse().command {
		Command::Records {
			file,
			tick,
			kind,
			key,
		} => records(&file, tick, kind, key.as_deref()).map(|()| true),
		Command::Stats { file } => stats(&file),
		Command::Repack {
			file,
			level,
			unfinished,
			share_icons,
		} => {
			let started = Instant::now();
			repack::repack(
				&file,
				level,
				REPACK_FRAME,
				unfinished,
				share_icons.as_deref(),
			)
			.map(|outcome| {
				match outcome {
					None => {
						println!("nothing to do: already v8, its icons shared or not asked to be")
					}
					Some(done) => println!(
						"{:.1} MiB -> {:.1} MiB in {:.0} s{}{}",
						done.old_bytes as f64 / 1048576.0,
						done.new_bytes as f64 / 1048576.0,
						started.elapsed().as_secs_f64(),
						match done.dropped_bytes {
							0 => String::new(),
							n => format!(", left out a cut-short tail of {n} bytes"),
						},
						match done.shared {
							None => String::new(),
							Some((moved, grew)) => format!(
								", moved {moved} compiled icons out, the pack grew {:.1} MiB",
								grew as f64 / 1048576.0
							),
						}
					),
				}
				true
			})
		}
	};
	match result {
		Ok(true) => ExitCode::SUCCESS,
		Ok(false) => ExitCode::FAILURE,
		Err(err) => {
			eprintln!("{err}");
			ExitCode::FAILURE
		}
	}
}
