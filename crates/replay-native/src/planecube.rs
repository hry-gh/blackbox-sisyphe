//! The plane masters and relays tgstation's family and CM-SS13 build for a
//! player's main HUD (`code/_onclick/hud/rendering/`), for the free camera to
//! draw through instead of a borrowed player's, and for a tick with no screen
//! recorded. A port of `tools/replay-viewer/planecube.mjs` and its `cubes/`,
//! with the Monkestation table brought up to Monkestation master and CM-SS13's
//! added.

use crate::{
	drawlist::{AF_KEEP_TOGETHER, AF_NO_CLIENT_COLOR, AF_PLANE_MASTER},
	world::{Look, Looks, Thing, WHITE, World},
};
use replay_format::{AtomKind, Filter, NONE};
use std::sync::{Arc, LazyLock};

const AF_PASS_MOUSE: u32 = 1024;
const BLEND_DEFAULT: u8 = 0;
const BLEND_OVERLAY: u8 = 1;
const BLEND_ADD: u8 = 2;
const BLEND_MULTIPLY: u8 = 4;
const FILTER_BLUR: u8 = 1;
const FILTER_OUTLINE: u8 = 2;
const FILTER_DROP_SHADOW: u8 = 3;
const FILTER_ALPHA: u8 = 7;
const FILTER_DISPLACE: u8 = 8;
const FILTER_COLOR: u8 = 9;
const FILTER_ANGULAR_BLUR: u8 = 11;
const FILTER_BLOOM: u8 = 14;
const MASK_INVERSE: u16 = 1;
const OUTLINE_SQUARE: u16 = 2;
/// Minimum light level (0..100) applied to lighting plates when night vision
/// is toggled on.
pub const NIGHT_VISION_CUTOFF: f32 = 40.0;
/// A multi-z deck's planes shrink by this per level below the shown one
/// (`build_planes_offset`).
const MULTIZ_SCALE: f32 = 0.965;
/// The looks and objs this adds take ids from here up, or past the tick's
/// highest, so the same rows keep the same ids from tick to tick.
const FIRST_ID: u32 = 0xF000_0000;

const IDENTITY: [f32; 20] = [
	1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
	0.0,
];
/// `parallax_updated` gives the whitifier this while parallax shows, so space
/// turns white and the parallax plane's multiply leaves the parallax itself.
const PARALLAX_WHITE: [f32; 20] = [
	0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0,
	0.0,
];

/// One `add_relay_to` call.
#[derive(Clone, Default)]
struct Relay {
	plane: i32,
	layer: Option<f32>,
	color: Option<[f32; 20]>,
	blend: Option<u8>,
	/// To the same plane one deck up, from every deck but the top.
	up: bool,
}

fn relay(plane: i32) -> Relay {
	Relay {
		plane,
		..Relay::default()
	}
}

/// One plane master type the group builds and shows by default.
#[derive(Clone)]
struct Row {
	name: &'static str,
	plane: i32,
	/// Its `render_relay_planes`; None takes the cube's default.
	relays: Option<&'static [i32]>,
	extra: Vec<Relay>,
	/// Its own render_target, ending " #0".
	target: Option<&'static str>,
	blend: u8,
	blend_override: Option<u8>,
	color: Option<[f32; 20]>,
	alpha: u8,
	filters: Vec<Filter>,
	/// BLOCKS_PLANE_OFFSETTING: one copy, never offset.
	fixed: bool,
	/// multiz_scaled FALSE.
	flat: bool,
	/// Copied onto every lower deck's copy of its plane (parallax).
	mirror: bool,
	/// The parallax whitifier.
	whitifier: bool,
	/// mouse_opacity MOUSE_OPACITY_TRANSPARENT: nothing on the plane takes the mouse.
	mouse_transparent: bool,
}

fn row(name: &'static str, plane: i32) -> Row {
	Row {
		name,
		plane,
		relays: None,
		extra: Vec::new(),
		target: None,
		blend: BLEND_OVERLAY,
		blend_override: None,
		color: None,
		alpha: 255,
		filters: Vec::new(),
		fixed: false,
		flat: false,
		mirror: false,
		whitifier: false,
		mouse_transparent: false,
	}
}

/// A screen object the game gives every player on one of its planes (CM's
/// lighting backdrops). It borrows the icon of an appearance already on that
/// plane in one of `states`, which the color then paints over.
struct Backdrop {
	plane: i32,
	layer: f32,
	rgba: u32,
	blend: u8,
	states: &'static [&'static str],
}

pub struct Cube {
	/// LOWEST_EVER_PLANE: a plane below it belongs to a lower deck.
	pub lowest: i32,
	/// PLANE_RANGE.
	range: i32,
	default_relays: &'static [i32],
	/// The master plate, and the transparent plate that stacks the decks onto
	/// it in a game with more than one.
	master: i32,
	transparent: Option<i32>,
	/// Gets the light cutoff pair.
	lighting_plates: &'static [i32],
	/// The plane the borrowed screen's parallax sits on, in a game with one.
	parallax: Option<i32>,
	/// Where a plane's relay sits on its plate (`relay_render_to_plane`).
	relay_layer: fn(i32) -> f32,
	rows: Vec<Row>,
	backdrops: Vec<Backdrop>,
}

/// The cube for the game the recording names, None for a game nobody wrote one
/// for: that one keeps drawing through a borrowed screen.
pub fn cube(codebase: &str) -> Option<&'static Cube> {
	static TGSTATION: LazyLock<Cube> = LazyLock::new(tgstation);
	static MONKESTATION: LazyLock<Cube> = LazyLock::new(monkestation);
	static CMSS13: LazyLock<Cube> = LazyLock::new(cmss13);
	match codebase {
		"tgstation" => Some(&*TGSTATION),
		"monkestation" => Some(&*MONKESTATION),
		"cmss13" => Some(&*CMSS13),
		_ => None,
	}
}

