//! The viewer's look: Inter for text, Phosphor's bold icons mixed into it, and
//! a dark palette around the chat panel's background with tgui's button blue as
//! the one accent.

use eframe::egui::{
	self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, FontTweak, Margin,
	Shadow, Stroke, TextStyle, Vec2, style::HandleShape,
};
use std::sync::Arc;

pub mod icon {
	pub const BROADCAST: &str = "\u{E0F2}";
	pub const CARET_LEFT: &str = "\u{E138}";
	pub const CARET_RIGHT: &str = "\u{E13A}";
	pub const CHART_BAR: &str = "\u{E150}";
	#[cfg(target_arch = "wasm32")]
	pub const CHECK: &str = "\u{E182}";
	#[cfg(any(windows, target_os = "linux", target_arch = "wasm32"))]
	pub const CHAT_TEXT: &str = "\u{E17A}";
	pub const CLOCK: &str = "\u{E19A}";
	pub const CORNERS_OUT: &str = "\u{E1D0}";
	pub const DOWNLOAD_SIMPLE: &str = "\u{E20C}";
	pub const EYE: &str = "\u{E220}";
	pub const FILM_STRIP: &str = "\u{E792}";
	pub const FOLDER_OPEN: &str = "\u{E256}";
	pub const GRID_NINE: &str = "\u{EC8C}";
	pub const KEY: &str = "\u{E2D6}";
	#[cfg(target_arch = "wasm32")]
	pub const LINK: &str = "\u{E2E2}";
	pub const LOCK_SIMPLE: &str = "\u{E308}";
	pub const MAGNIFYING_GLASS: &str = "\u{E30C}";
	pub const MOON: &str = "\u{E330}";
	pub const PAUSE: &str = "\u{E39E}";
	pub const PLAY: &str = "\u{E3D0}";
	#[cfg(target_arch = "wasm32")]
	pub const SPEAKER_HIGH: &str = "\u{E44A}";
	#[cfg(target_arch = "wasm32")]
	pub const SPEAKER_SLASH: &str = "\u{E45A}";
	pub const STACK: &str = "\u{E466}";
	pub const USERS: &str = "\u{E4D6}";
}

pub const PANEL: Color32 = Color32::from_rgb(0x17, 0x18, 0x1a);
pub const ACCENT: Color32 = Color32::from_rgb(0x40, 0x62, 0x8a);
const ACCENT_HOVER: Color32 = Color32::from_rgb(0x4d, 0x74, 0xa2);
pub const LIVE: Color32 = Color32::from_rgb(0xc2, 0x3b, 0x3b);
pub const WARN: Color32 = Color32::from_rgb(0xd8, 0x8a, 0x3a);
pub const ERROR: Color32 = Color32::from_rgb(0xe0, 0x6c, 0x6c);
const TEXT: Color32 = Color32::from_rgb(0xd6, 0xd9, 0xde);
const TEXT_WEAK: Color32 = Color32::from_rgb(0x8d, 0x93, 0x9c);
const WINDOW: Color32 = Color32::from_rgb(0x1c, 0x1d, 0x20);
const WIDGET: Color32 = Color32::from_rgb(0x25, 0x27, 0x2b);
const WIDGET_HOVER: Color32 = Color32::from_rgb(0x2f, 0x32, 0x37);
const WIDGET_ACTIVE: Color32 = Color32::from_rgb(0x38, 0x3c, 0x42);
const LINE: Color32 = Color32::from_rgb(0x2b, 0x2d, 0x31);
const SUNKEN: Color32 = Color32::from_rgb(0x10, 0x11, 0x12);

/// A button label: an icon and a word.
pub fn labelled(icon: &str, label: &str) -> String {
	format!("{icon}  {label}")
}

/// The bars above and below the map.
pub fn bar_frame() -> egui::Frame {
	egui::Frame::new()
		.fill(PANEL)
		.inner_margin(Margin::symmetric(10, 6))
}

pub fn apply(ctx: &egui::Context) {
	ctx.set_fonts(fonts());
	ctx.set_theme(egui::Theme::Dark);
	ctx.style_mut_of(egui::Theme::Dark, style);
}

