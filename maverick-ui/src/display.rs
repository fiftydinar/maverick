//! Per-output DPI properties and the Xft resources derived from them.
//!
//! The factory default is resolution-derived: 1920x1080 is 96 DPI (1x),
//! 3840x2160 is 192 DPI (2x), and so on. Physical panel size is deliberately
//! not consulted by default because EDIDs are unreliable. Users can ask for a
//! physical match with a 24-inch 1920x1080 panel by giving the output's
//! `diagonal` (inches) or `ppi`; `scale`/`dpi` are direct overrides. The
//! `[display]` table lives in `maverick/config.toml`; the system file is the
//! base and the user file overrides only the keys it sets.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode, Window};

use crate::wallpaper::{merge_values, read_value, user_config_path};

const REFERENCE_HEIGHT: f64 = 1080.0;
/// sqrt(1920² + 1080²) / 24, the physical PPI of the 24-inch reference.
const REFERENCE_PPI: f64 = 91.787_885;
const BASE_DPI: f64 = 96.0;
const MIN_DPI: i32 = 48;
const MAX_DPI: i32 = 384;

#[derive(Clone, Default)]
struct Rule {
    scale: Option<f64>,
    dpi: Option<i32>,
    ppi: Option<f64>,
    diagonal: Option<f64>,
}

#[derive(Clone, Default)]
struct Settings {
    base: Rule,
    outputs: HashMap<String, Rule>,
}

/// Apply the configured or resolution-derived DPI to every output and publish
/// the matching global Xft.dpi. `user` includes the user config on top of the
/// system config (the greeter uses only the system file).
pub fn apply<C: Connection>(conn: &C, root: Window, user: bool) -> Result<()> {
    let settings = load(user).unwrap_or_default();
    let atom = conn.intern_atom(false, b"DPI")?.reply()?.atom;
    if atom == x11rb::NONE {
        return Ok(());
    }

    let monitors = conn.randr_get_monitors(root, true)?.reply()?;
    let mut xft_dpi = None;

    for monitor in &monitors.monitors {
        for output in &monitor.outputs {
            let name = conn
                .get_atom_name(*output)
                .ok()
                .and_then(|cookie| cookie.reply().ok())
                .map(|reply| String::from_utf8_lossy(&reply.name).into_owned())
                .unwrap_or_default();
            let rule = settings.outputs.get(&name).unwrap_or(&settings.base);
            let dpi = resolve_dpi(rule, monitor.width, monitor.height);
            set_output_dpi(conn, *output, atom, dpi)?;
            if monitor.primary || xft_dpi.is_none() {
                xft_dpi = Some(dpi);
            }
        }
    }

    if let Some(dpi) = xft_dpi {
        set_xft_dpi(conn, root, dpi)?;
    }
    conn.flush()?;
    Ok(())
}

fn resolve_dpi(rule: &Rule, width: u16, height: u16) -> i32 {
    let auto_scale = if height > 0 {
        f64::from(height) / REFERENCE_HEIGHT
    } else {
        1.0
    };
    let scale = if let Some(dpi) = rule.dpi {
        return dpi.clamp(MIN_DPI, MAX_DPI);
    } else if let Some(scale) = rule.scale {
        scale
    } else if let Some(ppi) = rule.ppi {
        ppi / REFERENCE_PPI
    } else if let Some(diagonal) = rule.diagonal.filter(|diagonal| *diagonal > 0.0) {
        let pixels = (f64::from(width).powi(2) + f64::from(height).powi(2)).sqrt();
        (pixels / diagonal) / REFERENCE_PPI
    } else {
        auto_scale
    };
    (BASE_DPI * scale)
        .round()
        .clamp(f64::from(MIN_DPI), f64::from(MAX_DPI)) as i32
}

fn set_output_dpi<C: Connection>(
    conn: &C,
    output: randr::Output,
    atom: Atom,
    dpi: i32,
) -> Result<()> {
    let integer = u32::from(AtomEnum::INTEGER);
    if let Ok(cookie) = conn.randr_get_output_property(output, atom, integer, 0, 1, false, false)
        && let Ok(reply) = cookie.reply()
        && reply.type_ == integer
        && reply.format == 32
        && reply.num_items == 1
        && reply.bytes_after == 0
        && reply
            .data
            .as_slice()
            .try_into()
            .ok()
            .map(i32::from_ne_bytes)
            == Some(dpi)
    {
        return Ok(());
    }

    conn.randr_change_output_property(
        output,
        atom,
        integer,
        32,
        PropMode::REPLACE,
        1,
        &dpi.to_ne_bytes(),
    )?;
    Ok(())
}

