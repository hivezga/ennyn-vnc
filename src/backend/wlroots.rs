//! Sway and niri. They speak the same Wayland protocols the Hyprland backend uses for
//! capture (ext-image-copy-capture or wlr-screencopy), input (virtual keyboard and
//! pointer) and clipboard (data control), so only listing monitors and finding the focused
//! one differs: `swaymsg` and `niri msg`, both with JSON output.

use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::Monitor;

pub fn sway_available() -> bool {
    std::env::var_os("SWAYSOCK").is_some_and(|s| std::path::Path::new(&s).exists())
}

pub fn niri_available() -> bool {
    std::env::var_os("NIRI_SOCKET").is_some_and(|s| std::path::Path::new(&s).exists())
}

fn run_json(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    String::from_utf8(out.stdout).context("non-UTF-8 output")
}

pub fn sway_monitors() -> Result<Vec<Monitor>> {
    parse_sway(&run_json("swaymsg", &["-r", "-t", "get_outputs"])?)
}

pub fn niri_monitors() -> Result<Vec<Monitor>> {
    let outputs = run_json("niri", &["msg", "--json", "outputs"])?;
    let focused = run_json("niri", &["msg", "--json", "focused-output"]).ok();
    parse_niri(&outputs, focused.as_deref())
}

#[derive(Deserialize)]
struct SwayRect {
    x: i32,
    y: i32,
}

#[derive(Deserialize)]
struct SwayMode {
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct SwayOutput {
    name: String,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    scale: Option<f64>,
    rect: SwayRect,
    current_mode: Option<SwayMode>,
}

fn parse_sway(json: &str) -> Result<Vec<Monitor>> {
    let outputs: Vec<SwayOutput> = serde_json::from_str(json).context("swaymsg get_outputs")?;
    Ok(outputs
        .into_iter()
        .map(|o| {
            let (width, height) = o.current_mode.map_or((0, 0), |m| (m.width, m.height));
            Monitor {
                name: o.name,
                width,
                height,
                x: o.rect.x,
                y: o.rect.y,
                scale: o.scale.filter(|s| *s > 0.0).unwrap_or(1.0),
                focused: o.focused,
                disabled: !o.active || width == 0,
            }
        })
        .collect())
}

#[derive(Deserialize)]
struct NiriMode {
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct NiriLogical {
    x: i32,
    y: i32,
    scale: f64,
}

#[derive(Deserialize)]
struct NiriOutput {
    name: String,
    modes: Vec<NiriMode>,
    current_mode: Option<usize>,
    logical: Option<NiriLogical>,
}

#[derive(Deserialize)]
struct NiriFocused {
    name: String,
}

fn parse_niri(outputs: &str, focused: Option<&str>) -> Result<Vec<Monitor>> {
    // `niri msg --json outputs` is an object keyed by connector name.
    let map: std::collections::BTreeMap<String, NiriOutput> =
        serde_json::from_str(outputs).context("niri msg outputs")?;
    let focused = focused
        .and_then(|f| serde_json::from_str::<Option<NiriFocused>>(f).ok())
        .flatten()
        .map(|f| f.name);
    Ok(map
        .into_values()
        .map(|o| {
            let mode = o.current_mode.and_then(|i| o.modes.get(i));
            let (width, height) = mode.map_or((0, 0), |m| (m.width, m.height));
            let disabled = o.logical.is_none() || mode.is_none();
            let (x, y, scale) = o.logical.map_or((0, 0, 1.0), |l| (l.x, l.y, l.scale));
            Monitor {
                focused: focused.as_deref() == Some(o.name.as_str()),
                name: o.name,
                width,
                height,
                x,
                y,
                scale,
                disabled,
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sway_outputs() {
        let json = r#"[
          {"name":"HEADLESS-1","active":true,"focused":true,"scale":1.5,
           "rect":{"x":0,"y":0,"width":1280,"height":720},
           "current_mode":{"width":1920,"height":1080,"refresh":60000}},
          {"name":"HDMI-A-1","active":false,"focused":false,
           "rect":{"x":0,"y":0,"width":0,"height":0},"current_mode":null}
        ]"#;
        let m = parse_sway(json).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(
            (m[0].name.as_str(), m[0].width, m[0].height),
            ("HEADLESS-1", 1920, 1080)
        );
        assert!(m[0].focused && !m[0].disabled);
        assert_eq!(m[0].scale, 1.5);
        assert!(m[1].disabled);
    }

    #[test]
    fn parses_niri_outputs() {
        let outputs = r#"{
          "DP-1":{"name":"DP-1","make":"Dell","model":"U2720Q","serial":null,
            "physical_size":[600,340],
            "modes":[{"width":3840,"height":2160,"refresh_rate":60000,"is_preferred":true}],
            "current_mode":0,"vrr_supported":false,"vrr_enabled":false,
            "logical":{"x":0,"y":0,"width":1920,"height":1080,"scale":2.0,"transform":"Normal"}},
          "HDMI-A-1":{"name":"HDMI-A-1","make":"x","model":"y","serial":null,"physical_size":null,
            "modes":[],"current_mode":null,"vrr_supported":false,"vrr_enabled":false,"logical":null}
        }"#;
        let focused = r#"{"name":"DP-1","make":"Dell","model":"U2720Q"}"#;
        let m = parse_niri(outputs, Some(focused)).unwrap();
        let dp = m.iter().find(|m| m.name == "DP-1").unwrap();
        assert_eq!((dp.width, dp.height, dp.scale), (3840, 2160, 2.0));
        assert!(dp.focused && !dp.disabled);
        assert!(m.iter().find(|m| m.name == "HDMI-A-1").unwrap().disabled);
        assert!(
            !parse_niri(outputs, Some("null"))
                .unwrap()
                .iter()
                .any(|m| m.focused)
        );
    }
}
