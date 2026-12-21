use std::io::IsTerminal;
use std::str::FromStr;
use std::sync::OnceLock;

use ratatui::prelude::{Color, Modifier, Span, Style};

use crate::diff::highlight::{HighlightKind, HighlightSpan};
use crate::review::agent::KnownAgent;

static THEME: OnceLock<Theme> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemePreset {
    DefaultDark,
    DefaultLight,
    LumiereDark,
    LumiereLight,
    CatppuccinMocha,
    CatppuccinLatte,
    Dracula,
    Nord,
    GruvboxDark,
    GruvboxLight,
    OneDark,
    SolarizedDark,
    SolarizedLight,
    FlexokiDark,
    FlexokiLight,
}

impl FromStr for ThemePreset {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().replace('_', "-").as_str() {
            "default-dark" | "dark" => Ok(Self::DefaultDark),
            "default-light" | "light" => Ok(Self::DefaultLight),
            "lumiere-dark" => Ok(Self::LumiereDark),
            "lumiere-light" => Ok(Self::LumiereLight),
            "catppuccin-mocha" | "mocha" => Ok(Self::CatppuccinMocha),
            "catppuccin-latte" | "latte" => Ok(Self::CatppuccinLatte),
            "dracula" => Ok(Self::Dracula),
            "nord" => Ok(Self::Nord),
            "gruvbox-dark" => Ok(Self::GruvboxDark),
            "gruvbox-light" => Ok(Self::GruvboxLight),
            "one-dark" | "onedark" => Ok(Self::OneDark),
            "solarized-dark" => Ok(Self::SolarizedDark),
            "solarized-light" => Ok(Self::SolarizedLight),
            "flexoki-dark" => Ok(Self::FlexokiDark),
            "flexoki-light" => Ok(Self::FlexokiLight),
            _ => Err(format!(
                "Unknown theme '{s}'. Valid: default-dark, default-light, lumiere-dark, lumiere-light, catppuccin-mocha, catppuccin-latte, dracula, nord, gruvbox-dark, gruvbox-light, one-dark, solarized-dark, solarized-light, flexoki-dark, flexoki-light"
            )),
        }
    }
}

impl ThemeMode {
    pub fn detect() -> Self {
        // Asking the terminal for its background writes a query to stdout, which
        // would corrupt the annotations written there when stdout is captured.
        let luma = if std::io::stdout().is_terminal() {
            terminal_light::luma()
        } else {
            terminal_light::env::bg_color().map(|color| terminal_light::Color::Ansi(color).luma())
        };
        match luma {
            Ok(luma) if luma > 0.85 => ThemeMode::Light,
            _ => ThemeMode::Dark,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MarkupColors {
    pub accent: Color,
    pub accent_muted: Color,
    pub inline_code: Color,
    pub muted: Color,
}

#[derive(Debug, Clone)]
pub struct SyntaxColors {
    pub comment: Color,
    pub keyword: Color,
    pub string: Color,
    pub number: Color,
    pub function: Color,
    pub function_macro: Color,
    pub r#type: Color,
    pub variable_builtin: Color,
    pub variable_member: Color,
    pub module: Color,
    pub operator: Color,
    pub tag: Color,
    pub attribute: Color,
    pub label: Color,
    pub punctuation: Color,
    pub default_text: Color,
    pub markup: MarkupColors,
}

#[derive(Clone, Copy)]
struct SyntaxPalette {
    comment: Color,
    keyword: Color,
    string: Color,
    number: Color,
    function: Color,
    function_macro: Color,
    r#type: Color,
    variable_builtin: Color,
    variable_member: Color,
    module: Color,
    operator: Color,
    tag: Color,
    attribute: Color,
    label: Color,
    punctuation: Color,
    default_text: Color,
}

impl SyntaxColors {
    pub const fn color(&self, kind: HighlightKind) -> Color {
        match kind {
            HighlightKind::Comment => self.comment,
            HighlightKind::Keyword => self.keyword,
            HighlightKind::String => self.string,
            HighlightKind::Number => self.number,
            HighlightKind::Function => self.function,
            HighlightKind::FunctionMacro => self.function_macro,
            HighlightKind::Type => self.r#type,
            HighlightKind::VariableBuiltin => self.variable_builtin,
            HighlightKind::VariableMember => self.variable_member,
            HighlightKind::Module => self.module,
            HighlightKind::Operator => self.operator,
            HighlightKind::Tag => self.tag,
            HighlightKind::Attribute => self.attribute,
            HighlightKind::Label => self.label,
            HighlightKind::Punctuation => self.punctuation,
            HighlightKind::MarkupHeading1
            | HighlightKind::MarkupHeading2
            | HighlightKind::MarkupLink => self.markup.accent,
            HighlightKind::MarkupCode => self.markup.inline_code,
            HighlightKind::MarkupList => self.markup.accent_muted,
            HighlightKind::MarkupStrikethrough
            | HighlightKind::MarkupLinkUrl
            | HighlightKind::MarkupQuote
            | HighlightKind::MarkupDelimiter => self.markup.muted,
            HighlightKind::MarkupHeading
            | HighlightKind::MarkupStrong
            | HighlightKind::MarkupEmphasis
            | HighlightKind::VariableParameter
            | HighlightKind::Default => self.default_text,
        }
    }

    pub const fn style(&self, kind: HighlightKind) -> Style {
        let base = Style::new().fg(self.color(kind));
        match kind {
            HighlightKind::MarkupHeading1 => {
                base.add_modifier(Modifier::BOLD.union(Modifier::UNDERLINED))
            }
            HighlightKind::MarkupHeading2
            | HighlightKind::MarkupHeading
            | HighlightKind::MarkupStrong => base.add_modifier(Modifier::BOLD),
            HighlightKind::MarkupEmphasis | HighlightKind::MarkupQuote => {
                base.add_modifier(Modifier::ITALIC)
            }
            HighlightKind::MarkupStrikethrough => base.add_modifier(Modifier::CROSSED_OUT),
            HighlightKind::MarkupLink | HighlightKind::MarkupLinkUrl => {
                base.add_modifier(Modifier::UNDERLINED)
            }
            _ => base,
        }
    }

    pub fn render_line_spans<'a>(
        &self,
        tokens: &[HighlightSpan],
        bg: Option<Color>,
    ) -> Vec<Span<'a>> {
        let bg_color = bg.unwrap_or(Color::Reset);
        let mut prev_fg = None;
        tokens
            .iter()
            .map(|token| {
                let style = self.resolve_token_style(token, prev_fg).bg(bg_color);
                prev_fg = style.fg;
                Span::styled(token.text.clone(), style)
            })
            .collect()
    }

    pub fn render_styled_spans(
        &self,
        tokens: &[HighlightSpan],
        base_style: Style,
    ) -> Vec<Span<'static>> {
        tokens
            .iter()
            .map(|token| {
                let style = token.kind.map_or_else(
                    || base_style.fg(self.default_text),
                    |kind| base_style.patch(self.style(kind)),
                );
                Span::styled(token.text.clone(), style)
            })
            .collect()
    }