fn set_xft_dpi<C: Connection>(conn: &C, root: Window, dpi: i32) -> Result<()> {
    let property = AtomEnum::RESOURCE_MANAGER;
    let reply = conn
        .get_property(false, root, property, AtomEnum::STRING, 0, 1 << 20)?
        .reply()?;
    let current = String::from_utf8_lossy(&reply.value).into_owned();
    let wanted = format!("Xft.dpi: {dpi}");

    let mut lines: Vec<String> = current
        .lines()
        .filter(|line| !line.trim_start().starts_with("Xft.dpi:"))
        .map(str::to_string)
        .collect();
    lines.push(wanted);
    let next = lines.join("\n") + "\n";
    if next == current {
        return Ok(());
    }
    conn.change_property(
        PropMode::REPLACE,
        root,
        property,
        AtomEnum::STRING,
        8,
        next.len() as u32,
        next.as_bytes(),
    )?;
    Ok(())
}

fn load(user: bool) -> Option<Settings> {
    let system = read_value(Path::new("/etc/maverick/config.toml"))
        .ok()
        .flatten();
    let user_value = if user {
        user_config_path()
            .filter(|path| path.is_file())
            .and_then(|path| read_value(&path).ok().flatten())
    } else {
        None
    };
    let value = match (system, user_value) {
        (Some(system), Some(user)) => merge_values(system, user),
        (Some(system), None) => system,
        (None, Some(user)) => user,
        (None, None) => return None,
    };
    let display = value.get("display")?.as_table()?;
    let base = rule_from_table(display);
    let outputs = display
        .get("outputs")
        .and_then(toml::Value::as_table)
        .map(|outputs| {
            outputs
                .iter()
                .filter_map(|(name, value)| {
                    value
                        .as_table()
                        .map(|table| (name.clone(), rule_from_table(table)))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Settings { base, outputs })
}

fn rule_from_table(table: &toml::map::Map<String, toml::Value>) -> Rule {
    let scale = match table.get("scale") {
        Some(toml::Value::Integer(value)) => Some(*value as f64),
        Some(toml::Value::Float(value)) => Some(*value),
        _ => None,
    };
    let dpi = table
        .get("dpi")
        .and_then(toml::Value::as_integer)
        .map(|value| value.clamp(i64::from(MIN_DPI), i64::from(MAX_DPI)) as i32);
    let number = |key: &str| match table.get(key) {
        Some(toml::Value::Integer(value)) => Some(*value as f64),
        Some(toml::Value::Float(value)) => Some(*value),
        _ => None,
    };
    Rule {
        scale,
        dpi,
        ppi: number("ppi"),
        diagonal: number("diagonal"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_reference_and_doubling() {
        assert_eq!(resolve_dpi(&Rule::default(), 1920, 1080), 96);
        assert_eq!(resolve_dpi(&Rule::default(), 3840, 2160), 192);
        assert_eq!(resolve_dpi(&Rule::default(), 2560, 1440), 128);
        assert_eq!(resolve_dpi(&Rule::default(), 5120, 2880), 256);
        assert_eq!(resolve_dpi(&Rule::default(), 1280, 720), 64);
        assert_eq!(resolve_dpi(&Rule::default(), 640, 480), MIN_DPI);
    }

    #[test]
    fn manual_scale_and_dpi_win() {
        let scale = Rule {
            scale: Some(2.5),
            ..Rule::default()
        };
        assert_eq!(resolve_dpi(&scale, 1920, 1080), 240);
        let dpi = Rule {
            scale: Some(1.0),
            dpi: Some(144),
            ..Rule::default()
        };
        assert_eq!(resolve_dpi(&dpi, 3840, 2160), 144);
    }

    #[test]
    fn physical_match_uses_diagonal_or_ppi() {
        let reference = Rule {
            diagonal: Some(24.0),
            ..Rule::default()
        };
        assert_eq!(resolve_dpi(&reference, 1920, 1080), 96);

        let uhd_27 = Rule {
            ppi: Some(163.18),
            ..Rule::default()
        };
        assert_eq!(resolve_dpi(&uhd_27, 3840, 2160), 171);

        let qhd_27 = Rule {
            diagonal: Some(27.0),
            ..Rule::default()
        };
        assert_eq!(resolve_dpi(&qhd_27, 2560, 1440), 114);
    }
}
