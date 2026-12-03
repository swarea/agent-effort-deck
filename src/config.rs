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
    /// The pace of every new managed session's deck.
    pub deck: Pace,
    pub presets: BTreeMap<String, Preset>,
    /// Named appearance overlays chosen with --look.
    pub looks: BTreeMap<String, Look>,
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

/// Part of an appearance, laid over the user's own with --look. A look
/// changes presentation only: never tiers, instruments or their mechanics.
#[derive(Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Look {
    /// One line for `aed looks`.
    pub about: Option<String>,
    pub palette: Option<Palette>,
    pub gauge: Option<GaugeStyle>,
    pub gauge_fill: Option<GaugeFill>,
    pub mechanism: Option<MechanismStyle>,
    pub view: Option<View>,
    pub motion: Option<Motion>,
    pub colors: Option<Colors>,
}

impl Look {
    pub fn apply(&self, appearance: &mut Appearance) {
        let base = appearance;
        base.palette = self.palette.unwrap_or(base.palette);
        base.gauge = self.gauge.unwrap_or(base.gauge);
        base.gauge_fill = self.gauge_fill.unwrap_or(base.gauge_fill);
        base.mechanism = self.mechanism.unwrap_or(base.mechanism);
        base.view = self.view.unwrap_or(base.view);
        base.motion = self.motion.unwrap_or(base.motion);
        // Each color role the look names replaces that role only.
        if let Some(colors) = &self.colors {
            base.colors.quiet = colors.quiet.or(base.colors.quiet);
            base.colors.charge = colors.charge.or(base.colors.charge);
            base.colors.warning = colors.warning.or(base.colors.warning);
            base.colors.accent = colors.accent.or(base.colors.accent);
        }
    }
}

/// Looks that come with AED. A user look of the same name replaces one.
pub fn builtin_looks() -> Vec<(&'static str, Look)> {
    vec![
        (
            "workshop",
            Look {
                about: Some("upright gauge in segments with the working parts drawn".into()),
                gauge: Some(GaugeStyle::Vertical),
                gauge_fill: Some(GaugeFill::Segments),
                mechanism: Some(MechanismStyle::Drawn),
                motion: Some(Motion::Normal),
                ..Look::default()
            },
        ),
        (
            "compact",
            Look {
                about: Some("horizontal meter and a text readout for small panes".into()),
                gauge: Some(GaugeStyle::Horizontal),
                mechanism: Some(MechanismStyle::Text),
                view: Some(View::Instrument),
                ..Look::default()
            },
        ),
        (
            "quiet",
            Look {
                about: Some("monochrome, reduced motion and a text readout".into()),
                palette: Some(Palette::Monochrome),
                motion: Some(Motion::Reduced),
                mechanism: Some(MechanismStyle::Text),
                ..Look::default()
            },
        ),
    ]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grace: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_drain: Option<f64>,
}

impl Preset {
    pub fn pace(&self) -> Pace {
        Pace {
            cycle: self.cycle,
            grace: self.grace,
            idle_drain: self.idle_drain,
        }
    }
}

/// How fast a new managed session's deck runs. The demo keeps its own
/// quick defaults, and a resumed session keeps the pace it was saved with.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Pace {
    /// Seconds a full range lasts while the agent works.
    pub cycle: Option<f64>,
    /// Seconds to recover once the charge reaches zero.
    pub grace: Option<f64>,
    /// Percent of the working drain while the agent waits for a prompt.
    pub idle_drain: Option<f64>,
}

fn path() -> Option<PathBuf> {
    use crate::platform::env_path;
    if let Some(base) = env_path("XDG_CONFIG_HOME").filter(|path| path.is_absolute()) {
        return Some(base.join("aed/config.toml"));
    }
    #[cfg(windows)]
    {
        let legacy = env_path("HOME").map(|home| home.join(".config/aed/config.toml"));
        legacy.filter(|path| path.is_file()).or_else(|| {
            crate::platform::app_data("APPDATA", "Roaming").map(|base| base.join("aed/config.toml"))
        })
    }
    #[cfg(unix)]
    crate::platform::home()
        .ok()
        .map(|home| home.join(".config/aed/config.toml"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

impl Config {
    /// Every look by name, built-in ones first, a user's look replacing a
    /// built-in one of the same name.
    pub fn all_looks(&self) -> Vec<(String, Look)> {
        let mut looks: Vec<(String, Look)> = builtin_looks()
            .into_iter()
            .filter(|(name, _)| !self.looks.contains_key(*name))
            .map(|(name, look)| (name.to_owned(), look))
            .collect();
        looks.extend(self.looks.clone());
        looks
    }

    /// A look by name: the user's own first, then the built-in ones.
    pub fn look(&self, name: &str) -> Option<Look> {
        self.looks.get(name).cloned().or_else(|| {
            builtin_looks()
                .into_iter()
                .find(|(builtin, _)| *builtin == name)
                .map(|(_, look)| look)
        })
    }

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
        for name in config.looks.keys() {
            ensure!(
                valid_name(name),
                "look names use letters, numbers, '-' and '_' in {}",
                path.display()
            );
        }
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
    let path = path()
        .context("set XDG_CONFIG_HOME to save a preset without a user configuration directory")?;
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
    ensure!(
        crate::platform::try_lock(&file, true).context("lock AED configuration")?,
        "another AED is updating the configuration"
    );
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
    for (field, value) in [
        ("cycle", preset.cycle),
        ("grace", preset.grace),
        ("idle_drain", preset.idle_drain),
    ] {
        if let Some(value) = value {
            addition.push_str(&format!("{field} = {value}\n"));
        }
    }
    text.push_str(&addition);
    toml::from_str::<Config>(&text).context("validate the new preset")?;
    file.write_all(addition.as_bytes())?;
    file.sync_data()?;
    Ok(())
}