    fn resolve_token_style(&self, token: &HighlightSpan, prev_fg: Option<Color>) -> Style {
        match token.kind {
            Some(kind) => self.style(kind),
            None if token.text.bytes().all(|b| b == b' ' || b == b'\t') => {
                Style::default().fg(prev_fg.unwrap_or(self.default_text))
            }
            None => Style::default().fg(self.default_text),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DiffColors {
    pub added_bg: Color,
    pub added_gutter_bg: Color,
    pub added_gutter_fg: Color,
    pub deleted_bg: Color,
    pub deleted_gutter_bg: Color,
    pub deleted_gutter_fg: Color,
    pub context_bg: Color,
    pub empty_placeholder_fg: Color,
    pub added_word_bg: Color,
    pub deleted_word_bg: Color,
    pub selection_tint: Color,
}

#[derive(Debug, Clone)]
pub struct UiColors {
    pub bg: Color,
    pub surface_code: Color,
    pub surface_raised: Color,
    pub selection_bg: Color,
    pub selection_inactive_bg: Color,
    pub border: Color,
    pub border_focused: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub line_number: Color,
    pub accent: Color,
    pub accent_muted: Color,
    pub inline_code_fg: Color,
    pub added: Color,
    pub modified: Color,
    pub deleted: Color,
    pub search_match_bg: Color,
    pub search_match_fg: Color,
    pub search_current_bg: Color,
    pub search_current_fg: Color,
}

#[derive(Debug, Clone)]
pub struct Theme {
    pub mode: ThemeMode,
    pub syntax: SyntaxColors,
    pub diff: DiffColors,
    pub ui: UiColors,
}

#[derive(Clone, Copy)]
struct Palette {
    mode: ThemeMode,
    bg: Color,
    surface_code: Color,
    surface_raised: Color,
    border: Color,
    border_focused: Color,
    text_primary: Color,
    text_secondary: Color,
    text_muted: Color,
    line_number: Color,
    accent: Color,
    accent_muted: Color,
    inline_code_fg: Color,
    added: Color,
    modified: Color,
    deleted: Color,
    search_match_bg: Color,
    search_match_fg: Color,
    search_current_bg: Color,
    search_current_fg: Color,
}

const LUMIERE_DARK_CANVAS: Color = rgb(0x111418);
const LUMIERE_LIGHT_CANVAS: Color = rgb(0xF5F3ED);

const fn rgb(hex: u32) -> Color {
    Color::Rgb(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

const fn resolve_canvas(bg: Color, mode: ThemeMode) -> Color {
    match bg {
        Color::Reset => match mode {
            ThemeMode::Dark => LUMIERE_DARK_CANVAS,
            ThemeMode::Light => LUMIERE_LIGHT_CANVAS,
        },
        bg => bg,
    }
}

const fn blend(base: Color, tint: Color, alpha_pct: u16) -> Color {
    match (base, tint) {
        (Color::Rgb(br, bg, bb), Color::Rgb(tr, tg, tb)) => {
            let inv = 100 - alpha_pct;
            Color::Rgb(
                ((br as u16 * inv + tr as u16 * alpha_pct) / 100) as u8,
                ((bg as u16 * inv + tg as u16 * alpha_pct) / 100) as u8,
                ((bb as u16 * inv + tb as u16 * alpha_pct) / 100) as u8,
            )
        }
        _ => tint,
    }
}

impl Theme {
    pub fn canvas_color(&self) -> Color {
        resolve_canvas(self.ui.bg, self.mode)
    }

    pub fn agent_color(&self, author_name: &str) -> Color {
        let trimmed = author_name.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("agent") {
            return self.ui.added;
        }
        match KnownAgent::from_name(trimmed) {
            Some(KnownAgent::Pi) => self.ui.added,
            Some(KnownAgent::Agy) => self.syntax.attribute,
            Some(KnownAgent::Claude) => self.syntax.label,
            Some(KnownAgent::Codex) => self.syntax.function_macro,
            Some(KnownAgent::OpenCode) => self.syntax.string,
            Some(KnownAgent::Vibe) => self.syntax.module,
            Some(KnownAgent::Hermes) => self.syntax.keyword,
            Some(KnownAgent::Grok) => self.syntax.number,
            None => {
                let palette = [
                    self.ui.added,
                    self.syntax.function,
                    self.syntax.label,
                    self.syntax.function_macro,
                    self.syntax.string,
                    self.syntax.keyword,
                    self.syntax.number,
                ];
                let hash = trimmed.bytes().fold(0usize, |acc, byte| {
                    acc.wrapping_mul(31)
                        .wrapping_add(usize::from(byte.to_ascii_lowercase()))
                });
                palette[hash % palette.len()]
            }
        }
    }

    fn from_palette(p: Palette, diff: DiffColors, syntax: SyntaxPalette) -> Self {
        let canvas = resolve_canvas(p.bg, p.mode);
        let selection_alpha = match p.mode {
            ThemeMode::Dark => 13,
            ThemeMode::Light => 14,
        };
        let ui = UiColors {
            bg: p.bg,
            surface_code: p.surface_code,
            surface_raised: p.surface_raised,
            selection_bg: blend(canvas, p.accent, selection_alpha),
            selection_inactive_bg: p.surface_raised,
            border: p.border,
            border_focused: p.border_focused,
            text_primary: p.text_primary,
            text_secondary: p.text_secondary,
            text_muted: p.text_muted,
            line_number: p.line_number,
            accent: p.accent,
            accent_muted: p.accent_muted,
            inline_code_fg: p.inline_code_fg,
            added: p.added,
            modified: p.modified,
            deleted: p.deleted,
            search_match_bg: p.search_match_bg,
            search_match_fg: p.search_match_fg,
            search_current_bg: p.search_current_bg,
            search_current_fg: p.search_current_fg,
        };
        let syntax = SyntaxColors {
            comment: syntax.comment,
            keyword: syntax.keyword,
            string: syntax.string,
            number: syntax.number,
            function: syntax.function,
            function_macro: syntax.function_macro,
            r#type: syntax.r#type,
            variable_builtin: syntax.variable_builtin,
            variable_member: syntax.variable_member,
            module: syntax.module,
            operator: syntax.operator,
            tag: syntax.tag,
            attribute: syntax.attribute,
            label: syntax.label,
            punctuation: syntax.punctuation,
            default_text: syntax.default_text,
            markup: MarkupColors {
                accent: p.accent,
                accent_muted: p.accent_muted,
                inline_code: p.inline_code_fg,
                muted: p.text_muted,
            },
        };
        Self {
            mode: p.mode,
            syntax,
            diff,
            ui,
        }
    }

    pub fn dark() -> Self {
        Self::lumiere_dark_variant(true)
    }

    pub fn lumiere_dark() -> Self {
        Self::lumiere_dark_variant(false)
    }

    fn lumiere_dark_variant(inherit_terminal: bool) -> Self {
        let carbon = LUMIERE_DARK_CANVAS;
        let ivory = rgb(0xE9E5D8);
        let amber = rgb(0xF0B849);
        let code_bg = rgb(0x181C22);
        let added = rgb(0x82B886);
        let deleted = rgb(0xE0726E);
        let (bg, text_primary, text_secondary, punctuation) = if inherit_terminal {
            (Color::Reset, Color::Reset, rgb(0xB8BFC9), rgb(0xB4BBC6))
        } else {
            (carbon, ivory, rgb(0xCDC9BD), rgb(0xC8C5BC))
        };

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg,
                surface_code: code_bg,
                surface_raised: rgb(0x1F242B),
                border: rgb(0x444C58),
                border_focused: blend(carbon, amber, 54),
                text_primary,
                text_secondary,
                text_muted: rgb(0x90969F),
                line_number: rgb(0x686E78),
                accent: amber,
                accent_muted: rgb(0xB89040),
                inline_code_fg: rgb(0xD4B26E),
                added,
                modified: amber,
                deleted,
                search_match_bg: rgb(0x3D3118),
                search_match_fg: text_primary,
                search_current_bg: amber,
                search_current_fg: carbon,
            },
            DiffColors {
                added_bg: rgb(0x17241B),
                added_gutter_bg: rgb(0x1F3626),
                added_gutter_fg: added,
                deleted_bg: rgb(0x26181A),
                deleted_gutter_bg: rgb(0x3D2124),
                deleted_gutter_fg: deleted,
                context_bg: code_bg,
                empty_placeholder_fg: rgb(0x232830),
                added_word_bg: rgb(0x24422C),
                deleted_word_bg: rgb(0x4A2326),
                selection_tint: rgb(0x8C6D32),
            },
            SyntaxPalette {
                comment: rgb(0x7D8590),
                keyword: rgb(0xF27B74),
                string: rgb(0x9ECBFF),
                number: rgb(0x79C0FF),
                function: rgb(0xCFA8FA),
                function_macro: rgb(0x68C4C4),
                r#type: rgb(0xE6BD6A),
                variable_builtin: rgb(0xF27B74),
                variable_member: rgb(0x94C6F5),
                module: rgb(0xE5B973),
                operator: rgb(0xF27B74),
                tag: rgb(0x88D695),
                attribute: rgb(0x8EC2F0),
                label: rgb(0xF0A07E),
                punctuation,
                default_text: text_primary,
            },
        )
    }

    pub fn light() -> Self {
        Self::lumiere_light_variant(true)
    }

    pub fn lumiere_light() -> Self {
        Self::lumiere_light_variant(false)
    }

    fn lumiere_light_variant(inherit_terminal: bool) -> Self {
        let paper = LUMIERE_LIGHT_CANVAS;
        let graphite = rgb(0x292D30);
        let deep_amber = rgb(0xB67B15);
        let amber_text = rgb(0x8E5E0C);
        let code_bg = rgb(0xECE8DE);
        let added = rgb(0x2E7239);
        let modified = rgb(0x94610B);
        let deleted = rgb(0xB83B37);
        let (bg, border, text_primary, text_secondary, punctuation) = if inherit_terminal {
            (
                Color::Reset,
                rgb(0xB6BCC6),
                Color::Reset,
                rgb(0x4E555E),
                rgb(0x525861),
            )
        } else {
            (paper, rgb(0xC0B9AA), graphite, rgb(0x54585B), rgb(0x54585B))
        };

        Self::from_palette(
            Palette {
                mode: ThemeMode::Light,
                bg,
                surface_code: code_bg,
                surface_raised: rgb(0xE9E4D8),
                border,
                border_focused: deep_amber,
                text_primary,
                text_secondary,
                text_muted: rgb(0x707375),
                line_number: rgb(0x929490),
                accent: amber_text,
                accent_muted: deep_amber,
                inline_code_fg: rgb(0x85560A),
                added,
                modified,
                deleted,
                search_match_bg: rgb(0xF0DCA8),
                search_match_fg: text_primary,
                search_current_bg: modified,
                search_current_fg: paper,
            },
            DiffColors {
                added_bg: rgb(0xE6F0E4),
                added_gutter_bg: rgb(0xCBE0C7),
                added_gutter_fg: rgb(0x265E2F),
                deleted_bg: rgb(0xF7E5E3),
                deleted_gutter_bg: rgb(0xEFCBC7),
                deleted_gutter_fg: rgb(0x9B2C29),
                context_bg: code_bg,
                empty_placeholder_fg: rgb(0xDFDAD0),
                added_word_bg: rgb(0xC5DEC0),
                deleted_word_bg: rgb(0xEBC3BE),
                selection_tint: rgb(0xC9A45C),
            },
            SyntaxPalette {
                comment: rgb(0x6E7378),
                keyword: rgb(0xC22E37),
                string: rgb(0x1C4D8C),
                number: rgb(0x0E57A6),
                function: rgb(0x7546C7),
                function_macro: rgb(0x1E6B47),
                r#type: rgb(0x96550B),
                variable_builtin: rgb(0xC22E37),
                variable_member: rgb(0x0E57A6),
                module: rgb(0x96550B),
                operator: rgb(0xC22E37),
                tag: rgb(0x1F6E3D),
                attribute: rgb(0x0E57A6),
                label: rgb(0xA84F0C),
                punctuation,
                default_text: text_primary,
            },
        )
    }

    pub fn from_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Dark => Self::dark(),
            ThemeMode::Light => Self::light(),
        }
    }

    pub fn from_preset(preset: ThemePreset) -> Self {
        match preset {
            ThemePreset::DefaultDark => Self::dark(),
            ThemePreset::DefaultLight => Self::light(),
            ThemePreset::LumiereDark => Self::lumiere_dark(),
            ThemePreset::LumiereLight => Self::lumiere_light(),
            ThemePreset::CatppuccinMocha => Self::catppuccin_mocha(),
            ThemePreset::CatppuccinLatte => Self::catppuccin_latte(),
            ThemePreset::Dracula => Self::dracula(),
            ThemePreset::Nord => Self::nord(),
            ThemePreset::GruvboxDark => Self::gruvbox_dark(),
            ThemePreset::GruvboxLight => Self::gruvbox_light(),
            ThemePreset::OneDark => Self::one_dark(),
            ThemePreset::SolarizedDark => Self::solarized_dark(),
            ThemePreset::SolarizedLight => Self::solarized_light(),
            ThemePreset::FlexokiDark => Self::flexoki_dark(),
            ThemePreset::FlexokiLight => Self::flexoki_light(),
        }
    }

    pub fn catppuccin_mocha() -> Self {
        let mantle = rgb(0x181825);
        let base = rgb(0x1E1E2E);
        let surface0 = rgb(0x313244);
        let surface1 = rgb(0x45475A);
        let overlay0 = rgb(0x6C7086);
        let subtext0 = rgb(0xA6ADC8);
        let text = rgb(0xCDD6F4);
        let blue = rgb(0x89B4FA);
        let green = rgb(0xA6E3A1);
        let yellow = rgb(0xF9E2AF);
        let peach = rgb(0xFAB387);
        let red = rgb(0xF38BA8);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg: mantle,
                surface_code: base,
                surface_raised: surface0,
                border: surface1,
                border_focused: blend(mantle, blue, 60),
                text_primary: text,
                text_secondary: subtext0,
                text_muted: overlay0,
                line_number: rgb(0x585B70),
                accent: blue,
                accent_muted: blend(mantle, blue, 68),
                inline_code_fg: peach,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(mantle, yellow, 28),
                search_match_fg: text,
                search_current_bg: peach,
                search_current_fg: base,
            },
            DiffColors {
                added_bg: rgb(0x1E2823),
                added_gutter_bg: rgb(0x284632),
                added_gutter_fg: green,
                deleted_bg: rgb(0x2D1E23),
                deleted_gutter_bg: rgb(0x462832),
                deleted_gutter_fg: red,
                context_bg: base,
                empty_placeholder_fg: surface1,
                added_word_bg: rgb(0x325A3C),
                deleted_word_bg: rgb(0x64323C),
                selection_tint: blue,
            },
            SyntaxPalette {
                comment: overlay0,
                keyword: rgb(0xCBA6F7),
                string: green,
                number: peach,
                function: blue,
                function_macro: rgb(0x94E2D5),
                r#type: yellow,
                variable_builtin: red,
                variable_member: rgb(0x74C7EC),
                module: peach,
                operator: rgb(0x89DCEB),
                tag: green,
                attribute: blue,
                label: rgb(0xF5C2E7),
                punctuation: subtext0,
                default_text: text,
            },
        )
    }

    pub fn catppuccin_latte() -> Self {
        let mantle = rgb(0xE6E9EF);
        let base = rgb(0xEFF1F5);
        let surface0 = rgb(0xCCD0DA);
        let surface1 = rgb(0xBCC0CC);
        let overlay0 = rgb(0x8C8FA1);
        let subtext0 = rgb(0x5C5F77);
        let text = rgb(0x4C4F69);
        let blue = rgb(0x1E66F5);
        let green = rgb(0x40A02B);
        let yellow = rgb(0xDF8E1D);
        let peach = rgb(0xFE640B);
        let red = rgb(0xD20F39);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Light,
                bg: base,
                surface_code: mantle,
                surface_raised: surface0,
                border: surface1,
                border_focused: blue,
                text_primary: text,
                text_secondary: subtext0,
                text_muted: overlay0,
                line_number: overlay0,
                accent: blue,
                accent_muted: blend(base, blue, 65),
                inline_code_fg: peach,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(base, yellow, 35),
                search_match_fg: text,
                search_current_bg: peach,
                search_current_fg: Color::White,
            },
            DiffColors {
                added_bg: rgb(0xE6FAEB),
                added_gutter_bg: rgb(0xBEEBC8),
                added_gutter_fg: green,
                deleted_bg: rgb(0xFFEBEB),
                deleted_gutter_bg: rgb(0xFAC8C8),
                deleted_gutter_fg: red,
                context_bg: mantle,
                empty_placeholder_fg: surface1,
                added_word_bg: rgb(0xA0E6B4),
                deleted_word_bg: rgb(0xFFB4B4),
                selection_tint: blue,
            },
            SyntaxPalette {
                comment: overlay0,
                keyword: rgb(0x8839EF),
                string: green,
                number: peach,
                function: blue,
                function_macro: rgb(0x179299),
                r#type: yellow,
                variable_builtin: red,
                variable_member: rgb(0x209FB5),
                module: peach,
                operator: rgb(0x04A5E5),
                tag: green,
                attribute: blue,
                label: rgb(0xEA76CB),
                punctuation: subtext0,
                default_text: text,
            },
        )
    }

    pub fn dracula() -> Self {
        let bg = rgb(0x21222C);
        let base = rgb(0x282A36);
        let current = rgb(0x44475A);
        let comment = rgb(0x6272A4);
        let fg = rgb(0xF8F8F2);
        let purple = rgb(0xBD93F9);
        let green = rgb(0x50FA7B);
        let orange = rgb(0xFFB86C);
        let yellow = rgb(0xF1FA8C);
        let red = rgb(0xFF5555);
        let pink = rgb(0xFF79C6);
        let cyan = rgb(0x8BE9FD);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg,
                surface_code: base,
                surface_raised: current,
                border: current,
                border_focused: blend(bg, purple, 60),
                text_primary: fg,
                text_secondary: rgb(0xD6D6CE),
                text_muted: comment,
                line_number: comment,
                accent: purple,
                accent_muted: blend(bg, purple, 70),
                inline_code_fg: orange,
                added: green,
                modified: orange,
                deleted: red,
                search_match_bg: blend(bg, yellow, 25),
                search_match_fg: fg,
                search_current_bg: orange,
                search_current_fg: base,
            },
            DiffColors {
                added_bg: rgb(0x233228),
                added_gutter_bg: rgb(0x285032),
                added_gutter_fg: green,
                deleted_bg: rgb(0x322328),
                deleted_gutter_bg: rgb(0x502832),
                deleted_gutter_fg: red,
                context_bg: base,
                empty_placeholder_fg: current,
                added_word_bg: rgb(0x32643C),
                deleted_word_bg: rgb(0x64323C),
                selection_tint: purple,
            },
            SyntaxPalette {
                comment,
                keyword: pink,
                string: yellow,
                number: purple,
                function: green,
                function_macro: cyan,
                r#type: cyan,
                variable_builtin: orange,
                variable_member: fg,
                module: orange,
                operator: pink,
                tag: pink,
                attribute: green,
                label: orange,
                punctuation: fg,
                default_text: fg,
            },
        )
    }

    pub fn nord() -> Self {
        let nord0 = rgb(0x2E3440);
        let nord1 = rgb(0x3B4252);
        let nord2 = rgb(0x434C5E);
        let nord3 = rgb(0x4C566A);
        let nord4 = rgb(0xD8DEE9);
        let nord6 = rgb(0xECEFF4);
        let nord8 = rgb(0x88C0D0);
        let nord11 = rgb(0xBF616A);
        let nord12 = rgb(0xD08770);
        let nord13 = rgb(0xEBCB8B);
        let nord14 = rgb(0xA3BE8C);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg: nord0,
                surface_code: rgb(0x343B49),
                surface_raised: nord2,
                border: nord2,
                border_focused: blend(nord0, nord8, 60),
                text_primary: nord6,
                text_secondary: nord4,
                text_muted: rgb(0x7B88A1),
                line_number: nord3,
                accent: nord8,
                accent_muted: blend(nord0, nord8, 70),
                inline_code_fg: nord12,
                added: nord14,
                modified: nord13,
                deleted: nord11,
                search_match_bg: blend(nord0, nord13, 28),
                search_match_fg: nord6,
                search_current_bg: nord12,
                search_current_fg: nord0,
            },
            DiffColors {
                added_bg: rgb(0x283732),
                added_gutter_bg: rgb(0x324B3C),
                added_gutter_fg: nord14,
                deleted_bg: rgb(0x372D32),
                deleted_gutter_bg: rgb(0x4B373C),
                deleted_gutter_fg: nord11,
                context_bg: nord1,
                empty_placeholder_fg: nord1,
                added_word_bg: rgb(0x3C644B),
                deleted_word_bg: rgb(0x6E4146),
                selection_tint: nord8,
            },
            SyntaxPalette {
                comment: nord3,
                keyword: rgb(0x81A1C1),
                string: nord14,
                number: rgb(0xB48EAD),
                function: nord8,
                function_macro: rgb(0x8FBCBB),
                r#type: nord13,
                variable_builtin: nord11,
                variable_member: nord4,
                module: nord12,
                operator: rgb(0x81A1C1),
                tag: rgb(0x81A1C1),
                attribute: nord8,
                label: nord12,
                punctuation: nord4,
                default_text: nord6,
            },
        )
    }

    pub fn gruvbox_dark() -> Self {
        let bg = rgb(0x282828);
        let bg1 = rgb(0x3C3836);
        let bg2 = rgb(0x504945);
        let gray = rgb(0x928374);
        let fg = rgb(0xEBDBB2);
        let fg2 = rgb(0xD5C4A1);
        let yellow = rgb(0xFABD2F);
        let orange = rgb(0xFE8019);
        let green = rgb(0xB8BB26);
        let red = rgb(0xFB4934);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg,
                surface_code: rgb(0x32302F),
                surface_raised: bg1,
                border: bg2,
                border_focused: blend(bg, yellow, 60),
                text_primary: fg,
                text_secondary: fg2,
                text_muted: gray,
                line_number: rgb(0x7C6F64),
                accent: yellow,
                accent_muted: blend(bg, yellow, 70),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(bg, yellow, 28),
                search_match_fg: fg,
                search_current_bg: orange,
                search_current_fg: bg,
            },
            DiffColors {
                added_bg: rgb(0x283223),
                added_gutter_bg: rgb(0x3C5032),
                added_gutter_fg: green,
                deleted_bg: rgb(0x372323),
                deleted_gutter_bg: rgb(0x553232),
                deleted_gutter_fg: red,
                context_bg: rgb(0x32302F),
                empty_placeholder_fg: bg1,
                added_word_bg: rgb(0x466437),
                deleted_word_bg: rgb(0x733732),
                selection_tint: yellow,
            },
            SyntaxPalette {
                comment: gray,
                keyword: red,
                string: green,
                number: rgb(0xD3869B),
                function: green,
                function_macro: rgb(0x8EC07C),
                r#type: yellow,
                variable_builtin: orange,
                variable_member: fg,
                module: orange,
                operator: red,
                tag: rgb(0x8EC07C),
                attribute: rgb(0x83A598),
                label: orange,
                punctuation: fg,
                default_text: fg,
            },
        )
    }

    pub fn gruvbox_light() -> Self {
        let bg = rgb(0xFBF1C7);
        let bg1 = rgb(0xEBDBB2);
        let bg2 = rgb(0xD5C4A1);
        let gray = rgb(0x928374);
        let fg = rgb(0x3C3836);
        let fg2 = rgb(0x504945);
        let yellow = rgb(0xB57614);
        let orange = rgb(0xAF3A03);
        let green = rgb(0x79740E);
        let red = rgb(0xCC241D);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Light,
                bg,
                surface_code: rgb(0xF2E5BC),
                surface_raised: bg1,
                border: bg2,
                border_focused: yellow,
                text_primary: fg,
                text_secondary: fg2,
                text_muted: gray,
                line_number: gray,
                accent: yellow,
                accent_muted: blend(bg, yellow, 65),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(bg, yellow, 35),
                search_match_fg: fg,
                search_current_bg: orange,
                search_current_fg: Color::White,
            },
            DiffColors {
                added_bg: rgb(0xEBFAE6),
                added_gutter_bg: rgb(0xC8E6BE),
                added_gutter_fg: green,
                deleted_bg: rgb(0xFFF0EB),
                deleted_gutter_bg: rgb(0xFAD2C8),
                deleted_gutter_fg: red,
                context_bg: rgb(0xF2E5BC),
                empty_placeholder_fg: bg2,
                added_word_bg: rgb(0xB4EBA5),
                deleted_word_bg: rgb(0xFFC3B4),
                selection_tint: yellow,
            },
            SyntaxPalette {
                comment: gray,
                keyword: red,
                string: green,
                number: rgb(0xB16286),
                function: green,
                function_macro: rgb(0x689D6A),
                r#type: yellow,
                variable_builtin: orange,
                variable_member: fg,
                module: orange,
                operator: red,
                tag: rgb(0x689D6A),
                attribute: rgb(0x458588),
                label: orange,
                punctuation: fg,
                default_text: fg,
            },
        )
    }

    pub fn one_dark() -> Self {
        let bg = rgb(0x21252B);
        let base = rgb(0x282C34);
        let gutter = rgb(0x3E4451);
        let comment = rgb(0x5C6370);
        let fg = rgb(0xABB2BF);
        let blue = rgb(0x61AFEF);
        let green = rgb(0x98C379);
        let yellow = rgb(0xE5C07B);
        let orange = rgb(0xD19A66);
        let red = rgb(0xE06C75);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg,
                surface_code: base,
                surface_raised: gutter,
                border: gutter,
                border_focused: blend(bg, blue, 60),
                text_primary: fg,
                text_secondary: rgb(0x989FAC),
                text_muted: comment,
                line_number: rgb(0x4C5263),
                accent: blue,
                accent_muted: blend(bg, blue, 70),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(bg, yellow, 28),
                search_match_fg: fg,
                search_current_bg: orange,
                search_current_fg: base,
            },
            DiffColors {
                added_bg: rgb(0x233228),
                added_gutter_bg: rgb(0x325037),
                added_gutter_fg: green,
                deleted_bg: rgb(0x322326),
                deleted_gutter_bg: rgb(0x503237),
                deleted_gutter_fg: red,
                context_bg: base,
                empty_placeholder_fg: gutter,
                added_word_bg: rgb(0x376441),
                deleted_word_bg: rgb(0x6E373C),
                selection_tint: blue,
            },
            SyntaxPalette {
                comment,
                keyword: rgb(0xC678DD),
                string: green,
                number: orange,
                function: blue,
                function_macro: rgb(0x56B6C2),
                r#type: yellow,
                variable_builtin: red,
                variable_member: fg,
                module: orange,
                operator: rgb(0xC678DD),
                tag: red,
                attribute: orange,
                label: orange,
                punctuation: fg,
                default_text: fg,
            },
        )
    }

    pub fn solarized_dark() -> Self {
        let base03 = rgb(0x002B36);
        let base02 = rgb(0x073642);
        let base01 = rgb(0x586E75);
        let base0 = rgb(0x839496);
        let base1 = rgb(0x93A1A1);
        let yellow = rgb(0xB58900);
        let orange = rgb(0xCB4B16);
        let red = rgb(0xDC322F);
        let blue = rgb(0x268BD2);
        let green = rgb(0x859900);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg: base03,
                surface_code: base02,
                surface_raised: base02,
                border: rgb(0x194B57),
                border_focused: blend(base03, blue, 60),
                text_primary: base1,
                text_secondary: base0,
                text_muted: base01,
                line_number: base01,
                accent: blue,
                accent_muted: blend(base03, blue, 70),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(base03, yellow, 30),
                search_match_fg: base1,
                search_current_bg: orange,
                search_current_fg: base03,
            },
            DiffColors {
                added_bg: rgb(0x003232),
                added_gutter_bg: rgb(0x00463C),
                added_gutter_fg: green,
                deleted_bg: rgb(0x321E1E),
                deleted_gutter_bg: rgb(0x462828),
                deleted_gutter_fg: red,
                context_bg: base02,
                empty_placeholder_fg: base02,
                added_word_bg: rgb(0x14554B),
                deleted_word_bg: rgb(0x64322D),
                selection_tint: blue,
            },
            SyntaxPalette {
                comment: base01,
                keyword: green,
                string: rgb(0x2AA198),
                number: rgb(0x6C71C4),
                function: blue,
                function_macro: rgb(0xD33682),
                r#type: yellow,
                variable_builtin: orange,
                variable_member: base1,
                module: orange,
                operator: green,
                tag: blue,
                attribute: rgb(0x2AA198),
                label: orange,
                punctuation: base0,
                default_text: base0,
            },
        )
    }

    pub fn solarized_light() -> Self {
        let base3 = rgb(0xFDF6E3);
        let base2 = rgb(0xEEE8D5);
        let base1 = rgb(0x93A1A1);
        let base00 = rgb(0x657B83);
        let base01 = rgb(0x586E75);
        let yellow = rgb(0xB58900);
        let orange = rgb(0xCB4B16);
        let red = rgb(0xDC322F);
        let blue = rgb(0x268BD2);
        let green = rgb(0x859900);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Light,
                bg: base3,
                surface_code: base2,
                surface_raised: base2,
                border: rgb(0xD3CCB8),
                border_focused: blue,
                text_primary: base01,
                text_secondary: base00,
                text_muted: base1,
                line_number: base1,
                accent: blue,
                accent_muted: blend(base3, blue, 65),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: blend(base3, yellow, 35),
                search_match_fg: base01,
                search_current_bg: orange,
                search_current_fg: Color::White,
            },
            DiffColors {
                added_bg: rgb(0xE6FAEB),
                added_gutter_bg: rgb(0xC8EBD2),
                added_gutter_fg: green,
                deleted_bg: rgb(0xFFF0EE),
                deleted_gutter_bg: rgb(0xFAD2CD),
                deleted_gutter_fg: red,
                context_bg: base2,
                empty_placeholder_fg: base2,
                added_word_bg: rgb(0xAFEBBE),
                deleted_word_bg: rgb(0xFFBEB9),
                selection_tint: blue,
            },
            SyntaxPalette {
                comment: base1,
                keyword: green,
                string: rgb(0x2AA198),
                number: rgb(0x6C71C4),
                function: blue,
                function_macro: rgb(0xD33682),
                r#type: yellow,
                variable_builtin: orange,
                variable_member: base01,
                module: orange,
                operator: green,
                tag: blue,
                attribute: rgb(0x2AA198),
                label: orange,
                punctuation: base00,
                default_text: base00,
            },
        )
    }

    pub fn flexoki_dark() -> Self {
        let bg = rgb(0x100F0F);
        let bg2 = rgb(0x1C1B1A);
        let ui = rgb(0x282726);
        let ui2 = rgb(0x343331);
        let tx = rgb(0xCECDC3);
        let tx2 = rgb(0xB7B5AC);
        let tx3 = rgb(0x575653);
        let cyan = rgb(0x3AA99F);
        let green = rgb(0x879A39);
        let yellow = rgb(0xD0A215);
        let orange = rgb(0xDA702C);
        let red = rgb(0xD14D41);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Dark,
                bg,
                surface_code: bg2,
                surface_raised: ui2,
                border: ui,
                border_focused: blend(bg, cyan, 60),
                text_primary: tx,
                text_secondary: tx2,
                text_muted: rgb(0x878580),
                line_number: tx3,
                accent: cyan,
                accent_muted: blend(bg, cyan, 70),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: rgb(0x503D02),
                search_match_fg: rgb(0xFAEEC6),
                search_current_bg: orange,
                search_current_fg: bg,
            },
            DiffColors {
                added_bg: rgb(0x1A1E0C),
                added_gutter_bg: rgb(0x313D07),
                added_gutter_fg: green,
                deleted_bg: rgb(0x261312),
                deleted_gutter_bg: rgb(0x551B18),
                deleted_gutter_fg: red,
                context_bg: bg2,
                empty_placeholder_fg: ui,
                added_word_bg: rgb(0x3D4C07),
                deleted_word_bg: rgb(0x6C201C),
                selection_tint: cyan,
            },
            SyntaxPalette {
                comment: tx3,
                keyword: green,
                string: cyan,
                number: rgb(0x8B7EC8),
                function: orange,
                function_macro: rgb(0xCE5D97),
                r#type: yellow,
                variable_builtin: red,
                variable_member: rgb(0x4385BE),
                module: orange,
                operator: tx,
                tag: green,
                attribute: rgb(0x4385BE),
                label: rgb(0xCE5D97),
                punctuation: tx,
                default_text: tx,
            },
        )
    }

    pub fn flexoki_light() -> Self {
        let bg = rgb(0xFFFCF0);
        let bg2 = rgb(0xF2F0E5);
        let ui = rgb(0xE6E4D9);
        let ui2 = rgb(0xDAD8CE);
        let tx = rgb(0x100F0F);
        let tx2 = rgb(0x6F6E69);
        let tx3 = rgb(0x9F9D96);
        let cyan = rgb(0x24837B);
        let green = rgb(0x66800B);
        let yellow = rgb(0xAD8301);
        let orange = rgb(0xBC5215);
        let red = rgb(0xAF3029);

        Self::from_palette(
            Palette {
                mode: ThemeMode::Light,
                bg,
                surface_code: bg2,
                surface_raised: ui2,
                border: ui,
                border_focused: cyan,
                text_primary: tx,
                text_secondary: tx2,
                text_muted: tx3,
                line_number: tx3,
                accent: cyan,
                accent_muted: blend(bg, cyan, 65),
                inline_code_fg: orange,
                added: green,
                modified: yellow,
                deleted: red,
                search_match_bg: rgb(0xF6E2A0),
                search_match_fg: tx,
                search_current_bg: rgb(0xEC8B49),
                search_current_fg: tx,
            },
            DiffColors {
                added_bg: rgb(0xEDEECF),
                added_gutter_bg: rgb(0xCDD597),
                added_gutter_fg: green,
                deleted_bg: rgb(0xFFE1D5),
                deleted_gutter_bg: rgb(0xFDB2A2),
                deleted_gutter_fg: red,
                context_bg: bg2,
                empty_placeholder_fg: ui,
                added_word_bg: rgb(0xBEC97E),
                deleted_word_bg: rgb(0xF89A8A),
                selection_tint: cyan,
            },
            SyntaxPalette {
                comment: tx3,
                keyword: green,
                string: cyan,
                number: rgb(0x5E409D),
                function: orange,
                function_macro: rgb(0xA02F6F),
                r#type: yellow,
                variable_builtin: red,
                variable_member: rgb(0x205EA6),
                module: orange,
                operator: tx2,
                tag: green,
                attribute: rgb(0x205EA6),
                label: rgb(0xA02F6F),
                punctuation: tx2,
                default_text: tx,
            },
        )
    }
}

