//! Shared logical menu and egui painter. Native hosts own focus, activation and placement.
pub mod software_painter;
use egui::{
    Align, Align2, Context, FontData, FontDefinitions, FontFamily, FontId, Layout, RawInput, Rect,
    UiBuilder, pos2, vec2,
};
use ovenling_ui as ui;
use software_painter::{PaintError, SoftwarePainter};
use std::sync::Arc;

pub static INTER_REGULAR: &[u8] = include_bytes!("../../../assets/fonts/inter/Inter-Regular.ttf");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Copy,
    Save,
    FlipHorizontal,
    RotateClockwise,
    RotateCounterclockwise,
    CropView,
    ResetView,
    Size,
    Opacity,
    ClickThrough,
    Close,
    Back,
    SizeDown,
    SizeUp,
    ResetSize,
    OpacityDown,
    OpacityUp,
    ResetOpacity,
}
use Action::{
    Back, ClickThrough, Close, Copy as CopyImage, CropView, FlipHorizontal, Opacity, OpacityDown,
    OpacityUp, ResetOpacity, ResetSize, ResetView, RotateClockwise, RotateCounterclockwise, Save,
    Size, SizeDown, SizeUp,
};
pub const WIDTH: u32 = 300;
pub const SEPARATOR: u32 = 9;
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "The shared control height is a positive integer in logical pixels."
)]
pub const ROW: u32 = ui::CONTROL_HEIGHT as u32;
#[derive(Default, Debug, Clone, Copy, Eq, PartialEq)]
pub enum Page {
    #[default]
    Main,
    Size,
    Opacity,
}
impl Page {
    pub fn rows(self) -> &'static [Option<Action>] {
        match self {
            Self::Main => &[
                Some(CopyImage),
                Some(Save),
                None,
                Some(FlipHorizontal),
                Some(RotateClockwise),
                Some(RotateCounterclockwise),
                Some(CropView),
                Some(ResetView),
                None,
                Some(Size),
                Some(Opacity),
                None,
                Some(ClickThrough),
                Some(Close),
            ],
            Self::Size => &[
                Some(Back),
                None,
                Some(SizeDown),
                Some(SizeUp),
                Some(ResetSize),
            ],
            Self::Opacity => &[
                Some(Back),
                None,
                Some(OpacityDown),
                Some(OpacityUp),
                Some(ResetOpacity),
            ],
        }
    }
    pub fn height(self) -> u32 {
        self.rows()
            .iter()
            .map(|a| if a.is_some() { ROW } else { SEPARATOR })
            .sum()
    }
    pub fn step(self, current: Option<Action>, reverse: bool) -> Option<Action> {
        let mut actions = self.rows().iter().flatten().copied();
        if reverse {
            next(actions.rev(), current)
        } else {
            next(&mut actions, current)
        }
    }
}
fn next(mut actions: impl Iterator<Item = Action>, current: Option<Action>) -> Option<Action> {
    let first = actions.next()?;
    if let Some(c) = current {
        if c != first {
            actions.find(|&a| a == c);
        }
        Some(actions.next().unwrap_or(first))
    } else {
        Some(first)
    }
}
impl Action {
    pub const fn keeps_menu_open(self) -> bool {
        matches!(self, SizeUp | SizeDown | OpacityUp | OpacityDown)
    }

