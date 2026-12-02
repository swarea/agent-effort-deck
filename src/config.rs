//! User preferences and named tier policies. Native launch settings are
//! selected separately and are never loaded from the working directory.

use crate::Host;
use anyhow::{Context, Result, ensure};
use crossterm::style::Color;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::PathBuf,
};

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
    pub gauge_fill: GaugeFill,
    pub mechanism: MechanismStyle,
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

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GaugeStyle {
    #[default]
    Auto,
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GaugeFill {
    #[default]
    Solid,
    Segments,
}

/// How an instrument's working parts are shown when there is room.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MechanismStyle {
    /// A small drawing in Unicode Braille and block characters.
    #[default]
    Drawn,
    /// One line of text.
    Text,
}

impl GaugeFill {
    pub fn other(self) -> Self {
        match self {
            Self::Solid => Self::Segments,
            Self::Segments => Self::Solid,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum View {
    #[default]
    Combined,
    Instrument,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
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
    /// Keys for actions, replacing each named action's default keys.
    pub keys: std::collections::BTreeMap<crate::input::Action, Vec<String>>,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            mouse: true,
            keys: Default::default(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub host: Host,
    pub tiers: Vec<String>,
    /// The instrument a new session starts with. A resumed session keeps
    /// its own unless --instrument says otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instrument: Option<crate::instrument::Kind>,
}

fn path() -> Option<PathBuf> {
    let xdg = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"));
    xdg.filter(|path| path.is_absolute())
        .or(home)
        .map(|base| base.join("aed/config.toml"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl Config {
    pub fn load() -> Result<Self> {
        let Some(path) = path() else {
            return Ok(Self::default());
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let config: Self =
            toml::from_str(&text).with_context(|| format!("read {}", path.display()))?;
        crate::input::Keymap::new(&config.controls.keys)
            .with_context(|| format!("read [controls.keys] in {}", path.display()))?;
        for (name, preset) in &config.presets {
            ensure!(
                valid_name(name),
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

/// Append an explicitly selected policy while preserving existing comments and preferences.
pub fn save_preset(name: &str, preset: &Preset) -> Result<()> {
    ensure!(
        valid_name(name),
        "preset names use letters, numbers, '-' and '_'"
    );
    let path = path().context("set XDG_CONFIG_HOME or HOME to save a preset")?;
    fs::create_dir_all(path.parent().expect("config directory"))?;
    let mut open = fs::OpenOptions::new();
    open.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: The descriptor stays open until the append completes.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(io::Error::last_os_error()).context("lock AED configuration");
        }
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let current: Config =
        toml::from_str(&text).with_context(|| format!("read {}", path.display()))?;
    ensure!(
        !current.presets.contains_key(name),
        "preset {name} already exists in {}",
        path.display()
    );
    let mut addition = format!(
        "\n[presets.{name}]\nhost = \"{}\"\ntiers = {}\n",
        preset.host.name(),
        serde_json::to_string(&preset.tiers)?
    );
    if let Some(kind) = preset.instrument {
        addition.push_str(&format!("instrument = \"{}\"\n", kind.name()));
    }
    text.push_str(&addition);
    toml::from_str::<Config>(&text).context("validate the new preset")?;
    file.write_all(addition.as_bytes())?;
    file.sync_data()?;
    Ok(())
}