fn fonts() -> FontDefinitions {
	let mut fonts = FontDefinitions::default();
	fonts.font_data.insert(
		"inter".to_owned(),
		Arc::new(
			FontData::from_static(include_bytes!("../assets/Inter-Regular.ttf")).tweak(FontTweak {
				hinting: Some(true),
				..FontTweak::default()
			}),
		),
	);
	// a fallback sits on the text font's baseline, which leaves icons high beside
	// text
	fonts.font_data.insert(
		"phosphor".to_owned(),
		Arc::new(
			FontData::from_static(include_bytes!("../assets/Phosphor-Bold.ttf")).tweak(FontTweak {
				y_offset_factor: 0.1,
				..FontTweak::default()
			}),
		),
	);
	let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
	proportional.insert(0, "inter".to_owned());
	proportional.insert(1, "phosphor".to_owned());
	fonts
		.families
		.entry(FontFamily::Monospace)
		.or_default()
		.push("phosphor".to_owned());
	fonts
}

fn style(style: &mut egui::Style) {
	style.text_styles = [
		(TextStyle::Small, FontId::proportional(11.0)),
		(TextStyle::Body, FontId::proportional(13.0)),
		(TextStyle::Button, FontId::proportional(13.0)),
		(TextStyle::Heading, FontId::proportional(16.0)),
		(TextStyle::Monospace, FontId::monospace(12.5)),
	]
	.into();

	let spacing = &mut style.spacing;
	spacing.item_spacing = Vec2::new(6.0, 5.0);
	spacing.button_padding = Vec2::new(9.0, 4.0);
	spacing.interact_size = Vec2::new(24.0, 24.0);
	spacing.window_margin = Margin::same(12);
	spacing.menu_margin = Margin::same(6);
	spacing.slider_rail_height = 5.0;
	spacing.combo_height = 320.0;

	let visuals = &mut style.visuals;
	*visuals = egui::Visuals::dark();
	visuals.override_text_color = None;
	visuals.weak_text_color = Some(TEXT_WEAK);
	visuals.hyperlink_color = Color32::from_rgb(0x66, 0x99, 0xff);
	visuals.panel_fill = PANEL;
	visuals.window_fill = WINDOW;
	visuals.window_stroke = Stroke::new(1.0, LINE);
	visuals.window_corner_radius = CornerRadius::same(8);
	visuals.menu_corner_radius = CornerRadius::same(6);
	visuals.window_shadow = Shadow {
		offset: [0, 8],
		blur: 24,
		spread: 0,
		color: Color32::from_black_alpha(150),
	};
	visuals.popup_shadow = Shadow {
		offset: [0, 4],
		blur: 14,
		spread: 0,
		color: Color32::from_black_alpha(140),
	};
	visuals.faint_bg_color = WIDGET;
	visuals.extreme_bg_color = SUNKEN;
	visuals.code_bg_color = WIDGET;
	visuals.selection.bg_fill = ACCENT;
	visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
	visuals.slider_trailing_fill = true;
	visuals.handle_shape = HandleShape::Circle;
	visuals.window_highlight_topmost = false;

	let radius = CornerRadius::same(5);
	let widgets = &mut visuals.widgets;
	widgets.noninteractive.bg_fill = WINDOW;
	widgets.noninteractive.weak_bg_fill = WINDOW;
	widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
	widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
	widgets.noninteractive.corner_radius = radius;
	for (visual, fill, text) in [
		(&mut widgets.inactive, WIDGET, TEXT),
		(&mut widgets.hovered, WIDGET_HOVER, Color32::WHITE),
		(&mut widgets.active, WIDGET_ACTIVE, Color32::WHITE),
		(&mut widgets.open, WIDGET_HOVER, Color32::WHITE),
	] {
		visual.bg_fill = fill;
		visual.weak_bg_fill = fill;
		visual.bg_stroke = Stroke::NONE;
		visual.fg_stroke = Stroke::new(1.5, text);
		visual.corner_radius = radius;
		visual.expansion = 0.0;
	}
	widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_HOVER.gamma_multiply(0.6));
}
