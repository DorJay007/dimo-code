use ratatui::style::{Color, Modifier, Style};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    #[default]
    Auto,
    Dark,
    Light,
    Ansi,
}

impl ThemeMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" | "自动" => Some(Self::Auto),
            "dark" | "暗色" | "深色" => Some(Self::Dark),
            "light" | "亮色" | "浅色" => Some(Self::Light),
            "ansi" | "16" | "16色" => Some(Self::Ansi),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dark => "dark",
            Self::Light => "light",
            Self::Ansi => "ansi",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub mode: ThemeMode,
    pub resolved_light: bool,
    pub no_color: bool,

    pub accent: Color,
    pub accent_dim: Color,
    pub user_accent: Color,
    pub user_bg: Color,
    pub text: Color,
    pub muted: Color,
    pub border: Color,
    pub border_focus: Color,
    pub surface: Color,
    pub surface_highlight: Color,
    pub warn: Color,
    #[allow(dead_code)]
    pub warn_bg: Color,
    pub error: Color,
    #[allow(dead_code)]
    pub error_bg: Color,
    pub success: Color,
    pub peach: Color,

    pub code_fg: Color,
    pub code_bg: Color,

    pub syn_keyword: Color,
    pub syn_type: Color,
    pub syn_string: Color,
    pub syn_number: Color,
    pub syn_comment: Color,
    pub syn_macro: Color,

    pub diff_add_fg: Color,
    pub diff_add_bg: Color,
    pub diff_add_emph_bg: Color,
    pub diff_del_fg: Color,
    pub diff_del_bg: Color,
    pub diff_del_emph_bg: Color,
    pub diff_hunk_fg: Color,
    pub diff_hunk_bg: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark(false)
    }
}

