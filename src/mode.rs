//! Classify page modes from documented canvases, never from dark cards or footers.
use serde_yaml_ng::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    #[default]
    Dark,
    Light,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Dark,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Support {
    pub dark: bool,
    pub light: bool,
}

impl Support {
    pub fn includes(self, mode: Mode) -> bool {
        match mode {
            Mode::Dark => self.dark,
            Mode::Light => self.light,
        }
    }
}

pub(crate) struct Tokens(pub Value);

impl Tokens {
    pub fn parse(document: &str) -> Self {
        let mut lines = document.lines();
        if lines.next() != Some("---") {
            return Self(Value::Null);
        }
        let mut yaml = String::new();
        for line in lines {
            if line == "---" {
                return Self(serde_yaml_ng::from_str(&yaml).unwrap_or(Value::Null));
            }
            yaml.push_str(line);
            yaml.push('\n');
        }
        Self(Value::Null)
    }

    pub fn get(&self, path: &str) -> Option<String> {
        let mut value = &self.0;
        for part in path.split('.') {
            value = value.get(part)?;
        }
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    pub fn resolved(&self, path: &str) -> Option<String> {
        let mut value = self.get(path)?;
        for _ in 0..8 {
            if let Some(reference) = value.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                value = self.get(reference)?;
            } else {
                return Some(value);
            }
        }
        None
    }

    pub fn pick(&self, paths: &[&str], valid: fn(&str) -> bool, fallback: &str) -> String {
        paths
            .iter()
            .filter_map(|path| self.resolved(path))
            .find(|v| valid(v))
            .unwrap_or_else(|| fallback.into())
    }

    pub fn canvas(&self) -> Option<String> {
        ["colors.canvas", "colors.background", "colors.bg"]
            .iter()
            .filter_map(|path| self.resolved(path))
            .find(|v| hex(v))
    }

    fn set_color(&mut self, role: &str, value: String) {
        if !self.0.is_mapping() {
            self.0 = Value::Mapping(Default::default());
        }
        if !self.0["colors"].is_mapping() {
            self.0["colors"] = Value::Mapping(Default::default());
        }
        self.0["colors"][role] = Value::String(value);
    }

    /// Only explicit mode maps and page-background tokens count as alternate modes.
    pub fn for_mode(document: &str, mode: Mode) -> Self {
        let mut tokens = Self::parse(document);
        let name = mode.name();
        for prefix in ["themes", "modes", "colorSchemes", "colors", ""] {
            let path = if prefix.is_empty() {
                name.into()
            } else {
                format!("{prefix}.{name}")
            };
            let mut node = &tokens.0;
            for part in path.split('.') {
                node = node.get(part).unwrap_or(&Value::Null);
            }
            if node.is_mapping() {
                let overlay = node.clone();
                let mut scoped = Self(overlay.clone());
                if prefix == "colors" {
                    scoped = Self(Value::Mapping(Default::default()));
                    scoped.0["colors"] = overlay.clone();
                }
                if prefix == "colors" {
                    merge(&mut tokens.0["colors"], &overlay);
                } else {
                    merge(&mut tokens.0, &overlay);
                }
                // An alternate `background` or `text` must beat the base `canvas`/`ink`.
                for (role, aliases) in [
                    ("canvas", &["canvas", "background", "bg"][..]),
                    ("ink", &["ink", "text", "text-primary", "body"][..]),
                    (
                        "surface-card",
                        &["surface-card", "surface", "surface-soft"][..],
                    ),
                    ("hairline", &["hairline", "border"][..]),
                ] {
                    let value = aliases
                        .iter()
                        .map(|alias| format!("colors.{alias}"))
                        .filter(|path| scoped.get(path).is_some())
                        .filter_map(|path| tokens.resolved(&path))
                        .find(|value| hex(value));
                    if let Some(value) = value {
                        tokens.set_color(role, value);
                    }
                }
            }
        }
        let roles: &[(&str, &[&str])] = &[
            ("canvas", &["canvas", "background", "bg"]),
            ("ink", &["ink", "text", "text-primary", "body"]),
            ("surface-card", &["surface-card", "surface", "surface-soft"]),
            ("hairline", &["hairline", "border"]),
            ("primary", &["primary", "accent"]),
        ];
        for (role, aliases) in roles {
            let value = aliases
                .iter()
                .flat_map(|alias| {
                    [
                        format!("colors.{alias}-{name}"),
                        format!("colors.{alias}-on-{name}"),
                        format!("colors.{name}-{alias}"),
                    ]
                })
                .filter_map(|path| tokens.resolved(&path))
                .find(|v| hex(v));
            if let Some(value) = value {
                tokens.set_color(role, value);
            }
        }
        // Some analyses document the alternate canvas in prose rather than YAML.
        // Require a precise page-canvas statement, not a generic mention of dark mode.
        for phrase in [
            format!("{name} mode in which the canvas drops to `{{"),
            format!("{name} mode in which the canvas switches to `{{"),
        ] {
            if let Some(rest) = document.split_once(&phrase).map(|(_, rest)| rest)
                && let Some((reference, _)) = rest.split_once("}`")
                && let Some(value) = tokens.resolved(reference).filter(|v| hex(v))
            {
                tokens.set_color("canvas", value);
            }
        }
        tokens
    }
}

