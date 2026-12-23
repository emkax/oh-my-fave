//! Shared OhMyFAVE terminal theme: a dark palette tuned to match the
//! desktop GUI's terminal colors, with role, mode and tool accents.
//! Truecolor is used when the terminal advertises it; otherwise colors are
//! mapped to the nearest xterm-256 entry so the UI still looks right.

use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};

use crate::permission::Mode;

pub mod hex {
    pub const TEXT: u32 = 0xc0caf5;
    pub const MUTED: u32 = 0x8b93b8;
    pub const FAINT: u32 = 0x565f89;
    pub const BORDER: u32 = 0x3b4261;
    pub const ACCENT: u32 = 0x7aa2f7;
    pub const ACCENT2: u32 = 0xbb9af7;
    pub const CYAN: u32 = 0x7dcfff;
    pub const OK: u32 = 0x9ece6a;
    pub const WARN: u32 = 0xe0af68;
    pub const ERR: u32 = 0xf7768e;
    pub const ORANGE: u32 = 0xff9e64;
    pub const CODE_BG: u32 = 0x1f2335;
    pub const USER_BG: u32 = 0x24283b;
    pub const ADD_BG: u32 = 0x1e3326;
    pub const DEL_BG: u32 = 0x3a1f27;
    pub const SEL_BG: u32 = 0x2f3b5c;
    pub const INK: u32 = 0x15161e;
}

fn truecolor() -> bool {
    static T: OnceLock<bool> = OnceLock::new();
    *T.get_or_init(|| {
        if std::env::var_os("OHMYFAVE_256COLOR").is_some() {
            return false;
        }
        let ct = std::env::var("COLORTERM")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let prog = std::env::var("TERM_PROGRAM").unwrap_or_default();
        ct.contains("truecolor")
            || ct.contains("24bit")
            || matches!(
                prog.as_str(),
                "iTerm.app" | "WezTerm" | "vscode" | "OhMyFAVE" | "ghostty" | "Hyper"
            )
            || std::env::var_os("WT_SESSION").is_some()
            || std::env::var_os("KITTY_WINDOW_ID").is_some()
    })
}

/// Nearest xterm-256 color for an RGB value.
pub fn to_256(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        return match r {
            0..=7 => 16,
            249..=255 => 231,
            v => 232 + ((u16::from(v) - 8) * 24 / 241).min(23) as u8,
        };
    }
    let q = |v: u8| ((u16::from(v) * 5 + 127) / 255) as u8;
    16 + 36 * q(r) + 6 * q(g) + q(b)
}

pub fn rgb(hex: u32) -> Color {
    let (r, g, b) = ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
    if truecolor() {
        Color::Rgb(r, g, b)
    } else {
        Color::Indexed(to_256(r, g, b))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub border: Color,
    pub accent: Color,
    pub accent2: Color,
    pub cyan: Color,
    pub ok: Color,
    pub warn: Color,
    pub err: Color,
    pub orange: Color,
    pub code_bg: Color,
    pub user_bg: Color,
    pub add_bg: Color,
    pub del_bg: Color,
    pub sel_bg: Color,
    pub ink: Color,
}

pub fn theme() -> &'static Theme {
    static T: OnceLock<Theme> = OnceLock::new();
    T.get_or_init(|| Theme {
        text: rgb(hex::TEXT),
        muted: rgb(hex::MUTED),
        faint: rgb(hex::FAINT),
        border: rgb(hex::BORDER),
        accent: rgb(hex::ACCENT),
        accent2: rgb(hex::ACCENT2),
        cyan: rgb(hex::CYAN),
        ok: rgb(hex::OK),
        warn: rgb(hex::WARN),
        err: rgb(hex::ERR),
        orange: rgb(hex::ORANGE),
        code_bg: rgb(hex::CODE_BG),
        user_bg: rgb(hex::USER_BG),
        add_bg: rgb(hex::ADD_BG),
        del_bg: rgb(hex::DEL_BG),
        sel_bg: rgb(hex::SEL_BG),
        ink: rgb(hex::INK),
    })
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

/// A colored pill: dark text on a colored background.
pub fn pill(c: Color) -> Style {
    Style::new()
        .fg(theme().ink)
        .bg(c)
        .add_modifier(Modifier::BOLD)
}

/// Role colors, identical to the desktop GUI's role palette.
pub fn role_color(role: &str) -> Color {
    rgb(match role {
        "project-manager" => 0xc586c0,
        "back-end" => 0x4fc1ff,
        "front-end" => 0x4ec9b0,
        "testing" => 0xdcdcaa,
        "god-mode" => 0xf48771,
        "reviewer" => 0xb5cea8,
        "security" => 0xd7ba7d,
        "devops" => 0x9cdcfe,
        _ => hex::ACCENT,
    })
}

pub fn mode_color(mode: Mode) -> Color {
    let t = theme();
    match mode {
        Mode::Plan => t.cyan,
        Mode::Ask => t.accent,
        Mode::AutoEdit => t.orange,
        Mode::Yolo => t.err,
    }
}

pub fn tool_color(name: &str) -> Color {
    let t = theme();
    match name {
        "read" | "grep" | "find" | "ls" | "web_fetch" => t.cyan,
        "edit" | "write" | "apply_patch" => t.orange,
        "bash" | "jobs" => t.accent2,
        "todo" => t.ok,
        _ => t.accent,
    }
}

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_rgb_to_the_256_color_cube_and_gray_ramp() {
        assert_eq!(to_256(0, 0, 0), 16);
        assert_eq!(to_256(255, 255, 255), 231);
        assert_eq!(to_256(255, 0, 0), 196);
        assert_eq!(to_256(0x7a, 0xa2, 0xf7), 16 + 36 * 2 + 6 * 3 + 5);
        let gray = to_256(128, 128, 128);
        assert!((232..=255).contains(&gray));
        assert_ne!(role_color("back-end"), role_color("front-end"));
        assert_eq!(mode_color(Mode::Yolo), theme().err);
    }
}
