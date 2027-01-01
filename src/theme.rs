//! Argus-inspired Fluent Win11 color palette (dark & light modes).

use gpui::{Hsla, Rgba, rgb};

#[derive(Clone, Copy)]
pub struct Palette {
    pub window_bg: Hsla,
    pub layer: Hsla,
    pub layer_strong: Hsla,
    pub ink: Hsla,
    pub ink_2: Hsla,
    pub ink_3: Hsla,
    pub accent: Hsla,
    pub accent_tint: Hsla,
    pub on_accent: Hsla,
    pub stroke: Hsla,
    pub stroke_strong: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub control_checked: Hsla,
    pub hover: Hsla,
    pub hover_strong: Hsla,
    pub press: Hsla,
    pub ok: Hsla,
    pub ok_tint: Hsla,
    pub warning: Hsla,
    pub warning_tint: Hsla,
    pub danger: Hsla,
    pub close_hover: Hsla,
    pub close_active: Hsla,
    pub source_chatgpt: Hsla,
    pub source_antigravity: Hsla,
    pub switch_off: Hsla,
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a,
    }
    .into()
}

impl Palette {
    pub fn for_mode(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    /// Exact Argus dark design tokens (`resources/theme.json`).
    pub fn dark() -> Self {
        let accent: Hsla = rgb(0x4cc2ff).into();
        let ok: Hsla = rgb(0x4fd18b).into();
        let warning: Hsla = rgb(0xf4b446).into();
        Self {
            window_bg: rgb(0x202020).into(),
            layer: rgba(255, 255, 255, 0.038),
            layer_strong: rgba(255, 255, 255, 0.065),
            ink: rgb(0xf1f2f6).into(),
            ink_2: rgb(0xa9adbb).into(),
            ink_3: rgb(0x6f7384).into(),
            accent,
            accent_tint: accent.opacity(0.14),
            on_accent: rgb(0x00213b).into(),
            stroke: rgba(255, 255, 255, 0.075),
            stroke_strong: rgba(255, 255, 255, 0.13),
            control: rgba(255, 255, 255, 0.06),
            control_hover: rgba(255, 255, 255, 0.09),
            control_checked: rgba(255, 255, 255, 0.13),
            hover: rgba(255, 255, 255, 0.048),
            hover_strong: rgba(255, 255, 255, 0.085),
            press: rgba(255, 255, 255, 0.03),
            ok,
            ok_tint: ok.opacity(0.13),
            warning,
            warning_tint: warning.opacity(0.14),
            danger: rgb(0xff6a5c).into(),
            close_hover: rgb(0xc42b1c).into(),
            close_active: Hsla::from(rgb(0xc42b1c)).opacity(0.88),
            source_chatgpt: rgb(0x45c8b4).into(),
            source_antigravity: rgb(0x9b8cff).into(),
            switch_off: rgb(0x6f7384).into(),
        }
    }

    /// Exact Argus light design tokens (`resources/theme.json`).
    pub fn light() -> Self {
        let accent: Hsla = rgb(0x0067c0).into();
        let ok: Hsla = rgb(0x1f9d55).into();
        let warning: Hsla = rgb(0xc27a00).into();
        Self {
            window_bg: rgb(0xf3f3f3).into(),
            layer: rgba(255, 255, 255, 0.65),
            layer_strong: rgba(255, 255, 255, 0.88),
            ink: rgb(0x1b1c22).into(),
            ink_2: rgb(0x5b5f6d).into(),
            ink_3: rgb(0x8e92a0).into(),
            accent,
            accent_tint: accent.opacity(0.11),
            on_accent: rgb(0xffffff).into(),
            stroke: rgba(0, 0, 0, 0.075),
            stroke_strong: rgba(0, 0, 0, 0.14),
            control: rgba(255, 255, 255, 0.72),
            control_hover: rgba(250, 250, 250, 0.92),
            control_checked: rgb(0xffffff).into(),
            hover: rgba(0, 0, 0, 0.04),
            hover_strong: rgba(0, 0, 0, 0.07),
            press: rgba(0, 0, 0, 0.08),
            ok,
            ok_tint: ok.opacity(0.11),
            warning,
            warning_tint: warning.opacity(0.12),
            danger: rgb(0xc42b1c).into(),
            close_hover: rgb(0xc42b1c).into(),
            close_active: Hsla::from(rgb(0xc42b1c)).opacity(0.88),
            source_chatgpt: rgb(0x0b8273).into(),
            source_antigravity: rgb(0x6a52ec).into(),
            switch_off: rgb(0x8e92a0).into(),
        }
    }
}