pub fn init(config_theme: Option<&str>) {
    // Priority: config file > env var > OS auto-detect
    let theme_name = config_theme
        .map(ToString::to_string)
        .or_else(|| std::env::var("LUMIERE_THEME").ok());

    let theme = if let Some(name) = theme_name {
        match name.parse::<ThemePreset>() {
            Ok(preset) => Theme::from_preset(preset),
            Err(err) => {
                #[expect(
                    clippy::print_stderr,
                    reason = "startup theme warning before TUI enters raw mode"
                )]
                {
                    eprintln!("\x1b[33mwarning:\x1b[0m {err}");
                }
                Theme::from_mode(ThemeMode::detect())
            }
        }
    } else {
        Theme::from_mode(ThemeMode::detect())
    };
    let _ = THEME.set(theme);
}

pub fn get() -> &'static Theme {
    THEME.get_or_init(|| Theme::from_mode(ThemeMode::detect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::cognitive_complexity,
        reason = "checks invariants across all built-in theme presets"
    )]
    fn test_presets_parse_and_satisfy_rgb_and_brand_invariants() {
        let cases = [
            ("default-dark", ThemePreset::DefaultDark, false),
            ("dark", ThemePreset::DefaultDark, false),
            ("default-light", ThemePreset::DefaultLight, false),
            ("light", ThemePreset::DefaultLight, false),
            ("lumiere-dark", ThemePreset::LumiereDark, true),
            ("lumiere-light", ThemePreset::LumiereLight, true),
            ("catppuccin-mocha", ThemePreset::CatppuccinMocha, true),
            ("catppuccin-latte", ThemePreset::CatppuccinLatte, true),
            ("dracula", ThemePreset::Dracula, true),
            ("nord", ThemePreset::Nord, true),
            ("gruvbox-dark", ThemePreset::GruvboxDark, true),
            ("gruvbox-light", ThemePreset::GruvboxLight, true),
            ("one-dark", ThemePreset::OneDark, true),
            ("solarized-dark", ThemePreset::SolarizedDark, true),
            ("solarized-light", ThemePreset::SolarizedLight, true),
            ("flexoki-dark", ThemePreset::FlexokiDark, true),
            ("flexoki-light", ThemePreset::FlexokiLight, true),
        ];
        for (name, expected, explicit_bg) in cases {
            assert_eq!(name.parse::<ThemePreset>(), Ok(expected), "preset {name}");
            let theme = Theme::from_preset(expected);
            if explicit_bg {
                assert!(
                    matches!(theme.ui.bg, Color::Rgb(_, _, _)),
                    "preset {name} should use explicit RGB bg"
                );
                assert!(
                    matches!(theme.ui.text_primary, Color::Rgb(_, _, _)),
                    "preset {name} should use explicit RGB text_primary"
                );
                assert!(
                    matches!(theme.syntax.default_text, Color::Rgb(_, _, _)),
                    "preset {name} should use explicit RGB default_text"
                );
            } else {
                assert_eq!(
                    theme.ui.bg,
                    Color::Reset,
                    "default preset {name} should inherit terminal bg"
                );
                assert_eq!(
                    theme.ui.text_primary,
                    Color::Reset,
                    "default preset {name} should inherit terminal fg"
                );
                assert_eq!(
                    theme.syntax.default_text,
                    Color::Reset,
                    "default preset {name} should inherit terminal syntax default_text"
                );
                assert_eq!(
                    theme.ui.search_match_fg,
                    Color::Reset,
                    "default preset {name} should inherit terminal search_match_fg"
                );
            }
            assert_ne!(
                theme.ui.border, theme.ui.border_focused,
                "preset {name} should distinguish focused and inactive borders"
            );
            for color in [
                theme.canvas_color(),
                theme.ui.surface_code,
                theme.ui.selection_bg,
                theme.ui.border,
                theme.ui.border_focused,
                theme.ui.accent,
                theme.diff.selection_tint,
            ] {
                assert!(
                    matches!(color, Color::Rgb(_, _, _)),
                    "preset {name} leaked non-RGB color {color:?}"
                );
            }
            let canvas = theme.canvas_color();
            assert_ne!(theme.ui.surface_code, canvas, "preset {name}");
            assert_ne!(theme.ui.selection_bg, canvas, "preset {name}");
        }
        assert!("nonexistent-theme".parse::<ThemePreset>().is_err());

        let dark = Theme::lumiere_dark();
        assert_eq!(dark.ui.bg, rgb(0x111418));
        assert_eq!(dark.ui.text_primary, rgb(0xE9E5D8));
        assert_eq!(dark.ui.accent, rgb(0xF0B849));

        let light = Theme::lumiere_light();
        assert_eq!(light.ui.bg, rgb(0xF5F3ED));
        assert_eq!(light.ui.text_primary, rgb(0x292D30));
        assert_eq!(light.ui.border_focused, rgb(0xB67B15));
    }

    #[test]
    fn test_agent_colors_resolve_aliases_and_stay_rgb_across_modes() {
        let dark = Theme::lumiere_dark();
        assert_eq!(dark.agent_color("agy"), dark.agent_color("antigravity"));
        assert_eq!(dark.agent_color("agy"), dark.syntax.attribute);
        assert_eq!(dark.agent_color("claude"), dark.agent_color("claude-code"));
        assert_eq!(dark.agent_color("claude"), dark.syntax.label);
        assert_eq!(dark.agent_color("vibe"), dark.agent_color("vibe-rs"));
        assert_eq!(dark.agent_color("vibe"), dark.syntax.module);
        assert_eq!(dark.agent_color("grok"), dark.agent_color("grok-build"));
        assert_ne!(dark.agent_color("pi"), dark.agent_color("agy"));
        assert_ne!(dark.agent_color("pi"), dark.agent_color("claude"));
        assert_ne!(dark.agent_color("codex"), dark.agent_color("agy"));
        for theme in [Theme::lumiere_dark(), Theme::lumiere_light()] {
            for name in [
                "pi",
                "agy",
                "antigravity",
                "claude",
                "claude-code",
                "codex",
                "opencode",
                "vibe",
                "vibe-rs",
                "hermes",
                "grok",
                "custom-bot",
            ] {
                assert!(matches!(theme.agent_color(name), Color::Rgb(_, _, _)));
            }
        }
    }

    #[test]
    fn test_whitespace_spans_inherit_previous_foreground() {
        use crate::diff::highlight::FileHighlighter;

        let t = Theme::lumiere_dark();
        let hl = FileHighlighter::new("def compute(x):\n    return x * 2 + 1\n", "test.py");
        let line1 = t.syntax.render_line_spans(hl.line_tokens(1), None);
        let def_idx = line1
            .iter()
            .position(|s| s.content == "def")
            .expect("def token");
        assert_eq!(line1[def_idx].style.fg, Some(t.syntax.keyword));
        assert_eq!(line1[def_idx + 1].content, " ");
        assert_eq!(line1[def_idx + 1].style.fg, Some(t.syntax.keyword));
    }

    #[test]
    fn test_markdown_styles_match_palette_and_do_not_bleed_modifiers_to_spaces() {
        use crate::diff::highlight::FileHighlighter;

        let t = Theme::lumiere_dark();
        let hl = FileHighlighter::new(
            "[docs](https://lumiere.computer) <https://example.com> **bold**\n",
            "README.md",
        );
        let spans = t.syntax.render_line_spans(hl.line_tokens(1), None);

        let docs = spans
            .iter()
            .find(|s| s.content == "docs")
            .expect("link text");
        assert_eq!(docs.style.fg, Some(t.ui.accent));
        assert!(docs.style.add_modifier.contains(Modifier::UNDERLINED));

        let url = spans
            .iter()
            .find(|s| s.content == "https://lumiere.computer")
            .expect("link url");
        assert_eq!(url.style.fg, Some(t.ui.text_muted));
        assert!(url.style.add_modifier.contains(Modifier::UNDERLINED));

        // Whitespace-only span immediately following an underlined autolink inherits fg
        // without inheriting UNDERLINED.
        let autolink_idx = spans
            .iter()
            .position(|s| s.content.contains("https://example.com"))
            .expect("autolink span");
        assert!(spans[autolink_idx]
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
        let after_autolink = &spans[autolink_idx + 1];
        assert_eq!(after_autolink.content, " ");
        assert_eq!(after_autolink.style.fg, Some(t.ui.text_muted));
        assert!(!after_autolink
            .style
            .add_modifier
            .contains(Modifier::UNDERLINED));
    }
}