fn filter(kind: u8) -> Filter {
	Filter {
		kind,
		flags: 0,
		fields: 0,
		values: [0.0; 7],
		color: 0,
		icon: NONE,
		render_source: Vec::new(),
		name: NONE,
		color_matrix: None,
		transform: None,
		blend_mode: 0,
	}
}

/// values: size, offset, x, y; colors are 0xAABBGGRR.
fn drop_shadow(x: f32, y: f32, size: f32, color: u32) -> Filter {
	Filter {
		values: [size, 0.0, x, y, 0.0, 0.0, 0.0],
		color,
		..filter(FILTER_DROP_SHADOW)
	}
}

pub fn outline(size: f32, color: u32, flags: u16) -> Filter {
	Filter {
		values: [size, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
		color,
		flags,
		..filter(FILTER_OUTLINE)
	}
}

fn bloom(threshold: u32, size: f32, offset: f32) -> Filter {
	Filter {
		values: [size, offset, 0.0, 0.0, 0.0, 0.0, 0.0],
		color: threshold,
		..filter(FILTER_BLOOM)
	}
}

fn blur(size: f32) -> Filter {
	Filter {
		values: [size, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
		..filter(FILTER_BLUR)
	}
}

fn angular_blur(x: f32, y: f32, size: f32) -> Filter {
	Filter {
		values: [size, 0.0, x, y, 0.0, 0.0, 0.0],
		..filter(FILTER_ANGULAR_BLUR)
	}
}

fn displace(render_source: &str, size: f32) -> Filter {
	Filter {
		values: [size, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
		render_source: render_source.as_bytes().to_vec(),
		..filter(FILTER_DISPLACE)
	}
}

fn alpha_mask(render_source: &str, flags: u16) -> Filter {
	Filter {
		render_source: render_source.as_bytes().to_vec(),
		flags,
		..filter(FILTER_ALPHA)
	}
}

fn color_filter(matrix: [f32; 20]) -> Filter {
	Filter {
		color_matrix: Some(matrix),
		..filter(FILTER_COLOR)
	}
}

/// `set_light_cutoff`'s pair: subtract c, then add it back.
/// Each filter clamps to 0..1, so every channel ends up at least c.
pub fn light_cutoff(cutoff: f32) -> [Filter; 2] {
	let c = cutoff / 100.0;
	[-c, c].map(|k| {
		let mut matrix = IDENTITY;
		matrix[16..19].fill(k);
		color_filter(matrix)
	})
}

/// Whether a plane master name is a lighting plate (`"Lighting plate"` or
/// `"Lighting plate #<deck>"`, and CM's two lighting plane masters), matching
/// the built-in cubes and recorded tgstation / Monkestation / CM screens across
/// all decks.
pub fn is_lighting_plate(name: &str) -> bool {
	[
		"Lighting plate",
		"lighting plane master",
		"exterior lighting plane master",
	]
	.iter()
	.any(|base| {
		name.strip_prefix(base)
			.is_some_and(|rest| rest.is_empty() || rest.starts_with(" #"))
	})
}

fn retarget(name: &str, deck: i32) -> String {
	match name.strip_suffix(" #0") {
		Some(base) => format!("{base} #{deck}"),
		None => name.to_owned(),
	}
}

/// Hands a look out as the Arc it had last time when nothing changed, so the
/// web worker does not send it again (`wire.rs`).
fn keep(looks: &mut Looks, id: u32, look: Look) -> Arc<Look> {
	if let Some(was) = looks.made.get(&id)
		&& **was == look
	{
		return was.clone();
	}
	let look = Arc::new(look);
	looks.made.insert(id, look.clone());
	look
}

fn screen_look(name: &str, plane: i32, aflags: u32, screen_loc: &str) -> Look {
	Look {
		name: name.into(),
		icon: None,
		icon_state: "".into(),
		maptext: "".into(),
		maptext_box: [0; 4],
		dir: 2,
		flags: u64::from(aflags) << 21,
		layer: 0.0,
		plane,
		overlays: Arc::new([]),
		underlays: Arc::new([]),
		screen_loc: screen_loc.into(),
		invisibility: 0,
		rgba: WHITE,
		cm: None,
		offset: [0; 4],
		icon_wz: [0; 2],
		transform: None,
		blend_mode: BLEND_DEFAULT,
		glide_size: 0.0,
		render_source: None,
		render_target: None,
		filters: Arc::new([]),
		vis_flags: 0,
	}
}

/// Adds the cube to `world`'s screen, as a player standing on the level shown
/// with default settings has it. `cutoff` is that player's lighting_cutoff,
/// 0..100.
pub fn add(world: &mut World, cube: &Cube, cutoff: f32, looks: &mut Looks) {
	// A deck k levels below the top of its stack draws on planes `range * k`
	// below their true ones (GET_NEW_PLANE).
	// The level shown becomes deck 0, and the decks open space shows below it
	// 1, 2 and so on, each with its own copy of the planes.
	// FLOAT_PLANE and the planes relative to it (below -10000) never move.
	let offset_of = |plane: i32| {
		if plane < cube.lowest && plane > -10000 {
			(cube.lowest - plane + cube.range - 1) / cube.range
		} else {
			0
		}
	};
	let shown = world
		.cells
		.values()
		.filter_map(|app| world.appearances.get(app))
		.map(|look| offset_of(look.plane))
		.min()
		.unwrap_or(i32::MAX);
	let mut depth = 0;
	let moved: Vec<(u32, Look)> = world
		.appearances
		.iter()
		.filter_map(|(&id, look)| {
			let k = offset_of(look.plane);
			if k == 0 {
				return None;
			}
			// (something above the level shown has no planes of its own here:
			// it joins the level shown)
			let plane = if k >= shown {
				look.plane + cube.range * shown
			} else {
				cube.lowest + (look.plane - cube.lowest).rem_euclid(cube.range)
			};
			depth = depth.max(offset_of(plane));
			Some((id, Look {
				plane,
				..Look::clone(look)
			}))
		})
		.collect();
	for (id, look) in moved {
		let look = keep(looks, id, look);
		world.appearances.insert(id, look);
	}

	// the free camera keeps a borrowed player's parallax, on any deck's copy
	let parallax = world.screen.iter().any(|&(kind, id)| {
		world
			.get(kind, id)
			.and_then(|thing| world.appearances.get(&thing.app))
			.is_some_and(|look| {
				cube.parallax
					.is_some_and(|parallax| (look.plane - parallax).rem_euclid(cube.range) == 0)
			})
	});
	let below = |row_fixed: bool, plane: i32, deck: i32| {
		if row_fixed {
			plane
		} else {
			plane - cube.range * deck
		}
	};
	let fixed = |plane: i32| cube.rows.iter().any(|row| row.fixed && row.plane == plane);

	let past =
		|ids: &mut dyn Iterator<Item = u32>| ids.max().map_or(FIRST_ID, |id| FIRST_ID.max(id + 1));
	let mut next_app = past(&mut world.appearances.keys().copied());
	let mut next_obj = past(&mut world.objs.keys().copied());
	let mut add = |world: &mut World, look: Look| {
		let (app, id) = (next_app, next_obj);
		next_app += 1;
		next_obj += 1;
		world.appearances.insert(app, keep(looks, app, look));
		world.objs.insert(id, Thing {
			kind: AtomKind::Obj,
			id,
			app,
			dir: 2,
			pixel: [0; 4],
			step: [0.0; 2],
			bounds: None,
			app_t: None,
			tile: None,
			vis: Vec::new(),
			glide: None,
			particles: None,
		});
		world.screen.push((AtomKind::Obj, id));
	};

	for deck in 0..=depth {
		for row in &cube.rows {
			if deck > 0 && row.fixed {
				continue;
			}
			let plane = below(row.fixed, row.plane, deck);
			let mut relays: Vec<Relay> = row
				.relays
				.unwrap_or(cube.default_relays)
				.iter()
				.map(|&plane| relay(plane))
				.chain(row.extra.iter().cloned())
				.filter(|relay| !relay.up || deck > 0)
				.map(|relay| {
					let to = if relay.up { deck - 1 } else { deck };
					Relay {
						plane: below(fixed(relay.plane), relay.plane, to),
						..relay
					}
				})
				.collect();
			// a lower deck's finished picture goes onto the transparent plate
			// of the deck above instead of the screen (the master plate's
			// offset_change)
			if deck > 0
				&& row.plane == cube.master
				&& let Some(transparent) = cube.transparent
			{
				relays = vec![relay(below(false, transparent, deck - 1))];
			}
			if deck == 0 && row.mirror {
				relays.extend((1..=depth).map(|to| Relay {
					blend: Some(BLEND_OVERLAY),
					..relay(below(false, row.plane, to))
				}));
			}
			let name = format!("{} #{deck}", row.name);
			let target = match row.target {
				Some(target) => Some(retarget(target, deck)),
				None if !relays.is_empty() => {
					Some(format!("*{name}: AUTOGENERATED RENDER TGT #{deck}"))
				}
				None => None,
			};
			let cutoff_pair = (cube.lighting_plates.contains(&row.plane) && cutoff > 0.0)
				.then(|| light_cutoff(cutoff))
				.into_iter()
				.flatten();
			let filters: Arc<[Filter]> = row
				.filters
				.iter()
				.cloned()
				.chain(cutoff_pair)
				.map(|mut filter| {
					if !filter.render_source.is_empty() {
						let source = String::from_utf8_lossy(&filter.render_source);
						filter.render_source = retarget(&source, deck).into_bytes();
					}
					filter
				})
				.collect();
			let scale = MULTIZ_SCALE.powi(deck);
			let color = if row.whitifier && parallax {
				Some(PARALLAX_WHITE)
			} else {
				row.color
			};
			let target: Option<Arc<str>> = target.map(Arc::from);
			add(world, Look {
				// (a screen object's default, as recorded masters carry it)
				layer: 3.0,
				cm: color,
				rgba: (u32::from(row.alpha) << 24) | (WHITE & 0x00FF_FFFF),
				filters,
				// (generate_render_relays: the blend moves to the relays,
				// except multiply)
				blend_mode: if row.blend == BLEND_MULTIPLY {
					BLEND_MULTIPLY
				} else {
					BLEND_DEFAULT
				},
				render_target: target.clone(),
				transform: (deck > 0 && !row.flat).then_some([scale, 0.0, 0.0, 0.0, scale, 0.0]),
				// (mouse_opacity is kept less one, so transparent's 0 is 3 in its two bits)
				flags: (u64::from(AF_PLANE_MASTER) << 21)
					| if row.mouse_transparent { 3 << 12 } else { 0 },
				..screen_look(&name, plane, AF_PLANE_MASTER, "CENTER")
			});
			for relay in relays {
				let aflags = AF_PASS_MOUSE | AF_NO_CLIENT_COLOR | AF_KEEP_TOGETHER;
				let name = target.as_deref().unwrap_or_default();
				add(world, Look {
					cm: relay.color,
					// (a lower plane's relays under a higher one's on the same
					// plate)
					layer: relay.layer.unwrap_or((cube.relay_layer)(plane)),
					blend_mode: relay.blend.or(row.blend_override).unwrap_or(row.blend),
					render_source: target.clone(),
					..screen_look(name, relay.plane, aflags, "1,1")
				});
			}
		}
	}

	// (scaled past the whole map from wherever the camera's centre is)
	let scale = 2.0 * world.map.0.max(world.map.1) as f32 + 2.0;
	for backdrop in &cube.backdrops {
		let Some((icon, state)) = world.appearances.values().find_map(|look| {
			(look.plane == backdrop.plane && backdrop.states.contains(&&*look.icon_state))
				.then(|| Some((look.icon?, look.icon_state.clone())))
				.flatten()
		}) else {
			continue;
		};
		add(world, Look {
			icon: Some(icon),
			icon_state: state,
			layer: backdrop.layer,
			rgba: backdrop.rgba,
			blend_mode: backdrop.blend,
			transform: Some([scale, 0.0, 0.0, 0.0, scale, 0.0]),
			..screen_look("", backdrop.plane, 0, "CENTER")
		});
	}
}

/// What both games' plates have in common: `__DEFINES/lighting.dm`.
const EM_BLOCK_COLOR: [f32; 20] = [
	0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
	0.0,
];
const EM_MASK_MATRIX: [f32; 20] = [
	0.0,
	0.0,
	0.0,
	1.0 / 3.0,
	0.0,
	0.0,
	0.0,
	1.0 / 3.0,
	0.0,
	0.0,
	0.0,
	1.0 / 3.0,
	0.0,
	0.0,
	0.0,
	0.0,
	1.0,
	1.0,
	1.0,
	0.0,
];
const SPECULAR_EMISSIVE_CUTOFF: f32 = 0.3;
const SPECULAR_EMISSIVE_OVERLAY_CONTRAST: f32 = 1.4;
const OVERLAY_LIGHTING_WEIGHT: f32 = 0.4;
const DEFAULT_EMISSIVE_BLOOM_SIZE: f32 = 2.0;
const TRANSPARENT_PLATE_COLOR: [f32; 20] = [
	0.9, 0.0, 0.0, 0.0, 0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 0.9, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
	0.0,
];
/// The light mask: full white where there is anything.
const LIGHT_MASK_COLOR: [f32; 20] = [
	255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0, 255.0,
	255.0, 255.0, 255.0, 0.0, 0.0, 0.0, 0.0,
];
/// handle_sight's relay forces alpha to 1, so an empty pixel multiplies the
/// game plate black.
const ALPHA_TO_ONE: [f32; 20] = [
	1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
	1.0,
];
/// "#04080FAA", ambient occlusion's shadow.
const AO_SHADOW: u32 = 0xAA0F_0804;
/// "#04080F20", runechat's outline.
const RUNECHAT_OUTLINE: u32 = 0x200F_0804;

fn em_block_relay(plane: i32, layer: f32) -> Relay {
	Relay {
		layer: Some(layer),
		color: Some(EM_BLOCK_COLOR),
		..relay(plane)
	}
}

/// Planes every tgstation-family game since tg's emissive bloom and specular
/// rework numbers the same way (`__DEFINES/layers.dm`).
mod planes {
	pub const LOWEST_EVER_PLANE: i32 = -50;
	pub const PLANE_RANGE: i32 = 107;
	pub const PLANE_SPACE_PARALLAX: i32 = -20;
	pub const RENDER_PLANE_TRANSPARENT: i32 = -11;
	pub const RENDER_PLANE_GAME_WORLD: i32 = -1;
	pub const RENDER_PLANE_TURF_LIGHTING: i32 = 12;
	pub const RENDER_PLANE_EMISSIVE: i32 = 14;
	pub const RENDER_PLANE_EMISSIVE_BLOOM_MASK: i32 = 15;
	pub const RENDER_PLANE_EMISSIVE_BLOOM: i32 = 16;
	pub const RENDER_PLANE_SPECULAR_MASK: i32 = 17;
	pub const RENDER_PLANE_UNLIT_GAME: i32 = 20;
	pub const RENDER_PLANE_O_LIGHTING: i32 = 21;
	pub const RENDER_PLANE_LIGHTING: i32 = 22;
	pub const RENDER_PLANE_LIGHT_MASK: i32 = 23;
	pub const RENDER_PLANE_SPECULAR: i32 = 24;
	pub const RENDER_PLANE_GAME: i32 = 50;
	pub const RENDER_PLANE_NON_GAME: i32 = 55;
	pub const RENDER_PLANE_MASTER: i32 = 57;
	// every render target gets its deck's offset on the end
	// (OFFSET_RENDER_TARGET)
	pub const EMISSIVE_RENDER_TARGET: &str = "*RENDER_PLANE_EMISSIVE #0";
	pub const EMISSIVE_BLOOM_MASK_RENDER_TARGET: &str = "*RENDER_PLANE_EMISSIVE_BLOOM_MASK #0";
	pub const SPECULAR_MASK_RENDER_TARGET: &str = "*RENDER_PLANE_SPECULAR_MASK #0";
	pub const LIGHT_MASK_RENDER_TARGET: &str = "*RENDER_PLANE_LIGHT_MASK #0";
}

/// The rows tgstation (at 2fcccb1e599) and Monkestation (at 2147412a4a3) share,
/// from the click catcher up to the light mask.
/// Left out because they start hidden or show only for some players: field of
/// vision blocker and plates, displacement, seethrough, default, weather and
/// its mask, plates and glow, pipecrawl, camera static and escape menu.
/// Picks for what a recording does not hold: no field of vision, ambient
/// occlusion on, emissive bloom 2.
fn shared_rows() -> Vec<Row> {
	use planes::{
		EMISSIVE_BLOOM_MASK_RENDER_TARGET, EMISSIVE_RENDER_TARGET, LIGHT_MASK_RENDER_TARGET,
		PLANE_SPACE_PARALLAX, RENDER_PLANE_EMISSIVE, RENDER_PLANE_EMISSIVE_BLOOM,
		RENDER_PLANE_EMISSIVE_BLOOM_MASK, RENDER_PLANE_GAME, RENDER_PLANE_GAME_WORLD,
		RENDER_PLANE_LIGHT_MASK, RENDER_PLANE_LIGHTING, RENDER_PLANE_NON_GAME,
		RENDER_PLANE_O_LIGHTING, RENDER_PLANE_SPECULAR, RENDER_PLANE_SPECULAR_MASK,
		RENDER_PLANE_TRANSPARENT, RENDER_PLANE_TURF_LIGHTING, RENDER_PLANE_UNLIT_GAME,
		SPECULAR_MASK_RENDER_TARGET,
	};
	let c = SPECULAR_EMISSIVE_CUTOFF;
	let k = SPECULAR_EMISSIVE_OVERLAY_CONTRAST;
	vec![
		Row {
			flat: true,
			..row("Click Catcher", -40)
		},
		Row {
			relays: Some(&[RENDER_PLANE_UNLIT_GAME, RENDER_PLANE_LIGHT_MASK]),
			extra: vec![Relay {
				layer: Some(3.0),
				..relay(RENDER_PLANE_EMISSIVE)
			}],
			whitifier: true,
			..row("Parallax whitifier", -21)
		},
		Row {
			blend: BLEND_MULTIPLY,
			flat: true,
			mirror: true,
			..row("Parallax", PLANE_SPACE_PARALLAX)
		},
		// (holds the picture of the deck below)
		Row {
			color: Some(TRANSPARENT_PLATE_COLOR),
			flat: true,
			..row("Transparent plate", RENDER_PLANE_TRANSPARENT)
		},
		Row {
			relays: Some(&[RENDER_PLANE_LIGHT_MASK]),
			..row("Transparent Floor", -10)
		},
		Row {
			relays: Some(&[RENDER_PLANE_UNLIT_GAME, RENDER_PLANE_LIGHT_MASK]),
			extra: vec![em_block_relay(RENDER_PLANE_EMISSIVE, 2.0)],
			..row("Floor", -6)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME_WORLD, RENDER_PLANE_LIGHT_MASK]),
			extra: vec![em_block_relay(RENDER_PLANE_EMISSIVE, 4.0)],
			..row("Wall", -5)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME_WORLD]),
			..row("Game", -4)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME_WORLD]),
			..row("Upper Game", -3)
		},
		// (ambient occlusion)
		Row {
			flat: true,
			filters: vec![drop_shadow(0.0, -2.0, 4.0, AO_SHADOW)],
			..row("Game world plate", RENDER_PLANE_GAME_WORLD)
		},
		row("Area", 3),
		row("Massive object", 4),
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("Ghost", 5)
		},
		row("Point", 6),
		Row {
			relays: Some(&[RENDER_PLANE_TURF_LIGHTING]),
			blend_override: Some(BLEND_ADD),
			..row("Turf Lighting", 10)
		},
		Row {
			relays: Some(&[RENDER_PLANE_O_LIGHTING]),
			blend: BLEND_ADD,
			..row("Overlight light visual", 11)
		},
		// (flashlights get the cutoff here but not overlay light's contrast, so
		// they reflect better)
		Row {
			relays: Some(&[RENDER_PLANE_LIGHTING]),
			blend: BLEND_ADD,
			flat: true,
			extra: vec![Relay {
				color: Some([
					1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
					-c, -c, -c, 0.0,
				]),
				..relay(RENDER_PLANE_SPECULAR)
			}],
			..row(
				"Turf lighting post-processing plate",
				RENDER_PLANE_TURF_LIGHTING,
			)
		},
		// one relay per channel: red and green glow, red also blooms, blue is
		// shine
		Row {
			relays: Some(&[]),
			extra: vec![
				Relay {
					color: Some([
						1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
						1.0, 0.0, 0.0, 0.0, 0.0,
					]),
					..relay(RENDER_PLANE_EMISSIVE)
				},
				Relay {
					color: Some([
						255.0, 255.0, 255.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
						0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
					]),
					..relay(RENDER_PLANE_EMISSIVE_BLOOM)
				},
				Relay {
					color: Some([
						1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
						0.0, 0.0, 0.0, 0.0, 0.0,
					]),
					..relay(RENDER_PLANE_EMISSIVE_BLOOM_MASK)
				},
				Relay {
					color: Some([
						0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0,
						0.0, 1.0, 1.0, 1.0, 0.0,
					]),
					..relay(RENDER_PLANE_SPECULAR_MASK)
				},
			],
			..row("Emissive", 13)
		},
		Row {
			target: Some(EMISSIVE_RENDER_TARGET),
			relays: Some(&[]),
			flat: true,
			filters: vec![color_filter(EM_MASK_MATRIX)],
			..row("Emissive Plate", RENDER_PLANE_EMISSIVE)
		},
		Row {
			target: Some(EMISSIVE_BLOOM_MASK_RENDER_TARGET),
			relays: Some(&[]),
			flat: true,
			..row(
				"Emissive bloom mask plate",
				RENDER_PLANE_EMISSIVE_BLOOM_MASK,
			)
		},
		Row {
			relays: Some(&[RENDER_PLANE_O_LIGHTING]),
			blend: BLEND_ADD,
			flat: true,
			filters: vec![
				alpha_mask(EMISSIVE_BLOOM_MASK_RENDER_TARGET, 0),
				// threshold black, offset ceil(size / 2)
				bloom(
					0xFF00_0000,
					DEFAULT_EMISSIVE_BLOOM_SIZE,
					(DEFAULT_EMISSIVE_BLOOM_SIZE / 2.0).ceil(),
				),
			],
			..row("Emissive bloom plate", RENDER_PLANE_EMISSIVE_BLOOM)
		},
		Row {
			target: Some(SPECULAR_MASK_RENDER_TARGET),
			relays: Some(&[]),
			flat: true,
			..row("Specular mask plate", RENDER_PLANE_SPECULAR_MASK)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME]),
			flat: true,
			extra: vec![Relay {
				blend: Some(BLEND_MULTIPLY),
				..relay(RENDER_PLANE_EMISSIVE_BLOOM)
			}],
			..row("Unlit Game rendering plate", RENDER_PLANE_UNLIT_GAME)
		},
		Row {
			relays: Some(&[RENDER_PLANE_LIGHTING]),
			blend: BLEND_ADD,
			flat: true,
			extra: vec![
				// dims turf light where overlay light is
				Relay {
					blend: Some(BLEND_MULTIPLY),
					color: Some([
						-1.0,
						-1.0,
						-1.0,
						0.0,
						-1.0,
						-1.0,
						-1.0,
						0.0,
						-1.0,
						-1.0,
						-1.0,
						0.0,
						0.0,
						0.0,
						0.0,
						OVERLAY_LIGHTING_WEIGHT,
						1.0,
						1.0,
						1.0,
						0.0,
					]),
					..relay(RENDER_PLANE_TURF_LIGHTING)
				},
				Relay {
					color: Some([
						k, 0.0, 0.0, 0.0, 0.0, k, 0.0, 0.0, 0.0, 0.0, k, 0.0, 0.0, 0.0, 0.0, 1.0,
						-c, -c, -c, 0.0,
					]),
					..relay(RENDER_PLANE_SPECULAR)
				},
			],
			..row("Overlight plate", RENDER_PLANE_O_LIGHTING)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME]),
			blend_override: Some(BLEND_MULTIPLY),
			flat: true,
			filters: vec![alpha_mask(EMISSIVE_RENDER_TARGET, MASK_INVERSE)],
			..row("Lighting plate", RENDER_PLANE_LIGHTING)
		},
		Row {
			target: Some(LIGHT_MASK_RENDER_TARGET),
			relays: Some(&[]),
			blend: BLEND_MULTIPLY,
			flat: true,
			color: Some(LIGHT_MASK_COLOR),
			extra: vec![Relay {
				color: Some(ALPHA_TO_ONE),
				..relay(RENDER_PLANE_GAME)
			}],
			..row("Light Mask", RENDER_PLANE_LIGHT_MASK)
		},
		Row {
			relays: Some(&[RENDER_PLANE_GAME]),
			blend: BLEND_ADD,
			flat: true,
			filters: vec![alpha_mask(SPECULAR_MASK_RENDER_TARGET, 0)],
			..row("Specular plate", RENDER_PLANE_SPECULAR)
		},
	]
}

