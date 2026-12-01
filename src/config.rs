//! User preferences and named tier policies. Native launch settings are
//! selected separately and are never loaded from the working directory.

use crate::Host;
use anyhow::{Context, Result, ensure};
use crossterm::style::Color;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::PathBuf};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub appearance: Appearance,
    pub controls: Controls,
    pub presets: BTreeMap<String, Preset>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Appearance {
    pub palette: Palette,
    pub gauge: GaugeStyle,
    pub view: View,
    pub motion: Motion,
    pub colors: Colors,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Palette {
    #[default]
    Auto,
    Terminal,
    Monochrome,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GaugeStyle {
    #[default]
    Auto,
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum View {
    #[default]
    Combined,
    Instrument,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Motion {
    #[default]
    Normal,
    Reduced,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Colors {
    pub quiet: Option<Rgb>,
    pub charge: Option<Rgb>,
    pub warning: Option<Rgb>,
    pub accent: Option<Rgb>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(try_from = "String")]
pub struct Rgb(u8, u8, u8);

impl Rgb {
    pub fn terminal(self, rgb: bool) -> Color {
        let Self(r, g, b) = self;
        if rgb {
            Color::Rgb { r, g, b }
        } else {
            let level = |value| ((u16::from(value) * 5 + 127) / 255) as u8;
            Color::AnsiValue(16 + 36 * level(r) + 6 * level(g) + level(b))
        }
    }
}

impl TryFrom<String> for Rgb {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let invalid = "expected a color in #rrggbb format";
        let digits = value.strip_prefix('#').ok_or(invalid)?;
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid);
        }
        let value = u32::from_str_radix(digits, 16).map_err(|_| invalid)?;
        Ok(Self((value >> 16) as u8, (value >> 8) as u8, value as u8))
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Controls {
    pub mouse: bool,
}

impl Default for Controls {
    fn default() -> Self {
        Self { mouse: true }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub host: Host,
    pub tiers: Vec<String>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"));
        let Some(base) = xdg.filter(|path| path.is_absolute()).or(home) else {
            return Ok(Self::default());
        };
        let path = base.join("aed/config.toml");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let config: Self =
            toml::from_str(&text).with_context(|| format!("read {}", path.display()))?;
        for (name, preset) in &config.presets {
            ensure!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
                "preset names use letters, numbers, '-' and '_' in {}",
                path.display()
            );
            ensure!(
                !preset.tiers.is_empty()
                    && preset.tiers.iter().all(|model| {
                        !model.is_empty()
                            && model.trim() == model
                            && !model.chars().any(char::is_control)
                    }),
                "preset {name} requires a nonempty ordered list of model IDs in {}",
                path.display()
            );
        }
        Ok(config)
    }
}