impl Theme {
    pub fn detect() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let env_mode = std::env::var("DIMO_CODE_THEME")
            .ok()
            .and_then(|v| ThemeMode::parse(&v))
            .unwrap_or(ThemeMode::Auto);
        Self::from_mode(env_mode, no_color)
    }

    pub fn from_mode(mode: ThemeMode, no_color: bool) -> Self {
        let mut theme = match mode {
            ThemeMode::Dark => Self::dark(no_color),
            ThemeMode::Light => Self::light(no_color),
            ThemeMode::Ansi => Self::ansi(no_color),
            ThemeMode::Auto => {
                if !supports_truecolor() {
                    Self::ansi(no_color)
                } else if detect_light_background() {
                    Self::light(no_color)
                } else {
                    Self::dark(no_color)
                }
            }
        };
        theme.mode = mode;
        theme
    }

    pub fn dark(no_color: bool) -> Self {
        Self {
            mode: ThemeMode::Dark,
            resolved_light: false,
            no_color,

            accent: Color::Rgb(99, 203, 203),
            accent_dim: Color::Rgb(56, 130, 135),
            user_accent: Color::Rgb(122, 162, 247),
            user_bg: Color::Rgb(26, 33, 48),
            text: Color::Reset,
            muted: Color::Rgb(135, 149, 168),
            border: Color::Rgb(62, 74, 92),
            border_focus: Color::Rgb(99, 203, 203),
            surface: Color::Rgb(22, 27, 36),
            surface_highlight: Color::Rgb(35, 44, 62),
            warn: Color::Rgb(235, 179, 92),
            warn_bg: Color::Rgb(43, 35, 20),
            error: Color::Rgb(242, 119, 122),
            error_bg: Color::Rgb(45, 22, 26),
            success: Color::Rgb(126, 211, 136),
            peach: Color::Rgb(235, 148, 134),

            code_fg: Color::Rgb(166, 227, 227),
            code_bg: Color::Rgb(24, 30, 40),

            syn_keyword: Color::Rgb(198, 138, 242),
            syn_type: Color::Rgb(235, 198, 114),
            syn_string: Color::Rgb(149, 214, 145),
            syn_number: Color::Rgb(242, 158, 116),
            syn_comment: Color::Rgb(110, 124, 145),
            syn_macro: Color::Rgb(110, 205, 219),

            diff_add_fg: Color::Rgb(142, 224, 152),
            diff_add_bg: Color::Rgb(20, 44, 28),
            diff_add_emph_bg: Color::Rgb(36, 86, 50),
            diff_del_fg: Color::Rgb(245, 138, 140),
            diff_del_bg: Color::Rgb(48, 22, 26),
            diff_del_emph_bg: Color::Rgb(96, 36, 42),
            diff_hunk_fg: Color::Rgb(122, 162, 247),
            diff_hunk_bg: Color::Rgb(24, 34, 52),
        }
    }

    pub fn light(no_color: bool) -> Self {
        Self {
            mode: ThemeMode::Light,
            resolved_light: true,
            no_color,

            accent: Color::Rgb(13, 122, 128),
            accent_dim: Color::Rgb(72, 146, 152),
            user_accent: Color::Rgb(37, 99, 235),
            user_bg: Color::Rgb(238, 244, 255),
            text: Color::Reset,
            muted: Color::Rgb(100, 116, 139),
            border: Color::Rgb(186, 198, 214),
            border_focus: Color::Rgb(13, 122, 128),
            surface: Color::Rgb(244, 246, 250),
            surface_highlight: Color::Rgb(226, 234, 246),
            warn: Color::Rgb(180, 83, 9),
            warn_bg: Color::Rgb(255, 248, 230),
            error: Color::Rgb(190, 18, 60),
            error_bg: Color::Rgb(255, 240, 242),
            success: Color::Rgb(21, 128, 61),
            peach: Color::Rgb(194, 65, 12),

            code_fg: Color::Rgb(15, 118, 110),
            code_bg: Color::Rgb(241, 245, 249),

            syn_keyword: Color::Rgb(126, 34, 206),
            syn_type: Color::Rgb(161, 98, 7),
            syn_string: Color::Rgb(21, 128, 61),
            syn_number: Color::Rgb(194, 65, 12),
            syn_comment: Color::Rgb(100, 116, 139),
            syn_macro: Color::Rgb(2, 132, 199),

            diff_add_fg: Color::Rgb(22, 101, 52),
            diff_add_bg: Color::Rgb(220, 252, 231),
            diff_add_emph_bg: Color::Rgb(134, 239, 172),
            diff_del_fg: Color::Rgb(153, 27, 27),
            diff_del_bg: Color::Rgb(254, 226, 226),
            diff_del_emph_bg: Color::Rgb(252, 165, 165),
            diff_hunk_fg: Color::Rgb(29, 78, 216),
            diff_hunk_bg: Color::Rgb(235, 244, 255),
        }
    }

    pub fn ansi(no_color: bool) -> Self {
        Self {
            mode: ThemeMode::Ansi,
            resolved_light: false,
            no_color,

            accent: Color::Cyan,
            accent_dim: Color::Cyan,
            user_accent: Color::Blue,
            user_bg: Color::Reset,
            text: Color::Reset,
            muted: Color::DarkGray,
            border: Color::DarkGray,
            border_focus: Color::Cyan,
            surface: Color::Reset,
            surface_highlight: Color::Reset,
            warn: Color::Yellow,
            warn_bg: Color::Reset,
            error: Color::Red,
            error_bg: Color::Reset,
            success: Color::Green,
            peach: Color::Yellow,

            code_fg: Color::Cyan,
            code_bg: Color::Reset,

            syn_keyword: Color::Magenta,
            syn_type: Color::Yellow,
            syn_string: Color::Green,
            syn_number: Color::Yellow,
            syn_comment: Color::DarkGray,
            syn_macro: Color::Cyan,

            diff_add_fg: Color::Green,
            diff_add_bg: Color::Reset,
            diff_add_emph_bg: Color::Reset,
            diff_del_fg: Color::Red,
            diff_del_bg: Color::Reset,
            diff_del_emph_bg: Color::Reset,
            diff_hunk_fg: Color::Blue,
            diff_hunk_bg: Color::Reset,
        }
    }

    pub fn fg(&self, color: Color) -> Style {
        if self.no_color {
            Style::default()
        } else {
            Style::default().fg(color)
        }
    }

    pub fn style(&self, fg: Color, bg: Color) -> Style {
        if self.no_color {
            Style::default()
        } else {
            let mut style = Style::default().fg(fg);
            if bg != Color::Reset {
                style = style.bg(bg);
            }
            style
        }
    }

    pub fn pill(&self, bg: Color) -> Style {
        if self.no_color {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else {
            let fg = if self.resolved_light {
                Color::White
            } else {
                Color::Black
            };
            Style::default()
                .fg(fg)
                .bg(bg)
                .add_modifier(Modifier::BOLD)
        }
    }

    pub fn selected(&self) -> Style {
        if self.no_color || self.surface_highlight == Color::Reset {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
                .fg(self.accent)
                .bg(self.surface_highlight)
                .add_modifier(Modifier::BOLD)
        }
    }
}

fn supports_truecolor() -> bool {
    if let Ok(ct) = std::env::var("COLORTERM")
        && (ct.eq_ignore_ascii_case("truecolor") || ct.eq_ignore_ascii_case("24bit"))
    {
        return true;
    }
    if let Ok(term) = std::env::var("TERM") {
        let lower = term.to_ascii_lowercase();
        if lower == "dumb" || lower == "vt100" || lower == "ansi" {
            return false;
        }
    }
    true
}

fn detect_light_background() -> bool {
    let Ok(value) = std::env::var("COLORFGBG") else {
        return false;
    };
    let Some(bg) = value.rsplit(';').next().and_then(|v| v.parse::<u8>().ok()) else {
        return false;
    };
    matches!(bg, 7 | 15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_modes_and_no_color_preserve_semantics() {
        let dark = Theme::from_mode(ThemeMode::Dark, false);
        assert!(!dark.resolved_light);
        assert_eq!(dark.accent, Color::Rgb(99, 203, 203));

        let light = Theme::from_mode(ThemeMode::Light, false);
        assert!(light.resolved_light);
        assert_eq!(light.accent, Color::Rgb(13, 122, 128));
        assert_ne!(light.code_fg, Color::LightCyan);

        let muted = Theme::from_mode(ThemeMode::Dark, true);
        assert_eq!(muted.fg(muted.error), Style::default());
        assert!(muted.pill(muted.accent).add_modifier.contains(Modifier::REVERSED));

        assert_eq!(ThemeMode::parse("浅色"), Some(ThemeMode::Light));
        assert_eq!(ThemeMode::parse("ansi"), Some(ThemeMode::Ansi));
    }
}