/// The rows from High Game up, which both games number the same.
fn top_rows() -> Vec<Row> {
	use planes::{RENDER_PLANE_GAME, RENDER_PLANE_MASTER, RENDER_PLANE_NON_GAME};
	vec![
		Row {
			relays: Some(&[RENDER_PLANE_GAME]),
			..row("High Game", 32)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			fixed: true,
			..row("Fullscreen", 33)
		},
		// (ambient occlusion)
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			filters: vec![outline(2.0, RUNECHAT_OUTLINE, OUTLINE_SQUARE)],
			..row("Runechat", 34)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("Balloon chat", 35)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			fixed: true,
			..row("HUD", 40)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			fixed: true,
			..row("Above HUD", 41)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			fixed: true,
			..row("Splashscreen", 42)
		},
		Row {
			relays: Some(&[RENDER_PLANE_MASTER]),
			flat: true,
			..row("Game rendering plate", RENDER_PLANE_GAME)
		},
		Row {
			relays: Some(&[RENDER_PLANE_MASTER]),
			flat: true,
			..row("Non-Game rendering plate", RENDER_PLANE_NON_GAME)
		},
		Row {
			relays: Some(&[]),
			flat: true,
			..row("Master rendering plate", RENDER_PLANE_MASTER)
		},
	]
}