    pub const fn page(self) -> Option<Page> {
        match self {
            Size => Some(Page::Size),
            Opacity => Some(Page::Opacity),
            Back => Some(Page::Main),
            _ => None,
        }
    }
    pub const fn label(self) -> &'static str {
        match self {
            CopyImage => "Copy",
            Save => "Save as…",
            FlipHorizontal => "Flip horizontal",
            RotateClockwise => "Rotate clockwise",
            RotateCounterclockwise => "Rotate counterclockwise",
            CropView => "Crop view",
            ResetView => "Reset view",
            Size => "Size",
            Opacity => "Opacity",
            ClickThrough => "Click through",
            Close => "Close",
            Back => "Back",
            SizeDown => "Decrease size",
            SizeUp => "Increase size",
            ResetSize => "Reset size",
            OpacityDown => "Decrease opacity",
            OpacityUp => "Increase opacity",
            ResetOpacity => "Reset opacity",
        }
    }
    pub const fn shortcut(self, windows: bool) -> &'static str {
        match self {
            ResetSize => "Ctrl+0",
            ResetOpacity => "0",
            CopyImage if windows => "Ctrl+C",
            Save if windows => "Ctrl+S",
            FlipHorizontal if windows => "F",
            RotateClockwise if windows => "R",
            RotateCounterclockwise if windows => "Shift+R",
            CropView if windows => "C",
            Close if windows => "Esc",
            _ => "",
        }
    }
    const fn icon(self) -> char {
        match self {
            CopyImage => '\u{e09e}',
            Save => '\u{e14d}',
            FlipHorizontal => '\u{e35d}',
            RotateClockwise => '\u{e149}',
            RotateCounterclockwise | ResetSize | ResetOpacity => '\u{e148}',
            CropView => '\u{e0ab}',
            ResetView => '\u{e2a1}',
            Size => '\u{e2ec}',
            Opacity => '\u{e59c}',
            ClickThrough => '\u{e1d7}',
            Close => '\u{e1b2}',
            Back => '\u{e048}',
            SizeDown | OpacityDown => '\u{e11c}',
            SizeUp | OpacityUp => '\u{e13d}',
        }
    }
}

#[derive(Default)]
pub struct Painter {
    ctx: Context,
    cpu: SoftwarePainter,
    initialized: bool,
}
impl std::fmt::Debug for Painter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Painter").finish_non_exhaustive()
    }
}
impl Painter {
    fn init(&mut self) {
        let mut fonts = FontDefinitions::empty();
        for (name, family, bytes) in [
            ("Inter", FontFamily::Proportional, INTER_REGULAR),
            (
                "Lucide",
                FontFamily::Name("Lucide".into()),
                include_bytes!("../../../assets/fonts/lucide/actions.ttf").as_slice(),
            ),
        ] {
            fonts
                .font_data
                .insert(name.into(), Arc::new(FontData::from_static(bytes)));
            fonts.families.insert(family, vec![name.into()]);
        }
        fonts
            .families
            .insert(FontFamily::Monospace, vec!["Inter".into()]);
        self.ctx.set_fonts(fonts);
        self.initialized = true;
    }