fn merge(target: &mut Value, overlay: &Value) {
    if let (Some(target), Some(overlay)) = (target.as_mapping_mut(), overlay.as_mapping()) {
        for (key, value) in overlay {
            if value.is_mapping() && target.get(key).is_some_and(Value::is_mapping) {
                merge(target.get_mut(key).expect("key exists"), value);
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

pub(crate) fn hex(value: &str) -> bool {
    value
        .strip_prefix('#')
        .is_some_and(|v| matches!(v.len(), 3 | 6) && v.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn luminance(color: &str) -> f64 {
    let hex = color.trim_start_matches('#');
    let expanded = if hex.len() == 3 {
        hex.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        hex.into()
    };
    let value = u32::from_str_radix(&expanded, 16).unwrap_or(0);
    let rgb = [((value >> 16) & 255), ((value >> 8) & 255), (value & 255)].map(|c| {
        let c = c as f64 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722
}

pub fn background_mode(canvas: &str) -> Mode {
    if luminance(canvas) < 0.179 {
        Mode::Dark
    } else {
        Mode::Light
    }
}

pub fn support(document: &str) -> Support {
    let matches = |mode| {
        Tokens::for_mode(document, mode)
            .canvas()
            .is_some_and(|canvas| background_mode(&canvas) == mode)
    };
    Support {
        dark: matches(Mode::Dark),
        light: matches(Mode::Light),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_canvas_not_accent_or_dark_components() {
        let doc = "---\ncolors:\n  canvas: '#fff'\n  primary: '#000'\n  surface-dark: '#111'\n---\nDark mode is not supported.";
        assert_eq!(
            support(doc),
            Support {
                dark: false,
                light: true
            }
        );
        assert_eq!(
            support(&doc.replace("canvas: '#fff'", "canvas: '#123'")),
            Support {
                dark: true,
                light: false
            }
        );
        assert_eq!(support("no tokens"), Support::default());
    }

    #[test]
    fn explicit_dual_mode_tokens_and_maps_are_in_both_filters() {
        for doc in [
            "---\ncolors:\n  canvas-light: '#fff'\n  canvas-dark: '#111'\n---",
            "---\ncolors:\n  canvas: '#fff'\nthemes:\n  dark:\n    colors:\n      canvas: '#111'\n---",
            "---\ncolors:\n  light:\n    background: '#fff'\n  dark:\n    background: '#111'\n---",
            "---\ncolors:\n  canvas: '#fff'\n  night: '#111'\nthemes:\n  dark:\n    colors:\n      background: '{colors.night}'\n---",
            "---\ncolors:\n  paper: '#fff'\n  night: '#111'\n  canvas: '{colors.paper}'\n---\nA first-class dark mode in which the canvas drops to `{colors.night}`.",
        ] {
            assert_eq!(
                support(doc),
                Support {
                    dark: true,
                    light: true
                },
                "{doc}"
            );
        }
    }

    #[test]
    fn invalid_colors_and_reference_cycles_do_not_imply_modes() {
        for doc in [
            "---\ncolors:\n  canvas: red\n---",
            "---\ncolors:\n  canvas: '{colors.canvas}'\n---",
            "---\ncolors:\n  canvas: '#fff'\n  canvas-dark: '#eee'\n---",
        ] {
            assert!(!support(doc).dark);
        }
    }
}