fn family_cube(rows: Vec<Row>) -> Cube {
	use planes::{
		LOWEST_EVER_PLANE, PLANE_RANGE, PLANE_SPACE_PARALLAX, RENDER_PLANE_LIGHTING,
		RENDER_PLANE_MASTER, RENDER_PLANE_TRANSPARENT, RENDER_PLANE_UNLIT_GAME,
	};
	Cube {
		lowest: LOWEST_EVER_PLANE,
		range: PLANE_RANGE,
		default_relays: &[RENDER_PLANE_UNLIT_GAME],
		master: RENDER_PLANE_MASTER,
		transparent: Some(RENDER_PLANE_TRANSPARENT),
		lighting_plates: &[RENDER_PLANE_LIGHTING],
		parallax: Some(PLANE_SPACE_PARALLAX),
		relay_layer: |plane| (plane + (LOWEST_EVER_PLANE * 30).abs()) as f32,
		rows,
		backdrops: Vec::new(),
	}
}

/// tgstation at 2fcccb1e599; OculisStation's matches, and crimson-grid records
/// under this name too.
fn tgstation() -> Cube {
	use planes::RENDER_PLANE_GAME;
	let mut rows = shared_rows();
	rows.push(Row {
		relays: Some(&[RENDER_PLANE_GAME]),
		..row("Above lighting", 25)
	});
	rows.extend(top_rows());
	family_cube(rows)
}