    /// Paint one native Windows item or a complete Wayland popup in BGRA.
    ///
    /// # Errors
    /// Returns a paint error for invalid canvas dimensions or texture data.
    #[allow(clippy::cast_precision_loss)]
    pub fn paint(
        &mut self,
        canvas: &mut [u8],
        size: [u32; 2],
        rows: &[Option<Action>],
        selected: Option<Action>,
        dark: bool,
        windows: bool,
    ) -> Result<(), PaintError> {
        if !self.initialized {
            self.init();
        }
        let [w, h] = size.map(|v| v as f32);
        let height = rows
            .iter()
            .map(|a| if a.is_some() { ROW } else { SEPARATOR })
            .sum::<u32>() as f32;
        if size.contains(&0) || rows.is_empty() {
            return Err(PaintError::InvalidCanvas);
        }
        let scale = (w / WIDTH as f32).min(h / height);
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h) / scale);
        let mut input = RawInput {
            screen_rect: Some(bounds),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale);
        let mut output = self.ctx.run_ui(input, |root| {
            let mut style = egui::Style::default();
            ui::settings_style(&mut style, dark);
            ui::menu_style(&mut style);
            root.set_style(style);
            root.painter()
                .rect_filled(bounds, 0., ui::tone(dark, ui::BODY));
            let factor = bounds.height() / height;
            let mut y = 0.;
            for (i, &action) in rows.iter().enumerate() {
                let bottom = y + factor
                    * if action.is_some() {
                        ui::CONTROL_HEIGHT
                    } else {
                        SEPARATOR as f32
                    };
                let rect = Rect::from_min_max(pos2(4., y), pos2(bounds.right() - 4., bottom));
                y = bottom;
                let mut row = root.new_child(
                    UiBuilder::new()
                        .id_salt(i)
                        .max_rect(rect)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                row.set_clip_rect(rect);
                let Some(action) = action else {
                    row.with_layout(Layout::top_down(Align::Min), |ui| {
                        ui::menu_separator(ui);
                    });
                    continue;
                };
                let danger = action == Close;
                if selected == Some(action) {
                    row.painter().rect_filled(
                        rect.shrink2(vec2(0., 1.)),
                        ui::CONTROL_RADIUS,
                        ui::selected_fill(dark),
                    );
                }
                let color = if danger {
                    ui::error_color(dark)
                } else if selected == Some(action) {
                    ui::tone(dark, ui::ACCENT)
                } else {
                    ui::text_color(dark)
                };
                let font = FontId::new(ui::ICON_SIZE, FontFamily::Name("Lucide".into()));
                row.painter().text(
                    pos2(rect.left() + 19., rect.center().y),
                    Align2::CENTER_CENTER,
                    action.icon(),
                    font.clone(),
                    color,
                );
                if matches!(action, Size | Opacity) {
                    row.painter().text(
                        pos2(rect.right() - 18., rect.center().y),
                        Align2::CENTER_CENTER,
                        '\u{e06f}',
                        font,
                        color,
                    );
                }
                row.add_space(28.);
                row.visuals_mut().override_text_color = Some(color);
                let label = if action == Save && !windows {
                    "Save"
                } else {
                    action.label()
                };
                ui::menu_item(&mut row, label, action.shortcut(windows), danger);
            }
        });
        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        self.cpu.paint(
            canvas,
            size.map(|v| v as usize),
            output.pixels_per_point,
            &primitives,
            std::mem::take(&mut output.textures_delta),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Page, Painter, ROW, WIDTH};
    #[test]
    fn navigation_wraps_and_skips_separators() {
        for page in [Page::Main, Page::Size, Page::Opacity] {
            let actions = page.rows().iter().flatten().copied().collect::<Vec<_>>();
            for (i, &a) in actions.iter().enumerate() {
                let next = actions[(i + 1) % actions.len()];
                assert_eq!(page.step(Some(a), false), Some(next));
                assert_eq!(page.step(Some(next), true), Some(a));
            }
        }
    }
    #[test]
    fn menu_labels_icons_and_shortcuts_render_at_each_scale() {
        let mut painter = Painter::default();
        for dark in [true, false] {
            for scale in [2, 3, 4] {
                let width = WIDTH * scale / 2;
                let height = ROW * scale / 2;
                let mut pixels = vec![0; (width * height * 4) as usize];
                for page in [Page::Main, Page::Size, Page::Opacity] {
                    for &action in page.rows().iter().flatten() {
                        painter
                            .paint(
                                &mut pixels,
                                [width, height],
                                &[Some(action)],
                                None,
                                dark,
                                true,
                            )
                            .unwrap();
                        let has_ink = |left: u32, right: u32| {
                            pixels.chunks_exact(4 * width as usize).any(|row| {
                                row[(2 * scale * left) as usize..(2 * scale * right) as usize]
                                    .chunks_exact(4)
                                    .any(|p| p != &pixels[..4])
                            })
                        };
                        assert!(has_ink(10, 34), "missing icon {action:?}");
                        assert!(has_ink(39, 180), "missing label {action:?}");
                        if matches!(action, Action::Size | Action::Opacity) {
                            let visible = pixels.chunks_exact(4 * width as usize).any(|row| {
                                row[(2 * scale * 268) as usize..(2 * scale * 288) as usize]
                                    .chunks_exact(4)
                                    .any(|p| p[1].abs_diff(pixels[1]) > 100)
                            });
                            assert!(visible, "low contrast chevron {action:?}, dark={dark}");
                        }
                        if !action.shortcut(true).is_empty() {
                            assert!(has_ink(230, 296), "missing hint {action:?}");
                        }
                        assert!(!has_ink(296, 300), "clipping {action:?}");
                    }
                    let h = page.height() * scale / 2;
                    let mut canvas = vec![0; (width * h * 4) as usize];
                    painter
                        .paint(
                            &mut canvas,
                            [width, h],
                            page.rows(),
                            Some(Action::Copy),
                            dark,
                            false,
                        )
                        .unwrap();
                    assert!(canvas.chunks_exact(4).all(|p| p[3] == 255));
                }
            }
        }
    }
}
