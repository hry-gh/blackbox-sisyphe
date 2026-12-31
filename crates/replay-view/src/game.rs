//! What a viewer needs from a game that no recording holds: the map control's
//! stylesheet, which maptext takes its fonts, sizes and outlines from, and the
//! plane runechat sits on. Looked up by the codebase the recorder was told.

use crate::runechat::Plane;

pub struct Game {
	/// The map control's `style` from the game's `interface/skin.dmf`.
	pub map_style: &'static str,
	pub runechat: Plane,
}

// tgstation's skin.dmf at 2fcccb1e599 and Monkestation's carry the same style
const TG_MAP_STYLE: &str = "img.icon { width: auto; height: auto } .center { text-align: center; } .maptext { \
	 font-family: 'Grand9K Pixel'; font-size: 6pt; -dm-text-outline: 1px black; color: white; \
	 line-height: 1.0; } .command_headset { font-weight: bold; } .context { font-family: \
	 'Pixellari'; font-size: 12pt; -dm-text-outline: 1px black; }  .subcontext { font-family: \
	 'TinyUnicode'; font-size: 12pt; line-height: 0.75; } .small { font-family: 'Spess Font'; \
	 font-size: 6pt; line-height: 1.4; } .big { font-family: 'Pixellari'; font-size: 12pt; } \
	 .reallybig { font-size: 12pt; } .extremelybig { font-size: 12pt; } .greentext { color: \
	 #00FF00; font-size: 6pt; } .redtext { color: #FF0000; font-size: 6pt; } .clown { color: \
	 #FF69BF; font-weight: bold; } .his_grace { color: #15D512; } .hypnophrase { color: #0d0d0d; \
	 font-weight: bold; } .yell { font-weight: bold; } .italics { font-family: 'Spess Font'; \
	 font-size: 6pt; line-height: 1.4; }";

// CM-SS13's MAP_STYLESHEET (__DEFINES/__game.dm at b06ea74a5f3), which client/New sets on the map
const CM_MAP_STYLE: &str = "img.icon { width: auto; height: auto } .center { text-align: center; }  .maptext { \
	 font-family: 'Small Fonts'; font-size: 7px; -dm-text-outline: 1px black; color: white; \
	 line-height: 1.1; } .center { text-align: center; } .langchat { font-family: 'Small Fonts'; \
	 font-size: 7px; -dm-text-outline: 1px black; } .langchat_small { font-size: 6px; } \
	 .langchat_yell { font-weight: bold; font-size: 10px; } .langchat_smaller_bolded { \
	 font-weight: bold; font-size: 7px; } .langchat_bolded { font-weight: bold; font-size: 8px; } \
	 .langchat_announce { font-weight: bold; font-size: 12px; } .langchat_bolditalicbig \
	 {font-weight: bold; font-size: 24px; font-style: italic; } .langchat_italic {font-style: \
	 italic; }";

/// None for a game nobody wrote down: its maptext draws in the default font.
pub fn game(codebase: &str) -> Option<Game> {
	match codebase {
		// RUNECHAT_PLANE and PLANE_RANGE from each game's __DEFINES
		"tgstation" => Some(Game {
			map_style: TG_MAP_STYLE,
			runechat: Plane {
				plane: 34,
				range: 107,
			},
		}),
		"monkestation" => Some(Game {
			map_style: TG_MAP_STYLE,
			runechat: Plane {
				plane: 34,
				range: 107,
			},
		}),
		"cmss13" => Some(Game {
			map_style: CM_MAP_STYLE,
			runechat: Plane {
				plane: 501,
				range: 10_000,
			},
		}),
		_ => None,
	}
}