/// Monkestation at 2147412a4a3: tgstation's stack plus a lighting bloom plane,
/// at light_bloom's default of 100, and an emissive plate that relays onto the
/// one a deck up.
fn monkestation() -> Cube {
	use planes::{RENDER_PLANE_EMISSIVE, RENDER_PLANE_GAME};
	let mut rows = shared_rows();
	let plate = rows
		.iter_mut()
		.find(|row| row.plane == RENDER_PLANE_EMISSIVE)
		.expect("the shared rows hold the emissive plate");
	plate.extra.push(Relay {
		layer: Some(1.0),
		up: true,
		..relay(RENDER_PLANE_EMISSIVE)
	});
	rows.push(Row {
		relays: Some(&[RENDER_PLANE_GAME]),
		alpha: 165,
		blend_override: Some(BLEND_ADD),
		..row("Lighting bloom", 25)
	});
	rows.push(Row {
		relays: Some(&[RENDER_PLANE_GAME]),
		..row("Above lighting", 26)
	});
	rows.extend(top_rows());
	family_cube(rows)
}

/// CM-SS13's planes (`__DEFINES/layers.dm`). CM draws open space on planes of
/// its own above LOWEST_EVER_PLANE, so it has only the one deck.
mod cm_planes {
	pub const LOWEST_EVER_PLANE: i32 = -200;
	pub const OPEN_SPACE_PLANE_START: i32 = -9;
	pub const OPEN_SPACE_PLANE_END: i32 = -20;
	pub const OPENSPACE_BACKDROP_PLANE: i32 = -8;
	pub const FLOOR_PLANE: i32 = -7;
	pub const GAME_PLANE: i32 = -5;
	pub const ABOVE_GAME_PLANE: i32 = -4;
	pub const SEETHROUGH_PLANE: i32 = -3;
	pub const ROOF_PLANE: i32 = -2;
	pub const BLACKNESS_PLANE: i32 = 0;
	pub const ABOVE_BLACKNESS_PLANE: i32 = 1;
	pub const ABOVE_BLACKNESS_BACKDROP_PLANE: i32 = 2;
	pub const DISPLACEMENT_PLATE_RENDER_LAYER: i32 = 10;
	pub const GHOST_PLANE: i32 = 80;
	pub const EMISSIVE_PLANE: i32 = 90;
	pub const LIGHTING_PLANE: i32 = 100;
	pub const EXTERIOR_LIGHTING_PLANE: i32 = 101;
	pub const DROPSHIP_ROOF_PLANE: i32 = 102;
	pub const NVG_PLANE: i32 = 110;
	pub const O_LIGHTING_VISUAL_PLANE: i32 = 120;
	pub const ABOVE_LIGHTING_PLANE: i32 = 150;
	pub const RUNECHAT_PLANE: i32 = 501;
	pub const FULLSCREEN_PLANE: i32 = 900;
	pub const RENDER_PLANE_GAME: i32 = 990;
	pub const RENDER_PLANE_NON_GAME: i32 = 995;
	pub const RENDER_PLANE_MASTER: i32 = 999;
	pub const HUD_PLANE: i32 = 1000;
	pub const ABOVE_HUD_PLANE: i32 = 1100;
	pub const TACMAP_PLANE: i32 = 1149;
	pub const CINEMATIC_PLANE: i32 = 1200;
	pub const ESCAPE_MENU_PLANE: i32 = 1300;
	pub const EMISSIVE_RENDER_TARGET: &str = "*EMISSIVE_PLANE";
	pub const O_LIGHTING_VISUAL_RENDER_TARGET: &str = "O_LIGHT_VISUAL_PLANE";
	pub const DISPLACEMENT_PLATE_RENDER_TARGET: &str = "*DISPLACEMENT_PLATE_RENDER_TARGET";
	pub const BACKGROUND_LAYER: f32 = 20000.0;
	pub const LIGHTING_BACKPLANE_LAYER: f32 = 14.5;
	pub const LIGHTING_PRIMARY_DIMMER_LAYER: f32 = 15.1;
}

/// CM-SS13 at b06ea74a5f3: every plane master `/datum/hud/New` builds, with
/// ambient occlusion on (the default preference), no sun on the lighting
/// backdrop (pre-round, indoors or off the ground level), and the dropship
/// roof shown.
///
/// Every turf CM lights carries a `lighting_object.dmi` underlay on the
/// lighting plane: "transparent" is opaque white, "dark" opaque black. The two
/// fullscreen backdrops `lighting/backdrop()` adds sit with them: one black at
/// alpha 60 under everything (BACKGROUND_LAYER), where no turf covers it, and
/// one added in black above the turfs, which makes the whole plate opaque so
/// that an uncovered pixel multiplies the game black.
fn cmss13() -> Cube {
	use cm_planes::*;
	let lighting_filters = || {
		vec![
			alpha_mask(EMISSIVE_RENDER_TARGET, MASK_INVERSE),
			alpha_mask(O_LIGHTING_VISUAL_RENDER_TARGET, MASK_INVERSE),
		]
	};
	let backdrop_shadow = |size| drop_shadow(1.0, -1.0, size, AO_SHADOW);
	let mut rows = vec![
		Row {
			blend: BLEND_MULTIPLY,
			filters: vec![
				backdrop_shadow(-10.0),
				backdrop_shadow(-15.0),
				backdrop_shadow(-20.0),
			],
			..row("open space plane master", OPENSPACE_BACKDROP_PLANE)
		},
		row("floor plane master", FLOOR_PLANE),
		Row {
			filters: vec![drop_shadow(0.0, -2.0, 4.0, AO_SHADOW)],
			..row("game world plane master", GAME_PLANE)
		},
		row("above game world plane master", ABOVE_GAME_PLANE),
		Row {
			mouse_transparent: true,
			..row("see-through plane", SEETHROUGH_PLANE)
		},
		row("roof plane master", ROOF_PLANE),
		Row {
			blend: BLEND_MULTIPLY,
			mouse_transparent: true,
			..row("darkness plane master", BLACKNESS_PLANE)
		},
		Row {
			filters: vec![angular_blur(0.0, 0.0, 0.3)],
			..row("above blackness plane master", ABOVE_BLACKNESS_PLANE)
		},
		Row {
			blend: BLEND_MULTIPLY,
			alpha: 125,
			filters: vec![drop_shadow(1.0, -1.0, -20.0, AO_SHADOW)],
			..row(
				"above blackness backdrop plane master",
				ABOVE_BLACKNESS_BACKDROP_PLANE,
			)
		},
		Row {
			target: Some(DISPLACEMENT_PLATE_RENDER_TARGET),
			relays: Some(&[]),
			mouse_transparent: true,
			..row("displacement plane", DISPLACEMENT_PLATE_RENDER_LAYER)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("ghost plane master", GHOST_PLANE)
		},
		Row {
			target: Some(EMISSIVE_RENDER_TARGET),
			relays: Some(&[]),
			filters: vec![color_filter(EM_MASK_MATRIX)],
			mouse_transparent: true,
			..row("emissive plane master", EMISSIVE_PLANE)
		},
		Row {
			blend_override: Some(BLEND_MULTIPLY),
			filters: lighting_filters(),
			mouse_transparent: true,
			..row("lighting plane master", LIGHTING_PLANE)
		},
		Row {
			blend_override: Some(BLEND_MULTIPLY),
			filters: lighting_filters(),
			mouse_transparent: true,
			..row("exterior lighting plane master", EXTERIOR_LIGHTING_PLANE)
		},
		row("dropship roof plane master", DROPSHIP_ROOF_PLANE),
		Row {
			blend_override: Some(BLEND_MULTIPLY),
			..row("NVG plane", NVG_PLANE)
		},
		Row {
			target: Some(O_LIGHTING_VISUAL_RENDER_TARGET),
			blend: BLEND_MULTIPLY,
			blend_override: Some(BLEND_MULTIPLY),
			mouse_transparent: true,
			..row(
				"overlight light visual plane master",
				O_LIGHTING_VISUAL_PLANE,
			)
		},
		row("above lighting plane master", ABOVE_LIGHTING_PLANE),
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			filters: vec![drop_shadow(0.0, -2.0, 4.0, AO_SHADOW)],
			..row("runechat plane master", RUNECHAT_PLANE)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			mouse_transparent: true,
			..row("fullscreen alert plane", FULLSCREEN_PLANE)
		},
		Row {
			relays: Some(&[RENDER_PLANE_MASTER]),
			filters: vec![displace(DISPLACEMENT_PLATE_RENDER_TARGET, 10.0)],
			..row("game rendering plate", RENDER_PLANE_GAME)
		},
		Row {
			relays: Some(&[RENDER_PLANE_MASTER]),
			..row("non-game rendering plate", RENDER_PLANE_NON_GAME)
		},
		Row {
			relays: Some(&[]),
			..row("master rendering plate", RENDER_PLANE_MASTER)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("HUD plane", HUD_PLANE)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("above HUD plane", ABOVE_HUD_PLANE)
		},
		Row {
			relays: Some(&[]),
			..row("minimap plane", TACMAP_PLANE)
		},
		Row {
			relays: Some(&[RENDER_PLANE_NON_GAME]),
			..row("cinematic plane", CINEMATIC_PLANE)
		},
		Row {
			relays: Some(&[]),
			..row("Escape Menu", ESCAPE_MENU_PLANE)
		},
	];
	// (the names must differ: each makes its own render target)
	rows.extend(
		(0..=OPEN_SPACE_PLANE_START - OPEN_SPACE_PLANE_END).map(|offset| Row {
			filters: vec![blur(0.5 + 0.25 * (offset + 1) as f32)],
			..row(
				Box::leak(format!("open space plane {offset}").into_boxed_str()),
				OPEN_SPACE_PLANE_START - offset,
			)
		}),
	);
	let lit = &["transparent", "dark"];
	Cube {
		lowest: LOWEST_EVER_PLANE,
		range: 10_000,
		default_relays: &[RENDER_PLANE_GAME],
		master: RENDER_PLANE_MASTER,
		transparent: None,
		lighting_plates: &[LIGHTING_PLANE, EXTERIOR_LIGHTING_PLANE],
		parallax: None,
		relay_layer: |plane| (plane + LOWEST_EVER_PLANE.abs()) as f32 * 0.5,
		rows,
		backdrops: vec![
			Backdrop {
				plane: LIGHTING_PLANE,
				layer: BACKGROUND_LAYER + LIGHTING_PRIMARY_DIMMER_LAYER,
				rgba: 0x3C00_0000,
				blend: BLEND_OVERLAY,
				states: lit,
			},
			Backdrop {
				plane: LIGHTING_PLANE,
				layer: LIGHTING_BACKPLANE_LAYER,
				rgba: 0xFF00_0000,
				blend: BLEND_ADD,
				states: lit,
			},
		],
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn lighting_plate_names() {
		assert!(is_lighting_plate("Lighting plate"));
		assert!(is_lighting_plate("Lighting plate #0"));
		assert!(is_lighting_plate("Lighting plate #2"));
		assert!(!is_lighting_plate("Turf Lighting"));
		assert!(!is_lighting_plate("Lighting bloom #0"));
		assert!(!is_lighting_plate("Light Mask #0"));
		assert!(!is_lighting_plate("Above lighting #0"));
		assert!(!is_lighting_plate(""));
		assert!(is_lighting_plate("lighting plane master"));
		assert!(is_lighting_plate("lighting plane master #0"));
		assert!(is_lighting_plate("exterior lighting plane master #0"));
		assert!(!is_lighting_plate("lighting plane masters"));
		assert!(!is_lighting_plate("overlight light visual plane master #0"));
	}

	#[test]
	fn every_render_source_names_a_target() {
		for name in ["tgstation", "monkestation", "cmss13"] {
			let cube = cube(name).expect("built in");
			let targets: Vec<&str> = cube.rows.iter().filter_map(|row| row.target).collect();
			for row in &cube.rows {
				for filter in &row.filters {
					if filter.render_source.is_empty() {
						continue;
					}
					let source = std::str::from_utf8(&filter.render_source).expect("utf-8");
					assert!(
						targets.contains(&source),
						"{name}: {} reads {source}, which no row renders to",
						row.name
					);
				}
			}
		}
	}

	#[test]
	fn cmss13_relays_layer_like_relay_render_to_plane() {
		let cube = cube("cmss13").expect("built in");
		assert_eq!((cube.relay_layer)(-7), 96.5);
		assert_eq!((cube.relay_layer)(100), 150.0);
		assert_eq!(
			cube.rows
				.iter()
				.filter(|row| row.plane <= cm_planes::OPEN_SPACE_PLANE_START)
				.count(),
			12
		);
	}

	#[test]
	fn light_cutoff_builds_subtract_then_add_pair() {
		let pair = light_cutoff(NIGHT_VISION_CUTOFF);
		assert_eq!(pair[0].kind, FILTER_COLOR);
		assert_eq!(pair[1].kind, FILTER_COLOR);
		let sub = pair[0].color_matrix.expect("subtract matrix");
		let add = pair[1].color_matrix.expect("add matrix");
		assert_eq!([sub[0], sub[5], sub[10], sub[15]], [1.0, 1.0, 1.0, 1.0]);
		assert_eq!([add[0], add[5], add[10], add[15]], [1.0, 1.0, 1.0, 1.0]);
		assert_eq!(&sub[16..20], &[-0.4, -0.4, -0.4, 0.0]);
		assert_eq!(&add[16..20], &[0.4, 0.4, 0.4, 0.0]);
	}
}
